//! Windows notification area and macOS menu bar. Keep native handles on
//! the application thread and forward callbacks through the winit queue.
use super::*;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use std::sync::Mutex;
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, Submenu},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

fn shortcut(spec: &str) -> Result<HotKey, String> {
    use nerocore_engine::config::{ALT, CTRL, SHIFT, SUPER, hotkey};
    let (mask, key) = hotkey(spec)?;
    let mut text = String::new();
    for (flag, name) in [
        (CTRL, "Ctrl+"),
        (SHIFT, "Shift+"),
        (ALT, "Alt+"),
        (SUPER, "Super+"),
    ] {
        if mask & flag != 0 {
            text.push_str(name);
        }
    }
    text.push_str(&key);
    text.parse::<HotKey>().map_err(|e| e.to_string())
}

fn menu(
    lines: &[String],
    online: bool,
    a: &Automation,
    note: &str,
) -> Result<Menu, tray_icon::menu::Error> {
    let menu = Menu::new();
    let item =
        |id: &str, label: &str, enabled| menu.append(&MenuItem::with_id(id, label, enabled, None));
    let confirm = |id: &str, label: &str, enabled| {
        let sub = Submenu::new(label, enabled);
        sub.append(&MenuItem::with_id(
            id,
            format!("Confirm {label}"),
            true,
            None,
        ))?;
        menu.append(&sub)
    };
    item("open", "Open dashboard", true)?;
    item("history", "View history", true)?;
    for line in lines {
        menu.append(&MenuItem::new(line, false, None))?;
    }
    if !note.is_empty() {
        menu.append(&MenuItem::new(
            note.chars().take(90).collect::<String>(),
            false,
            None,
        ))?;
    }
    if online {
        if a.paused {
            confirm("resume", "Resume automation", true)?;
        } else {
            item("pause", "Pause automation", true)?;
        }
        confirm("run", "Run configured recovery", a.enabled && !a.paused)?;
        confirm("stop", "Stop monitoring", true)?;
    } else {
        item("start", "Start monitoring", true)?;
    }
    item("exit", "Quit desktop", true)?;
    Ok(menu)
}

struct Agent<'a> {
    paths: &'a Paths,
    config: Config,
    tray: Option<TrayIcon>,
    key: Option<(GlobalHotKeyManager, HotKey)>,
    key_status: String,
    state: Arc<Mutex<String>>,
    note: String,
    displayed: Option<(Vec<String>, String, bool, bool)>,
    gauge: (Option<Level>, Option<f32>),
    tooltip: String,
    next: Instant,
    next_settings: Instant,
    feed: Option<Feed>,
}
impl Agent<'_> {
    fn register(&mut self) {
        if let Some((manager, key)) = self.key.take() {
            let _ = manager.unregister(key);
        }
        let spec = &self.config.ui.hotkey;
        self.key_status.clear();
        if spec.is_empty() {
            return;
        }
        let register = || {
            let key = shortcut(spec)?;
            let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
            manager.register(key).map_err(|e| e.to_string())?;
            Ok::<_, String>((manager, key))
        };
        match register() {
            Ok(pair) => {
                self.key = Some(pair);
                self.key_status = format!("hotkey {spec} active");
            }
            Err(e) => self.key_status = format!("hotkey unavailable ({e})"),
        }
    }
    fn update_tray(&mut self, status: Option<&Status>) -> Result<(), Box<dyn std::error::Error>> {
        if !self.config.ui.tray {
            self.tray = None;
            self.displayed = None;
            return Ok(());
        }
        let a = &self.config.automation;
        let display = (summary(status, a), self.note.clone(), a.paused, a.enabled);
        if self.displayed.as_ref() == Some(&display) {
            return Ok(());
        }
        let lines = &display.0;
        let level = status.and_then(|s| s.pressure.as_ref()).map(|p| p.level);
        let gauge = (level, utilization(status));
        let image = || {
            let mut pixels = icon(gauge.0, gauge.1, 32);
            for px in pixels.as_chunks_mut::<4>().0 {
                px.rotate_left(1);
            }
            Icon::from_rgba(pixels, 32, 32)
        };
        let tooltip = lines.join("\n").chars().take(120).collect::<String>();
        let menu = Box::new(menu(lines, status.is_some(), a, &self.note)?);
        if let Some(tray) = &self.tray {
            if self.gauge != gauge {
                tray.set_icon(Some(image()?))?;
            }
            if self.tooltip != tooltip {
                tray.set_tooltip(Some(&tooltip))?;
            }
            tray.set_menu(Some(menu));
        } else {
            self.tray = Some(
                TrayIconBuilder::new()
                    .with_icon(image()?)
                    .with_tooltip(&tooltip)
                    .with_menu(menu)
                    .build()?,
            );
        }
        self.gauge = gauge;
        self.tooltip = tooltip;
        self.displayed = Some(display);
        Ok(())
    }
    fn refresh(&mut self, el: &ActiveEventLoop, initial: bool) {
        let dir = &self.paths.runtime;
        if initial || Instant::now() >= self.next_settings {
            self.next_settings = Instant::now() + Duration::from_secs(10);
            let c = settings(dir).unwrap_or_else(|| {
                nerocore_platform::storage::load(&self.paths.config)
                    .unwrap_or_else(|_| self.config.clone())
            });
            let changed = c.ui.hotkey != self.config.ui.hotkey;
            self.config = c;
            if initial || changed {
                self.register();
            }
            if !self.config.ui.tray {
                self.feed = None;
            } else if self.feed.is_none() {
                self.feed = Some(Feed::start(dir));
            }
        }
        let status = self.feed.as_ref().and_then(Feed::latest);
        let mut parts = vec![];
        if let Err(e) = self.update_tray(status.as_deref()) {
            parts.push(format!("tray unavailable ({e})"));
        } else if self.tray.is_some() {
            parts.push("tray active".into());
        }
        if !self.key_status.is_empty() {
            parts.push(self.key_status.clone());
        }
        if let Ok(mut state) = self.state.lock() {
            *state = parts.join(", ");
        }
        if !wants_agent(&self.config) {
            el.exit();
        }
        self.next =
            Instant::now() + Duration::from_secs(if self.config.ui.low_resource { 5 } else { 2 });
        el.set_control_flow(ControlFlow::WaitUntil(self.next));
    }
}
impl ApplicationHandler<String> for Agent<'_> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        self.refresh(el, true);
    }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if Instant::now() >= self.next {
            self.refresh(el, false);
        }
    }
    fn user_event(&mut self, el: &ActiveEventLoop, msg: String) {
        let dir = &self.paths.runtime;
        let call = |op| reply(query(dir, Request::Control(Box::new(op))));
        match msg.as_str() {
            "open" => return open(dir),
            "history" => return open_history(dir),
            "exit" => {
                let _ = instance::send(dir, instance::DASHBOARD, "quit");
                return el.exit();
            }
            "quit" => return el.exit(),
            "reload" => return self.refresh(el, true),
            "run" => self.note = call(Operation::Run),
            "pause" | "resume" => {
                self.note = call(Operation::Pause {
                    paused: msg == "pause",
                    confirmed: msg == "resume",
                })
            }
            "stop" => self.note = reply(query(dir, Request::Stop)),
            "start" => {
                self.note = client::start_daemon(dir)
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_default()
            }
            _ => return,
        }
        self.next_settings = Instant::now();
        self.refresh(el, false);
    }
}

pub fn run(paths: &Paths, open_dashboard: bool) -> ExitCode {
    let mut builder = EventLoop::<String>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = match builder.build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let state = Arc::new(Mutex::new(String::from("starting")));
    let shared = state.clone();
    let proxy = event_loop.create_proxy();
    let held = instance::acquire(&paths.runtime, instance::AGENT, move |cmd| match cmd {
        "ping" => "ok".into(),
        "status" => shared.lock().map(|s| s.clone()).unwrap_or_default(),
        "quit" | "reload" => {
            let _ = proxy.send_event(cmd.into());
            "ok".into()
        }
        _ => "unknown".into(),
    });
    if open_dashboard {
        open(&paths.runtime);
    }
    let _held = match held {
        Ok(Some(h)) => h,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
        let _ = proxy.send_event(e.id.0);
    }));
    let proxy = event_loop.create_proxy();
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.state == HotKeyState::Pressed {
            let _ = proxy.send_event("run".into());
        }
    }));
    let mut agent = Agent {
        paths,
        config: Config::default(),
        tray: None,
        key: None,
        key_status: String::new(),
        state,
        note: String::new(),
        displayed: None,
        gauge: (None, None),
        tooltip: String::new(),
        next: Instant::now(),
        next_settings: Instant::now(),
        feed: None,
    };
    match event_loop.run_app(&mut agent) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_hotkeys_map_to_native_keys() {
        for key in ["Ctrl+Alt+M", "win+1", "Shift+Super+F12", "m + control"] {
            shortcut(key).unwrap();
        }
        assert!(shortcut("M").is_err());
    }
}
