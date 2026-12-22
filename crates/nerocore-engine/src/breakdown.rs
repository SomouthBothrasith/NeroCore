//! Where all RAM is, including memory that no process shows. The definition of
//! each group is in `docs/architecture.md`.
use crate::metrics::{Metric, Unavailable};
use serde::{Deserialize, Serialize};

/// Raw figures in bytes, named as in `/proc/meminfo`. The last three come from
/// other files or are details of a group.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Figures {
    pub mem_total: u64,
    pub mem_free: Metric<u64>,
    pub buffers: Metric<u64>,
    /// Includes `shmem`, but not `Buffers` or `SwapCached`.
    pub cached: Metric<u64>,
    pub anon_pages: Metric<u64>,
    pub shmem: Metric<u64>,
    pub s_reclaimable: Metric<u64>,
    pub s_unreclaim: Metric<u64>,
    pub kernel_stack: Metric<u64>,
    pub page_tables: Metric<u64>,
    /// Not part of `page_tables`.
    pub sec_page_tables: Metric<u64>,
    pub percpu: Metric<u64>,
    pub zswap: Metric<u64>,
    /// Huge pages of all sizes, in use or waiting in the pool.
    pub hugetlb: Metric<u64>,
    /// `GPUActive` and `GPUReclaim`.
    pub graphics: Metric<u64>,
    /// RAM used by all zram devices.
    pub zram: Metric<u64>,
    /// Free pages on per-CPU lists, which `mem_free` leaves out.
    pub free_lists: Metric<u64>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Apps,
    FileCache,
    SharedMemory,
    KernelReclaimable,
    Kernel,
    CompressedSwap,
    Free,
    Other,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Apps => "Apps",
            Self::FileCache => "File cache, can be freed",
            Self::SharedMemory => "Files in RAM and shared memory",
            Self::KernelReclaimable => "Kernel, can be freed",
            Self::Kernel => "Kernel",
            Self::CompressedSwap => "Compressed swap",
            Self::Free => "Free",
            Self::Other => "Other, such as graphics drivers",
        }
    }

    /// One plain sentence.
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Apps => "Data that running programs keep in RAM for themselves.",
            Self::FileCache => {
                "Recently used files, kept for speed and given back when apps need RAM."
            }
            Self::SharedMemory => {
                "Files stored in RAM instead of on disk, and memory that programs share."
            }
            Self::KernelReclaimable => {
                "Lists of files and folders that Linux remembers and can shrink when apps need RAM."
            }
            Self::Kernel => "Memory that Linux needs for its own work.",
            Self::CompressedSwap => "Data moved out of the way and stored compressed in RAM.",
            Self::Free => "RAM that nothing is using right now.",
            Self::Other => "Memory that Linux does not count in any group above.",
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub kind: Kind,
    /// Missing when the system reports none of the group's figures.
    pub bytes: Metric<u64>,
}

/// A figure that could not be read. Its memory is part of [`Kind::Other`].
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MissingFigure {
    pub name: String,
    pub reason: Unavailable,
}

/// The groups that have a size always add up to `total_bytes`.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Breakdown {
    pub total_bytes: u64,
    /// Every [`Kind`] once, in display order.
    pub groups: [Group; 8],
    /// The part of Other reserved as huge pages. Only programs that ask for
    /// huge pages can use it.
    pub huge_pages_bytes: Metric<u64>,
    /// The part of Other that graphics drivers report. Many drivers and older
    /// kernels report nothing, so this can be zero or missing while they do
    /// use memory.
    pub graphics_bytes: Metric<u64>,
    pub missing: Vec<MissingFigure>,
    /// How far the figures exceeded total memory. They are not read at one
    /// instant, so memory that moves can be counted twice. This amount was
    /// taken off Free first, then off the next groups.
    pub excess_bytes: u64,
}

impl Breakdown {
    pub fn get(&self, kind: Kind) -> Metric<u64> {
        self.groups
            .iter()
            .find(|g| g.kind == kind)
            .map_or(Metric::default(), |g| g.bytes)
    }

    /// Share of total memory, from 0 to 100.
    pub fn percent(&self, bytes: u64) -> f64 {
        bytes as f64 * 100.0 / self.total_bytes.max(1) as f64
    }
}

/// A folder whose files are stored in RAM (tmpfs).
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RamFolder {
    /// Can contain a user name. Show it on request only and never store it.
    pub path: String,
    /// Size of the files. Parts of them may have been moved to swap, so the
    /// folders can add up to more than [`Kind::SharedMemory`].
    pub bytes: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RamFolders {
    /// Largest first, at most [`MAX_FOLDERS`]. Empty folders are left out.
    pub largest: Vec<RamFolder>,
    /// Smaller folders that did not fit in the list.
    pub omitted: u32,
    /// Folders in RAM whose size is unknown: hidden below another mount, not
    /// safe to check, without a size limit or not accessible.
    pub unchecked: u32,
}

pub const MAX_FOLDERS: usize = 16;

/// The answer to one request. Folders in containers and in other users'
/// private mounts are not visible to the daemon.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub memory: Breakdown,
    pub folders: Metric<RamFolders>,
}

/// Sort all memory into groups. Every byte is in exactly one group.
pub fn breakdown(f: &Figures) -> Breakdown {
    let mut missing = Vec::new();
    // A figure that is not reported leaves its memory in Other. A group with
    // none of its figures has no size, which is different from zero.
    let mut sum = |parts: &[(&str, Metric<u64>)]| {
        let mut total = Metric::<u64>::default();
        for (name, value) in parts {
            total = match (total, *value) {
                (Metric::Value(a), Metric::Value(b)) => Metric::Value(a.saturating_add(b)),
                (Metric::Missing(_), Metric::Value(b)) => Metric::Value(b),
                (known, Metric::Missing(reason)) => {
                    missing.push(MissingFigure {
                        name: (*name).into(),
                        reason,
                    });
                    match known {
                        Metric::Value(_) => known,
                        Metric::Missing(_) => Metric::Missing(reason),
                    }
                }
            };
        }
        total
    };
    let apps = sum(&[("AnonPages", f.anon_pages)]);
    let shared = sum(&[("Shmem", f.shmem)]);
    // Without Shmem, the part of Cached that can be freed is unknown.
    let cache = match (sum(&[("Cached", f.cached)]), f.shmem) {
        (Metric::Value(cached), Metric::Value(shmem)) => {
            sum(&[("Buffers", f.buffers), ("Cached", Metric::Value(cached))])
                .map(|n| n.saturating_sub(shmem))
        }
        (Metric::Missing(reason), _) | (_, Metric::Missing(reason)) => Metric::Missing(reason),
    };
    let reclaimable = sum(&[("SReclaimable", f.s_reclaimable)]);
    let kernel = sum(&[
        ("SUnreclaim", f.s_unreclaim),
        ("KernelStack", f.kernel_stack),
        ("PageTables", f.page_tables),
        ("SecPageTables", f.sec_page_tables),
        ("Percpu", f.percpu),
    ]);
    let compressed = sum(&[("Zswap", f.zswap), ("zram", f.zram)]);
    let free = sum(&[
        ("MemFree", f.mem_free),
        ("per-CPU free lists", f.free_lists),
    ]);

    let mut groups = [
        (Kind::Apps, apps),
        (Kind::FileCache, cache),
        (Kind::SharedMemory, shared),
        (Kind::KernelReclaimable, reclaimable),
        (Kind::Kernel, kernel),
        (Kind::CompressedSwap, compressed),
        (Kind::Free, free),
        (Kind::Other, Metric::Value(0)),
    ]
    .map(|(kind, bytes)| Group { kind, bytes });

    let known = groups.iter().fold(0u128, |sum, g| match g.bytes {
        Metric::Value(n) => sum + u128::from(n),
        Metric::Missing(_) => sum,
    });
    let total = u128::from(f.mem_total);
    let excess = known.saturating_sub(total);
    // Free is read from two files and changes fastest, so it is the most
    // likely to be counted twice.
    let mut left = excess;
    for kind in [
        Kind::Free,
        Kind::FileCache,
        Kind::KernelReclaimable,
        Kind::CompressedSwap,
        Kind::SharedMemory,
        Kind::Apps,
        Kind::Kernel,
    ] {
        for g in groups.iter_mut().filter(|g| g.kind == kind) {
            if let Metric::Value(n) = &mut g.bytes {
                let cut = left.min(u128::from(*n));
                *n -= cut as u64;
                left -= cut;
            }
        }
    }
    let other = total.saturating_sub(known) as u64;
    groups[7].bytes = Metric::Value(other);
    let part = |m: Metric<u64>| m.map(|n| n.min(other));
    Breakdown {
        total_bytes: f.mem_total,
        groups,
        huge_pages_bytes: part(f.hugetlb),
        graphics_bytes: part(f.graphics),
        missing,
        excess_bytes: excess.min(u128::from(u64::MAX)) as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every figure has its own power of ten, so a sum shows its parts.
    fn figures() -> Figures {
        let v = Metric::Value;
        Figures {
            mem_total: 10_000_000_000_000,
            mem_free: v(1),
            free_lists: v(10),
            buffers: v(100),
            cached: v(11_000),
            shmem: v(1_000),
            anon_pages: v(100_000),
            s_reclaimable: v(1_000_000),
            s_unreclaim: v(10_000_000),
            kernel_stack: v(100_000_000),
            page_tables: v(1_000_000_000),
            sec_page_tables: v(10_000_000_000),
            percpu: v(100_000_000_000),
            zswap: v(1_000_000_000_000),
            zram: v(2_000_000_000_000),
            hugetlb: v(7),
            graphics: v(9),
        }
    }

    fn total(b: &Breakdown) -> u64 {
        b.groups
            .iter()
            .map(|g| match g.bytes {
                Metric::Value(n) => n,
                Metric::Missing(_) => 0,
            })
            .sum()
    }

    #[test]
    fn every_figure_is_counted_once() {
        let b = breakdown(&figures());
        for (kind, bytes) in [
            (Kind::Apps, 100_000),
            (Kind::FileCache, 10_100),
            (Kind::SharedMemory, 1_000),
            (Kind::KernelReclaimable, 1_000_000),
            (Kind::Kernel, 111_110_000_000),
            (Kind::CompressedSwap, 3_000_000_000_000),
            (Kind::Free, 11),
        ] {
            assert_eq!(b.get(kind), Metric::Value(bytes), "{kind:?}");
        }
        assert_eq!(total(&b), b.total_bytes);
        assert_eq!(b.excess_bytes, 0);
        assert!(b.missing.is_empty());
        assert_eq!(b.huge_pages_bytes, Metric::Value(7));
        assert_eq!(b.graphics_bytes, Metric::Value(9));
    }

    #[test]
    fn missing_figures_are_named_and_never_zero() {
        let gone = Metric::Missing(Unavailable::Unsupported);
        let b = breakdown(&Figures {
            shmem: gone,
            percpu: gone,
            zswap: gone,
            zram: Metric::Missing(Unavailable::PermissionDenied),
            ..figures()
        });
        assert_eq!(b.get(Kind::SharedMemory), gone);
        // Cached alone would present shared memory as memory that can be freed.
        assert_eq!(b.get(Kind::FileCache), gone);
        assert_eq!(b.get(Kind::Kernel), Metric::Value(11_110_000_000));
        assert!(matches!(b.get(Kind::CompressedSwap), Metric::Missing(_)));
        let names: Vec<_> = b.missing.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Shmem", "Percpu", "Zswap", "zram"]);
        assert_eq!(b.missing[3].reason, Unavailable::PermissionDenied);
        assert_eq!(total(&b), b.total_bytes);
    }

    #[test]
    fn figures_above_the_total_are_trimmed_and_reported() {
        let v = Metric::Value;
        let base = Figures {
            mem_total: 1000,
            anon_pages: v(700),
            cached: v(200),
            shmem: v(50),
            mem_free: v(150),
            hugetlb: v(40),
            ..Default::default()
        };
        let b = breakdown(&base);
        assert_eq!(b.excess_bytes, 50);
        assert_eq!(b.get(Kind::Free), v(100));
        assert_eq!(b.get(Kind::Other), v(0));
        assert_eq!(b.huge_pages_bytes, v(0));
        assert_eq!(total(&b), 1000);
        // Free alone cannot cover this. The rest comes off the file cache.
        let b = breakdown(&Figures {
            anon_pages: v(900),
            ..base
        });
        assert_eq!((b.get(Kind::Free), b.get(Kind::FileCache)), (v(0), v(50)));
        assert_eq!(total(&b), 1000);
        // Nonsense still adds up and does not overflow.
        let b = breakdown(&Figures {
            anon_pages: v(u64::MAX),
            mem_free: v(u64::MAX),
            free_lists: v(u64::MAX),
            ..base
        });
        assert_eq!(total(&b), 1000);
        assert_eq!(b.excess_bytes, u64::MAX);
        // More shared memory than cache: the difference is not negative.
        let b = breakdown(&Figures {
            shmem: v(300),
            ..base
        });
        assert_eq!(b.get(Kind::FileCache), v(0));
    }
}
