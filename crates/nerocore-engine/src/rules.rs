//! Durable executable rules and per-instance resolution. Matching is never
//! sufficient to authorize a native action.
use crate::{
    metrics::Metric,
    snapshot::{ProcessIdentity, ProcessMetrics, Protection},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Release,
    Pause,
    Close,
    Terminate,
    Enforce,
}

impl Action {
    pub fn risk(self) -> &'static str {
        match self {
            Self::Release => {
                "Requests memory release from a cooperating application. Reclamation is not guaranteed."
            }
            Self::Pause => "Brief suspension can stall dependent work and may free no RAM.",
            Self::Close => "A close request can interrupt work or lose unsaved data.",
            Self::Terminate => "Forced termination loses unsaved work and can corrupt files.",
            Self::Enforce => {
                "Resource limits can stall work, cause allocation failures or terminate the workload."
            }
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    /// One path is an application. Several paths form an explicit group.
    pub executables: Vec<PathBuf>,
    #[serde(default)]
    pub soft_mib: Option<u64>,
    #[serde(default)]
    pub hard_mib: Option<u64>,
    #[serde(default = "yes")]
    pub warn: bool,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub disposable: bool,
    #[serde(default)]
    pub track_children: bool,
    #[serde(default)]
    pub disabled_until: u64,
    #[serde(default)]
    pub actions: Vec<Action>,
    /// Only used for hard enforcement in an explicitly managed scope.
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub accept_limit_risk: bool,
}

/// Linux adds this to the path of a running program whose file was replaced
/// or removed, as a package upgrade does.
const DELETED: &str = " (deleted)";

/// The path a running program was installed at, even after an upgrade.
/// Use it only to protect or measure a process. An approval to act needs the
/// exact path.
pub fn installed_path(path: &Path) -> &Path {
    path.to_str()
        .and_then(|s| s.strip_suffix(DELETED))
        .map_or(path, Path::new)
}

pub fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && !path
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
        && path.to_str().is_some_and(|s| {
            s.len() <= 4096 && !s.chars().any(char::is_control) && !s.ends_with(DELETED)
        })
}

impl Rule {
    pub fn validate(&self) -> Result<(), String> {
        if self.name.is_empty()
            || self.name.len() > 64
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(
                "use a unique rule name with 1–64 letters, digits, dots, underscores or hyphens"
                    .into(),
            );
        }
        if !(1..=32).contains(&self.executables.len())
            || !self.executables.iter().all(|p| valid_path(p))
            || self.executables.iter().collect::<HashSet<_>>().len() != self.executables.len()
        {
            return Err("rules require 1–32 distinct absolute executable paths".into());
        }
        if [self.soft_mib, self.hard_mib]
            .into_iter()
            .flatten()
            .any(|n| !(1..=1 << 30).contains(&n))
            || self
                .soft_mib
                .zip(self.hard_mib)
                .is_some_and(|(s, h)| s >= h)
        {
            return Err("limits must be positive MiB with soft below hard".into());
        }
        if self.actions.iter().collect::<HashSet<_>>().len() != self.actions.len()
            || self.protected && !self.actions.is_empty()
        {
            return Err("duplicate actions or actions on a protected rule".into());
        }
        if !self.disposable
            && self
                .actions
                .iter()
                .any(|a| matches!(a, Action::Pause | Action::Terminate))
        {
            return Err("pause and termination require explicit disposable status".into());
        }
        if self.actions.contains(&Action::Enforce) {
            if !self.accept_limit_risk
                || self.hard_mib.is_none() && self.soft_mib.is_none()
                || !self.scope.as_deref().is_some_and(|s| {
                    s.strip_prefix("nerocore-")
                        .and_then(|suffix| suffix.strip_suffix(".scope"))
                        .is_some_and(|name| !name.is_empty())
                        && s.len() <= 128
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
            {
                return Err("enforcement needs a limit, a dedicated nerocore-*.scope and explicit risk acceptance".into());
            }
        } else if self.scope.is_some() || self.accept_limit_risk {
            return Err("scope and risk consent require the enforce action".into());
        }
        Ok(())
    }

    pub fn exceeded(&self, bytes: u64) -> bool {
        self.soft_mib
            .or(self.hard_mib)
            .is_some_and(|m| bytes >= m * 1_048_576)
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub rules: Vec<Rule>,
    pub protected: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Denial {
    Identity,
    Ownership,
    Protected,
    UnknownProtection,
    Unmatched,
    ChildOnly,
    Conflict,
    Disabled,
    IncompleteAncestry,
}

pub struct Target<'a> {
    pub identity: ProcessIdentity,
    pub row: &'a ProcessMetrics,
    /// Direct parent first. Never use an arbitrary PID to infer lineage.
    pub parents: &'a [ProcessMetrics],
    pub complete: bool,
}

impl Policy {
    pub fn validate(&self) -> Result<(), String> {
        if self.rules.len() > 128
            || self.protected.len() > 256
            || !self.protected.iter().all(|p| valid_path(p))
        {
            return Err("invalid protection path or policy size limit exceeded".into());
        }
        let mut names = HashSet::new();
        for r in &self.rules {
            r.validate()?;
            if !names.insert(&r.name) {
                return Err("duplicate rule name".into());
            }
        }
        Ok(())
    }

    /// Whether a path or a rule protects this executable. A program that was
    /// upgraded while running stays protected.
    pub fn protected_path(&self, path: &Path) -> bool {
        let path = installed_path(path);
        self.protected.iter().any(|p| p == path)
            || self
                .rules
                .iter()
                .any(|r| r.protected && r.executables.iter().any(|p| p == path))
    }

    pub fn resolve(&self, t: &Target<'_>, owner: &str, now: u64) -> Result<&Rule, Denial> {
        let row = t.row;
        if row.pid <= 1 || row.identity() != Ok(t.identity) {
            return Err(Denial::Identity);
        }
        if !matches!(&row.owner_id,Metric::Value(uid) if uid==owner && !uid.is_empty()) {
            return Err(Denial::Ownership);
        }
        let Metric::Value(path) = &row.executable else {
            return Err(Denial::Identity);
        };
        if !valid_path(path) {
            return Err(Denial::Identity);
        }
        if self.protected_path(path)
            || matches!(
                row.protection,
                Metric::Value(
                    Protection::System | Protection::NeroCore | Protection::UserProtected
                )
            )
        {
            return Err(Denial::Protected);
        }
        let mut inherited = false;
        if self.rules.iter().any(|r| r.track_children) {
            let mut child = row;
            for parent in t.parents {
                if child.parent_pid != Metric::Value(parent.pid)
                    || parent.identity().map_or(true, |id| {
                        child
                            .identity()
                            .map_or(true, |c| c.start_ticks < id.start_ticks)
                    })
                    || parent.owner_id != row.owner_id
                {
                    return Err(Denial::IncompleteAncestry);
                }
                let Metric::Value(exe) = &parent.executable else {
                    return Err(Denial::IncompleteAncestry);
                };
                let exe = installed_path(exe);
                for r in self
                    .rules
                    .iter()
                    .filter(|r| r.track_children && r.executables.iter().any(|p| p == exe))
                {
                    if r.protected || self.protected_path(exe) {
                        return Err(Denial::Protected);
                    }
                    inherited |= r.disabled_until <= now;
                }
                child = parent;
            }
            if !t.complete {
                return Err(Denial::IncompleteAncestry);
            }
        }
        let mut matches = self.rules.iter().filter(|r| r.executables.contains(path));
        let Some(r) = matches.next() else {
            return Err(if inherited {
                Denial::ChildOnly
            } else {
                Denial::Unmatched
            });
        };
        if matches.next().is_some() {
            return Err(Denial::Conflict);
        }
        if r.disabled_until > now {
            return Err(Denial::Disabled);
        }
        if row.protection != Metric::Value(Protection::Unprotected) {
            return Err(Denial::UnknownProtection);
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::fixture;
    fn row(pid: u32, path: &str) -> ProcessMetrics {
        let mut p = ProcessMetrics::new(pid);
        p.executable = Metric::Value(if cfg!(windows) {
            format!("C:{path}").into()
        } else {
            path.into()
        });
        p.start_ticks = Metric::Value(pid as u64);
        p.owner_id = Metric::Value("42".into());
        p.protection = Metric::Value(Protection::Unprotected);
        p
    }
    fn policy() -> Policy {
        fixture("version=1\n[[policy.rules]]\nname='workers'\nexecutables=['/a/bin','/b/bin']\nsoft_mib=10\ntrack_children=true").policy
    }
    fn target(p: &ProcessMetrics) -> Target<'_> {
        Target {
            identity: p.identity().unwrap(),
            row: p,
            parents: &[],
            complete: true,
        }
    }
    #[test]
    fn protection_overrides_even_disabled_and_conflicting_rules() {
        let mut cfg = policy();
        let p = row(7, "/b/bin");
        let mut rule = cfg.rules[0].clone();
        rule.name = "other".into();
        cfg.rules.push(rule);
        assert_eq!(cfg.resolve(&target(&p), "42", 0), Err(Denial::Conflict));
        cfg.rules[0].protected = true;
        cfg.rules[0].disabled_until = 100;
        assert_eq!(cfg.resolve(&target(&p), "42", 0), Err(Denial::Protected));
    }
    #[test]
    fn lifetime_owner_and_same_name_are_not_interchangeable() {
        let mut cfg = policy();
        let mut p = row(7, "/c/bin");
        assert_eq!(cfg.resolve(&target(&p), "42", 0), Err(Denial::Unmatched));
        p.executable = row(7, "/a/bin").executable;
        cfg.rules[0].disabled_until = 10;
        assert_eq!(cfg.resolve(&target(&p), "42", 9), Err(Denial::Disabled));
        let r = cfg.resolve(&target(&p), "42", 10).unwrap();
        assert!(r.exceeded(20 << 20) && r.actions.is_empty());
        let mut t = target(&p);
        t.identity.start_ticks += 1;
        assert_eq!(cfg.resolve(&t, "42", 10), Err(Denial::Identity));
        p.owner_id = Metric::default();
        assert_eq!(cfg.resolve(&target(&p), "42", 10), Err(Denial::Ownership));
    }
    #[test]
    fn ancestry_only_extends_tracking_or_protection() {
        let mut cfg = policy();
        let parents = [row(7, "/a/bin")];
        let mut child = row(8, "/other");
        child.parent_pid = Metric::Value(7);
        let t = Target {
            parents: &parents,
            ..target(&child)
        };
        assert_eq!(cfg.resolve(&t, "42", 0), Err(Denial::ChildOnly));
        cfg.rules[0].protected = true;
        assert_eq!(cfg.resolve(&t, "42", 0), Err(Denial::Protected));
    }
    #[cfg(unix)]
    #[test]
    fn an_upgrade_while_running_keeps_protection_and_grants_nothing() {
        let mut cfg = policy();
        // An approval never extends to a replaced program.
        let upgraded = row(7, "/a/bin (deleted)");
        assert_eq!(
            cfg.resolve(&target(&upgraded), "42", 0),
            Err(Denial::Identity)
        );
        // A child with its own rule still inherits protection.
        let mut own = cfg.rules[0].clone();
        own.name = "child".into();
        own.executables = vec!["/child".into()];
        own.track_children = false;
        cfg.rules.push(own);
        let parents = [upgraded];
        let mut child = row(8, "/child");
        child.parent_pid = Metric::Value(7);
        let t = Target {
            parents: &parents,
            ..target(&child)
        };
        assert_eq!(cfg.resolve(&t, "42", 0).unwrap().name, "child");
        cfg.rules[0].protected = true;
        assert_eq!(cfg.resolve(&t, "42", 0), Err(Denial::Protected));
        assert!(cfg.protected_path(Path::new("/a/bin (deleted)")));
        assert!(!cfg.protected_path(Path::new("/other (deleted)")));
        cfg.protected.push("/listed".into());
        assert!(cfg.protected_path(Path::new("/listed (deleted)")));
    }
    #[test]
    fn enforcement_needs_a_named_nerocore_scope() {
        let mut rule = policy().rules.remove(0);
        rule.actions.push(Action::Enforce);
        rule.accept_limit_risk = true;
        rule.scope = Some("nerocore-editor.scope".into());
        rule.validate().unwrap();
        for scope in ["nerocore-.scope", "other-editor.scope"] {
            rule.scope = Some(scope.into());
            assert!(rule.validate().is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_or_unsafe_policy() {
        let mut r = policy().rules.remove(0);
        r.actions.push(Action::Terminate);
        assert!(r.validate().is_err());
        r.disposable = true;
        r.hard_mib = Some(5);
        assert!(r.validate().is_err());
        r.hard_mib = Some(15);
        r.executables = vec!["bin".into()];
        assert!(r.validate().is_err());
    }
}
