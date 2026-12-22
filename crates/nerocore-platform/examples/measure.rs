//! Linux-only release measurements. Run inside a disposable network namespace:
//!
//! ```sh
//! unshare --user --map-current-user --net \
//!     target/release/examples/measure target/release [idle | desktop /dev/dri/renderD128 | tray | tray-low | llvmpipe | guard]
//! ```
//!
//! Every daemon, dashboard and tray agent uses temporary XDG directories with
//! warnings and automation disabled. No real process is acted on. The tray agent
//! registers with a minimal host on a private session bus. With a render node,
//! only the hardware-rendered dashboard is measured, with the default choice
//! and with Mesa explicitly selected. Use `llvmpipe` for software rendering
//! alone or `tray` for the agent alone (`tray-low` enables low-resource mode).
//!
//! Use `idle` for just the two-minute daemon baseline and
//! `desktop /dev/dri/renderD128` to measure the default dashboard and
//! daemon together for two minutes. Tray runs also time the connected daemon.
//! To account for writes on disk, set TMPDIR to a disk-backed directory.
//! Use `target/release/examples/measure scan` to time this binary's own
//! Linux process collector without starting any services.
//!
//! With `guard`, the daemon runs with the freeze guard on in dry run, which
//! signals nothing. Alone, it is measured at idle. Given a file bind-mounted
//! over `/proc/meminfo`, it is measured with memory near and below the
//! guard's threshold, without using any memory:
//!
//! ```sh
//! cp /proc/meminfo meminfo
//! unshare --user --map-root-user --mount --net sh -c '
//!     mount --bind meminfo /proc/meminfo &&
//!     exec unshare --user --map-user=$(id -u) --map-group=$(id -g) \
//!         target/release/examples/measure target/release guard meminfo'
//! ```
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This measurement driver requires Linux procfs and a headless Cage session.");
}

#[cfg(target_os = "linux")]
fn main() {
    linux::run()
}

#[cfg(target_os = "linux")]
mod linux {
    use rustix::{net::sockopt::socket_peercred, param::clock_ticks_per_second};
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixStream,
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread::{self, sleep},
        time::{Duration, Instant},
    };

    /// Extra idle processes for the large-process-set run.
    const EXTRA_PROCESSES: usize = 2000;

    struct Session {
        bin: PathBuf,
        home: tempfile::TempDir,
    }
    impl Session {
        fn cmd(&self, name: &str) -> Command {
            let mut cmd = Command::new(name);
            for key in [
                "XDG_CONFIG_HOME",
                "XDG_STATE_HOME",
                "XDG_RUNTIME_DIR",
                "XDG_CACHE_HOME",
                "XDG_DATA_HOME",
            ] {
                let path = self.home.path().join(key);
                fs::create_dir_all(&path).unwrap();
                cmd.env(key, path);
            }
            cmd.env("HOME", self.home.path())
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("WAYLAND_SOCKET")
                .env_remove("DBUS_SESSION_BUS_ADDRESS");
            cmd
        }
        fn socket(&self, role: &str) -> PathBuf {
            self.home
                .path()
                .join(format!("XDG_RUNTIME_DIR/nerocore/{role}.sock"))
        }
        fn gui(&self, cmd: &str) -> (u32, String) {
            self.send("dashboard", cmd)
        }
        fn send(&self, role: &str, cmd: &str) -> (u32, String) {
            let mut s = UnixStream::connect(self.socket(role)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let pid = socket_peercred(&s).unwrap().pid.as_raw_nonzero().get() as u32;
            writeln!(s, "{cmd}").unwrap();
            let mut line = String::new();
            BufReader::new(s).read_line(&mut line).unwrap();
            (pid, line.trim().into())
        }
        fn start(&self, extra: &str) -> Guard {
            self.start_with(false, extra)
        }
        fn start_with(&self, tray: bool, extra: &str) -> Guard {
            let path = self.home.path().join("XDG_CONFIG_HOME/nerocore");
            fs::create_dir_all(&path).unwrap();
            let low = tray && std::env::args_os().nth(2).as_deref() == Some("tray-low".as_ref());
            let config = format!(
                "version=1\n[ui]\ntray={tray}\nlow_resource={low}\n[notifications]\nenabled=false\n{extra}"
            );
            fs::write(path.join("config.toml"), config).unwrap();
            let mut child = Guard(
                self.cmd(self.bin.join("nerocore-daemon").to_str().unwrap())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            sleep(Duration::from_secs(3));
            assert!(child.0.try_wait().unwrap().is_none());
            self.cli(&["status"]);
            child
        }
        fn cli(&self, args: &[&str]) -> String {
            let out = self
                .cmd(self.bin.join("nerocore").to_str().unwrap())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?} failed");
            String::from_utf8(out.stdout).unwrap()
        }
        fn stop(&self, daemon: Guard) {
            self.cli(&["daemon", "stop", "--yes"]);
            daemon.finish();
        }
    }
    struct Guard(Child);
    impl Guard {
        fn finish(mut self) {
            let limit = Instant::now() + Duration::from_secs(10);
            while self.0.try_wait().unwrap().is_none() {
                assert!(Instant::now() < limit);
                sleep(Duration::from_millis(25));
            }
            assert!(self.0.wait().unwrap().success());
        }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    fn read(pid: u32, file: &str) -> String {
        fs::read_to_string(format!("/proc/{pid}/{file}")).unwrap()
    }
    fn field(text: &str, key: &str) -> u64 {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }
    fn counters(pid: u32) -> (u64, u64) {
        let stat = read(pid, "stat");
        let mut fields = stat.rsplit_once(')').unwrap().1.split_whitespace().skip(11);
        let mut ticks = || fields.next().unwrap().parse::<u64>().unwrap();
        (ticks() + ticks(), field(&read(pid, "io"), "write_bytes:"))
    }
    fn load() -> String {
        fs::read_to_string("/proc/loadavg")
            .unwrap()
            .split_whitespace()
            .take(3)
            .collect::<Vec<_>>()
            .join(" ")
    }
    // Use the per-client DRM render time if the driver exposes it. Multiple
    // file descriptors can share a client, so count each client once.
    fn gpu_ns(pid: u32) -> Option<u64> {
        let mut clients = std::collections::HashMap::new();
        for fd in fs::read_dir(format!("/proc/{pid}/fdinfo")).ok()?.flatten() {
            let Ok(info) = fs::read_to_string(fd.path()) else {
                continue;
            };
            let Some(id) = info.lines().find_map(|s| s.strip_prefix("drm-client-id:")) else {
                continue;
            };
            if let Some(ns) = info
                .lines()
                .find_map(|s| s.strip_prefix("drm-engine-render:"))
                .and_then(|t| t.trim().strip_suffix(" ns"))
                .and_then(|s| s.parse::<u64>().ok())
            {
                clients.insert(id.trim().to_owned(), ns);
            }
        }
        (!clients.is_empty()).then(|| clients.values().sum())
    }

    /// Sample RSS once a second. CPU is user plus system ticks over the
    /// whole window. Writes are bytes the process caused to reach storage.
    fn measure(label: &str, pid: u32, seconds: usize) {
        let before = load();
        let start = Instant::now();
        let (cpu, bytes) = counters(pid);
        let gpu = gpu_ns(pid);
        let mut rss = Vec::new();
        for _ in 0..seconds {
            sleep(Duration::from_secs(1));
            rss.push(field(&read(pid, "smaps_rollup"), "Rss:"));
        }
        let (end, written) = counters(pid);
        let elapsed = start.elapsed().as_secs_f64();
        let status = read(pid, "status");
        let pss = field(&read(pid, "smaps_rollup"), "Pss:");
        let percent = (end - cpu) as f64 * 100. / (clock_ticks_per_second() as f64 * elapsed);
        println!(
            "{label}: {elapsed:.1}s RSS KiB first={} last={} mean={} max={} | anon={} file={} shmem={} pss={} | CPU={percent:.3}% ({} ticks) write_bytes={} | load {before} -> {}",
            rss[0],
            rss[seconds - 1],
            rss.iter().sum::<u64>() / seconds as u64,
            rss.iter().max().unwrap(),
            field(&status, "RssAnon:"),
            field(&status, "RssFile:"),
            field(&status, "RssShmem:"),
            pss,
            end - cpu,
            written - bytes,
            load(),
        );
        if let (Some(before), Some(after)) = (gpu, gpu_ns(pid))
            && let Some(ns) = after.checked_sub(before)
        {
            println!("{label}: DRM render engine busy {ns} ns over {elapsed:.1}s");
        }
    }

    /// Resident KiB per mapping in `/proc/PID/smaps`, merged by path and
    /// largest first. Anonymous regions are named `[anonymous]`.
    fn mappings(pid: u32) -> Vec<(String, u64)> {
        sum_by_mapping(pid, "Rss:")
    }

    /// Sum one `smaps` field per mapping path, largest first.
    fn sum_by_mapping(pid: u32, key: &str) -> Vec<(String, u64)> {
        let mut sizes = std::collections::HashMap::<String, u64>::new();
        let mut path = String::new();
        for line in read(pid, "smaps").lines() {
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or_default();
            if !first.ends_with(':') {
                path = words.skip(4).collect::<Vec<_>>().join(" ");
                if path.is_empty() {
                    path = "[anonymous]".to_owned();
                }
            } else if first == key {
                *sizes.entry(path.clone()).or_default() += field(line, key);
            }
        }
        let mut sizes: Vec<_> = sizes.into_iter().collect();
        sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        sizes
    }

    fn file_name(path: &str) -> &str {
        path.rsplit_once('/').map_or(path, |(_, file)| file)
    }

    /// Graphics driver libraries and buffers, recognized by path.
    const DRIVERS: [&str; 14] = [
        "libnvidia-",
        "libEGL",
        "libGLX",
        "libGL.",
        "libGLdispatch",
        "libGLES",
        "libglapi",
        "libgallium",
        "libLLVM",
        "libvulkan",
        "libdrm",
        "libgbm",
        "_dri.so",
        "mesa",
    ];

    /// Resident KiB in five groups that together cover the whole process.
    fn groups(pid: u32) -> String {
        let mut kib = [0u64; 5];
        for (path, size) in mappings(pid) {
            let group = if path == "[heap]" {
                3
            } else if path.starts_with('/') && file_name(&path).starts_with("nerocore") {
                1
            } else if DRIVERS.iter().any(|d| path.contains(d)) || path.starts_with("/dev/dri") {
                0
            } else if path.starts_with('/') && !path.starts_with("/memfd:") {
                2
            } else {
                4
            };
            kib[group] += size;
        }
        format!(
            "graphics drivers {}, NeroCore code {}, other libraries {}, heap {}, other private {}",
            kib[0], kib[1], kib[2], kib[3], kib[4]
        )
    }

    /// The largest mappings by file name.
    fn largest(pid: u32, count: usize) -> String {
        mappings(pid)
            .iter()
            .take(count)
            .map(|(path, kib)| format!("{} {kib}", file_name(path)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Mesa's EGL vendor file, if another EGL vendor is installed beside it.
    fn mesa_vendor() -> Option<PathBuf> {
        let files: Vec<PathBuf> = ["/etc/glvnd/egl_vendor.d", "/usr/share/glvnd/egl_vendor.d"]
            .iter()
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        let mesa = files
            .iter()
            .find(|f| fs::read_to_string(f).is_ok_and(|t| t.contains("libEGL_mesa")))?;
        (files.len() > 1).then(|| mesa.clone())
    }

    /// With `vendor`, only that EGL vendor is offered to the dashboard.
    fn dashboard(
        session: &Session,
        daemon: &Guard,
        node: Option<&std::ffi::OsStr>,
        vendor: Option<&Path>,
        seconds: usize,
    ) {
        let mut cmd = session.cmd("dbus-run-session");
        cmd.args(["--", "cage", "--"])
            .arg(session.bin.join("nerocore-gui"))
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("XDG_SESSION_TYPE", "wayland")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let label = if let Some(device) = node {
            cmd.env("WLR_RENDERER", "gles2")
                .env("WLR_RENDER_DRM_DEVICE", device)
                .env_remove("LIBGL_ALWAYS_SOFTWARE");
            if let Some(file) = vendor {
                cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", file);
                "dashboard (GPU, Mesa only)"
            } else {
                "dashboard (GPU)"
            }
        } else {
            cmd.env("WLR_RENDERER", "pixman")
                .env("LIBGL_ALWAYS_SOFTWARE", "1");
            "dashboard (llvmpipe)"
        };
        let mut desktop = Guard(cmd.spawn().unwrap());
        let limit = Instant::now() + Duration::from_secs(15);
        while !session.socket("dashboard").exists() {
            assert!(desktop.0.try_wait().unwrap().is_none() && Instant::now() < limit);
            sleep(Duration::from_millis(100));
        }
        sleep(Duration::from_secs(5));
        let (pid, frames) = session.gui("frames");
        assert_eq!(session.gui("daemon-pid").1, daemon.0.id().to_string());
        thread::scope(|scope| {
            scope.spawn(|| measure("daemon with dashboard", daemon.0.id(), seconds));
            measure(label, pid, seconds);
        });
        println!(
            "{label}: frames {frames} -> {} over the window",
            session.gui("frames").1
        );
        println!("{label}: resident KiB by group: {}", groups(pid));
        println!("{label}: largest resident KiB: {}", largest(pid, 12));
        let private: Vec<String> = sum_by_mapping(pid, "Anonymous:")
            .iter()
            .take(12)
            .map(|(path, kib)| format!("{} {kib}", file_name(path)))
            .collect();
        println!("{label}: largest anonymous KiB: {}", private.join(", "));
        let mut stacks = 0;
        let mut regions = 0;
        for line in read(pid, "maps").lines() {
            if line.split_whitespace().nth(5).is_none() {
                regions += 1;
            }
            stacks += usize::from(line.ends_with("[stack]"));
        }
        // The largest unnamed regions: size and resident KiB, and the file
        // mapped just before, whose zero-filled data an unnamed region can be.
        let mut unnamed = Vec::new();
        let mut current: Option<(u64, u64, String)> = None;
        let mut previous = String::new();
        for line in read(pid, "smaps").lines() {
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or_default();
            if !first.ends_with(':') {
                if let Some(r) = current.take() {
                    unnamed.push(r);
                }
                match words.nth(4) {
                    None => {
                        let (a, b) = first.split_once('-').unwrap();
                        let size = u64::from_str_radix(b, 16).unwrap()
                            - u64::from_str_radix(a, 16).unwrap();
                        current = Some((size >> 10, 0, previous.clone()));
                    }
                    Some(path) => previous = file_name(path).to_owned(),
                }
            } else if first == "Rss:"
                && let Some(r) = &mut current
            {
                r.1 = field(line, "Rss:");
            }
        }
        unnamed.extend(current);
        unnamed.sort_by_key(|u| std::cmp::Reverse(u.1));
        let top: Vec<String> = unnamed
            .iter()
            .take(10)
            .map(|(size, rss, after)| format!("{rss}/{size} after {after}"))
            .collect();
        println!(
            "{label}: largest unnamed regions, resident/size KiB: {}",
            top.join(", ")
        );
        let anon = || field(&read(pid, "status"), "RssAnon:");
        let before = anon();
        let heap = session.gui("heap").1;
        let trimmed = session.gui("trim").1;
        sleep(Duration::from_millis(500));
        println!(
            "{label}: allocator before trim {heap}; after {trimmed}; RssAnon {before} -> {} KiB",
            anon()
        );
        let threads = fs::read_dir(format!("/proc/{pid}/task")).unwrap().count();
        println!("{label}: {threads} threads, {regions} unnamed mappings, {stacks} main stack");
        assert_eq!(session.gui("quit").1, "ok");
        desktop.finish();
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists() && !session.socket("dashboard").exists()
        );
        println!("{label}: process exited and released its socket");
    }

    /// Answer the StatusNotifierWatcher calls an item makes and record the
    /// services that register.
    fn watcher(address: &str, stop: &AtomicBool, items: &Mutex<Vec<String>>) {
        use dbus::{
            MessageType,
            arg::{PropMap, RefArg, Variant},
        };
        let conn = dbus::blocking::Connection::new_address(address).unwrap();
        conn.request_name("org.kde.StatusNotifierWatcher", false, false, true)
            .unwrap();
        let channel = conn.channel();
        let property = |name: &str| -> Option<Variant<Box<dyn RefArg>>> {
            Some(Variant(match name {
                "IsStatusNotifierHostRegistered" => Box::new(true),
                "ProtocolVersion" => Box::new(0i32),
                "RegisteredStatusNotifierItems" => Box::new(items.lock().unwrap().clone()),
                _ => return None,
            }))
        };
        while !stop.load(Ordering::Acquire) {
            let Some(m) = channel
                .blocking_pop_message(Duration::from_millis(200))
                .unwrap()
            else {
                continue;
            };
            if m.msg_type() != MessageType::MethodCall {
                continue;
            }
            let member = m.member().map(|m| m.to_string()).unwrap_or_default();
            let reply = match member.as_str() {
                "RegisterStatusNotifierItem" => {
                    let service: String = m.read1().unwrap();
                    let sender = m.sender().unwrap().to_string();
                    let name = if service.starts_with('/') {
                        sender
                    } else {
                        service
                    };
                    items.lock().unwrap().push(name);
                    m.method_return()
                }
                "RegisterStatusNotifierHost" => m.method_return(),
                "Get" => {
                    let (_, name): (String, String) = m.read2().unwrap();
                    match property(&name) {
                        Some(value) => m.method_return().append1(value),
                        None => m.error(
                            &"org.freedesktop.DBus.Error.UnknownProperty".into(),
                            c"unknown property",
                        ),
                    }
                }
                "GetAll" => {
                    let all: PropMap = [
                        "IsStatusNotifierHostRegistered",
                        "ProtocolVersion",
                        "RegisteredStatusNotifierItems",
                    ]
                    .into_iter()
                    .filter_map(|n| Some((n.to_owned(), property(n)?)))
                    .collect();
                    m.method_return().append1(all)
                }
                _ => m.error(
                    &"org.freedesktop.DBus.Error.UnknownMethod".into(),
                    c"unknown method",
                ),
            };
            channel.send(reply).unwrap();
            channel.flush();
        }
    }

    /// Read every property of each registered item, then again after each
    /// change signal, as a panel does to redraw the icon and tooltip.
    fn host(
        address: &str,
        stop: &AtomicBool,
        items: &Mutex<Vec<String>>,
        signals: &AtomicUsize,
        reads: &AtomicUsize,
    ) {
        let conn = dbus::blocking::Connection::new_address(address).unwrap();
        conn.add_match_no_cb("type='signal',interface='org.kde.StatusNotifierItem'")
            .unwrap();
        let refresh = |service: &str| {
            let proxy = conn.with_proxy(service, "/StatusNotifierItem", Duration::from_secs(2));
            let all: Result<(dbus::arg::PropMap,), _> = proxy.method_call(
                "org.freedesktop.DBus.Properties",
                "GetAll",
                ("org.kde.StatusNotifierItem",),
            );
            if all.is_ok() {
                reads.fetch_add(1, Ordering::Relaxed);
            }
        };
        let mut known = 0;
        while !stop.load(Ordering::Acquire) {
            let current = items.lock().unwrap().clone();
            current[known..].iter().for_each(|s| refresh(s));
            known = current.len();
            let message = conn
                .channel()
                .blocking_pop_message(Duration::from_millis(200))
                .unwrap();
            if let Some(m) = message
                && m.msg_type() == dbus::MessageType::Signal
            {
                signals.fetch_add(1, Ordering::Relaxed);
                current.iter().for_each(|s| refresh(s));
            }
        }
    }

    /// The default desktop setup keeps a tray agent after the dashboard
    /// closes. It subscribes to the daemon without starting a renderer.
    fn tray(session: &Session) {
        let mut bus = Guard(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let address = BufReader::new(bus.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let items = Arc::new(Mutex::new(Vec::new()));
        let signals = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let threads = [
            {
                let (a, s, i) = (address.clone(), stop.clone(), items.clone());
                thread::spawn(move || watcher(&a, &s, &i))
            },
            {
                let (a, s, i) = (address.clone(), stop.clone(), items.clone());
                let (n, r) = (signals.clone(), reads.clone());
                thread::spawn(move || host(&a, &s, &i, &n, &r))
            },
        ];
        sleep(Duration::from_millis(500));
        let daemon = session.start_with(true, "");
        let agent = Guard(
            session
                .cmd(session.bin.join("nerocore-gui").to_str().unwrap())
                .arg("--tray")
                .env("DBUS_SESSION_BUS_ADDRESS", &address)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let limit = Instant::now() + Duration::from_secs(15);
        while !session.socket("agent").exists()
            || session.send("agent", "status").1 != "tray icon shown"
        {
            assert!(Instant::now() < limit, "the tray agent did not register");
            sleep(Duration::from_millis(100));
        }
        let (pid, _) = session.send("agent", "ping");
        assert_eq!(pid, agent.0.id());
        sleep(Duration::from_secs(5));
        let before = (
            signals.load(Ordering::Relaxed),
            reads.load(Ordering::Relaxed),
        );
        thread::scope(|scope| {
            scope.spawn(|| measure("daemon with tray", daemon.0.id(), 60));
            measure("tray agent", pid, 60);
        });
        println!("tray agent: resident KiB by group: {}", groups(pid));
        let graphics = read(pid, "maps")
            .lines()
            .filter(|l| {
                ["libEGL", "libGL", "libgallium", "libvulkan"]
                    .iter()
                    .any(|n| l.contains(n))
            })
            .count();
        let devices = fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap()
            .flatten()
            .filter(|fd| fs::read_link(fd.path()).is_ok_and(|t| t.starts_with("/dev/dri")))
            .count();
        println!(
            "tray agent: {} change signals, {} host property reads over the window; {graphics} graphics library mappings, {devices} open GPU devices",
            signals.load(Ordering::Relaxed) - before.0,
            reads.load(Ordering::Relaxed) - before.1,
        );
        assert_eq!(session.send("agent", "quit").1, "ok");
        agent.finish();
        assert!(!session.socket("agent").exists());
        println!("tray agent: process exited and released its socket");
        session.stop(daemon);
        stop.store(true, Ordering::Release);
        threads.into_iter().for_each(|t| t.join().unwrap());
        drop(bus);
    }

    fn sequence(session: &Session) -> u64 {
        let status = session.cli(&["status", "--json"]);
        let tail = &status[status.find("\"sequence\":").unwrap() + 11..];
        tail[..tail.find(|c: char| !c.is_ascii_digit()).unwrap()]
            .parse()
            .unwrap()
    }

    /// Measure while counting samples.
    fn sampled(session: &Session, label: &str, pid: u32, seconds: usize) {
        let first = sequence(session);
        measure(label, pid, seconds);
        let rate = (sequence(session) - first) as f64 / seconds as f64;
        println!("{label}: {rate:.1} samples a second");
    }

    /// Rewrite a field of the meminfo file in place, at the same width, so
    /// a concurrent read never sees a truncated file.
    fn set(path: &Path, values: &[(&str, u64)]) {
        use std::os::unix::fs::FileExt;
        let text = fs::read_to_string(path).unwrap();
        let out: String = text
            .lines()
            .map(|line| {
                let key = line.split(':').next().unwrap();
                match values.iter().find(|(k, _)| *k == key) {
                    Some((_, kib)) => {
                        let width = line.len() - key.len() - 4;
                        format!("{key}:{kib:>width$} kB\n")
                    }
                    None => format!("{line}\n"),
                }
            })
            .collect();
        assert_eq!(out.len(), text.len(), "a value is too wide");
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.write_all_at(out.as_bytes(), 0).unwrap();
    }

    fn guard(session: &Session, meminfo: Option<&Path>) {
        if meminfo.is_none() {
            let daemon = session.start("");
            sampled(session, "guard off, idle", daemon.0.id(), 120);
            session.stop(daemon);
        }
        let daemon = session.start("[guard]\nenabled=true\ndry_run=true\n");
        let pid = daemon.0.id();
        // Let the guard thread arm and prepare.
        sleep(Duration::from_secs(2));
        print!("{}", session.cli(&["guard", "show"]));
        let locked = field(&read(pid, "status"), "VmLck:");
        println!("daemon VmLck {locked} KiB");
        let Some(meminfo) = meminfo else {
            sampled(session, "guard on, idle", pid, 120);
            session.stop(daemon);
            return;
        };
        let total = field(&fs::read_to_string("/proc/meminfo").unwrap(), "MemTotal:");
        let swap = field(&fs::read_to_string("/proc/meminfo").unwrap(), "SwapTotal:");
        let term = (total * 4 / 100).clamp(128 << 10, 1 << 20);
        println!("simulated: {total} KiB total, close threshold {term} KiB");
        // Swap nearly full, so only available memory separates the guard
        // from acting.
        for (label, available) in [
            ("2 GiB above the threshold", term + (2 << 20)),
            ("256 MiB above the threshold", term + (256 << 10)),
            ("below the threshold", term - (64 << 10)),
        ] {
            set(
                meminfo,
                &[("MemAvailable", available), ("SwapFree", swap / 100)],
            );
            sleep(Duration::from_secs(3));
            sampled(session, &format!("guard on, {label}"), pid, 60);
        }
        print!("{}", session.cli(&["guard", "show"]));
        let available = field(
            &fs::read_to_string("/proc/meminfo").unwrap(),
            "MemAvailable:",
        );
        assert!(available < term, "the meminfo file was not mounted");
        session.stop(daemon);
    }

    fn scan_cost() {
        use nerocore_platform::{ProcessScanner, native::Processes};
        use rustix::time::{ClockId, clock_gettime};
        let cpu = || {
            let t = clock_gettime(ClockId::ProcessCPUTime);
            Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
        };
        let mut scanner = Processes::default();
        let mut rows = 0;
        let mut identified = 0u64;
        let mut apps = 0;
        const SCANS: u32 = 12;
        let start = cpu();
        for _ in 0..SCANS {
            scanner
                .scan_processes(&mut |row| {
                    rows += 1;
                    identified += u64::from(row.data.identity().is_ok());
                    std::hint::black_box(row);
                })
                .unwrap();
            apps = scanner.apps().apps.len();
        }
        let mean = (cpu() - start) / SCANS;
        println!(
            "{SCANS} scans, {identified}/{rows} rows identified, {apps} app units, {mean:?} CPU per scan"
        );
    }

    pub fn run() {
        if std::env::args_os().nth(1).as_deref() == Some("scan".as_ref()) {
            scan_cost();
            return;
        }
        let bin = fs::canonicalize(
            std::env::args_os()
                .nth(1)
                .expect("pass the release binary directory"),
        )
        .unwrap();
        let node = std::env::args_os().nth(2);
        let session = Session {
            bin,
            home: tempfile::tempdir().unwrap(),
        };
        if node
            .as_deref()
            .is_some_and(|mode| mode == "tray" || mode == "tray-low")
        {
            tray(&session);
            return;
        }
        if node.as_deref() == Some("guard".as_ref()) {
            let meminfo = std::env::args_os()
                .nth(3)
                .map(|p| fs::canonicalize(p).unwrap());
            guard(&session, meminfo.as_deref());
            return;
        }
        let daemon = session.start("");
        if node.as_deref() == Some("idle".as_ref()) {
            measure("daemon idle", daemon.0.id(), 120);
            session.stop(daemon);
            return;
        }
        if node.as_deref() == Some("llvmpipe".as_ref()) {
            dashboard(&session, &daemon, None, None, 30);
            session.stop(daemon);
            return;
        }
        if node.as_deref() == Some("desktop".as_ref()) {
            let device = std::env::args_os().nth(3).expect("pass a DRM render node");
            dashboard(&session, &daemon, Some(&device), None, 120);
            session.stop(daemon);
            return;
        }
        if let Some(node) = &node {
            dashboard(&session, &daemon, Some(node), None, 30);
            if let Some(mesa) = mesa_vendor() {
                dashboard(&session, &daemon, Some(node), Some(&mesa), 30);
            }
            session.stop(daemon);
            return;
        }
        measure("daemon idle", daemon.0.id(), 120);
        dashboard(&session, &daemon, None, None, 30);
        measure("daemon after GUI exit", daemon.0.id(), 15);
        session.stop(daemon);
        tray(&session);

        // Sustained sampling at the default Critical cadence, default scans.
        let mut critical = String::from("[monitor]\n");
        for level in ["normal", "elevated", "high", "critical", "emergency"] {
            critical.push_str(&format!("{level}_interval_ms=250\n"));
        }
        let daemon = session.start(&critical);
        measure("daemon 4 Hz, default scans", daemon.0.id(), 120);
        session.stop(daemon);

        // Sustained sampling at the fastest supported cadence with 1 s scans.
        let mut fast = String::from("[monitor]\nprocess_interval_ms=1000\n");
        for level in ["normal", "elevated", "high", "critical", "emergency"] {
            fast.push_str(&format!("{level}_interval_ms=100\n"));
        }
        let daemon = session.start(&fast);
        measure("daemon 10 Hz, 1 s scans", daemon.0.id(), 120);
        session.stop(daemon);

        // Idle children add rows without adding memory pressure.
        let children: Vec<Guard> = (0..EXTRA_PROCESSES)
            .map(|_| {
                Guard(
                    Command::new("sleep")
                        .arg("900")
                        .stdin(Stdio::null())
                        .spawn()
                        .unwrap(),
                )
            })
            .collect();
        let daemon = session.start("");
        sleep(Duration::from_secs(16));
        let status = session.cli(&["status"]);
        let rows = status
            .split("processes ")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or("unknown");
        println!(
            "large process set: {} extra processes, {rows} processes in the latest scan",
            children.len()
        );
        measure("daemon default, large process set", daemon.0.id(), 60);
        let daemon_fast = {
            session.stop(daemon);
            session.start("[monitor]\nprocess_interval_ms=1000\n")
        };
        measure(
            "daemon 1 s scans, large process set",
            daemon_fast.0.id(),
            30,
        );
        session.stop(daemon_fast);
        drop(children);
        println!("{}", fs::read_to_string("/proc/net/dev").unwrap());
    }
}
