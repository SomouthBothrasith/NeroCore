use super::*;
use crate::SystemSampler;
use nerocore_engine::{
    metrics::Sample,
    snapshot::{SystemMetrics, SystemSnapshot},
};
use std::{io::Read, path::PathBuf};

pub struct System {
    buffer: String,
    cpu: Option<(u64, u64)>,
    disks: Vec<PathBuf>,
    zram: Vec<PathBuf>,
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

impl System {
    pub fn new() -> Self {
        let (disks, zram) = block_devices().unwrap_or_default();
        Self {
            buffer: String::with_capacity(8192),
            cpu: None,
            disks,
            zram,
        }
    }
}

/// The `stat` file of each disk and the `mm_stat` file of each zram device.
pub(super) fn block_devices() -> Result<(Vec<PathBuf>, Vec<PathBuf>), Unavailable> {
    let (mut disks, mut zram) = (Vec::new(), Vec::new());
    for e in fs::read_dir("/sys/block").map_err(reason)?.flatten() {
        let path = e.path();
        if e.file_name().as_encoded_bytes().starts_with(b"zram") {
            zram.push(path.join("mm_stat"));
        } else if path.join("device").exists() {
            disks.push(path.join("stat"));
        }
    }
    Ok((disks, zram))
}

/// RAM a zram device uses, from its `mm_stat`: compressed data plus overhead.
pub(super) fn zram_bytes(mm_stat: &str) -> Result<u64, Unavailable> {
    number(mm_stat.split_ascii_whitespace().nth(2))
}

fn contents<'a>(buf: &'a mut String, path: &Path) -> Result<&'a str, Unavailable> {
    buf.clear();
    fs::File::open(path)
        .and_then(|f| f.take(262144).read_to_string(buf))
        .map_err(reason)?;
    Ok(buf)
}

fn memory(text: &str) -> SystemMetrics {
    let total = kib(text, "MemTotal:");
    let available = kib(text, "MemAvailable:");
    let used = total.and_then(|t| t.checked_sub(available?).ok_or(Unavailable::InvalidData));
    let swap = kib(text, "SwapTotal:");
    SystemMetrics {
        physical_total_bytes: metric(total),
        available_bytes: metric(available),
        used_bytes: metric(used),
        utilization_bps: metric(used.and_then(|u| ratio(u, total?))),
        shared_bytes: metric(kib(text, "Shmem:")),
        swap_total_bytes: metric(swap),
        swap_used_bytes: metric(swap.and_then(|t| {
            t.checked_sub(kib(text, "SwapFree:")?)
                .ok_or(Unavailable::InvalidData)
        })),
        committed_bytes: metric(kib(text, "Committed_AS:")),
        commit_limit_bytes: metric(kib(text, "CommitLimit:")),
        compressed_bytes: metric(kib(text, "Zswap:")),
        ..Default::default()
    }
}

fn ratio(part: u64, total: u64) -> Result<u16, Unavailable> {
    if total == 0 || part > total {
        return Err(Unavailable::InvalidData);
    }
    Ok((u128::from(part) * 10000 / u128::from(total)) as u16)
}

fn cpu(text: &str) -> Result<(u64, u64), Unavailable> {
    let mut fields = text.split_ascii_whitespace();
    if fields.next() != Some("cpu") {
        return Err(Unavailable::InvalidData);
    }
    let (mut busy, mut idle) = (0u64, 0u64);
    for i in 0..8 {
        let sum = if matches!(i, 3 | 4) {
            &mut idle
        } else {
            &mut busy
        };
        *sum = sum
            .checked_add(number(fields.next())?)
            .ok_or(Unavailable::InvalidData)?;
    }
    Ok((busy, idle))
}

fn cpu_delta(old: Option<(u64, u64)>, new: (u64, u64)) -> Result<u16, Unavailable> {
    let (busy, idle) = old.ok_or(Unavailable::NotCollected)?;
    let b = new.0.checked_sub(busy).ok_or(Unavailable::InvalidData)?;
    let i = new.1.checked_sub(idle).ok_or(Unavailable::InvalidData)?;
    ratio(b, b.checked_add(i).ok_or(Unavailable::InvalidData)?)
}

fn psi(text: Result<&str, Unavailable>, category: &str) -> Metric<u64> {
    metric(text.and_then(|text| {
        let line = text
            .lines()
            .find(|l| l.starts_with(category))
            .ok_or(Unavailable::Unsupported)?;
        number(
            line.split_ascii_whitespace()
                .find_map(|s| s.strip_prefix("total=")),
        )
    }))
}

fn disks(buf: &mut String, paths: &[PathBuf]) -> Result<(u64, u64), Unavailable> {
    if paths.is_empty() {
        return Err(Unavailable::Unsupported);
    }
    let mut totals = (0u64, 0u64);
    for path in paths {
        let mut fields = contents(buf, path)?.split_ascii_whitespace();
        for (sum, offset) in [(&mut totals.0, 2), (&mut totals.1, 3)] {
            *sum = number(fields.nth(offset))?
                .checked_mul(512)
                .and_then(|n| sum.checked_add(n))
                .ok_or(Unavailable::InvalidData)?;
        }
    }
    Ok(totals)
}

impl SystemSampler for System {
    fn sample_system(&mut self) -> Result<SystemSnapshot, Unavailable> {
        let collected_at = now();
        let buf = &mut self.buffer;
        let mut m = memory(contents(buf, Path::new("/proc/meminfo"))?);
        m.commit_limit_enforced = metric(
            contents(buf, Path::new("/proc/sys/vm/overcommit_memory")).and_then(|s| {
                match s.trim() {
                    "2" => Ok(true),
                    "0" | "1" => Ok(false),
                    _ => Err(Unavailable::InvalidData),
                }
            }),
        );
        if !matches!(m.physical_total_bytes, Metric::Value(1..)) {
            return Err(Unavailable::InvalidData);
        }
        for path in &self.zram {
            let used = contents(buf, path).and_then(zram_bytes);
            m.compressed_bytes = metric(used.and_then(|u| match m.compressed_bytes {
                Metric::Value(n) => n.checked_add(u).ok_or(Unavailable::InvalidData),
                Metric::Missing(e) => Err(e),
            }));
        }
        let vm = contents(buf, Path::new("/proc/vmstat"));
        let swap = |key| {
            metric(vm.and_then(|s| field(s, key)).and_then(|n| {
                n.checked_mul(rustix::param::page_size() as u64)
                    .ok_or(Unavailable::InvalidData)
            }))
        };
        m.swap_in_bytes_total = swap("pswpin");
        m.swap_out_bytes_total = swap("pswpout");
        m.major_faults_total = metric(vm.and_then(|s| field(s, "pgmajfault")));
        m.oom_kills_total = metric(vm.and_then(|s| field(s, "oom_kill")));
        let pressure = contents(buf, Path::new("/proc/pressure/memory"));
        m.psi_some_us_total = psi(pressure, "some ");
        m.psi_full_us_total = psi(pressure, "full ");
        let ticks = contents(buf, Path::new("/proc/stat")).and_then(cpu);
        m.cpu_bps = metric(ticks.and_then(|t| cpu_delta(self.cpu, t)));
        self.cpu = ticks.ok();
        let io = disks(buf, &self.disks);
        m.disk_read_bytes_total = metric(io.map(|d| d.0));
        m.disk_written_bytes_total = metric(io.map(|d| d.1));
        Ok(Sample {
            collected_at,
            data: m,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_psi_reset_and_cache_accounting() {
        assert_eq!(
            psi(Err(Unavailable::Unsupported), "some "),
            Metric::Missing(Unavailable::Unsupported)
        );
        assert_eq!(
            psi(Ok("some avg10=1.20 total=123"), "some "),
            Metric::Value(123)
        );
        assert_eq!(
            cpu_delta(Some((10, 60)), (9, 80)),
            Err(Unavailable::InvalidData)
        );
        assert_eq!(cpu_delta(Some((10, 60)), (20, 90)), Ok(2500));
        let m = memory("MemTotal: 100 kB\nMemAvailable: 70 kB\nMemFree: 10 kB");
        assert_eq!(m.used_bytes, Metric::Value(30 * 1024));
        assert_eq!(m.utilization_bps, Metric::Value(3000));
        assert_eq!(
            m.commit_limit_bytes,
            Metric::Missing(Unavailable::Unsupported)
        );
    }

    #[test]
    fn live_totals_match_procfs() {
        let m = System::new().sample_system().unwrap().data;
        let text = read("/proc/meminfo").unwrap();
        for (actual, key) in [
            (m.physical_total_bytes, "MemTotal:"),
            (m.swap_total_bytes, "SwapTotal:"),
            (m.commit_limit_bytes, "CommitLimit:"),
        ] {
            assert_eq!(actual, metric(kib(&text, key)));
        }
        let vm = read("/proc/vmstat").unwrap();
        assert_eq!(m.oom_kills_total, metric(field(&vm, "oom_kill")));
    }
}
