//! Group RSS is advisory. It can double-count shared pages, and never authorizes control.
use crate::{
    metrics::Metric,
    rules::{Policy, installed_path},
    snapshot::{ProcessIdentity, ProcessSnapshot, Protection},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Advisory,
    Eligible,
    Partial,
    Enforced,
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub mode: Mode,
    pub reason: String,
    pub cgroup_v2: bool,
    pub memory_controller: bool,
    pub user_scope: bool,
    pub delegated: bool,
    pub psi: bool,
    pub memory_high: Option<String>,
    pub memory_max: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub rule: String,
    pub representative: ProcessIdentity,
    pub members: usize,
    pub rss_bytes: u64,
    pub exceeded: bool,
    pub warn: bool,
}

impl Policy {
    pub fn usage(&self, rows: &mut [ProcessSnapshot], owner: &str, now: u64) -> Vec<Usage> {
        if self.rules.is_empty() && self.protected.is_empty() {
            return vec![];
        }
        let by_pid: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(i, s)| (s.data.pid, i))
            .collect();
        let track = self.rules.iter().any(|r| r.track_children);
        let mut totals = vec![None::<Usage>; self.rules.len()];
        for i in 0..rows.len() {
            let row = &rows[i].data;
            if !matches!(&row.owner_id,Metric::Value(o) if o==owner && !o.is_empty()) {
                continue;
            }
            let Ok(id) = row.identity() else { continue };
            let mut child = row;
            let mut protected = false;
            let mut counted = [false; 128];
            for depth in 0..=32 {
                if let Metric::Value(path) = &child.executable {
                    let path = installed_path(path);
                    if depth == 0 && self.protected_path(path) {
                        protected = true;
                    }
                    for (index, r) in self.rules.iter().take(counted.len()).enumerate() {
                        if (depth > 0 && !r.track_children)
                            || !r.executables.iter().any(|p| p == path)
                        {
                            continue;
                        }
                        protected |= self.protected_path(path);
                        if counted[index]
                            || r.disabled_until > now
                            || (r.soft_mib.is_none() && r.hard_mib.is_none())
                        {
                            continue;
                        }
                        let Metric::Value(bytes) = row.resident_bytes else {
                            continue;
                        };
                        counted[index] = true;
                        let total = totals[index].get_or_insert_with(|| Usage {
                            rule: r.name.clone(),
                            representative: id,
                            members: 0,
                            rss_bytes: 0,
                            exceeded: false,
                            warn: r.warn,
                        });
                        total.members += 1;
                        total.rss_bytes = total.rss_bytes.saturating_add(bytes);
                        total.exceeded = r.exceeded(total.rss_bytes);
                        if depth == 0 {
                            total.representative = id;
                        }
                    }
                }
                if !track {
                    break;
                }
                let Metric::Value(ppid) = child.parent_pid else {
                    break;
                };
                let Some(index) = by_pid.get(&ppid) else {
                    break;
                };
                let parent = &rows[*index].data;
                let (Ok(parent_id), Ok(child_id)) = (parent.identity(), child.identity()) else {
                    break;
                };
                if parent.owner_id != row.owner_id
                    || parent_id.start_ticks > child_id.start_ticks
                    || parent_id == child_id
                {
                    break;
                }
                child = parent;
            }
            if protected
                && !matches!(
                    row.protection,
                    Metric::Value(Protection::System | Protection::NeroCore)
                )
            {
                rows[i].data.protection = Metric::Value(Protection::UserProtected);
            }
        }
        totals.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::ProcessMetrics;
    #[test]
    fn aggregate_only_verified_children_once() {
        let mut p = Policy::default();
        p.rules.push(toml::from_str("name='group'\nexecutables=['/app']\nsoft_mib=3\ntrack_children=true\nprotected=true").unwrap());
        let mut rows: Vec<_> = (2..=6)
            .map(|pid| {
                let mut row = ProcessMetrics::new(pid);
                row.start_ticks = Metric::Value(if pid == 5 { 1 } else { pid as u64 });
                row.parent_pid = Metric::Value(2);
                row.owner_id = Metric::Value(if pid == 6 { "2" } else { "1" }.into());
                row.executable = Metric::Value(if pid <= 3 { "/app" } else { "/child" }.into());
                row.resident_bytes = Metric::Value(1 << 20);
                ProcessSnapshot {
                    collected_at: Default::default(),
                    data: row,
                }
            })
            .collect();
        rows[0].data.parent_pid = Metric::Value(1);
        let result = p.usage(&mut rows, "1", 0);
        assert_eq!(result[0].members, 3);
        assert!(result[0].exceeded);
        assert_eq!(
            rows[2].data.protection,
            Metric::Value(Protection::UserProtected)
        );
        // Upgrading the program while it runs changes neither.
        for row in &mut rows[..2] {
            row.data.executable = Metric::Value("/app (deleted)".into());
        }
        rows[2].data.protection = Metric::default();
        assert_eq!(p.usage(&mut rows, "1", 0), result);
        assert_eq!(
            rows[2].data.protection,
            Metric::Value(Protection::UserProtected)
        );
        p.rules[0].disabled_until = 10;
        assert!(p.usage(&mut rows, "1", 9).is_empty());
    }
}
