//! Memory of the user's applications, as systemd starts them: one scope or
//! service each under `app.slice`. Everything here is read-only.
use super::*;
use nerocore_engine::apps::{App, AppList, MAX_APPS};
use std::{collections::HashMap, fs::File, os::unix::fs::FileExt, path::PathBuf};

/// The units seen during one process scan. A unit is read once, when its first
/// process is found, so units without processes cost nothing and are not listed.
pub(super) struct Units {
    root: PathBuf,
    parent: String,
    list: AppList,
    /// Path below `parent` to position in the list.
    known: HashMap<String, u32>,
}

impl Default for Units {
    fn default() -> Self {
        Self::at("/sys/fs/cgroup".into(), control::scope_parent())
    }
}

impl Units {
    fn at(root: PathBuf, parent: String) -> Self {
        Self {
            root,
            parent,
            list: AppList::default(),
            known: HashMap::new(),
        }
    }

    pub(super) fn begin(&mut self) {
        self.known.clear();
        // With cgroup v1 the paths mean something else.
        let unified = self.root.join("cgroup.controllers").exists();
        self.list = AppList {
            unavailable: (!unified).then_some(Unavailable::Unsupported),
            ..Default::default()
        };
    }

    pub(super) fn take(&mut self) -> AppList {
        std::mem::take(&mut self.list)
    }

    /// The application of the process at `proc`. `Unsupported` means that it
    /// runs outside every application unit.
    pub(super) fn locate(&mut self, proc: &Path) -> Metric<u32> {
        if let Some(why) = self.list.unavailable {
            return Metric::Missing(why);
        }
        let mut buf = [0; 4096];
        let n = match File::open(proc.join("cgroup")).and_then(|f| f.read_at(&mut buf, 0)) {
            Ok(n) => n,
            Err(e) => return Metric::Missing(process::stat_error(e)),
        };
        // A cut path could name another unit.
        if n == buf.len() {
            return Metric::Missing(Unavailable::InvalidData);
        }
        let Some(unit) = std::str::from_utf8(&buf[..n])
            .ok()
            .and_then(|text| unit_in(text, &self.parent))
        else {
            return Metric::Missing(Unavailable::Unsupported);
        };
        if let Some(index) = self.known.get(unit) {
            return Metric::Value(*index);
        }
        if self.list.apps.len() >= MAX_APPS {
            self.list.truncated = true;
            return Metric::Missing(Unavailable::NotCollected);
        }
        let dir = self.root.join(&self.parent).join(unit);
        let Some(app) = measure(&dir, unit) else {
            return Metric::Missing(Unavailable::ProcessExited);
        };
        let index = self.list.apps.len() as u32;
        self.list.apps.push(app);
        self.known.insert(unit.to_owned(), index);
        Metric::Value(index)
    }
}

/// The scope or service below `parent` that a process belongs to, from its
/// `/proc/PID/cgroup` text. systemd nests slices, such as one for each terminal
/// or D-Bus activated program, and a unit may divide its own group further.
fn unit_in<'a>(cgroup: &'a str, parent: &str) -> Option<&'a str> {
    let path = control::unified_path(cgroup)?.strip_prefix(parent)?;
    let mut end = 0;
    for name in path.split('/') {
        end += name.len();
        if name.ends_with(".scope") || name.ends_with(".service") {
            return Some(&path[..end]);
        }
        if !name.ends_with(".slice") {
            return None;
        }
        end += 1;
    }
    None
}

/// `None` if the unit ended while it was being read.
fn measure(dir: &Path, unit: &str) -> Option<App> {
    let single = |name| metric(read(dir.join(name)).and_then(|s| number(Some(s.trim_ascii()))));
    let total_bytes = single("memory.current");
    let swap_bytes = single("memory.swap.current");
    let stat = read(dir.join("memory.stat"));
    let stat = stat.as_deref().map_err(|e| *e);
    let shmem = stat.and_then(|s| field(s, "shmem"));
    let app_bytes = metric(stat.and_then(|s| {
        field(s, "anon")?
            .checked_add(shmem?)
            .ok_or(Unavailable::InvalidData)
    }));
    // `file` includes `shmem`, which is not cache: it can only be swapped.
    let cache_bytes = metric(stat.and_then(|s| Ok(field(s, "file")?.saturating_sub(shmem?))));
    let complete = [total_bytes, swap_bytes, app_bytes, cache_bytes]
        .iter()
        .all(|m| matches!(m, Metric::Value(_)));
    if !complete && !dir.is_dir() {
        return None;
    }
    Some(App {
        unit: Some(unit.rsplit('/').next().unwrap_or(unit).to_owned()),
        app_bytes,
        cache_bytes,
        swap_bytes,
        total_bytes,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "user.slice/app.slice/";

    /// A fake cgroup tree and a fake process that can be moved between groups.
    struct Fake {
        dir: tempfile::TempDir,
        units: Units,
    }

    impl Fake {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("cgroup.controllers"), "memory\n").unwrap();
            let mut units = Units::at(dir.path().into(), PARENT.into());
            units.begin();
            Self { dir, units }
        }

        fn unit(&self, path: &str, files: &[(&str, &str)]) {
            let unit = self.dir.path().join(PARENT).join(path);
            fs::create_dir_all(&unit).unwrap();
            for (name, text) in files {
                fs::write(unit.join(name), text).unwrap();
            }
        }

        fn locate(&mut self, cgroup: &str) -> Metric<u32> {
            fs::write(self.dir.path().join("cgroup"), cgroup).unwrap();
            self.units.locate(self.dir.path())
        }

        fn inside(&mut self, path: &str) -> Metric<u32> {
            self.locate(&format!("0::/{PARENT}{path}\n"))
        }
    }

    const NORMAL: [(&str, &str); 3] = [
        ("memory.current", "9000\n"),
        ("memory.swap.current", "70\n"),
        (
            "memory.stat",
            "anon 1000\nfile 5000\nkernel 40\nshmem 300\ninactive_anon 1\nshmem_thp 0\n",
        ),
    ];

    #[test]
    fn units_are_measured_once_and_shared_by_their_processes() {
        let mut f = Fake::new();
        f.unit("app-niri-fuzzel-1.scope", &NORMAL);
        f.unit(r"app-dbus\x2dx.slice/dbus-x@0.service", &NORMAL);
        assert_eq!(f.inside("app-niri-fuzzel-1.scope"), Metric::Value(0));
        assert_eq!(
            f.inside(r"app-dbus\x2dx.slice/dbus-x@0.service"),
            Metric::Value(1)
        );
        // Konsole and container tools divide their own scope.
        assert_eq!(
            f.inside("app-niri-fuzzel-1.scope/tab(9).scope"),
            Metric::Value(0)
        );
        let list = f.units.take();
        assert_eq!(list.apps.len(), 2);
        assert_eq!(list.apps[1].unit.as_deref(), Some("dbus-x@0.service"));
        let app = &list.apps[0];
        assert_eq!(app.app_bytes, Metric::Value(1300));
        assert_eq!(app.cache_bytes, Metric::Value(4700));
        assert_eq!(app.swap_bytes, Metric::Value(70));
        assert_eq!(app.total_bytes, Metric::Value(9000));
        f.units.begin();
        assert!(f.units.list.apps.is_empty() && f.units.known.is_empty());
    }

    #[test]
    fn processes_outside_application_units_have_no_app() {
        let mut f = Fake::new();
        for path in ["x.scope", "app-a.slice", "init.scope"] {
            f.unit(path, &NORMAL);
        }
        for cgroup in [
            "0::/\n",
            "0::/user.slice/session.slice/x.scope\n",
            "0::/system.slice/x.service\n",
            "0::/user.slice/app.slice\n",
            "0::/user.slice/app.slice/app-a.slice\n",
            "0::/user.slice/app.slice/app-a.slice/folder/x.scope\n",
            "0::/user.slice/app.slice/dbus.socket\n",
            "0::/user.slice/app.slice/x.scope (deleted)\n",
            "0::/other/user.slice/app.slice/x.scope\n",
            "4:memory:/user.slice/app.slice/x.scope\n",
            "",
        ] {
            let outside = Metric::Missing(Unavailable::Unsupported);
            assert_eq!(f.locate(cgroup), outside, "{cgroup}");
        }
        assert_eq!(
            f.inside(&format!("{}.scope", "x".repeat(4096))),
            Metric::Missing(Unavailable::InvalidData)
        );
        assert!(f.units.take().apps.is_empty());
    }

    #[test]
    fn missing_files_and_a_missing_memory_controller_are_not_zero() {
        let missing = Metric::Missing(Unavailable::Unsupported);
        let mut f = Fake::new();
        f.unit("none.scope", &[("cgroup.procs", "")]);
        f.unit("noswap.scope", &[NORMAL[0], NORMAL[2]]);
        f.unit("nostat.scope", &NORMAL[..2]);
        f.unit(
            "odd.scope",
            &[("memory.current", "max\n"), ("memory.stat", "anon 5\n")],
        );
        for (i, unit) in ["none", "noswap", "nostat", "odd"].iter().enumerate() {
            let at = f.inside(&format!("{unit}.scope"));
            assert_eq!(at, Metric::Value(i as u32));
        }
        let apps = f.units.take().apps;
        for m in [
            apps[0].app_bytes,
            apps[0].cache_bytes,
            apps[0].swap_bytes,
            apps[0].total_bytes,
            apps[1].swap_bytes,
            apps[2].app_bytes,
            apps[2].cache_bytes,
            apps[3].app_bytes,
        ] {
            assert_eq!(m, missing);
        }
        assert_eq!(apps[1].app_bytes, Metric::Value(1300));
        assert_eq!(apps[2].total_bytes, Metric::Value(9000));
        assert_eq!(
            apps[3].total_bytes,
            Metric::Missing(Unavailable::InvalidData)
        );
    }

    #[test]
    fn an_app_that_ends_during_the_scan_is_left_out() {
        let mut f = Fake::new();
        f.unit("next.scope", &NORMAL);
        assert_eq!(
            f.inside("gone.scope"),
            Metric::Missing(Unavailable::ProcessExited)
        );
        assert_eq!(f.inside("next.scope"), Metric::Value(0));
        // It was read before it ended, so its last figures stay.
        fs::remove_dir_all(f.dir.path().join(PARENT).join("next.scope")).unwrap();
        assert_eq!(f.inside("next.scope"), Metric::Value(0));
        fs::remove_file(f.dir.path().join("cgroup")).unwrap();
        assert_eq!(
            f.units.locate(f.dir.path()),
            Metric::Missing(Unavailable::ProcessExited)
        );
    }

    #[test]
    fn the_list_is_bounded() {
        let mut f = Fake::new();
        for i in 0..MAX_APPS + 2 {
            f.unit(&format!("{i}.scope"), &NORMAL);
            let at = f.inside(&format!("{i}.scope"));
            if i < MAX_APPS {
                assert_eq!(at, Metric::Value(i as u32));
            } else {
                assert_eq!(at, Metric::Missing(Unavailable::NotCollected));
            }
        }
        assert_eq!(f.inside("3.scope"), Metric::Value(3));
        let list = f.units.take();
        assert_eq!(list.apps.len(), MAX_APPS);
        assert!(list.truncated);
    }

    #[test]
    fn without_cgroup_v2_nothing_is_read() {
        let mut f = Fake::new();
        f.unit("a.scope", &NORMAL);
        fs::remove_file(f.dir.path().join("cgroup.controllers")).unwrap();
        f.units.begin();
        let missing = Metric::Missing(Unavailable::Unsupported);
        assert_eq!(f.inside("a.scope"), missing);
        assert_eq!(f.units.take().unavailable, Some(Unavailable::Unsupported));
    }
}
