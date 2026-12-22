//! Deterministic admission and escalation. Only daemon code can perform an action.
use crate::{
    config::Automation,
    pressure::{Confidence, Level},
    rules::{Action, Denial, Rule},
    snapshot::ProcessIdentity,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Observation,
    Warning,
    Cooperative,
    GracefulClose,
    EmergencyTermination,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub target: ProcessIdentity,
    pub rule: Option<String>,
    pub level: Level,
    pub available_bytes: Option<u64>,
    pub rss_bytes: Option<u64>,
    pub stage: Stage,
    pub action: Option<Action>,
    pub risk: String,
    pub reason: String,
    pub eligible: bool,
    pub dry_run: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Evidence {
    pub sampled: Duration,
    pub now: Duration,
    pub level: Level,
    pub confidence: Confidence,
    pub available: Option<u64>,
    pub reserve: u64,
    pub fresh: bool,
    pub warned: bool,
}
impl Evidence {
    pub fn shortage(self) -> bool {
        self.fresh
            && self.confidence != Confidence::Low
            && self.level >= Level::High
            && self
                .available
                .is_some_and(|a| self.reserve > 0 && a <= self.reserve)
    }
}

pub struct Candidate<'a> {
    pub id: ProcessIdentity,
    pub rss: Option<u64>,
    pub matched: Result<&'a Rule, Denial>,
    pub supported: &'a [Action],
}

#[derive(Clone, Copy, Debug)]
pub struct Intent {
    pub preview: bool,
    pub paused: bool,
    /// Explicit requests must match the next admissible stage.
    pub requested: Option<Action>,
}

#[derive(Default)]
pub struct Planner {
    recent: VecDeque<Duration>,
    last: HashMap<String, Duration>,
    progress: HashMap<ProcessIdentity, Action>,
    last_attempt: Option<Duration>,
    grace_until: Duration,
    records: VecDeque<Decision>,
}

impl Planner {
    pub fn rechecked(&self, at: Duration) -> bool {
        self.last_attempt.is_none_or(|t| at > t)
    }
    pub fn observe(&mut self, e: Evidence) {
        if e.fresh && e.available.is_some_and(|n| n > e.reserve) {
            self.progress.clear();
        }
    }

    pub fn records(&self) -> &VecDeque<Decision> {
        &self.records
    }

    pub fn plan(&mut self, a: &Automation, e: Evidence, c: Candidate<'_>, i: Intent) -> Decision {
        let mut d = Decision {
            target: c.id,
            rule: c.matched.as_ref().ok().map(|r| r.name.clone()),
            level: e.level,
            available_bytes: e.available,
            rss_bytes: c.rss,
            stage: if e.level >= Level::High {
                Stage::Warning
            } else {
                Stage::Observation
            },
            action: None,
            risk: String::new(),
            reason: String::new(),
            eligible: false,
            dry_run: i.preview || a.dry_run,
        };
        match self.evaluate(a, e, c, i, &mut d) {
            Err(reason) => d.reason = reason,
            Ok(()) => {
                d.eligible = true;
                d.reason = if d.dry_run {
                    "Policy permits this step. Preview only."
                } else {
                    "Policy permits this step subject to final verification."
                }
                .into();
            }
        }
        if self.records.len() == 64 {
            self.records.pop_front();
        }
        self.records.push_back(d.clone());
        d
    }

    fn evaluate(
        &self,
        a: &Automation,
        e: Evidence,
        c: Candidate<'_>,
        i: Intent,
        d: &mut Decision,
    ) -> Result<(), String> {
        let r = c.matched.map_err(|why| format!("Policy denied: {why:?}"))?;
        let order = [
            Action::Release,
            Action::Pause,
            Action::Close,
            Action::Terminate,
        ];
        let after = self
            .progress
            .get(&c.id)
            .and_then(|last| order.iter().position(|x| x == last))
            .map_or(0, |idx| idx + 1);
        let enforce = i.requested == Some(Action::Enforce);
        let action = if enforce {
            Action::Enforce
        } else {
            order[after..]
                .iter()
                .copied()
                .find(|x| r.actions.contains(x))
                .ok_or("No further recovery action approved")?
        };
        d.action = Some(action);
        d.risk = action.risk().into();
        if a.paused || i.paused || !a.enabled {
            return Err("Automation is paused or globally disabled".into());
        }
        if !r.actions.contains(&action) || r.protected || i.requested.is_some_and(|x| x != action) {
            return Err("Requested action is not the next approved step".into());
        }
        if !c.supported.contains(&action) {
            return Err("Required native capability or permission unavailable".into());
        }
        if !e.fresh || e.confidence == Confidence::Low {
            return Err("No fresh evidence".into());
        }
        if !enforce {
            if !e.shortage() {
                return Err("Pressure is stale, uncertain or sufficient headroom remains".into());
            }
            if !e.warned {
                return Err("Waiting for warning and grace period".into());
            }
            if c.rss.is_none_or(|n| {
                n == 0 || (r.soft_mib.is_some() || r.hard_mib.is_some()) && !r.exceeded(n)
            }) {
                return Err("Missing resident memory or budget not reached".into());
            }
        } else if !r.accept_limit_risk || r.scope.is_none() {
            return Err("No informed opt-in for resource limits".into());
        }
        if action == Action::Close && e.level < Level::Critical {
            return Err("Graceful close requires Critical pressure".into());
        }
        if action == Action::Pause && !r.disposable {
            return Err("Pause requires disposable opt-in".into());
        }
        if action == Action::Terminate
            && !(r.disposable
                && a.allow_termination
                && e.level == Level::Emergency
                && e.confidence == Confidence::High)
        {
            return Err("Termination requires confident Emergency pressure, disposable opt-in and global permission".into());
        }
        if self.last_attempt.is_some_and(|t| e.sampled <= t) {
            return Err("Waiting for a fresh post-action measurement".into());
        }
        if e.now < self.grace_until {
            return Err("Grace period active".into());
        }
        if self
            .last
            .get(&r.name)
            .is_some_and(|t| e.now.saturating_sub(*t) < Duration::from_secs(a.cooldown_seconds))
        {
            return Err("Application cooldown active".into());
        }
        if self
            .recent
            .iter()
            .filter(|t| e.now.saturating_sub(**t) < Duration::from_secs(a.window_seconds))
            .count()
            >= a.max_actions
        {
            return Err("Action allowance exhausted".into());
        }
        if self.progress.len() >= 4096 && !self.progress.contains_key(&c.id) {
            return Err("Recovery tracking capacity reached".into());
        }
        d.stage = match action {
            Action::Release | Action::Pause | Action::Enforce => Stage::Cooperative,
            Action::Close => Stage::GracefulClose,
            Action::Terminate => Stage::EmergencyTermination,
        };
        Ok(())
    }

    /// Count failed attempts too. Failures never unlock more disruptive steps.
    pub fn attempted(&mut self, a: &Automation, d: &Decision, completed: Duration, success: bool) {
        let (Some(rule), Some(action)) = (&d.rule, d.action) else {
            return;
        };
        if !d.eligible || d.dry_run {
            return;
        }
        self.last_attempt = Some(completed);
        self.last
            .retain(|_, t| completed.saturating_sub(*t) < Duration::from_secs(a.cooldown_seconds));
        self.last.insert(rule.clone(), completed);
        if self.recent.len() == 32 {
            self.recent.pop_front();
        }
        self.recent.push_back(completed);
        if action == Action::Close {
            self.grace_until = completed + Duration::from_secs(a.grace_seconds);
        }
        if success && action != Action::Enforce {
            self.progress.insert(d.target, action);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/clock.rs"]
mod clock;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    const ALL: [Action; 4] = [
        Action::Release,
        Action::Pause,
        Action::Close,
        Action::Terminate,
    ];

    fn config() -> Config {
        crate::config::fixture(
            r#"version=1
[automation]
enabled=true
dry_run=false
allow_termination=true
cooldown_seconds=2
grace_seconds=10
max_actions=4
[[policy.rules]]
name="demo"
executables=["/tmp/example"]
disposable=true
actions=["release","pause","close","terminate"]
"#,
        )
    }
    fn evidence(now: Duration) -> Evidence {
        Evidence {
            now,
            sampled: now,
            level: Level::Emergency,
            confidence: Confidence::High,
            available: Some(100),
            reserve: 200,
            fresh: true,
            warned: true,
        }
    }
    fn decide(p: &mut Planner, c: &Config, e: Evidence, preview: bool) -> Decision {
        p.observe(e);
        p.plan(
            &c.automation,
            e,
            Candidate {
                id: ProcessIdentity {
                    pid: 7,
                    start_ticks: 1,
                },
                rss: Some(1024),
                matched: Ok(&c.policy.rules[0]),
                supported: &ALL,
            },
            Intent {
                preview,
                paused: false,
                requested: None,
            },
        )
    }
    #[test]
    fn mock_timeline_preview_cooldown_grace_and_nonresponsive_target() {
        let c = config();
        let mut clock = clock::ManualClock::default();
        let mut p = Planner::default();
        let mut recorded = Vec::new();
        for action in ALL {
            let e = evidence(clock.now());
            let preview = decide(&mut p, &c, e, true);
            assert!(preview.dry_run && preview.eligible);
            p.attempted(&c.automation, &preview, e.now, true);
            let d = decide(&mut p, &c, e, false);
            assert!(d.eligible && !d.dry_run);
            assert_eq!(d.action, Some(action));
            recorded.push(action);
            p.attempted(&c.automation, &d, e.now, true);
            assert!(!decide(&mut p, &c, e, false).eligible);
            clock.advance(Duration::from_secs(1));
            assert!(!decide(&mut p, &c, evidence(clock.now()), false).eligible);
            clock.advance(Duration::from_secs(if action == Action::Close {
                9
            } else {
                1
            }));
        }
        assert_eq!(recorded, ALL);
        assert!(
            p.records()
                .iter()
                .any(|d| d.reason.contains("Grace period"))
        );
    }
    #[test]
    fn a_sample_from_the_same_tick_as_an_action_is_not_a_later_one() {
        let c = config();
        let mut p = Planner::default();
        let at = Duration::from_secs(100);
        let d = decide(&mut p, &c, evidence(at), false);
        p.attempted(&c.automation, &d, at, true);
        assert!(!p.rechecked(at));
        assert!(p.rechecked(at + Duration::from_nanos(1)));
        // Every wait has passed, but the sample is not newer than the action.
        let mut e = evidence(at + Duration::from_secs(60));
        e.sampled = at;
        let d = decide(&mut p, &c, e, false);
        assert!(!d.eligible && d.reason.contains("post-action"));
        e.sampled += Duration::from_nanos(1);
        assert!(decide(&mut p, &c, e, false).eligible);
    }
    #[test]
    fn recovered_headroom_cancels_escalation_and_failures_do_not_advance() {
        let mut c = config();
        c.policy.rules[0].actions = vec![Action::Close, Action::Terminate];
        let mut p = Planner::default();
        let mut e = evidence(Duration::ZERO);
        let d = decide(&mut p, &c, e, false);
        p.attempted(&c.automation, &d, e.now, true);
        e.available = Some(400);
        assert!(!decide(&mut p, &c, e, false).eligible);
        e = evidence(Duration::from_secs(15));
        let again = decide(&mut p, &c, e, false);
        assert_eq!(again.action, Some(Action::Close));
        p.attempted(&c.automation, &again, e.now, false);
        assert_eq!(
            decide(&mut p, &c, evidence(Duration::from_secs(30)), false).action,
            Some(Action::Close)
        );
    }
    #[test]
    fn defaults_opt_out_and_limit() {
        let mut c = config();
        let mut p = Planner::default();
        let e = evidence(Duration::ZERO);
        c.automation = Automation::default();
        assert_eq!(decide(&mut p, &c, e, false).stage, Stage::Warning);
        assert_eq!(
            decide(
                &mut p,
                &c,
                Evidence {
                    level: Level::Normal,
                    ..e
                },
                false
            )
            .stage,
            Stage::Observation
        );
        c.automation.enabled = true;
        c.automation.dry_run = false;
        c.policy.rules[0].actions = vec![Action::Terminate];
        assert!(!decide(&mut p, &c, e, false).eligible);
        c.policy.rules[0].actions = ALL.to_vec();
        c.automation.max_actions = 1;
        let d = decide(&mut p, &c, e, false);
        p.attempted(&c.automation, &d, e.now, true);
        assert!(
            decide(&mut p, &c, evidence(Duration::from_secs(70)), false)
                .reason
                .contains("allowance")
        );
        assert!(decide(&mut p, &c, evidence(Duration::from_secs(301)), false).eligible);
    }
}
