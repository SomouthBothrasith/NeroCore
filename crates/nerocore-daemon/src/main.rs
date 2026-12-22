mod control;
mod guard;
mod history;
mod incidents;
mod monitor;
mod server;
mod warnings;

const USAGE: &str = "Usage: nerocore-daemon [--help | --version]\n\nMonitors memory for the current user until it is stopped. It takes no other\narguments. Start it with 'nerocore daemon start'.";

/// Stops the daemon when it is dropped, also by a panic.
struct StopOnExit(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for StopOnExit {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
}

fn main() -> std::io::Result<()> {
    // Never start monitoring for someone who only asked a question.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [a] if a == "--help" || a == "-h" => {
            println!("{USAGE}");
            return Ok(());
        }
        [a] if a == "--version" || a == "-V" => {
            println!("nerocore-daemon {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
    use nerocore_platform::storage::{Paths, load_or_safe};
    #[cfg(unix)]
    use signal_hook::{
        consts::{SIGINT, SIGTERM},
        flag,
    };
    let paths = Paths::discover()?;
    let (mut config, warning) = load_or_safe(&paths.config);
    if let Some(e) = &warning {
        // This goes to the system journal. The full message quotes the file,
        // with the paths of the user's programs.
        let why = match e.kind() {
            std::io::ErrorKind::InvalidData => "the settings file is not valid".into(),
            _ => format!("the settings file cannot be read ({e})"),
        };
        eprintln!("using safe defaults: {why}. Run 'nerocore config validate' for details");
    }
    let shared = monitor::Shared::default();
    #[cfg(unix)]
    for signal in [SIGINT, SIGTERM] {
        flag::register(signal, shared.stop.clone())?;
    }
    let endpoint = nerocore_ipc::local::Endpoint::bind(&paths.runtime)?;
    let control = control::Controller::native(&paths, config.clone());
    let service = server::Service::new(
        control.clone(),
        shared.clone(),
        &config.monitor,
        warning.is_some(),
    );
    if warning.is_some() {
        // The user may have chosen to keep more than the default. Do not
        // delete it because the file cannot be read, as after going back from
        // a newer version.
        config.history.keep_all();
    }
    let listener = std::sync::Arc::new(endpoint);
    let server_endpoint = listener.clone();
    let stop = shared.stop.clone();
    let server = std::thread::Builder::new()
        .name("local-ipc".into())
        .spawn(move || {
            // Without this thread nobody can pause or stop anything.
            let _ended = StopOnExit(stop);
            service.serve(&server_endpoint)
        })?;
    let result = monitor::run(config, shared.clone(), control);
    shared
        .stop
        .store(true, std::sync::atomic::Ordering::Relaxed);
    server
        .join()
        .map_err(|_| std::io::Error::other("IPC thread failed"))??;
    drop(listener);
    result
}
