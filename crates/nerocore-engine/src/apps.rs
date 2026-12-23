//! Memory per application. Adding up the resident memory of an application's
//! processes counts shared memory once for each of them. Linux counts each page
//! once per systemd unit, so those figures are used where they exist.
use crate::{
    metrics::{Metric, Unavailable},
    rules::installed_path,
    snapshot::{ProcessMetrics, ProcessSnapshot},
};
use std::{collections::HashMap, path::Path};

/// Applications in one list, measured and estimated together.
pub const MAX_APPS: usize = 512;

#[derive(serde::Serialize, serde::Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The first process of the largest program in it. A unit is often named
    /// after the launcher, and a terminal's unit can hold many programs.
    pub name: Metric<String>,
    /// The systemd scope or service, unique for the user and as systemd writes
    /// it. `None` for processes grouped by program path or name.
    pub unit: Option<String>,
    /// Processes in the scan, not in the unit: a truncated scan has fewer.
    pub processes: u32,
    /// `anon + shmem` of the unit. With `estimate`, the added resident memory
    /// of its processes.
    pub app_bytes: Metric<u64>,
    /// File cache charged to the unit, which Linux can free.
    pub cache_bytes: Metric<u64>,
    pub swap_bytes: Metric<u64>,
    /// Everything charged to the unit, with file cache and kernel memory.
    pub total_bytes: Metric<u64>,
    /// `app_bytes` and `swap_bytes` are added up over processes, so memory they
    /// share counts more than once. Resident memory also includes mapped files.
    pub estimate: bool,
}

/// The applications of one process scan. [`ProcessMetrics::app`] is a position
/// in `apps` and has no meaning for another scan.
#[derive(serde::Serialize, serde::Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppList {
    pub apps: Vec<App>,
    /// More than [`MAX_APPS`] were found. The rest are not listed, whatever
    /// their size.
    pub truncated: bool,
    /// Why no units could be read at all, so that every total is an estimate.
    pub unavailable: Option<Unavailable>,
}

#[derive(Default, Clone)]
struct Sum {
    resident: Option<u64>,
    swap: Option<u64>,
    largest: Option<usize>,
    first: Option<usize>,
}

fn add(sum: &mut Option<u64>, value: Metric<u64>) {
    if let Metric::Value(n) = value {
        *sum = Some(sum.unwrap_or(0).saturating_add(n));
    }
}

fn known(value: Metric<u64>) -> Option<u64> {
    match value {
        Metric::Value(n) => Some(n),
        Metric::Missing(_) => None,
    }
}

fn program(row: &ProcessMetrics) -> Option<&Path> {
    match &row.executable {
        Metric::Value(p) => Some(installed_path(p)),
        Metric::Missing(_) => None,
    }
}

/// What holds processes outside every unit together.
#[derive(PartialEq, Eq, Hash)]
enum Together<'a> {
    Path(&'a Path),
    Name(&'a str),
}

impl AppList {
    /// Complete the units found by the scanner with what the processes show.
    /// Processes outside every unit are grouped by program path. Only root can
    /// read the path of another user's program, so these are grouped by name:
    /// one of them can be what fills the memory. Processes in a unit that was
    /// not listed stay without an application.
    pub fn finish(&mut self, rows: &mut [ProcessSnapshot]) {
        let mut programs: HashMap<Together, u32> = HashMap::new();
        for row in rows.iter_mut() {
            let ProcessMetrics {
                app,
                executable,
                name,
                resident_bytes,
                ..
            } = &mut row.data;
            let outside =
                self.unavailable.is_some() || *app == Metric::Missing(Unavailable::Unsupported);
            if !outside || matches!(app, Metric::Value(_)) {
                continue;
            }
            let program = match (&*executable, &*name) {
                (Metric::Value(path), _) => Together::Path(installed_path(path)),
                // Kernel threads have no memory of their own.
                (_, Metric::Value(name))
                    if !name.is_empty() && matches!(resident_bytes, Metric::Value(1..)) =>
                {
                    Together::Name(name)
                }
                _ => continue,
            };
            let index = match programs.get(&program) {
                Some(index) => *index,
                None if self.apps.len() >= MAX_APPS => {
                    self.truncated = true;
                    *app = Metric::Missing(Unavailable::NotCollected);
                    continue;
                }
                None => {
                    let index = self.apps.len() as u32;
                    self.apps.push(App {
                        app_bytes: Metric::Missing(Unavailable::Unsupported),
                        cache_bytes: Metric::Missing(Unavailable::Unsupported),
                        total_bytes: Metric::Missing(Unavailable::Unsupported),
                        ..Default::default()
                    });
                    programs.insert(program, index);
                    index
                }
            };
            *app = Metric::Value(index);
        }

        let mut sums = vec![Sum::default(); self.apps.len()];
        for (i, row) in rows.iter().enumerate() {
            let row = &row.data;
            let Some((app, sum)) = position(row).and_then(|n| {
                let app = self.apps.get_mut(n)?;
                Some((app, sums.get_mut(n)?))
            }) else {
                continue;
            };
            app.processes += 1;
            add(&mut sum.resident, row.resident_bytes);
            add(&mut sum.swap, row.swap_bytes);
            if sum
                .largest
                .is_none_or(|n| known(rows[n].data.resident_bytes) < known(row.resident_bytes))
            {
                sum.largest = Some(i);
            }
        }
        // Helper processes often rename themselves, such as the "Web Content"
        // of a browser. The one that started first has the familiar name.
        for (i, row) in rows.iter().enumerate() {
            let row = &row.data;
            let Some(sum) = position(row).and_then(|n| sums.get_mut(n)) else {
                continue;
            };
            let same = sum.largest == Some(i)
                || program(row).is_some()
                    && sum
                        .largest
                        .is_some_and(|n| program(&rows[n].data) == program(row));
            let age = |n: usize| (known(rows[n].data.start_ticks).unwrap_or(u64::MAX), n);
            if same && sum.first.is_none_or(|n| age(i) < age(n)) {
                sum.first = Some(i);
            }
        }
        for (app, sum) in self.apps.iter_mut().zip(sums) {
            if let Some(first) = sum.first {
                app.name = rows[first].data.name.clone();
            }
            if let (Metric::Missing(_), Some(resident)) = (app.app_bytes, sum.resident) {
                app.estimate = true;
                app.app_bytes = Metric::Value(resident);
                app.swap_bytes = sum
                    .swap
                    .map_or(Metric::Missing(Unavailable::Unsupported), Metric::Value);
            }
        }
    }
}

fn position(row: &ProcessMetrics) -> Option<usize> {
    match row.app {
        Metric::Value(n) => Some(n as usize),
        Metric::Missing(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Sample;
    use std::time::Duration;

    const OUTSIDE: Metric<u32> = Metric::Missing(Unavailable::Unsupported);

    fn row(pid: u32, name: &str, exe: &str, resident: u64, app: Metric<u32>) -> ProcessSnapshot {
        let mut row = ProcessMetrics::new(pid);
        row.start_ticks = Metric::Value(pid.into());
        row.name = Metric::Value(name.into());
        if !exe.is_empty() {
            row.executable = Metric::Value(exe.into());
        }
        row.resident_bytes = Metric::Value(resident);
        row.swap_bytes = Metric::Value(1);
        row.app = app;
        Sample {
            collected_at: Duration::ZERO,
            data: row,
        }
    }

    fn unit(name: &str, bytes: Metric<u64>) -> App {
        App {
            unit: Some(name.into()),
            app_bytes: bytes,
            swap_bytes: Metric::Value(7),
            ..Default::default()
        }
    }

    fn name(app: &App) -> &str {
        match &app.name {
            Metric::Value(n) => n,
            Metric::Missing(_) => "",
        }
    }

    #[test]
    fn a_unit_keeps_its_figures_and_is_named_after_its_largest_program() {
        let mut list = AppList {
            apps: vec![unit("app-niri-fuzzel-1.scope", Metric::Value(500))],
            ..Default::default()
        };
        let mut rows = [
            row(9, "launcher", "/bin/fuzzel", 10, Metric::Value(0)),
            // Largest, but renamed. The browser started before it.
            row(30, "Web Content", "/lib/firefox", 400, Metric::Value(0)),
            row(
                20,
                "firefox",
                "/lib/firefox (deleted)",
                300,
                Metric::Value(0),
            ),
        ];
        list.finish(&mut rows);
        let [app] = &list.apps[..] else {
            panic!("{list:?}")
        };
        assert_eq!(name(app), "firefox");
        assert_eq!(app.processes, 3);
        // Not 710, the sum of resident memory.
        assert_eq!(app.app_bytes, Metric::Value(500));
        assert_eq!(app.swap_bytes, Metric::Value(7));
        assert!(!app.estimate);
    }

    #[test]
    fn unreadable_programs_do_not_lend_their_name_to_each_other() {
        let mut list = AppList {
            apps: vec![unit("a.scope", Metric::Value(5))],
            ..Default::default()
        };
        let mut rows = [
            row(1, "sudo", "", 1, Metric::Value(0)),
            row(2, "pacman", "", 9, Metric::Value(0)),
        ];
        list.finish(&mut rows);
        assert_eq!(name(&list.apps[0]), "pacman");
    }

    #[test]
    fn processes_outside_units_are_grouped_by_installed_path_as_estimates() {
        let mut list = AppList {
            apps: vec![unit("a.scope", Metric::Value(5))],
            ..Default::default()
        };
        let mut rows = [
            row(1, "a", "/bin/a", 9, Metric::Value(0)),
            // The same program as in the unit, but not part of it.
            row(2, "a", "/bin/a", 9, OUTSIDE),
            row(3, "shell", "/bin/shell", 100, OUTSIDE),
            row(4, "shell", "/bin/shell (deleted)", 50, OUTSIDE),
            row(5, "kthreadd", "", 0, OUTSIDE),
            // In a unit that could not be listed.
            row(
                6,
                "b",
                "/bin/b",
                9,
                Metric::Missing(Unavailable::NotCollected),
            ),
        ];
        list.finish(&mut rows);
        let links = rows.each_ref().map(|r| position(&r.data));
        assert_eq!(links, [Some(0), Some(1), Some(2), Some(2), None, None]);
        assert_eq!(list.apps.len(), 3);
        let shell = &list.apps[2];
        assert_eq!((name(shell), shell.processes), ("shell", 2));
        assert_eq!(shell.app_bytes, Metric::Value(150));
        assert_eq!(shell.swap_bytes, Metric::Value(2));
        assert_eq!(shell.cache_bytes, Metric::Missing(Unavailable::Unsupported));
        assert!(shell.estimate && shell.unit.is_none());
        assert!(!list.apps[0].estimate);
    }

    /// A root program held 2 GiB in a test and was missing from the list.
    #[test]
    fn programs_of_other_users_are_grouped_by_name() {
        let mut list = AppList {
            apps: vec![unit("a.scope", Metric::Value(5))],
            ..Default::default()
        };
        let mut rows = [
            row(1, "a", "/bin/a", 9, Metric::Value(0)),
            row(2, "feeder", "", 100, OUTSIDE),
            row(3, "feeder", "", 50, OUTSIDE),
            row(4, "mysqld", "", 30, OUTSIDE),
            // The user's own program with that name is another one.
            row(5, "feeder", "/home/me/feeder", 1, OUTSIDE),
            row(6, "kworker/0:1", "", 0, OUTSIDE),
            row(7, "", "", 8, OUTSIDE),
        ];
        list.finish(&mut rows);
        let links = rows.each_ref().map(|r| position(&r.data));
        assert_eq!(
            links,
            [Some(0), Some(1), Some(1), Some(2), Some(3), None, None]
        );
        let feeder = &list.apps[1];
        assert_eq!((name(feeder), feeder.processes), ("feeder", 2));
        assert_eq!(feeder.app_bytes, Metric::Value(150));
        assert!(feeder.estimate && feeder.unit.is_none());
    }

    #[test]
    fn a_unit_without_a_memory_controller_is_estimated() {
        let missing = Metric::Missing(Unavailable::Unsupported);
        let mut list = AppList {
            apps: vec![unit("a.scope", missing), unit("b.scope", missing)],
            ..Default::default()
        };
        let mut rows = [
            row(1, "a", "/bin/a", 3, Metric::Value(0)),
            row(2, "b", "/bin/b", 4, Metric::Value(0)),
        ];
        list.finish(&mut rows);
        assert_eq!(list.apps[0].app_bytes, Metric::Value(7));
        assert_eq!(list.apps[0].swap_bytes, Metric::Value(2));
        assert!(list.apps[0].estimate);
        // No process was seen in it, so there is nothing to estimate from.
        assert_eq!(list.apps[1].app_bytes, missing);
        assert!(!list.apps[1].estimate);
    }

    #[test]
    fn without_units_every_program_is_grouped_and_the_list_is_bounded() {
        let mut list = AppList {
            unavailable: Some(Unavailable::Unsupported),
            ..Default::default()
        };
        let mut rows: Vec<_> = (0..MAX_APPS as u32 + 3)
            .map(|i| row(i, "x", &format!("/bin/{i}"), 1, Metric::default()))
            .collect();
        rows.push(row(9999, "x", "/bin/0", 1, Metric::default()));
        list.finish(&mut rows);
        assert_eq!(list.apps.len(), MAX_APPS);
        assert!(list.truncated);
        assert!(list.apps.iter().all(|a| a.estimate));
        assert_eq!(list.apps[0].processes, 2);
        assert_eq!(position(&rows[MAX_APPS].data), None);
    }
}
