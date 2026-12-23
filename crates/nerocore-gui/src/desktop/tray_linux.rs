use super::*;
use ksni::{
    MenuItem,
    blocking::TrayMethods,
    menu::{StandardItem, SubMenu},
};
use std::{
    os::unix::process::CommandExt,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// How often the agent registers its icon again by itself if no panel has it
/// yet, once every ten seconds. The library is told when a panel starts, but it
/// misses one that starts just while it registers, as can happen at login.
const RETRIES: u8 = 6;

/// What the icon and the rest of the agent do, for the settings page.
#[derive(Default)]
struct State {
    /// Whether a panel has the icon. `None` without an icon.
    icon: Option<bool>,
    rest: Vec<String>,
}

impl State {
    fn text(&self) -> String {
        let icon = self.icon.map(|shown| {
            if shown {
                "tray icon shown"
            } else {
                "waiting for a panel that shows tray icons"
            }
        });
        let rest = self.rest.iter().map(String::as_str);
        icon.into_iter().chain(rest).collect::<Vec<_>>().join("; ")
    }
}

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct Tray {
    state: Arc<Mutex<State>>,
    runtime: PathBuf,
    status: Option<Arc<Status>>,
    icons: Vec<ksni::Icon>,
    automation: Automation,
    note: Arc<Mutex<String>>,
    quit: Arc<AtomicBool>,
    wake: std::sync::mpsc::SyncSender<String>,
}

impl Tray {
    fn icons(s: Option<&Status>) -> Vec<ksni::Icon> {
        let level = s.and_then(|s| s.pressure.as_ref()).map(|p| p.level);
        let util = utilization(s);
        // Panels fetch the whole pixmap array, even when just the tooltip
        // changes. Send one antialiased image for the panel to scale.
        const SIDE: i32 = 32;
        vec![ksni::Icon {
            width: SIDE,
            height: SIDE,
            data: icon(level, util, SIDE),
        }]
    }
    fn call(&mut self, op: Operation) {
        let r = query(&self.runtime, Request::Control(Box::new(op)));
        if let Ok(Response::Rules { automation, .. }) = &r {
            self.automation = automation.clone();
        }
        *self.note.lock().unwrap_or_else(|e| e.into_inner()) = reply(r);
        let _ = self.wake.try_send("poll".into());
    }
    fn item(label: &str, enabled: bool, f: impl Fn(&mut Self) + Send + 'static) -> MenuItem<Self> {
        StandardItem {
            label: label.into(),
            enabled,
            activate: Box::new(f),
            ..Default::default()
        }
        .into()
    }
    fn info(label: String) -> MenuItem<Self> {
        StandardItem {
            label,
            enabled: false,
            ..Default::default()
        }
        .into()
    }
    fn confirm(label: &str, enabled: bool, items: Vec<MenuItem<Self>>) -> MenuItem<Self> {
        SubMenu {
            label: label.into(),
            enabled,
            submenu: items,
            ..Default::default()
        }
        .into()
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "nerocore".into()
    }
    fn title(&self) -> String {
        "NeroCore".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "NeroCore".into(),
            description: summary(self.status.as_deref(), &self.automation).join("\n"),
            ..Default::default()
        }
    }
    fn watcher_online(&self) {
        lock(&self.state).icon = Some(true);
    }
    /// No panel shows icons yet, or it is restarting. Keep the icon ready.
    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        lock(&self.state).icon = Some(false);
        true
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        open(&self.runtime);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let online = self.status.is_some();
        let a = &self.automation;
        let mut items = vec![
            Self::item("Open dashboard", true, |t| open(&t.runtime)),
            Self::confirm("Memory status", true, {
                let mut lines: Vec<_> = summary(self.status.as_deref(), a)
                    .into_iter()
                    .map(Self::info)
                    .collect();
                lines.push(MenuItem::Separator);
                lines.push(Self::item("Open history", true, |t| {
                    open_history(&t.runtime)
                }));
                lines
            }),
            MenuItem::Separator,
        ];
        items.push(if a.paused {
            Self::confirm(
                "Resume automation",
                online,
                vec![Self::item(
                    "Confirm: resume automatic recovery",
                    true,
                    |t| {
                        t.call(Operation::Pause {
                            paused: false,
                            confirmed: true,
                        })
                    },
                )],
            )
        } else {
            Self::item("Pause automation", online, |t| {
                t.call(Operation::Pause {
                    paused: true,
                    confirmed: false,
                })
            })
        });
        items.push(Self::confirm(
            "Run configured recovery",
            online && a.enabled && !a.paused,
            vec![
                Self::info("Uses the daemon's pressure, policy and dry-run checks".into()),
                Self::item("Confirm: run now", true, |t| t.call(Operation::Run)),
            ],
        ));
        let note = self.note.lock().map(|n| n.clone()).unwrap_or_default();
        if !note.is_empty() {
            let short: String = note.chars().take(90).collect();
            items.push(Self::info(format!("Last request: {short}")));
        }
        items.push(MenuItem::Separator);
        items.push(if online {
            Self::confirm(
                "Stop monitoring",
                true,
                vec![Self::item("Confirm: stop the daemon", true, |t| {
                    *t.note.lock().unwrap_or_else(|e| e.into_inner()) =
                        reply(query(&t.runtime, Request::Stop));
                    let _ = t.wake.try_send("poll".into());
                })],
            )
        } else {
            Self::item("Start monitoring", true, |t| {
                let r = client::start_daemon(&t.runtime);
                *t.note.lock().unwrap_or_else(|e| e.into_inner()) =
                    r.map_or_else(|e| e, |_| "Starting monitoring…".into());
                let _ = t.wake.try_send("poll".into());
            })
        });
        items.push(Self::item("Quit NeroCore desktop", true, |t| {
            let _ = instance::send(&t.runtime, instance::DASHBOARD, "quit");
            t.quit.store(true, Ordering::Release);
            let _ = t.wake.try_send("quit".into());
        }));
        items
    }
}

/// Put the icon on the session bus. At login the panel often starts later than
/// this, so a missing one is not an error.
fn show(tray: Tray) -> Result<ksni::blocking::Handle<Tray>, ksni::Error> {
    let state = tray.state.clone();
    lock(&state).icon = Some(true);
    let result = tray.assume_sni_available(true).spawn();
    if result.is_err() {
        lock(&state).icon = None;
    }
    result
}

pub fn run(paths: &Paths, open_dashboard: bool) -> ExitCode {
    let runtime = paths.runtime.clone();
    let (wake, rx) = mpsc::sync_channel::<String>(8);
    let state = Arc::new(Mutex::new(State {
        icon: None,
        rest: vec!["starting".into()],
    }));
    let (w, s) = (wake.clone(), state.clone());
    let held = instance::acquire(&runtime, instance::AGENT, move |cmd| match cmd {
        "ping" => "ok".into(),
        "status" => lock(&s).text(),
        "quit" | "reload" => {
            if w.try_send(cmd.into()).is_ok() {
                "ok".into()
            } else {
                "busy".into()
            }
        }
        _ => "unknown".into(),
    });
    let held = match held {
        Ok(Some(h)) => h,
        Ok(None) => {
            if open_dashboard {
                open(&runtime);
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("nerocore-gui: {e}");
            return ExitCode::FAILURE;
        }
    };
    let config = current_config(paths);
    if !wants_agent(&config) {
        if open_dashboard {
            open(&runtime);
        }
        return ExitCode::SUCCESS;
    }
    let note = Arc::new(Mutex::new(String::new()));
    let quit = Arc::new(AtomicBool::new(false));
    let mut parts = Vec::new();
    let tray = Tray {
        state: state.clone(),
        runtime: runtime.clone(),
        status: None,
        icons: Tray::icons(None),
        automation: config.automation.clone(),
        note: note.clone(),
        quit: quit.clone(),
        wake: wake.clone(),
    };
    let mut handle = if config.ui.tray {
        match show(tray.clone()) {
            Ok(h) => Some(h),
            Err(e) => {
                parts.push(format!("tray unavailable ({e})"));
                None
            }
        }
    } else {
        None
    };
    let mut hotkey_ok = false;
    if !config.ui.hotkey.is_empty() {
        let (dir, n) = (runtime.clone(), note.clone());
        match hotkey::listen(&config.ui.hotkey, move || {
            let r = query(&dir, Request::Control(Box::new(Operation::Run)));
            *n.lock().unwrap_or_else(|e| e.into_inner()) = reply(r);
        }) {
            Ok(()) => {
                hotkey_ok = true;
                parts.push(format!("hotkey {} active", config.ui.hotkey));
            }
            Err(e) => parts.push(format!("hotkey unavailable: {e}")),
        }
    }
    lock(&state).rest = parts;
    if handle.is_none() && !hotkey_ok {
        eprintln!("nerocore-gui: {}", lock(&state).text());
        if open_dashboard {
            open(&runtime);
        }
        return ExitCode::FAILURE;
    }
    if open_dashboard {
        open(&runtime);
    }
    let feed = handle.as_ref().map(|_| Feed::start(&runtime));
    let mut displayed = None;
    let mut automation = config.automation.clone();
    let mut next_settings = Instant::now() + Duration::from_secs(10);
    let mut low = config.ui.low_resource;
    let mut restart = false;
    let mut retries = 0;
    while !quit.load(Ordering::Acquire) {
        if let (Some(h), Some(feed)) = (&handle, &feed) {
            let status = feed.latest();
            let lines = summary(status.as_deref(), &automation);
            let message = note.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let display = (lines, message, automation.enabled, automation.paused);
            if displayed.as_ref() != Some(&display) {
                h.update(|t| {
                    let gauge = |s: Option<&Status>| {
                        (
                            s.and_then(|s| s.pressure.as_ref()).map(|p| p.level),
                            utilization(s),
                        )
                    };
                    if gauge(t.status.as_deref()) != gauge(status.as_deref()) {
                        t.icons = Tray::icons(status.as_deref());
                    }
                    t.status = status;
                    t.automation = automation.clone();
                });
                displayed = Some(display);
            }
        }
        let mut reload = false;
        let wait = Duration::from_secs(if low { 5 } else { 2 });
        match rx.recv_timeout(wait) {
            Ok(cmd) if cmd == "quit" => break,
            Ok(cmd) if cmd == "reload" || cmd == "poll" => reload = true,
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if reload || Instant::now() >= next_settings {
            if Instant::now() >= next_settings
                && retries < RETRIES
                && lock(&state).icon == Some(false)
                && let Some(h) = handle.take()
            {
                retries += 1;
                h.shutdown().wait();
                handle = show(tray.clone()).ok();
                displayed = None;
            }
            next_settings = Instant::now() + Duration::from_secs(10);
            if let Some(c) = settings(&runtime) {
                if !wants_agent(&c) {
                    break;
                }
                if (c.ui.tray, &c.ui.hotkey) != (config.ui.tray, &config.ui.hotkey) {
                    restart = true;
                    break;
                }
                low = c.ui.low_resource;
                automation = c.automation;
            }
        }
    }
    if let Some(h) = handle {
        h.shutdown().wait();
    }
    drop(held);
    if restart && let Ok(exe) = std::env::current_exe() {
        // Re-register the tray and hotkey from scratch with the new settings.
        let e = std::process::Command::new(exe).arg("--tray").exec();
        eprintln!("nerocore-gui: restart failed: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
