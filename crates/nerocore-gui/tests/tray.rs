//! The tray agent and a stand-in for the panel, on a session bus of their own.
#![cfg(target_os = "linux")]
use dbus::{
    arg::{RefArg, Variant},
    blocking::Connection,
};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const PANEL: &str = "org.kde.StatusNotifierWatcher";

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn status(runtime: &Path) -> String {
    let ask = || -> std::io::Result<String> {
        let mut s = UnixStream::connect(runtime.join("nerocore/agent.sock"))?;
        s.write_all(b"status\n")?;
        let mut text = String::new();
        s.read_to_string(&mut text)?;
        Ok(text.trim().into())
    };
    ask().unwrap_or_default()
}

fn wait_for(runtime: &Path, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = status(runtime);
        if now == want {
            return;
        }
        assert!(Instant::now() < deadline, "{now:?} instead of {want:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Start a panel and return it once the agent has registered its icon there.
fn panel(address: &str) -> Connection {
    let panel = Connection::new_address(address).unwrap();
    panel.request_name(PANEL, false, false, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "the icon was not registered");
        let wait = Duration::from_millis(100);
        let Some(call) = panel.channel().blocking_pop_message(wait).unwrap() else {
            continue;
        };
        if call.msg_type() != dbus::MessageType::MethodCall {
            continue;
        }
        let registers = call
            .member()
            .is_some_and(|m| &*m == "RegisterStatusNotifierItem");
        let reply = if registers {
            call.method_return()
        } else {
            // The library may ask whether a panel is there.
            let yes: Box<dyn RefArg> = Box::new(true);
            call.method_return().append1(Variant(yes))
        };
        panel.channel().send(reply).unwrap();
        panel.channel().flush();
        if registers {
            return panel;
        }
    }
}

#[test]
fn the_icon_waits_for_a_panel_that_starts_later() {
    let mut bus = Process(
        Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    let mut out = BufReader::new(bus.0.stdout.take().unwrap());
    out.read_line(&mut address).unwrap();
    let address = address.trim();

    let tmp = tempfile::tempdir().unwrap();
    let folder = |name: &str| {
        let path = tmp.path().join(name);
        fs::create_dir_all(&path).unwrap();
        path
    };
    let (config, runtime) = (folder("config"), folder("runtime"));
    fs::create_dir(config.join("nerocore")).unwrap();
    let settings = "version=1\n[ui]\ntray=true\nhotkey=''\n";
    fs::write(config.join("nerocore/config.toml"), settings).unwrap();
    let mut agent = Process(
        Command::new(env!("CARGO_BIN_EXE_nerocore-agent"))
            .arg("--tray")
            .env("HOME", tmp.path())
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_STATE_HOME", folder("state"))
            .env("XDG_CACHE_HOME", folder("cache"))
            .env("XDG_DATA_HOME", folder("data"))
            .env("DBUS_SESSION_BUS_ADDRESS", address)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .spawn()
            .unwrap(),
    );
    // As at login: no panel yet. The agent must not give up.
    let waiting = "waiting for a panel that shows tray icons";
    wait_for(&runtime, waiting);
    std::thread::sleep(Duration::from_millis(300));
    assert!(agent.0.try_wait().unwrap().is_none(), "the agent gave up");
    let first = panel(address);
    wait_for(&runtime, "tray icon shown");
    // The panel crashes or is restarted.
    drop(first);
    wait_for(&runtime, waiting);
    let _second = panel(address);
    wait_for(&runtime, "tray icon shown");
}
