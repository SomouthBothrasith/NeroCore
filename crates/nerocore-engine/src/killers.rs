//! Who else may end programs when memory runs low: other tools that run as
//! system services, and the kernel. NeroCore only reports them.
use crate::{
    metrics::{Metric, Unavailable},
    snapshot::ProcessMetrics,
};

/// A tool that ends programs when memory runs low.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Killer {
    SystemdOomd,
    Earlyoom,
    Nohang,
}

impl Killer {
    const ALL: [Self; 3] = [Self::SystemdOomd, Self::Earlyoom, Self::Nohang];

    /// Also the kernel's short name of its process.
    pub fn name(self) -> &'static str {
        match self {
            Self::SystemdOomd => "systemd-oomd",
            Self::Earlyoom => "earlyoom",
            Self::Nohang => "nohang",
        }
    }
}

/// nohang is a Python script. If it starts through `env`, as its authors ship
/// it, its process is named after the interpreter and only its unit tells.
const NOHANG_UNITS: [&str; 2] = ["nohang.service", "nohang-desktop.service"];

/// Root, a system account or an account systemd made up for one service
/// (`DynamicUser`). `own` is the user NeroCore runs as.
fn system_owner(uid: u32, own: u32) -> bool {
    uid == 0 || (uid != own && matches!(uid, 1..=999 | 61184..=65519))
}

/// Looks for the tools in the rows of one process scan.
pub struct Finder {
    own: u32,
    found: [bool; Killer::ALL.len()],
    /// Process 1 could be read. If not, `/proc` hides other users' processes
    /// and finding nothing means nothing.
    sees_system: bool,
}

impl Finder {
    pub fn new(own: u32) -> Self {
        Self {
            own,
            found: Default::default(),
            sees_system: false,
        }
    }

    /// `cgroup` reads the text of `/proc/PID/cgroup`. It is only called for
    /// Python programs of system accounts.
    pub fn row(&mut self, row: &ProcessMetrics, cgroup: impl FnOnce() -> Option<String>) {
        let (Metric::Value(name), Metric::Value(owner)) = (&row.name, &row.owner_id) else {
            return;
        };
        self.sees_system |= row.pid == 1;
        if !owner
            .parse()
            .is_ok_and(|uid: u32| system_owner(uid, self.own))
        {
            return;
        }
        let killer = Killer::ALL
            .into_iter()
            .find(|k| k.name() == name)
            .or_else(|| {
                let in_unit = |text: String| {
                    text.lines()
                        .filter_map(|l| l.rsplit('/').next())
                        .any(|unit| NOHANG_UNITS.contains(&unit))
                };
                (name.starts_with("python") && cgroup().is_some_and(in_unit))
                    .then_some(Killer::Nohang)
            });
        if let Some(killer) = killer {
            self.found[killer as usize] = true;
        }
    }

    /// The tools found, in a fixed order. An empty list means that the scan was
    /// complete and none of them runs. After a partial scan, more may run.
    pub fn finish(self, error: Option<Unavailable>) -> Metric<Vec<Killer>> {
        let tools: Vec<_> = Killer::ALL
            .into_iter()
            .filter(|k| self.found[*k as usize])
            .collect();
        match error {
            _ if !tools.is_empty() => Metric::Value(tools),
            Some(reason) => Metric::Missing(reason),
            None if !self.sees_system => Metric::Missing(Unavailable::PermissionDenied),
            None => Metric::Value(tools),
        }
    }
}

/// Turns the kernel's running total into new kills.
#[derive(Debug, Default)]
pub struct KillCounter(Option<u64>);

impl KillCounter {
    /// Kills since the last reading. The first reading and a total that went
    /// down only set a new starting point. A failed reading changes nothing,
    /// so the next good one still reports what happened in between.
    pub fn observe(&mut self, total: Metric<u64>) -> u64 {
        let Metric::Value(total) = total else {
            return 0;
        };
        let last = self.0.replace(total).unwrap_or(total);
        total.saturating_sub(last)
    }
}

/// One or two sentences about the tools, or why they are unknown.
pub fn tools_text(tools: &Metric<Vec<Killer>>) -> String {
    let tools = match tools {
        Metric::Value(tools) => tools,
        Metric::Missing(reason) => {
            return match reason {
                Unavailable::NotCollected => {
                    "Other tools that close apps have not been looked for yet.".into()
                }
                Unavailable::Unsupported => {
                    "Other tools that close apps cannot be detected on this system.".into()
                }
                Unavailable::PermissionDenied => {
                    "This system hides system services from NeroCore, so other tools that close apps cannot be detected.".into()
                }
                reason => format!(
                    "Other tools that close apps are unknown, because the process scan failed ({reason:?})."
                ),
            };
        }
    };
    let names: Vec<_> = tools.iter().map(|k| k.name()).collect();
    match names.as_slice() {
        [] => "systemd-oomd, earlyoom and nohang are not running as system services.".into(),
        [one] => format!(
            "{one} is also running. It can close apps on its own when memory is low, even before NeroCore does."
        ),
        [first @ .., last] => format!(
            "{} and {last} are also running. They can close apps on their own when memory is low, even before NeroCore does.",
            first.join(", ")
        ),
    }
}

fn processes(n: u64) -> String {
    format!("{n} process{}", if n == 1 { "" } else { "es" })
}

/// Which limit was reached is not known from the counter. It can be one that
/// the user set with `nerocore run` or the `enforce` step.
const WHICH_MEMORY: &str = "This can be the memory of the whole computer, or the limit of one app or container, also a limit set with NeroCore. Linux chose what to end, not NeroCore.";

/// The kernel's kills: `total` since the computer started, `seen` of them since
/// the daemon started. `None` if the system does not report them.
pub fn kernel_text(total: Metric<u64>, seen: Metric<u64>) -> Option<String> {
    let (Metric::Value(total), Metric::Value(seen)) = (total, seen) else {
        return None;
    };
    if total == 0 {
        return Some(
            "Linux has not ended any process because of memory since the computer started.".into(),
        );
    }
    let all = if total == 1 { "" } else { "all " };
    let when = match seen {
        0 => format!("{all}before NeroCore started"),
        n if n >= total => format!("{all}while NeroCore was running"),
        n => format!("{n} of them while NeroCore was running"),
    };
    Some(format!(
        "Since the computer started, Linux ended {} because memory ran out, {when}. {WHICH_MEMORY}",
        processes(total)
    ))
}

/// Title and text of the desktop notification after `count` new kernel kills.
pub fn kernel_notice(count: u64) -> (&'static str, String) {
    (
        "Linux ended a program",
        format!(
            "Linux ended {} because memory ran out. {WHICH_MEMORY}",
            processes(count)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1000;

    fn row(pid: u32, name: &str, owner: u32) -> ProcessMetrics {
        let mut row = ProcessMetrics::new(pid);
        row.name = Metric::Value(name.into());
        row.owner_id = Metric::Value(owner.to_string());
        row
    }

    fn find(rows: &[(&str, u32)]) -> Vec<Killer> {
        let mut finder = Finder::new(ME);
        finder.row(&row(1, "systemd", 0), || None);
        for (name, owner) in rows {
            finder.row(&row(50, name, *owner), || None);
        }
        match finder.finish(None) {
            Metric::Value(tools) => tools,
            Metric::Missing(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn tools_need_their_exact_name_and_a_system_owner() {
        use Killer::*;
        assert_eq!(find(&[]), []);
        assert_eq!(find(&[("systemd-oomd", 976)]), [SystemdOomd]);
        assert_eq!(find(&[("earlyoom", 61184)]), [Earlyoom]);
        assert_eq!(find(&[("earlyoom", 65519)]), [Earlyoom]);
        assert_eq!(find(&[("nohang", 0)]), [Nohang]);
        assert_eq!(
            find(&[
                ("nohang", 0),
                ("bash", 0),
                ("systemd-oomd", 976),
                ("nohang", 0),
                ("earlyoom", 0)
            ]),
            [SystemdOomd, Earlyoom, Nohang]
        );
        for name in [
            "systemd-oom",
            "systemd-oomd2",
            "Earlyoom",
            "earlyoom ",
            "",
            "python3",
        ] {
            assert_eq!(find(&[(name, 0)]), [], "{name:?}");
        }
        // Programs of this user, another user, `nobody` and a container user.
        for uid in [ME, 1001, 60000, 65534, 100_000] {
            assert_eq!(
                find(&[("earlyoom", uid), ("nohang", uid), ("systemd-oomd", uid)]),
                [],
                "{uid}"
            );
        }
    }

    #[test]
    fn an_account_with_a_low_number_does_not_count_as_a_system_owner() {
        assert!(!system_owner(500, 500));
        assert!(system_owner(500, 1000));
        assert!(system_owner(0, 0));
    }

    #[test]
    fn nohang_is_found_behind_its_interpreter_by_its_unit() {
        let found = |name, owner, cgroup: Option<&str>| {
            let mut finder = Finder::new(ME);
            finder.row(&row(1, "systemd", 0), || None);
            finder.row(&row(9, name, owner), || cgroup.map(Into::into));
            finder.finish(None) == Metric::Value(vec![Killer::Nohang])
        };
        let service = Some("0::/hostcritical.slice/nohang.service\n");
        assert!(found("python3", 0, service));
        assert!(found(
            "python3.14",
            0,
            Some("0::/hostcritical.slice/nohang-desktop.service\n")
        ));
        assert!(found(
            "python3",
            0,
            Some("4:memory:/\n1:name=systemd:/system.slice/nohang.service\n0::/\n")
        ));
        assert!(!found("python3", ME, service));
        assert!(!found("bash", 0, service));
        assert!(!found("python3", 0, None));
        for other in ["my-nohang.service", "nohang.service.d", "other.service"] {
            let text = format!("0::/system.slice/{other}\n");
            assert!(!found("python3", 0, Some(&text)), "{other}");
        }
    }

    #[test]
    fn an_unknown_result_is_not_reported_as_none() {
        let empty = || Finder::new(ME);
        assert_eq!(
            empty().finish(None),
            Metric::Missing(Unavailable::PermissionDenied)
        );
        assert_eq!(
            empty().finish(Some(Unavailable::Io)),
            Metric::Missing(Unavailable::Io)
        );
        // Process 1 is listed but cannot be read.
        let mut hidden = empty();
        hidden.row(&ProcessMetrics::new(1), || None);
        assert_eq!(
            hidden.finish(None),
            Metric::Missing(Unavailable::PermissionDenied)
        );
        // A tool that was seen counts even if the scan failed later.
        let mut partial = empty();
        partial.row(&row(7, "earlyoom", 0), || None);
        assert_eq!(
            partial.finish(Some(Unavailable::Io)),
            Metric::Value(vec![Killer::Earlyoom])
        );
    }

    #[test]
    fn the_counter_reports_only_new_kills() {
        let mut c = KillCounter::default();
        let gap = Metric::Missing(Unavailable::Io);
        let readings = [
            (gap, 0),
            (Metric::Value(7), 0), // the starting point
            (Metric::Value(7), 0),
            (Metric::Value(8), 1),
            (gap, 0),
            (Metric::Value(11), 3), // across the gap
            (Metric::Value(2), 0),  // reset
            (Metric::Value(2), 0),
            (Metric::Value(4), 2),
        ];
        for (i, (reading, new)) in readings.into_iter().enumerate() {
            assert_eq!(c.observe(reading), new, "reading {i}");
        }
    }

    #[test]
    fn texts_name_the_tools_and_do_not_blame_the_whole_computer() {
        use Killer::*;
        let text = |tools: &[Killer]| tools_text(&Metric::Value(tools.to_vec()));
        assert!(text(&[]).contains("are not running"));
        assert!(text(&[Earlyoom]).starts_with("earlyoom is also running. It can"));
        assert!(
            text(&[SystemdOomd, Earlyoom, Nohang])
                .starts_with("systemd-oomd, earlyoom and nohang are also running. They can")
        );
        for reason in [
            Unavailable::NotCollected,
            Unavailable::Unsupported,
            Unavailable::PermissionDenied,
            Unavailable::Io,
        ] {
            assert!(!tools_text(&Metric::Missing(reason)).contains("running"));
        }
        let (_, one) = kernel_notice(1);
        let (_, two) = kernel_notice(2);
        assert!(one.contains("ended 1 process because"));
        assert!(two.contains("ended 2 processes because"));
        for text in [&one, &two] {
            assert!(text.contains("one app or container"));
        }
        let v = Metric::Value;
        let kernel = |total, seen| kernel_text(v(total), v(seen)).unwrap();
        assert!(kernel(0, 0).contains("not ended any process"));
        assert!(kernel(3, 0).contains("3 processes because memory ran out, all before"));
        assert!(kernel(3, 1).contains(", 1 of them while NeroCore was running"));
        assert!(kernel(2, 2).contains(", all while NeroCore was running"));
        assert!(kernel(1, 0).contains("1 process because memory ran out, before"));
        assert!(kernel(1, 1).contains(", while NeroCore was running"));
        // A limit set with NeroCore can be the reason, so do not deny it.
        for text in [&one, &two, &kernel(3, 1)] {
            assert!(text.contains("also a limit set with NeroCore"), "{text}");
            assert!(text.ends_with("Linux chose what to end, not NeroCore."));
            assert!(!text.contains("did not do this"), "{text}");
        }
        assert_eq!(kernel_text(v(3), Metric::default()), None);
        assert_eq!(
            kernel_text(Metric::Missing(Unavailable::Unsupported), v(0)),
            None
        );
    }
}
