//! Manage an existing delegated leaf only. Never create groups or migrate tasks.
use super::control::app_scope;
use nerocore_engine::{
    budget::{Mode, Report},
    rules::{Action, Rule},
    snapshot::ProcessIdentity,
};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

fn read(dir: &Path, key: &str) -> Option<String> {
    let s = fs::read_to_string(dir.join(key)).ok()?;
    let value = s.trim();
    (value == "max" || value.parse::<u64>().is_ok()).then(|| value.to_owned())
}

fn single(dir: &Path, id: ProcessIdentity) -> bool {
    fs::read_to_string(dir.join("cgroup.procs")).is_ok_and(|p| p.trim() == id.pid.to_string())
        && no_descendants(dir)
}

/// Whether the group at `dir` surely has no groups inside it.
pub(super) fn no_descendants(dir: &Path) -> bool {
    fs::read_to_string(dir.join("cgroup.stat"))
        .is_ok_and(|s| s.lines().any(|l| l == "nr_descendants 0"))
}

fn open(dir: &Path, key: &str) -> Option<File> {
    let path = dir.join(key);
    let m = fs::symlink_metadata(&path).ok()?;
    if !m.is_file() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o200 == 0 {
        return None;
    }
    // Nonblocking writes keep direct reclaim out of the daemon.
    File::options()
        .write(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
        .ok()
}

fn controls(rule: &Rule) -> impl Iterator<Item = (&'static str, u64)> {
    [
        ("memory.high", rule.soft_mib),
        ("memory.max", rule.hard_mib),
    ]
    .into_iter()
    .filter_map(|(key, mib)| mib.map(|m| (key, m * 1048576)))
}

fn probe(dir: &Path, rule: Option<&Rule>) -> Report {
    let mut report = Report {
        user_scope: true,
        cgroup_v2: dir.join("cgroup.controllers").is_file(),
        psi: fs::read_to_string(dir.join("memory.pressure")).is_ok_and(|s| s.contains("some ")),
        memory_high: read(dir, "memory.high"),
        memory_max: read(dir, "memory.max"),
        ..Default::default()
    };
    report.memory_controller = dir
        .parent()
        .and_then(|p| fs::read_to_string(p.join("cgroup.subtree_control")).ok())
        .is_some_and(|s| s.split_whitespace().any(|x| x == "memory"));
    report.delegated = report.cgroup_v2
        && report.memory_controller
        && match rule.filter(|r| r.soft_mib.is_some() || r.hard_mib.is_some()) {
            Some(r) => controls(r).all(|(k, _)| read(dir, k).is_some() && open(dir, k).is_some()),
            None => ["memory.high", "memory.max"]
                .iter()
                .all(|k| read(dir, k).is_some() && open(dir, k).is_some()),
        };
    report
}

fn inspect(dir: &Path, id: ProcessIdentity, rule: &Rule) -> Report {
    let mut report = probe(dir, Some(rule));
    report.reason = if !report.cgroup_v2 || !report.memory_controller {
        "cgroup v2 memory controller unavailable"
    } else if !rule.actions.contains(&Action::Enforce)
        || !rule.accept_limit_risk
        || rule.validate().is_err()
    {
        "Advisory rule without explicit limit authorization"
    } else if dir.file_name().and_then(|s| s.to_str()) != rule.scope.as_deref() || !single(dir, id)
    {
        "Requires the approved dedicated user scope with only this instance and no descendants"
    } else if !report.delegated {
        "Requested memory controls missing, read-only or not delegated"
    } else {
        let matches = controls(rule)
            .filter(|(key, n)| {
                read(dir, key)
                    .and_then(|v| v.parse::<u64>().ok())
                    .is_some_and(|v| v <= *n)
            })
            .count();
        if matches == controls(rule).count() {
            report.mode = Mode::Enforced;
            "Requested or stricter limits observed"
        } else if matches > 0 {
            report.mode = Mode::Partial;
            "Only some limits are in effect"
        } else {
            report.mode = Mode::Eligible;
            "Eligible for explicit application of limits"
        }
    }
    .into();
    report
}

pub fn report(id: ProcessIdentity, rule: Option<&Rule>) -> Report {
    match app_scope(id.pid) {
        Some(dir) => match rule {
            Some(r) => inspect(&dir, id, r),
            None => probe(&dir, None),
        },
        None => Report {
            reason: "No managed user application scope".into(),
            cgroup_v2: Path::new("/sys/fs/cgroup/cgroup.controllers").exists(),
            ..Default::default()
        },
    }
}

fn apply_at(
    dir: &Path,
    id: ProcessIdentity,
    rule: &Rule,
    mut verify: impl FnMut() -> bool,
    mut write: impl FnMut(File, u64) -> bool,
) -> Result<(), String> {
    let current = inspect(dir, id, rule);
    if current.mode == Mode::Advisory {
        return Err(current.reason);
    }
    for (key, n) in controls(rule) {
        let Some(file) = open(dir, key) else {
            return Err(format!("{key} unavailable. Recheck effective limits"));
        };
        if !verify() || !single(dir, id) {
            return Err("Scope or identity changed. Recheck effective limits".into());
        }
        let value = read(dir, key).ok_or("missing control readback")?;
        if value.parse::<u64>().is_ok_and(|v| v <= n) {
            continue;
        }
        if !write(file, n) || read(dir, key) != Some(n.to_string()) {
            return Err(format!(
                "{key} write or readback failed. Recheck effective limits"
            ));
        }
    }
    if !verify() || inspect(dir, id, rule).mode != Mode::Enforced {
        return Err("Final verification failed. Recheck effective limits".into());
    }
    Ok(())
}

pub fn apply(
    id: ProcessIdentity,
    rule: &Rule,
    mut verify: impl FnMut() -> bool,
) -> Result<(), String> {
    let dir = app_scope(id.pid).ok_or("No delegated user scope")?;
    apply_at(
        &dir,
        id,
        rule,
        || app_scope(id.pid).as_ref() == Some(&dir) && verify(),
        |mut file, n| file.write_all(n.to_string().as_bytes()).is_ok(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    const ID: ProcessIdentity = ProcessIdentity {
        pid: 99,
        start_ticks: 3,
    };
    #[test]
    fn delegated_controls_and_verified_readback() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("nerocore-test.scope");
        fs::create_dir(&dir).unwrap();
        let r = Rule {
            name: "demo".into(),
            executables: vec!["/demo".into()],
            soft_mib: Some(16),
            hard_mib: Some(32),
            actions: vec![Action::Enforce],
            scope: Some("nerocore-test.scope".into()),
            accept_limit_risk: true,
            protected: false,
            track_children: false,
            disposable: true,
            warn: true,
            disabled_until: 0,
        };
        let mode = || inspect(&dir, ID, &r).mode;
        assert_eq!(mode(), Mode::Advisory);
        fs::write(temp.path().join("cgroup.subtree_control"), "memory").unwrap();
        for (k, v) in [
            ("cgroup.controllers", "memory"),
            ("cgroup.stat", "nr_descendants 0"),
            ("cgroup.procs", "99"),
            ("memory.pressure", "some avg10=0"),
            ("memory.high", "max"),
        ] {
            fs::write(dir.join(k), v).unwrap();
        }
        assert_eq!(mode(), Mode::Advisory);
        let max = dir.join("memory.max");
        fs::write(&max, "max").unwrap();
        fs::set_permissions(&max, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(mode(), Mode::Advisory);
        fs::set_permissions(&max, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(mode(), Mode::Eligible);
        assert!(inspect(&dir, ID, &r).psi);
        assert!(apply_at(&dir, ID, &r, || true, |_, _| true).is_err());
        assert_eq!(mode(), Mode::Eligible);
        assert!(
            apply_at(
                &dir,
                ID,
                &r,
                || true,
                |mut f, n| n == (16 << 20) && writeln!(f, "{n}").is_ok()
            )
            .is_err()
        );
        assert_eq!(mode(), Mode::Partial);
        apply_at(&dir, ID, &r, || true, |mut f, n| writeln!(f, "{n}").is_ok()).unwrap();
        assert_eq!(mode(), Mode::Enforced);
        fs::write(dir.join("cgroup.procs"), "99\n100").unwrap();
        assert_eq!(mode(), Mode::Advisory);
    }
}
