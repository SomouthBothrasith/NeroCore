//! Memory limits for a job that NeroCore starts: sizes, names and what the
//! kernel's counters say afterwards. Starting the job is up to the platform.

const MIB: u64 = 1 << 20;
/// Below this, most programs cannot even start.
pub const MIN: u64 = 64 * MIB;
/// Longest name a user can give a job.
const MAX_NAME: usize = 32;

/// Bytes in a size such as `512M` or `8G`. The units are binary: 1G is 1024M.
pub fn parse_size(text: &str) -> Result<u64, String> {
    let usage = || format!("'{text}' is not a size. Use a whole number with M or G, such as 8G");
    let (number, unit) = match text.as_bytes() {
        [_, .., b'M' | b'm'] => (&text[..text.len() - 1], MIB),
        [_, .., b'G' | b'g'] => (&text[..text.len() - 1], MIB << 10),
        _ => return Err(usage()),
    };
    if !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(usage());
    }
    let bytes = number.parse::<u64>().ok().and_then(|n| n.checked_mul(unit));
    // cgroup files and systemd use signed 64-bit sizes.
    match bytes.filter(|b| *b <= i64::MAX as u64) {
        Some(0) => Err("the size must not be zero".into()),
        Some(bytes) => Ok(bytes),
        None => Err(format!("'{text}' is too large")),
    }
}

/// A size in the form that [`parse_size`] reads, with the exact unit.
pub fn size_text(bytes: u64) -> String {
    match bytes {
        b if b >= MIB << 10 && b.is_multiple_of(MIB << 10) => format!("{} GiB", b >> 30),
        b if b.is_multiple_of(MIB) => format!("{} MiB", b >> 20),
        b => format!("{:.1} MiB", b as f64 / MIB as f64),
    }
}

/// What a job may use, in bytes.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Linux ends a process in the job when it cannot stay below this.
    pub hard: u64,
    /// Linux slows the job down and takes memory back above this.
    pub soft: u64,
}

impl Limits {
    /// Without a soft limit, nothing slows the job down before the hard limit.
    /// A job cannot swap, so Linux could only make it wait above a soft limit,
    /// and one that needs the memory would seem to hang instead of ending.
    pub fn new(hard: u64, soft: Option<u64>) -> Result<Self, String> {
        for (name, bytes) in [("limit", Some(hard)), ("soft limit", soft)] {
            if bytes.is_some_and(|b| b < MIN) {
                return Err(format!("the {name} must be at least {}", size_text(MIN)));
            }
        }
        let soft = soft.unwrap_or(hard);
        if soft > hard {
            return Err("the soft limit must not be above the limit".into());
        }
        Ok(Self { hard, soft })
    }
}

/// A name becomes part of a systemd unit name, so few characters are allowed.
pub fn check_name(name: &str) -> Result<(), String> {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
    if name.is_empty() || name.len() > MAX_NAME || !name.bytes().all(allowed) {
        return Err(format!(
            "a name has 1 to {MAX_NAME} letters, digits, dots, hyphens or underscores"
        ));
    }
    Ok(())
}

/// Counters of a job's control group since it started.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Events {
    /// Processes in the job that the kernel ended because of memory.
    pub oom_kill: u64,
    /// Times the job itself was at its limit and could not get more memory.
    /// `None` if the kernel does not say whose limit it was.
    pub own_oom: Option<u64>,
}

impl Events {
    /// From `memory.events`, which includes groups inside the job, and
    /// `memory.events.local`, which does not.
    pub fn parse(events: &str, local: Option<&str>) -> Option<Self> {
        let field = |text: &str, name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
        };
        Some(Self {
            oom_kill: field(events, "oom_kill")?,
            own_oom: local.and_then(|l| field(l, "oom")),
        })
    }

    pub fn kill(self) -> Kill {
        match (self.oom_kill, self.own_oom) {
            (0, _) => Kill::None,
            (processes, Some(0)) => Kill::Elsewhere { processes },
            (processes, Some(_)) => Kill::OwnLimit { processes },
            (_, None) => Kill::Unclear,
        }
    }
}

/// Whether something in the job was ended because of memory.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", tag = "reason")]
pub enum Kill {
    None,
    /// The job was at its own limit, and the kernel ended processes in it.
    OwnLimit {
        processes: u64,
    },
    /// The kernel ended processes in it, but the job was not at its limit.
    Elsewhere {
        processes: u64,
    },
    /// A process in the job was ended because of memory while a limit among
    /// the user's applications was reached. That is most likely the job's own.
    LikelyOwnLimit,
    /// Something was ended because of memory. Which limit it was is not known.
    Unclear,
    /// The evidence was gone before it could be read.
    Unknown,
}

impl Kill {
    /// What to tell the user. `None` if there is nothing to say. `failed` is
    /// whether the command itself reported a failure.
    pub fn text(self, limits: Limits, failed: bool) -> Option<String> {
        let ended = |n: u64| format!("{n} process{}", if n == 1 { "" } else { "es" });
        let limit = size_text(limits.hard);
        let result = if failed {
            "This is probably why it failed. Files it was writing may be incomplete."
        } else {
            "The command still reported success, but its result may be incomplete."
        };
        Some(match self {
            Self::None => return None,
            Self::OwnLimit { processes } => format!(
                "the job reached its limit of {limit} and Linux ended {} in it. {result}",
                ended(processes)
            ),
            Self::LikelyOwnLimit => format!(
                "Linux ended a process in this job because of memory, most likely because the job reached its limit of {limit}. {result}"
            ),
            Self::Elsewhere { processes } => format!(
                "Linux ended {} in this job because memory ran out, but the job had not reached its limit of {limit}. The whole computer or another group was probably out of memory.",
                ended(processes)
            ),
            Self::Unclear => format!(
                "a process in this job was ended because memory ran out. It is not known whether the job reached its limit of {limit}."
            ),
            Self::Unknown => format!(
                "it is not known whether the job reached its limit of {limit}, because it ended before NeroCore could check."
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_binary_and_whole() {
        assert_eq!(parse_size("8G"), Ok(8 << 30));
        assert_eq!(parse_size("8g"), Ok(8 << 30));
        assert_eq!(parse_size("1024M"), parse_size("1G"));
        assert_eq!(parse_size("1m"), Ok(MIB));
        assert_eq!(parse_size("8191M"), Ok(8191 * MIB));
        for zero in ["0G", "000M"] {
            assert!(parse_size(zero).unwrap_err().contains("zero"), "{zero}");
        }
        for huge in [
            "8589934592G",
            "17179869184G",
            "17592186044416M",
            "99999999999999999999G",
        ] {
            assert!(
                parse_size(huge).unwrap_err().contains("too large"),
                "{huge}"
            );
        }
        assert_eq!(parse_size("8589934591G"), Ok(8589934591 << 30));
        for text in [
            "", "8", "G", "M", "-1G", "+1G", "1.5G", " 8G", "8G ", "8 G", "8GB", "8GiB", "8K",
            "8T", "0x8G", "1e3M", "８G", "8Ｇ", "é",
        ] {
            assert!(
                parse_size(text).unwrap_err().contains("not a size"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn size_text_is_exact() {
        assert_eq!(size_text(8 << 30), "8 GiB");
        assert_eq!(size_text(7372 * MIB), "7372 MiB");
        assert_eq!(size_text(64 * MIB), "64 MiB");
        assert_eq!(size_text(MIB + 4096), "1.0 MiB");
    }

    #[test]
    fn limits_have_a_floor_and_a_default_soft_limit() {
        let limits = Limits::new(8 << 30, None).unwrap();
        assert_eq!((limits.hard, limits.soft), (8 << 30, 8 << 30));
        assert_eq!(Limits::new(8 << 30, Some(7 << 30)).unwrap().soft, 7 << 30);
        assert!(Limits::new(i64::MAX as u64, None).is_ok());
        // Equal limits turn the slowdown off.
        assert_eq!(Limits::new(MIN, Some(MIN)).unwrap().soft, MIN);
        assert!(
            Limits::new(MIN - 1, None)
                .unwrap_err()
                .contains("the limit must be at least 64 MiB")
        );
        assert!(Limits::new(1 << 30, Some(MIN - 1)).is_err());
        assert!(Limits::new(1 << 30, Some((1 << 30) + 1)).is_err());
    }

    #[test]
    fn names_fit_in_a_unit_name() {
        for name in ["build", "a", "my_job-2.x", &"x".repeat(32)] {
            assert!(check_name(name).is_ok(), "{name}");
        }
        for name in ["", "a b", "a/b", "a@b", "a\\b", "ü", "a\n", &"x".repeat(33)] {
            assert!(check_name(name).is_err(), "{name}");
        }
    }

    #[test]
    fn the_counters_tell_whose_limit_it_was() {
        let text = |oom, kill| {
            format!("low 0\nhigh 9\nmax 7\noom {oom}\noom_kill {kill}\noom_group_kill 5\n")
        };
        let kill = |oom, kills, own: Option<u64>| {
            let local = own.map(|n| text(n, 0));
            Events::parse(&text(oom, kills), local.as_deref())
                .unwrap()
                .kill()
        };
        assert_eq!(kill(0, 0, Some(0)), Kill::None);
        // At the limit, but the kernel found nothing to end.
        assert_eq!(kill(3, 0, Some(3)), Kill::None);
        assert_eq!(kill(1, 2, Some(1)), Kill::OwnLimit { processes: 2 });
        assert_eq!(kill(0, 1, Some(0)), Kill::Elsewhere { processes: 1 });
        // A smaller group inside the job was at its own limit.
        assert_eq!(kill(1, 1, Some(0)), Kill::Elsewhere { processes: 1 });
        assert_eq!(kill(1, 1, None), Kill::Unclear);
        assert_eq!(Events::parse("", None), None);
        assert_eq!(Events::parse("oom 1\noom_group_kill 1\n", None), None);
    }

    #[test]
    fn texts_blame_the_limit_only_with_evidence() {
        let limits = Limits::new(8 << 30, None).unwrap();
        let text = |kill: Kill| kill.text(limits, true).unwrap();
        assert_eq!(Kill::None.text(limits, true), None);
        let own = text(Kill::OwnLimit { processes: 1 });
        assert!(own.contains("reached its limit of 8 GiB and Linux ended 1 process in it"));
        assert!(own.contains("probably why it failed"));
        let own = Kill::OwnLimit { processes: 1 }.text(limits, false).unwrap();
        assert!(own.contains("reported success") && !own.contains("why it failed"));
        let likely = text(Kill::LikelyOwnLimit);
        assert!(likely.contains("most likely because the job reached its limit of 8 GiB"));
        assert!(likely.contains("probably why it failed"));
        let elsewhere = text(Kill::Elsewhere { processes: 2 });
        assert!(elsewhere.contains("2 processes") && elsewhere.contains("had not reached"));
        for kill in [Kill::Unclear, Kill::Unknown] {
            assert!(text(kill).contains("not known whether the job reached"));
        }
    }
}
