//! Shared accounting for native snapshots. Platform code owns the meaning of
//! available memory and CPU time. Missing values never enter rate calculations.
use crate::{
    ProcessScanner, SystemSampler,
    control::{Backend, Inspection},
    native,
};
use nerocore_engine::{
    budget::Report,
    metrics::{Metric, Sample, Unavailable},
    rules::{Action, Policy, Rule},
    snapshot::{ProcessIdentity, ProcessMetrics, ProcessSnapshot, Protection, SystemSnapshot},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Only Linux reports the figures this needs.
pub fn memory_report() -> Result<nerocore_engine::breakdown::Report, Unavailable> {
    Err(Unavailable::Unsupported)
}

#[derive(Default)]
pub struct System {
    previous: Option<(Duration, u64)>,
}
impl System {
    pub fn new() -> Self {
        Self::default()
    }
}
impl SystemSampler for System {
    fn sample_system(&mut self) -> Result<SystemSnapshot, Unavailable> {
        let at = native::now();
        let mut m = native::memory()?;
        if let (Metric::Value(total), Metric::Value(avail)) =
            (m.physical_total_bytes, m.available_bytes)
        {
            let used = total
                .checked_sub(avail)
                .filter(|_| total > 0)
                .ok_or(Unavailable::InvalidData)?;
            m.used_bytes = Metric::Value(used);
            m.utilization_bps =
                Metric::Value((u128::from(used) * 10000 / u128::from(total)) as u16);
            if let Some((prev, n)) = self.previous.replace((at, used))
                && let Some(dt) = at.checked_sub(prev).filter(|d| !d.is_zero())
                && let Ok(rate) = i64::try_from(
                    (i128::from(used) - i128::from(n)) * 1_000_000_000 / dt.as_nanos() as i128,
                )
            {
                m.growth_bytes_per_second = Metric::Value(rate);
            }
        }
        Ok(Sample {
            collected_at: at,
            data: m,
        })
    }
}
#[derive(Default)]
pub struct Processes {
    previous: HashMap<ProcessIdentity, (Duration, u64)>,
}
impl Processes {
    /// This system has no application units. Programs are grouped by path.
    pub fn apps(&mut self) -> nerocore_engine::apps::AppList {
        nerocore_engine::apps::AppList {
            unavailable: Some(Unavailable::Unsupported),
            ..Default::default()
        }
    }

    /// The tools that NeroCore looks for exist only on Linux.
    pub fn killers(&mut self) -> Metric<Vec<nerocore_engine::killers::Killer>> {
        Metric::Missing(Unavailable::Unsupported)
    }
}
impl ProcessScanner for Processes {
    fn scan_processes(
        &mut self,
        visit: &mut dyn FnMut(ProcessSnapshot),
    ) -> Result<(), Unavailable> {
        let mut next = HashMap::new();
        native::enumerate(&mut |mut row: ProcessMetrics, cpu: Option<u64>| {
            let at = native::now();
            if let (Ok(id), Some(n)) = (row.identity(), cpu) {
                if let Some(&(t, before)) = self.previous.get(&id)
                    && let Some(elapsed) = at.checked_sub(t).filter(|d| !d.is_zero())
                    && let Some(delta) = n.checked_sub(before)
                    && let Ok(rate) = u32::try_from(u128::from(delta) * 10000 / elapsed.as_nanos())
                {
                    row.cpu_bps = Metric::Value(rate);
                }
                if next.len() < 4096 {
                    next.insert(id, (at, n));
                }
            }
            visit(Sample {
                collected_at: at,
                data: row,
            });
        })?;
        self.previous = next;
        Ok(())
    }
}

pub struct Control {
    pub runtime: PathBuf,
}
impl Backend for Control {
    fn owner(&self) -> String {
        native::owner().unwrap_or_default()
    }
    fn budget(&self, id: ProcessIdentity, rule: Option<&Rule>) -> Report {
        native::budget(id, rule)
    }
    fn inspect(&mut self, id: ProcessIdentity) -> Result<Inspection, String> {
        let row =
            native::inspect(id.pid).map_err(|e| format!("Process details unavailable ({e:?})"))?;
        if row.identity() != Ok(id) {
            return Err("Stale process identity".into());
        }
        let mut parents = Vec::new();
        let mut complete = false;
        let mut parent = row.parent_pid;
        for _ in 0..32 {
            let Metric::Value(pid) = parent else {
                break;
            };
            if pid <= 1 {
                complete = true;
                break;
            }
            let Ok(next) = native::inspect(pid) else {
                break;
            };
            if let Metric::Value(ref uid) = next.owner_id
                && row.owner_id != Metric::Value(uid.clone())
            {
                complete = true;
                break;
            }
            parent = next.parent_pid;
            parents.push(next);
        }
        let mut supported = Vec::new();
        if row.protection == Metric::Value(Protection::Unprotected)
            && native::cooperative(&self.runtime, id.pid)
        {
            supported.push(Action::Release);
        }
        Ok(Inspection {
            row,
            parents,
            complete,
            supported,
        })
    }
    fn execute(
        &mut self,
        id: ProcessIdentity,
        exe: &Path,
        policy: &Policy,
        rule: &Rule,
        action: Action,
    ) -> Result<(), String> {
        let live = self.inspect(id)?;
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock error")?
            .as_secs();
        if live.row.executable != Metric::Value(exe.to_owned())
            || policy.resolve(&live.target(id), &self.owner(), wall) != Ok(rule)
            || !rule.actions.contains(&action)
            || !live.supported.contains(&action)
        {
            return Err("Final identity, policy or capability check denied".into());
        }
        match action {
            Action::Release => native::release(&self.runtime, id, exe),
            _ => Err("Native action unavailable on this platform".into()),
        }
    }
}

pub fn release_request(
    stream: &mut (impl std::io::Read + std::io::Write),
    id: ProcessIdentity,
    exe: &Path,
) -> Result<(), String> {
    let row = native::inspect(id.pid).map_err(|_| "Cannot verify process")?;
    if row.identity() != Ok(id)
        || row.executable != Metric::Value(exe.to_owned())
        || row.protection != Metric::Value(Protection::Unprotected)
    {
        return Err("Cooperative target changed".into());
    }
    let mut response = [0; 3];
    stream
        .write_all(b"NeroCore/1 release\n")
        .and_then(|_| stream.read_exact(&mut response))
        .map_err(|_| "Release timed out or failed")?;
    if response != *b"ok\n" {
        return Err("No release acknowledgement".into());
    }
    Ok(())
}
