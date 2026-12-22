//! Test-only guest supervisor and workloads. Compile with rustc, outside Cargo.
use std::{
    env, fs,
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};

const APP: &str = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice";
const MIB: usize = 1 << 20;
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn pressure(delay: u64, limit: usize) {
    while !std::path::Path::new("/go").exists() {
        sleep(ms(1));
    }
    // Keep allocated pages live. Hold surviving siblings in place on the first exit.
    let mut chunks = Vec::new();
    while chunks.len() < limit && !std::path::Path::new("/hold").exists() {
        let mut block = vec![0u8; 2 * MIB];
        for b in block.chunks_mut(4096) {
            b[0] = 1;
        }
        chunks.push(block);
        if delay > 0 {
            sleep(ms(delay));
        }
    }
    std::hint::black_box(&chunks);
    sleep(Duration::from_secs(30));
    std::hint::black_box(&chunks);
}

fn pulse() {
    while !std::path::Path::new("/go").exists() {
        sleep(ms(1));
    }
    let mut prev = Instant::now();
    let mut worst = Duration::ZERO;
    let mut late = 0;
    loop {
        sleep(ms(10));
        let now = Instant::now();
        let gap = now - prev;
        worst = worst.max(gap);
        if gap > ms(20) {
            late += 1;
        }
        prev = now;
        if std::path::Path::new("/done").exists() {
            break;
        }
    }
    println!("PULSE max_us={} over20={late}", worst.as_micros());
}

fn user(name: &str, args: &[&str], scope: Option<&str>) -> Child {
    let child = Command::new(name)
        .args(args)
        .gid(1000)
        .uid(1000)
        .spawn()
        .unwrap();
    if let Some(scope) = scope {
        let dir = format!("{APP}/{scope}.scope");
        fs::create_dir_all(&dir).unwrap();
        fs::write(format!("{dir}/cgroup.procs"), child.id().to_string()).unwrap();
        // Delegate only the test scope's bulk kill operation.
        if std::path::Path::new(&format!("{dir}/cgroup.kill")).exists() {
            std::os::unix::fs::chown(format!("{dir}/cgroup.kill"), Some(1000), Some(1000)).unwrap();
        }
    }
    child
}

fn memory() -> (u64, u64) {
    let info = fs::read_to_string("/proc/meminfo").unwrap();
    let get = |key: &str| -> u64 {
        info.lines()
            .find(|s| s.starts_with(key))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    };
    (get("MemAvailable:"), get("SwapFree:"))
}

fn run(mode: &str, job: &str) {
    let mut heartbeat = user("/bin/pulse", &[], Some("pulse"));
    let mut service = match mode {
        "guard" => Some(user("/bin/nerocore-daemon", &[], None)),
        "none" => None,
        _ => panic!(),
    };
    let (count, delay) = match job {
        "spike" => (1, "0"),
        "leak" | "outside" => (1, "12"),
        "multi" => (3, "36"),
        _ => panic!(),
    };
    let mut workers: Vec<_> = (0..count)
        .map(|_| user("/bin/hog", &[delay], (job != "outside").then_some("load")))
        .collect();
    sleep(ms(800));
    if mode == "guard" {
        assert!(
            user("/bin/nerocore", &["guard", "show"], None)
                .wait()
                .unwrap()
                .success()
        );
    }
    println!(
        "START pulse={} workers={:?} memory_kib={:?}",
        heartbeat.id(),
        workers.iter().map(Child::id).collect::<Vec<_>>(),
        memory()
    );
    let mut low = None;
    let mut first = None;
    let mut recovered = None;
    let mut minimum = u64::MAX;
    let mut swap_free = u64::MAX;
    let mut signals = Vec::new();
    let start = Instant::now();
    fs::write("/go", "").unwrap();
    while start.elapsed() < ms(16000) {
        let (available, swap) = memory();
        let now = start.elapsed().as_millis();
        minimum = minimum.min(available);
        swap_free = swap_free.min(swap);
        if available < 128 * 1024 {
            low.get_or_insert(now);
        }
        workers.retain_mut(|w| {
            if let Some(status) = w.try_wait().unwrap() {
                first.get_or_insert(now);
                signals.push((w.id(), status.signal().unwrap_or(0), now));
                fs::write("/hold", "").unwrap();
                false
            } else {
                true
            }
        });
        if let Some(at) = first {
            if available >= 160 * 1024 {
                recovered.get_or_insert(now);
            }
            if now >= at + 600 && recovered.is_some() {
                break;
            }
        }
        sleep(ms(5));
    }
    fs::write("/done", "").unwrap();
    let pulse = heartbeat.wait().unwrap();
    let service_ok = service
        .as_mut()
        .is_none_or(|s| s.try_wait().unwrap().is_none());
    for line in fs::read_to_string("/proc/vmstat")
        .unwrap()
        .lines()
        .filter(|s| s.starts_with("oom_kill "))
    {
        println!("KERNEL {line}");
    }
    println!(
        "RESULT {mode} {job} low={low:?} end={signals:?} recovered={recovered:?} min_kib={minimum} swap_free_kib={swap_free} protected_ok={} service_ok={service_ok}",
        pulse.success()
    );
    if mode == "guard" && service_ok {
        let _ = user("/bin/nerocore", &["audit"], None).wait();
    }
}

/// Several applications, each in its own scope, leave about 80 MiB available
/// before the guard starts. Ending one returns 220 MiB, which helps but stays
/// below the guest's close threshold, 20% of 2 GiB. Ending a second one
/// recovers. The kernel may count much of it as available only later.
fn chain() {
    const LEFT: u64 = 80 * 1024;
    const SIZE: u64 = 220;
    let mut heartbeat = user("/bin/pulse", &[], Some("pulse"));
    sleep(ms(300));
    let spare = memory().0 - LEFT;
    let count = spare / (SIZE * 1024);
    // The first application takes what the equal ones leave over.
    let rest = spare / 1024 - count * SIZE;
    let mut workers = Vec::new();
    for i in 0..=count {
        let chunks = if i == 0 { rest } else { SIZE } / 2;
        let scope = format!("load{i}");
        workers.push(user(
            "/bin/hog",
            &["0", &chunks.to_string()],
            Some(&scope),
        ));
    }
    fs::write("/go", "").unwrap();
    // Wait until the applications hold their memory.
    let start = Instant::now();
    while memory().0 > LEFT + 24 * 1024 && start.elapsed() < ms(5000) {
        sleep(ms(5));
    }
    sleep(ms(300));
    println!("START apps={} memory_kib={:?}", workers.len(), memory());
    let mut service = user("/bin/nerocore-daemon", &[], None);
    let start = Instant::now();
    let mut ended = Vec::new();
    // Long enough for a third action, which must not happen.
    while start.elapsed() < ms(9000) {
        workers.retain_mut(|w| match w.try_wait().unwrap() {
            Some(status) => {
                let signal = status.signal().unwrap_or(0);
                sleep(ms(200));
                ended.push((signal, start.elapsed().as_millis(), memory().0));
                false
            }
            None => true,
        });
        sleep(ms(5));
    }
    // Two applications' memory, less what the kernel does not count yet.
    let recovered = Some(memory().0).filter(|kib| *kib > LEFT + SIZE * 1024);
    fs::write("/done", "").unwrap();
    let pulse = heartbeat.wait().unwrap();
    let service_ok = service.try_wait().unwrap().is_none();
    let kernel = fs::read_to_string("/proc/vmstat").unwrap();
    for line in kernel.lines().filter(|s| s.starts_with("oom_kill ")) {
        println!("KERNEL {line}");
    }
    println!(
        "RESULT guard chain ended={} end={ended:?} recovered={recovered:?} protected_ok={} service_ok={service_ok}",
        ended.len(),
        pulse.success()
    );
    let _ = user("/bin/nerocore", &["audit"], None).wait();
}

fn main() {
    // Fail closed before starting any process or allocating a workload.
    assert_eq!(
        fs::read_to_string("/sys/class/dmi/id/product_name")
            .unwrap()
            .trim(),
        "NeroCore-Test-Guest"
    );
    assert!(
        fs::read_to_string("/proc/cmdline")
            .unwrap()
            .split_whitespace()
            .any(|x| x == "nerocore_vm_test=1")
    );
    let args: Vec<_> = env::args().collect();
    match args[0].as_str() {
        "/bin/hog" => pressure(
            args[1].parse().unwrap(),
            args.get(2).map_or(768, |n| n.parse().unwrap()),
        ),
        "/bin/pulse" => pulse(),
        _ if args[2] == "chain" => chain(),
        _ => run(&args[1], &args[2]),
    }
}
