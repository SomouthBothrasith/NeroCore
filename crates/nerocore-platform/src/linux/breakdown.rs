//! Figures for "Where did my RAM go?". Read on demand, never by the sampler.
use super::*;
use nerocore_engine::breakdown::{Figures, MAX_FOLDERS, RamFolder, RamFolders, Report, breakdown};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsStr,
    io::Read,
    os::unix::ffi::OsStrExt,
};

/// Bounds the work of one request. Longer files are refused, not cut: a cut
/// mount table could hide a network mount that covers a tmpfs.
const MAX_FILE: u64 = 4 << 20;

pub fn memory_report() -> Result<Report, Unavailable> {
    let meminfo = read_bounded("/proc/meminfo")?;
    // Read directly after meminfo, so little memory moves in between.
    let zoneinfo = read_bounded("/proc/zoneinfo");
    let zram = system::block_devices().and_then(|(_, zram)| {
        zram.iter().try_fold(0u64, |sum, path| {
            sum.checked_add(system::zram_bytes(&text(&read_bounded(path)?))?)
                .ok_or(Unavailable::InvalidData)
        })
    });
    let zoneinfo = zoneinfo.as_deref().map(text).map_err(|e| *e);
    Ok(Report {
        memory: breakdown(&figures(&text(&meminfo), zoneinfo.as_deref(), zram)?),
        folders: metric(read_bounded("/proc/self/mountinfo").map(|m| folders(&m, tmpfs_used))),
    })
}

fn read_bounded(path: impl AsRef<Path>) -> Result<Vec<u8>, Unavailable> {
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut data))
        .map_err(reason)?;
    if data.len() as u64 > MAX_FILE {
        return Err(Unavailable::InvalidData);
    }
    Ok(data)
}

fn text(data: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(data)
}

fn figures(
    meminfo: &str,
    zoneinfo: Result<&str, &Unavailable>,
    zram: Result<u64, Unavailable>,
) -> Result<Figures, Unavailable> {
    let k = |key| metric(kib(meminfo, key));
    let mem_total = kib(meminfo, "MemTotal:")?;
    if mem_total == 0 {
        return Err(Unavailable::InvalidData);
    }
    let page = rustix::param::page_size() as u64;
    Ok(Figures {
        mem_total,
        mem_free: k("MemFree:"),
        mem_available: k("MemAvailable:"),
        buffers: k("Buffers:"),
        cached: k("Cached:"),
        anon_pages: k("AnonPages:"),
        shmem: k("Shmem:"),
        s_reclaimable: k("SReclaimable:"),
        s_unreclaim: k("SUnreclaim:"),
        kernel_stack: k("KernelStack:"),
        page_tables: k("PageTables:"),
        sec_page_tables: k("SecPageTables:"),
        percpu: k("Percpu:"),
        zswap: k("Zswap:"),
        hugetlb: k("Hugetlb:"),
        graphics: metric(kib(meminfo, "GPUActive:").and_then(|active| {
            active
                .checked_add(kib(meminfo, "GPUReclaim:")?)
                .ok_or(Unavailable::InvalidData)
        })),
        zram: metric(zram),
        free_lists: metric(
            zoneinfo
                .map(|z| control::listed_pages(z).saturating_mul(page))
                .map_err(|e| *e),
        ),
    })
}

/// One line of `/proc/self/mountinfo`.
struct Mount<'a> {
    id: u32,
    parent: u32,
    device: &'a [u8],
    /// The folder of the file system that is mounted, `/` for all of it.
    root: &'a [u8],
    point: Vec<u8>,
    kind: &'a [u8],
}

impl<'a> Mount<'a> {
    fn parse(line: &'a [u8]) -> Option<Self> {
        let mut fields = line.split(|b| *b == b' ');
        let mut id = || std::str::from_utf8(fields.next()?).ok()?.parse().ok();
        let (id, parent) = (id()?, id()?);
        let (device, root) = (fields.next()?, fields.next()?);
        let point = unescape(fields.next()?);
        // Optional fields end with a single hyphen.
        fields.find(|f| *f == b"-")?;
        Some(Self {
            id,
            parent,
            device,
            root,
            point,
            kind: fields.next()?,
        })
    }

    /// File systems that answer without a server, a user program or an
    /// automatic mount. Checking a path that crosses anything else can hang.
    fn local(&self) -> bool {
        matches!(
            self.kind,
            b"tmpfs"
                | b"devtmpfs"
                | b"ramfs"
                | b"rootfs"
                | b"proc"
                | b"sysfs"
                | b"cgroup"
                | b"cgroup2"
                | b"ext2"
                | b"ext3"
                | b"ext4"
                | b"btrfs"
                | b"xfs"
                | b"f2fs"
                | b"zfs"
                | b"bcachefs"
                | b"jfs"
                | b"nilfs2"
                | b"vfat"
                | b"overlay"
                | b"squashfs"
                | b"erofs"
                | b"iso9660"
        )
    }
}

/// The kernel writes space, tab, newline and backslash as `\ooo`.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&first, tail)) = rest.split_first() {
        rest = tail;
        if first == b'\\'
            && let Some(digits) = tail.get(..3)
            && let Ok(digits) = std::str::from_utf8(digits)
            && let Ok(byte) = u8::from_str_radix(digits, 8)
        {
            out.push(byte);
            rest = &tail[3..];
        } else {
            out.push(first);
        }
    }
    out
}

/// The largest tmpfs mounts. `used` is called only for a path that leads to a
/// tmpfs and crosses nothing that can hang.
fn folders(mountinfo: &[u8], used: impl Fn(&Path) -> Option<u64>) -> RamFolders {
    let mounts: Vec<_> = mountinfo
        .split(|b| *b == b'\n')
        .filter_map(Mount::parse)
        .collect();
    let ids: HashSet<u32> = mounts.iter().map(|m| m.id).collect();
    let below: HashMap<(u32, &[u8]), &Mount> = mounts
        .iter()
        .map(|m| ((m.parent, m.point.as_slice()), m))
        .collect();
    let root = mounts
        .iter()
        .find(|m| m.point == b"/" && (m.parent == m.id || !ids.contains(&m.parent)));

    // Follow a path the way the kernel does, from the root mount through every
    // mount on the way, including mounts on top of each other.
    let reachable = |target: &Mount| {
        let Some(mut at) = root else { return false };
        let ends = target
            .point
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, b)| **b == b'/')
            .map(|(i, _)| i)
            .chain([target.point.len()]);
        for end in std::iter::once(1).chain(ends) {
            while let Some(next) = below.get(&(at.id, &target.point[..end])) {
                if next.id == at.id {
                    break;
                }
                if !at.local() {
                    return false;
                }
                at = next;
            }
            if !at.local() {
                return false;
            }
        }
        at.id == target.id
    };

    // One file system can be mounted in several places. Count it once, by the
    // shortest path to all of it.
    let mut devices: BTreeMap<&[u8], Option<&Mount>> = BTreeMap::new();
    for m in mounts.iter().filter(|m| m.kind == b"tmpfs") {
        let best = devices.entry(m.device).or_default();
        let rank = |m: &Mount| (m.root != b"/", m.point.len());
        if best.is_none_or(|b| rank(m) < rank(b)) && reachable(m) {
            *best = Some(m);
        }
    }
    let mut unchecked = 0;
    let mut largest = Vec::new();
    for mount in devices.into_values() {
        match mount.and_then(|m| {
            let path = Path::new(OsStr::from_bytes(&m.point));
            Some((path, used(path)?))
        }) {
            Some((_, 0)) => {}
            Some((path, bytes)) => largest.push(RamFolder {
                path: path.to_string_lossy().into_owned(),
                bytes,
            }),
            None => unchecked += 1,
        }
    }
    largest.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    let omitted = largest.len().saturating_sub(MAX_FOLDERS) as u32;
    largest.truncate(MAX_FOLDERS);
    RamFolders {
        largest,
        omitted,
        unchecked,
    }
}

/// Size of the files in a tmpfs. A tmpfs without a size limit reports no
/// blocks at all, so its use is unknown.
fn tmpfs_used(path: &Path) -> Option<u64> {
    const TMPFS_MAGIC: i64 = 0x0102_1994;
    let s = rustix::fs::statfs(path).ok()?;
    if s.f_type as i64 != TMPFS_MAGIC || s.f_blocks == 0 {
        return None;
    }
    s.f_blocks
        .checked_sub(s.f_bfree)?
        .checked_mul(u64::try_from(s.f_bsize).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nerocore_engine::{breakdown::Kind, metrics::Metric};
    use std::cell::RefCell;

    const GIB: u64 = 1 << 30;

    /// Meminfo text with sizes in MiB. `Cached` includes `Shmem`, as in Linux.
    fn meminfo(fields: &[(&str, u64)]) -> String {
        fields
            .iter()
            .map(|(name, mib)| format!("{:<16}{:>8} kB\n", format!("{name}:"), mib * 1024))
            .collect()
    }

    fn normal() -> Vec<(&'static str, u64)> {
        vec![
            ("MemTotal", 16384),
            ("MemFree", 2048),
            ("MemAvailable", 9000),
            ("Buffers", 10),
            ("Cached", 7000),
            ("SwapCached", 30),
            ("Zswap", 0),
            ("AnonPages", 5000),
            ("Mapped", 900),
            ("Shmem", 500),
            ("KReclaimable", 410),
            ("Slab", 650),
            ("SReclaimable", 400),
            ("SUnreclaim", 250),
            ("KernelStack", 20),
            ("PageTables", 60),
            ("SecPageTables", 5),
            ("VmallocUsed", 150),
            ("Percpu", 15),
            ("GPUActive", 0),
            ("GPUReclaim", 0),
            ("Hugetlb", 0),
        ]
    }

    fn set(fields: &mut [(&'static str, u64)], name: &str, mib: u64) {
        fields.iter_mut().find(|(n, _)| *n == name).unwrap().1 = mib;
    }

    /// Group sizes in MiB. Always checks the total and that nothing is kept
    /// back, which has a test of its own.
    fn groups(text: &str, zoneinfo: &str, zram: u64) -> [Option<u64>; 8] {
        let mut f = figures(text, Ok(zoneinfo), Ok(zram)).unwrap();
        f.mem_available = Metric::Value(f.mem_total);
        let b = breakdown(&f);
        assert_eq!(b.in_use_bytes + b.available_bytes, b.total_bytes);
        assert_eq!(b.get(Kind::KeptByLinux), Metric::Value(0));
        [
            Kind::Apps,
            Kind::FileCache,
            Kind::SharedMemory,
            Kind::KernelReclaimable,
            Kind::Kernel,
            Kind::CompressedSwap,
            Kind::Free,
            Kind::Other,
        ]
        .map(|kind| match b.get(kind) {
            Metric::Value(n) => Some(n >> 20),
            Metric::Missing(_) => None,
        })
    }

    #[test]
    fn available_memory_is_what_linux_reports() {
        // 2048 free, 6510 file cache and 400 of the kernel are 8958 MiB. Linux
        // expects a little more here, so nothing is kept back.
        let b = breakdown(&figures(&meminfo(&normal()), Ok(""), Ok(0)).unwrap());
        assert_eq!(b.get(Kind::KeptByLinux), Metric::Value(0));
        assert_eq!(b.available_bytes, 8958 << 20);
        let mut m = normal();
        set(&mut m, "Cached", 7600);
        let b = breakdown(&figures(&meminfo(&m), Ok(""), Ok(0)).unwrap());
        assert_eq!(b.get(Kind::KeptByLinux), Metric::Value(558 << 20));
        assert_eq!(b.available_bytes, 9000 << 20);
        assert_eq!(b.in_use_bytes, (16384 - 9000) << 20);
    }

    #[test]
    fn normal_memory_heavy_tmpfs_heavy_slab_and_zram() {
        let mut m = normal();
        let pages = (100 << 20) / rustix::param::page_size();
        let zones = format!("  pagesets\n    cpu: 0\n              count:    {pages}\n");
        // apps, cache, shared, kernel reclaimable, kernel, compressed, free, other
        assert_eq!(
            groups(&meminfo(&m), &zones, 0),
            [5000, 6510, 500, 400, 350, 0, 2148, 1476].map(Some)
        );
        // 6 GiB of files in /tmp: Cached grows by the same amount.
        set(&mut m, "AnonPages", 1000);
        set(&mut m, "Cached", 8000);
        set(&mut m, "Shmem", 6644);
        assert_eq!(
            groups(&meminfo(&m), "", 0),
            [1000, 1366, 6644, 400, 350, 0, 2048, 4576].map(Some)
        );
        let mut m = normal();
        set(&mut m, "Cached", 1000);
        set(&mut m, "SReclaimable", 3000);
        set(&mut m, "SUnreclaim", 2500);
        set(&mut m, "Slab", 5500);
        assert_eq!(
            groups(&meminfo(&m), "", 0),
            [5000, 510, 500, 3000, 2600, 0, 2048, 2726].map(Some)
        );
        // The zram pool is in no meminfo field, so it comes out of Other.
        let mut m = normal();
        set(&mut m, "Zswap", 300);
        assert_eq!(
            groups(&meminfo(&m), "", GIB),
            [5000, 6510, 500, 400, 350, 1324, 2048, 252].map(Some)
        );
    }

    #[test]
    fn missing_fields_stay_missing() {
        // Without Shmem, Zswap, SecPageTables, Percpu, Hugetlb and GPU fields.
        let old: Vec<_> = normal()
            .into_iter()
            .filter(|(n, _)| {
                ![
                    "Shmem",
                    "Zswap",
                    "SecPageTables",
                    "Percpu",
                    "Hugetlb",
                    "GPUActive",
                    "GPUReclaim",
                ]
                .contains(n)
            })
            .collect();
        let text = meminfo(&old);
        assert_eq!(
            groups(&text, "", 0),
            [
                Some(5000),
                None,
                None,
                Some(400),
                Some(330),
                Some(0),
                Some(2048),
                Some(8606)
            ]
        );
        let denied = Unavailable::PermissionDenied;
        let b = breakdown(&figures(&text, Err(&denied), Err(denied)).unwrap());
        let names: Vec<_> = b.missing.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Shmem",
                "SecPageTables",
                "Percpu",
                "Zswap",
                "zram",
                "per-CPU free lists"
            ]
        );
        let unsupported = Metric::Missing(Unavailable::Unsupported);
        assert_eq!(b.huge_pages_bytes, unsupported);
        assert_eq!(b.graphics_bytes, unsupported);
        for text in ["", "MemFree: 1 kB", "MemTotal: 0 kB"] {
            assert!(figures(text, Ok(""), Ok(0)).is_err());
        }
    }

    #[test]
    fn figures_that_do_not_add_up_and_reserved_huge_pages() {
        let mut m = normal();
        set(&mut m, "AnonPages", 7400);
        // 824 MiB too much. Free gives way first.
        assert_eq!(
            groups(&meminfo(&m), "", 0),
            [7400, 6510, 500, 400, 350, 0, 1224, 0].map(Some)
        );
        let b = breakdown(&figures(&meminfo(&m), Ok(""), Ok(0)).unwrap());
        assert_eq!(b.excess_bytes, 824 << 20);
        let mut m = normal();
        set(&mut m, "Hugetlb", 1024);
        set(&mut m, "GPUActive", 200);
        set(&mut m, "GPUReclaim", 50);
        let b = breakdown(&figures(&meminfo(&m), Ok(""), Ok(0)).unwrap());
        assert_eq!(b.huge_pages_bytes, Metric::Value(GIB));
        assert_eq!(b.graphics_bytes, Metric::Value(250 << 20));
        assert_eq!(b.get(Kind::Other), Metric::Value(1576 << 20));
    }

    /// The folders found, and every path that was asked for its size.
    fn listed(text: &str, size: impl Fn(&str) -> Option<u64>) -> (RamFolders, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let found = folders(text.as_bytes(), |p| {
            let p = p.to_str().unwrap();
            asked.borrow_mut().push(p.to_owned());
            size(p)
        });
        let mut asked = asked.into_inner();
        asked.sort();
        (found, asked)
    }

    #[test]
    fn only_tmpfs_mounts_that_cannot_hang_are_queried() {
        let text = "\
2 1 0:25 / / rw shared:1 - btrfs /dev/sda1 rw
30 2 0:5 / /dev rw shared:2 - devtmpfs dev rw
31 2 0:28 / /run rw shared:12 master:3 - tmpfs run rw
35 30 0:34 / /dev/shm rw - tmpfs tmpfs rw
40 2 0:40 / /mnt/nas rw - nfs4 server:/ rw
41 40 0:41 / /mnt/nas/tmp rw - tmpfs tmpfs rw
42 2 0:42 / /covered rw - tmpfs tmpfs rw
43 42 0:43 / /covered rw - nfs4 server:/ rw
44 2 0:44 / /hidden/cache rw - tmpfs tmpfs rw
45 2 0:45 / /hidden rw - fuse.sshfs host:/ rw
46 31 0:46 / /run/my\\040files rw - tmpfs none rw
47 2 0:28 /user /bind rw - tmpfs run rw
48 2 0:48 / /twice rw - tmpfs lower rw
49 48 0:49 / /twice rw - tmpfs upper rw
50 2 0:50 / /auto rw - autofs systemd-1 rw
51 50 0:51 / /auto rw - tmpfs tmpfs rw
broken line
";
        let (found, asked) = listed(text, |p| Some(p.len() as u64));
        assert_eq!(asked, ["/dev/shm", "/run", "/run/my files", "/twice"]);
        let paths: Vec<_> = found.largest.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["/run/my files", "/dev/shm", "/twice", "/run"]);
        // Below NFS, below a cover, below FUSE, the lower of two, on autofs.
        assert_eq!((found.omitted, found.unchecked), (0, 5));
    }

    #[test]
    fn the_folder_list_is_bounded_and_sorted() {
        let mut text = String::from("2 1 0:1 / / rw - ext4 /dev/sda1 rw\n");
        for i in 0..40 {
            text += &format!("{} 2 0:{} / /t{i} rw - tmpfs t rw\n", i + 10, i + 10);
        }
        let size = |p: &str| match p[2..].parse::<u64>().unwrap() {
            0 => None,
            n => Some(n - 1),
        };
        let (found, asked) = listed(&text, size);
        assert_eq!(asked.len(), 40);
        assert_eq!(found.largest.len(), MAX_FOLDERS);
        assert_eq!(found.largest[0].path, "/t39");
        // One is unknown and one is empty.
        assert_eq!((found.omitted, found.unchecked), (22, 1));
    }
}
