//! Returning the dashboard's memory to the system. On glibc, freed memory
//! stays with the process until it is trimmed, every thread that allocates
//! can get its own arena, and a freed large block raises the size above
//! which blocks get their own mapping, so later large blocks stay in the
//! heap after they are freed. Elsewhere the allocator calls are no-ops.
use nerocore_engine::pressure::Level;
use std::time::{Duration, Instant};

/// Allocator figures in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Heap {
    /// Allocated and not yet freed.
    pub in_use: u64,
    /// Freed but still held by the allocator.
    pub free: u64,
    /// In separate mappings for large allocations, included in `in_use`.
    pub mapped: u64,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod imp {
    use super::Heap;

    /// Share the main arena so short-lived workers don't retain spare heaps.
    const ARENAS: libc::c_int = 1;
    /// Blocks this large and larger get their own mapping, which is
    /// returned to the system as soon as the block is freed. Setting it
    /// also stops glibc from raising it after a large block is freed.
    const LARGE: libc::c_int = 64 << 10;

    pub fn tune() {
        // SAFETY: mallopt changes allocator parameters under glibc's own
        // lock. No pointer is involved, and it runs before other threads.
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, ARENAS);
            libc::mallopt(libc::M_MMAP_THRESHOLD, LARGE);
        }
    }

    pub fn release() {
        // SAFETY: malloc_trim returns free pages to the kernel under the
        // allocator's locks and leaves allocated memory untouched.
        unsafe {
            libc::malloc_trim(0);
        }
    }

    pub fn heap() -> Heap {
        // SAFETY: mallinfo2 only reads the allocator's counters.
        let info = unsafe { libc::mallinfo2() };
        Heap {
            in_use: (info.uordblks + info.hblkhd) as u64,
            free: info.fordblks as u64,
            mapped: info.hblkhd as u64,
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod imp {
    use super::Heap;
    pub fn tune() {}
    pub fn release() {}
    pub fn heap() -> Heap {
        Heap::default()
    }
}

pub use imp::{heap, release, tune};

/// After startup, shaders, fonts and the first status have been loaded.
const STARTUP: Duration = Duration::from_secs(5);
/// After a page change, a history load or an export.
const SETTLE: Duration = Duration::from_secs(2);

/// What to do in this frame.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// Drop caches that the next frames can rebuild.
    pub drop: bool,
    /// Return freed memory to the system now.
    pub trim: bool,
}

/// When the dashboard returns memory and drops caches.
pub struct Release {
    due: Option<Instant>,
    page: usize,
    /// Caches were dropped during the current episode of High pressure.
    dropped: bool,
    /// Times caches were dropped.
    pub drops: u32,
}

impl Release {
    pub fn new(now: Instant) -> Self {
        Self {
            due: Some(now + STARTUP),
            page: usize::MAX,
            dropped: false,
            drops: 0,
        }
    }

    /// Large transient work finished. Return its memory shortly, once
    /// several such events have settled.
    pub fn after_work(&mut self, now: Instant) {
        self.due = Some(self.due.map_or(now + SETTLE, |t| t.max(now + SETTLE)));
    }

    /// Decide for this frame. At High pressure or above, while the window
    /// is minimized or in the background, drop caches and trim once per
    /// pressure episode. The episode ends when pressure falls below High.
    pub fn tick(
        &mut self,
        now: Instant,
        page: usize,
        pressure: Option<Level>,
        background: bool,
    ) -> Step {
        let mut step = Step::default();
        if page != self.page {
            if self.page != usize::MAX {
                self.after_work(now);
            }
            self.page = page;
        }
        if pressure.is_some_and(|level| level < Level::High) {
            self.dropped = false;
        } else if pressure.is_some() && background && !self.dropped {
            self.dropped = true;
            self.drops += 1;
            step.drop = true;
            self.due = Some(now);
        }
        if self.due.is_some_and(|t| now >= t) {
            self.due = None;
            step.trim = true;
        }
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_after_work_and_drops_once_per_episode() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_millis(s);
        let mut r = Release::new(start);
        assert_eq!(
            r.tick(at(0), 0, Some(Level::Normal), false),
            Step::default()
        );
        assert!(r.tick(at(5_000), 0, Some(Level::Normal), false).trim);
        assert_eq!(r.tick(at(5_100), 0, None, false), Step::default());
        // A page change trims once things settle, and a later event delays it.
        assert!(!r.tick(at(6_000), 3, Some(Level::Normal), false).trim);
        r.after_work(at(7_000));
        assert!(!r.tick(at(8_500), 3, Some(Level::Normal), false).trim);
        assert!(r.tick(at(9_000), 3, Some(Level::Normal), false).trim);
        // High pressure in the foreground keeps caches.
        assert!(!r.tick(at(10_000), 3, Some(Level::High), false).drop);
        // In the background: drop and trim once for the episode.
        let step = r.tick(at(10_100), 3, Some(Level::Critical), true);
        assert!(step.drop && step.trim);
        assert_eq!(r.tick(at(10_150), 3, None, true), Step::default());
        for t in 0..50 {
            let step = r.tick(at(10_200 + t * 100), 3, Some(Level::Emergency), true);
            assert!(!step.drop && !step.trim);
        }
        assert_eq!(r.drops, 1);
        // A new episode may drop again.
        r.tick(at(20_000), 3, Some(Level::Elevated), true);
        assert!(r.tick(at(21_000), 3, Some(Level::High), true).drop);
        assert_eq!(r.drops, 2);
    }
}
