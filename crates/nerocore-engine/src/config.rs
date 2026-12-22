//! Strict on unknown keys, with safe defaults for omitted fields.
use serde::{Deserialize, Serialize};

macro_rules! settings {
    ($name:ident { $($key:ident: $ty:ty = $value:expr),+ $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name { $(pub $key: $ty),+ }
        impl Default for $name {
            fn default() -> Self { Self { $($key: $value),+ } }
        }
    };
}

settings!(Config {
    version: u32 = 1,
    monitor: Monitor = Monitor::default(),
    pressure: Pressure = Pressure::default(),
    growth: Growth = Growth::default(),
    automation: Automation = Automation::default(),
    guard: Guard = Guard::default(),
    policy: crate::rules::Policy = crate::rules::Policy::default(),
    history: History = History::default(),
    incidents: Incidents = Incidents::default(),
    notifications: Notifications = Notifications::default(),
    ui: Ui = Ui::default(),
});
settings!(Monitor {
    normal_interval_ms: u64 = 2000,
    elevated_interval_ms: u64 = 1000,
    high_interval_ms: u64 = 500,
    critical_interval_ms: u64 = 250,
    emergency_interval_ms: u64 = 250,
    process_interval_ms: u64 = 15_000,
});
settings!(Growth {
    windows_minutes: Vec<u64> = vec![1,5,15,30,60],
    minimum_growth_mib: u64 = 32,
});
settings!(Pressure {
    elevated_percent: u8 = 75,
    high_percent: u8 = 85,
    critical_percent: u8 = 92,
    emergency_percent: u8 = 97,
    hysteresis_percent: u8 = 5,
    sustain_ms: u64 = 2000,
    recovery_seconds: u64 = 5,
});
settings!(Automation {
    paused: bool = false,
    enabled: bool = false,
    dry_run: bool = true,
    allow_termination: bool = false,
    cooldown_seconds: u64 = 60,
    grace_seconds: u64 = 15,
    max_actions: usize = 3,
    window_seconds: u64 = 300,
});
settings!(Guard {
    enabled: bool = false,
    dry_run: bool = false,
    term_percent: u8 = 4,
    kill_percent: u8 = 2,
    swap_percent: u8 = 10,
    term_wait_seconds: u64 = 5,
    max_actions: usize = 3,
    window_seconds: u64 = 600,
});
const MIB: u64 = 1 << 20;
impl Guard {
    /// Available memory in bytes below which the guard asks an application
    /// to close, and below which it kills one. Each is a share of `total`,
    /// clamped so that small systems keep a usable margin and large systems
    /// are not acted on early. The kill threshold is always lower.
    pub fn thresholds(&self, total: u64) -> (u64, u64) {
        let share = |percent: u8| (u128::from(total) * u128::from(percent) / 100) as u64;
        (
            share(self.term_percent).clamp(128 * MIB, 1024 * MIB),
            share(self.kill_percent).clamp(64 * MIB, 512 * MIB),
        )
    }

    /// Whether the close and kill thresholds are in range and ordered.
    pub fn validate_percentages(&self) -> bool {
        (2..=20).contains(&self.term_percent) && (1..self.term_percent).contains(&self.kill_percent)
    }

    /// Whether the guard may act: turned on and not stopped by the global pause.
    pub fn armed(&self, automation: &Automation) -> bool {
        self.enabled && !automation.paused
    }
}
settings!(Notifications {
    enabled: bool = true,
    cooldown_seconds: u64 = 120,
});
settings!(History {
    enabled: bool = true,
    retention_days: u32 = 7,
    max_storage_mb: u32 = 50,
});
impl History {
    /// Raise the limits to the highest values that a user can set.
    pub fn keep_all(&mut self) {
        (self.retention_days, self.max_storage_mb) = (MAX_DAYS, MAX_MB);
    }
}
const MAX_DAYS: u32 = 3650;
const MAX_MB: u32 = 10240;
// Stores app names on this computer. Its limits are fixed.
settings!(Incidents {
    enabled: bool = false,
});
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
}
/// Which installed OpenGL drivers the dashboard may load.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuDrivers {
    /// On Linux, load only Mesa when a Mesa GPU drives every display.
    Display,
    /// Load every installed driver.
    All,
}
settings!(Ui {
    low_resource: bool = false,
    theme: Theme = Theme::Dark,
    start_minimized: bool = false,
    close_to_tray: bool = true,
    tray: bool = true,
    launch_at_login: bool = false,
    // Empty disables the emergency hotkey, for example `Ctrl+Alt+M`.
    hotkey: String = String::new(),
    gpu_drivers: GpuDrivers = GpuDrivers::Display,
});

/// Modifier bits for [`hotkey`]: Shift, Ctrl, Alt, Super.
pub const SHIFT: u8 = 1;
pub const CTRL: u8 = 2;
pub const ALT: u8 = 4;
pub const SUPER: u8 = 8;

/// Parses `Ctrl+Alt+M` style shortcuts. At least one of Ctrl, Alt or Super is
/// required so that ordinary typing can never trigger recovery. Keys are A–Z,
/// 0–9 or F1–F12, returned in canonical form.
pub fn hotkey(text: &str) -> Result<(u8, String), String> {
    let bad = || {
        "use a shortcut such as Ctrl+Alt+M with Ctrl, Alt or Super and a key A–Z, 0–9 or F1–F12"
            .to_string()
    };
    let mut mods = 0;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        let bit = match part.to_ascii_lowercase().as_str() {
            "shift" => SHIFT,
            "ctrl" | "control" => CTRL,
            "alt" => ALT,
            "super" | "meta" | "win" => SUPER,
            _ => 0,
        };
        if bit != 0 {
            if mods & bit != 0 {
                return Err(bad());
            }
            mods |= bit;
            continue;
        }
        let upper = part.to_ascii_uppercase();
        let valid = (upper.len() == 1 && upper.bytes().all(|b| b.is_ascii_alphanumeric()))
            || upper.strip_prefix('F').is_some_and(|digits| {
                digits
                    .parse::<u8>()
                    .is_ok_and(|n| (1..=12).contains(&n) && n.to_string() == digits)
            });
        if !valid || key.replace(upper).is_some() {
            return Err(bad());
        }
    }
    match key {
        Some(k) if mods & (CTRL | ALT | SUPER) != 0 => Ok((mods, k)),
        _ => Err(bad()),
    }
}

/// The sections of a settings file, in order. See [`Config::encode`].
#[derive(Serialize)]
struct Saved<'a> {
    version: u32,
    monitor: &'a Monitor,
    pressure: &'a Pressure,
    growth: &'a Growth,
    automation: &'a Automation,
    guard: &'a Guard,
    policy: &'a crate::rules::Policy,
    history: &'a History,
    #[serde(skip_serializing_if = "Option::is_none")]
    incidents: Option<&'a Incidents>,
    notifications: &'a Notifications,
    ui: &'a Ui,
}

impl<'a> Saved<'a> {
    fn new(config: &'a Config) -> Self {
        // Without `..`, a new section cannot be forgotten here.
        let Config {
            version,
            monitor,
            pressure,
            growth,
            automation,
            guard,
            policy,
            history,
            incidents,
            notifications,
            ui,
        } = config;
        Self {
            version: *version,
            monitor,
            pressure,
            growth,
            automation,
            guard,
            policy,
            history,
            incidents: (*incidents != Incidents::default()).then_some(incidents),
            notifications,
            ui,
        }
    }
}

impl Config {
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut table = input.parse::<toml::Table>().map_err(|e| e.to_string())?;
        // The original unversioned format is v0. Never import legacy authorization.
        if !table.contains_key("version") {
            table.insert("version".into(), 0.into());
        }
        let mut result: Self = table.try_into().map_err(|e: toml::de::Error| {
            let e = e.to_string();
            if e.contains("unknown field") {
                format!("{}. It may be a typing error, or a setting of a newer NeroCore. The file is kept as it is", e.trim_end())
            } else {
                e
            }
        })?;
        if result.version == 0 {
            result.version = 1;
            result.automation = Automation::default();
            result.guard = Guard::default();
            result.policy = Default::default();
            result.incidents = Incidents::default();
        }
        result.validate()?;
        Ok(result)
    }

    /// A stable FNV-1a digest of the encoded settings. Clients send it back with
    /// an update so the daemon can reject edits based on outdated settings.
    pub fn fingerprint(&self) -> u64 {
        let text = toml::to_string(self).unwrap_or_default();
        text.bytes().fold(0xcbf29ce484222325, |h, b| {
            (h ^ b as u64).wrapping_mul(0x100000001b3)
        })
    }

    /// Plain-language descriptions of changes from `old` that make recovery
    /// more likely or more disruptive, or that store app names. Each requires
    /// explicit confirmation.
    pub fn loosened(&self, old: &Config) -> Vec<String> {
        let (a, b) = (&self.automation, &old.automation);
        let mut out = Vec::new();
        if a.enabled && !b.enabled {
            out.push("Allow automatic recovery".to_string());
        }
        if !a.dry_run && b.dry_run {
            out.push("Turn off dry run so approved actions are executed".into());
        }
        if a.allow_termination && !b.allow_termination {
            out.push("Allow forced termination at Emergency pressure".into());
        }
        if !a.paused && b.paused {
            out.push(if self.guard.enabled {
                "Resume paused automation and the freeze guard".into()
            } else {
                "Resume paused automation".to_string()
            });
        }
        let (g, h) = (&self.guard, &old.guard);
        if g.enabled && !h.enabled {
            out.push("Turn on the freeze guard. When memory is nearly exhausted, it closes or kills your largest application without asking, and unsaved work in that application is lost".into());
        }
        if !g.dry_run && h.dry_run {
            out.push("Turn off the freeze guard's dry run so that it ends applications".into());
        }
        if g.term_percent > h.term_percent
            || g.kill_percent > h.kill_percent
            || g.swap_percent > h.swap_percent
            || g.term_wait_seconds < h.term_wait_seconds
            || g.max_actions > h.max_actions
            || g.window_seconds < h.window_seconds
        {
            out.push("Let the freeze guard act with more memory left, wait less before killing or act more often".into());
        }
        if a.max_actions > b.max_actions
            || a.cooldown_seconds < b.cooldown_seconds
            || a.grace_seconds < b.grace_seconds
            || a.window_seconds < b.window_seconds
        {
            out.push("Shorten recovery waiting periods or raise the action allowance".into());
        }
        if self.incidents.enabled && !old.incidents.enabled {
            out.push("Record memory shortages. This stores the names of your largest and fastest growing apps on this computer, for at most 30 days".into());
        }
        let p = (&self.pressure, &old.pressure);
        if p.0.high_percent < p.1.high_percent
            || p.0.critical_percent < p.1.critical_percent
            || p.0.emergency_percent < p.1.emergency_percent
        {
            out.push("Lower the High, Critical or Emergency thresholds that gate recovery".into());
        }
        for removed in old
            .policy
            .protected
            .iter()
            .filter(|x| !self.policy.protected.contains(x))
        {
            out.push(format!("Remove protection from {}", removed.display()));
        }
        // Removing a protected rule or one of its paths can expose a target
        // already covered by another rule, including tracked descendants.
        for prior in old.policy.rules.iter().filter(|r| r.protected) {
            let retained = self.policy.rules.iter().any(|r| {
                r.name == prior.name
                    && r.protected
                    && (!prior.track_children || r.track_children)
                    && prior
                        .executables
                        .iter()
                        .all(|path| r.executables.contains(path))
            });
            if !retained {
                out.push(format!(
                    "Remove or narrow protection from rule {}",
                    prior.name
                ));
            }
        }
        for rule in &self.policy.rules {
            let before = old.policy.rules.iter().find(|r| r.name == rule.name);
            let added: Vec<_> = rule
                .actions
                .iter()
                .filter(|x| before.is_none_or(|r| !r.actions.contains(x)))
                .map(|x| format!("{x:?}").to_lowercase())
                .collect();
            if !added.is_empty() {
                out.push(format!(
                    "Approve {} for rule {}",
                    added.join(", "),
                    rule.name
                ));
            }
            if let Some(r) = before {
                if rule.disposable && !r.disposable {
                    out.push(format!("Mark rule {} disposable", rule.name));
                }
                if !rule.actions.is_empty()
                    && (rule.executables.iter().any(|x| !r.executables.contains(x))
                        || rule.track_children && !r.track_children
                        || rule.soft_mib.or(rule.hard_mib) < r.soft_mib.or(r.hard_mib)
                        || rule.disabled_until < r.disabled_until)
                {
                    out.push(format!(
                        "Widen or lower the budget of rule {} with approved actions",
                        rule.name
                    ));
                }
            }
        }
        out
    }

    /// The text of a settings file. Older versions refuse a file with settings
    /// they do not know. Settings that came after 0.2.0 are therefore left out
    /// while they have their default, so that going back keeps rules and
    /// protection unless a new feature is in use.
    pub fn encode(&self) -> Result<String, String> {
        self.validate()?;
        toml::to_string_pretty(&Saved::new(self)).map_err(|e| e.to_string())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("unsupported configuration version".into());
        }
        self.policy.validate()?;
        let m = &self.monitor;
        let intervals = [
            m.normal_interval_ms,
            m.elevated_interval_ms,
            m.high_interval_ms,
            m.critical_interval_ms,
            m.emergency_interval_ms,
        ];
        if intervals.iter().any(|n| !(100..=60_000).contains(n))
            || !intervals.windows(2).all(|a| a[0] >= a[1])
        {
            return Err("system intervals must decrease or stay equal from normal to emergency within 100..60000 ms".into());
        }
        if !(1000..=300_000).contains(&m.process_interval_ms)
            || m.process_interval_ms <= m.critical_interval_ms
        {
            return Err(
                "process interval must be 1000..300000 ms and longer than the critical interval"
                    .into(),
            );
        }
        let windows = &self.growth.windows_minutes;
        if windows.is_empty()
            || !windows.windows(2).all(|p| p[0] < p[1])
            || !windows.iter().all(|n| [1, 5, 15, 30, 60].contains(n))
            || !(1..=1048576).contains(&self.growth.minimum_growth_mib)
        {
            return Err("growth windows must be an increasing subset of 1,5,15,30,60 with a positive minimum up to 1048576 MiB".into());
        }
        let p = &self.pressure;
        if !(100..=60_000).contains(&p.sustain_ms) || !(1..=300).contains(&p.recovery_seconds) {
            return Err(
                "pressure sustain must be 100..60000 ms and recovery 1..300 seconds".into(),
            );
        }
        let levels = [
            p.elevated_percent,
            p.high_percent,
            p.critical_percent,
            p.emergency_percent,
        ];
        if !levels.windows(2).all(|a| a[0] < a[1])
            || p.emergency_percent > 100
            || p.hysteresis_percent >= p.elevated_percent
            || p.hysteresis_percent == 0
        {
            return Err("pressure levels must increase through 100%, with positive hysteresis below elevated".into());
        }
        let a = &self.automation;
        if !(1..=3600).contains(&a.grace_seconds)
            || !(1..=32).contains(&a.max_actions)
            || !(1..=86400).contains(&a.window_seconds)
        {
            return Err(
                "invalid recovery grace (1..3600s), allowance (1..32) or window (1..86400s)".into(),
            );
        }
        if !(1..=86400).contains(&self.automation.cooldown_seconds) {
            return Err("automation cooldown must be 1..86400 seconds".into());
        }
        let g = &self.guard;
        if !g.validate_percentages() || !(1..=100).contains(&g.swap_percent) {
            return Err("freeze guard thresholds must be 2..20% to close and 1% up to below that to kill, with a free swap condition of 1..100%".into());
        }
        if !(1..=60).contains(&g.term_wait_seconds)
            || !(1..=32).contains(&g.max_actions)
            || !(60..=86400).contains(&g.window_seconds)
        {
            return Err(
                "invalid freeze guard wait (1..60s), allowance (1..32) or window (60..86400s)"
                    .into(),
            );
        }
        // The guard is a last resort. It must act after the Critical warning.
        if g.enabled && g.term_percent >= 100 - self.pressure.critical_percent {
            return Err(format!(
                "the freeze guard must act below the free memory left at Critical pressure ({}%). Lower its close threshold or the Critical threshold",
                100 - self.pressure.critical_percent
            ));
        }
        if !(10..=86400).contains(&self.notifications.cooldown_seconds) {
            return Err("notification cooldown must be 10..86400 seconds".into());
        }
        if !self.ui.hotkey.is_empty() {
            hotkey(&self.ui.hotkey)?;
        }
        if !(1..=MAX_DAYS).contains(&self.history.retention_days)
            || !(1..=MAX_MB).contains(&self.history.max_storage_mb)
        {
            return Err("history limits must be 1..3650 days and 1..10240 MB".into());
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn fixture(text: &str) -> Config {
    let source = if cfg!(windows) {
        text.replace("'/", "'C:/").replace("\"/", "\"C:/")
    } else {
        text.into()
    };
    Config::parse(&source).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_legacy_migration_are_safe() {
        let c = Config::default();
        assert!(!c.automation.enabled && c.automation.dry_run && !c.automation.allow_termination);
        assert!(!c.guard.enabled && !c.guard.armed(&c.automation));
        assert_eq!(Config::parse(&c.encode().unwrap()).unwrap(), c);
        for prefix in ["", "version=0\n"] {
            let old = Config::parse(&format!("{prefix}[ui]\ntheme='light'\n[automation]\nenabled=true\nallow_termination=true\ndry_run=false\n[guard]\nenabled=true\n[incidents]\nenabled=true")).unwrap();
            assert_eq!(old.version, 1);
            assert_eq!(old.ui.theme, Theme::Light);
            assert_eq!(old.automation, c.automation);
            assert_eq!(old.guard, c.guard);
            assert!(!old.incidents.enabled);
        }
    }

    #[test]
    fn rejects_invalid_and_ambiguous_values() {
        for invalid in [
            "version=2",
            "[growth]\nwindows_minutes=[1,1]",
            "[pressure]\nsustain_ms=0",
            "[notifications]\ncooldown_seconds=0",
            "[pressure]\nhigh_percent=98",
            "[pressure]\nhysteresis_percent=0",
            "[monitor]\nnormal_interval_ms=1",
            "[monitor]\nprocess_interval_ms=5",
            "[history]\nmax_storage_mb=999999",
            "[ui]\ntheme='blue'",
            "[automation]\nenabeld=true",
            "version=1\n[automation]\ncooldown_seconds=0",
            "[ui]\nhotkey='M'",
            "[ui]\nhotkey='Shift+M'",
            "[ui]\nhotkey='Ctrl+Ctrl+M'",
            "[ui]\nhotkey='Ctrl+F13'",
            "[ui]\nhotkey='Ctrl+M+N'",
            "[ui]\ntray_icon=true",
            "version=1\n[guard]\nkill_percent=4",
            "version=1\n[guard]\nkill_percent=5",
            "version=1\n[guard]\nterm_percent=1\nkill_percent=1",
            "version=1\n[guard]\nterm_percent=21",
            "version=1\n[guard]\nkill_percent=0",
            "version=1\n[guard]\nswap_percent=0",
            "version=1\n[guard]\nswap_percent=101",
            "version=1\n[guard]\nterm_wait_seconds=0",
            "version=1\n[guard]\nmax_actions=0",
            "version=1\n[guard]\nwindow_seconds=59",
            "version=1\n[guard]\nenabled=true\nterm_percent=8",
            "version=1\n[guard]\nenabled=true\n[pressure]\ncritical_percent=96\nemergency_percent=98",
            "version=1\n[guard]\nenable=true",
            "version=1\n[incidents]\nmax_incidents=9",
        ] {
            assert!(Config::parse(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn guard_thresholds_are_clamped_and_ordered() {
        let g = Guard::default();
        const GIB: u64 = 1024 * MIB;
        // 4% and 2% of 16 GiB.
        assert_eq!(g.thresholds(16 * GIB), (16 * GIB / 25, 16 * GIB / 50));
        assert_eq!(g.thresholds(GIB), (128 * MIB, 64 * MIB));
        assert_eq!(g.thresholds(256 * GIB), (GIB, 512 * MIB));
        let widest = Guard {
            term_percent: 20,
            kill_percent: 19,
            ..g.clone()
        };
        for total in [0, MIB, GIB, 3 * GIB, 64 * GIB, u64::MAX] {
            for guard in [&g, &widest] {
                let (term, kill) = guard.thresholds(total);
                assert!(kill < term, "{total}");
            }
        }
        // An enabled guard is valid at the default Critical threshold, and
        // pausing automation disarms it.
        let mut c = fixture("version=1\n[guard]\nenabled=true\nterm_percent=7\nkill_percent=3");
        assert!(c.guard.armed(&c.automation));
        c.automation.paused = true;
        assert!(!c.guard.armed(&c.automation));
        // A disabled guard does not constrain the pressure thresholds.
        fixture("version=1\n[pressure]\ncritical_percent=98\nemergency_percent=99");
    }

    #[test]
    fn guard_loosening_needs_confirmation() {
        let old = Config::default();
        let mut on = old.clone();
        on.guard.enabled = true;
        assert!(on.loosened(&old)[0].contains("unsaved work"));
        assert!(old.loosened(&on).is_empty());
        let mut dry = old.clone();
        dry.guard.dry_run = true;
        assert!(old.loosened(&dry)[0].contains("dry run"));
        type Change = fn(&mut Guard);
        let changes: [Change; 6] = [
            |g| g.term_percent += 1,
            |g| g.kill_percent += 1,
            |g| g.swap_percent += 1,
            |g| g.term_wait_seconds -= 1,
            |g| g.max_actions += 1,
            |g| g.window_seconds -= 1,
        ];
        for change in changes {
            let mut next = old.clone();
            change(&mut next.guard);
            assert_eq!(next.loosened(&old).len(), 1);
            assert!(old.loosened(&next).is_empty());
        }
        let mut paused = on.clone();
        paused.automation.paused = true;
        assert_eq!(
            on.loosened(&paused),
            ["Resume paused automation and the freeze guard"]
        );
    }

    #[test]
    fn storing_app_names_is_off_and_needs_confirmation() {
        let old = Config::parse("version=1\n[history]\nretention_days=3").unwrap();
        assert!(!old.incidents.enabled);
        let on = Config::parse("version=1\n[incidents]\nenabled=true").unwrap();
        let changes = on.loosened(&old);
        assert_eq!(changes.len(), 1);
        assert!(changes[0].contains("names") && changes[0].contains("on this computer"));
        assert!(old.loosened(&on).is_empty());
    }

    #[test]
    fn hotkeys_are_canonical() {
        assert_eq!(hotkey("ctrl + alt + m").unwrap(), (CTRL | ALT, "M".into()));
        assert_eq!(
            hotkey("Super+Shift+F12").unwrap(),
            (SUPER | SHIFT, "F12".into())
        );
        for bad in ["", "Ctrl", "Ctrl+F0", "Ctrl+F01", "Ctrl+Space", "Ctrl+é"] {
            assert!(hotkey(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn deleting_or_narrowing_protected_rules_needs_confirmation() {
        let prior = fixture(
            "version=1\n[[policy.rules]]\nname='editors'\nexecutables=['/one','/two']\nprotected=true\ntrack_children=true",
        );
        for change in 0..3 {
            let mut next = prior.clone();
            match change {
                0 => next.policy.rules.clear(),
                1 => {
                    next.policy.rules[0].executables.pop();
                }
                _ => next.policy.rules[0].track_children = false,
            }
            assert!(next.loosened(&prior)[0].contains("protection"));
        }
    }

    #[test]
    fn loosening_changes_are_listed() {
        let old = Config::default();
        let mut new = old.clone();
        assert!(new.loosened(&old).is_empty());
        new.ui.theme = Theme::Light;
        new.automation.dry_run = false;
        new.automation.enabled = true;
        new.automation.allow_termination = true;
        assert_eq!(new.loosened(&old).len(), 3);
        assert!(old.loosened(&new).is_empty());
        let mut ruled = old.clone();
        ruled.policy.protected.push("/usr/bin/editor".into());
        ruled.policy.rules.push(
            toml::from_str("name='w'\nexecutables=['/w']\nsoft_mib=100\nactions=['release']")
                .unwrap(),
        );
        let changes = ruled.loosened(&old);
        assert_eq!(changes, ["Approve release for rule w"]);
        let mut lower = ruled.clone();
        lower.policy.rules[0].soft_mib = Some(50);
        lower.policy.protected.clear();
        assert_eq!(lower.loosened(&ruled).len(), 2);
        assert_ne!(lower.fingerprint(), ruled.fingerprint());
        assert_eq!(ruled.fingerprint(), ruled.clone().fingerprint());
    }
}
