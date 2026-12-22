mod control;
mod guard;
mod history;
mod incidents;
mod monitor;
mod server;
mod warnings;

fn main() -> std::io::Result<()> {
    use nerocore_platform::storage::{Paths, load_or_safe};
    #[cfg(unix)]
    use signal_hook::{
        consts::{SIGINT, SIGTERM},
        flag,
    };
    let paths = Paths::discover()?;
    let (config, warning) = load_or_safe(&paths.config);
    if let Some(e) = &warning {
        eprintln!("using safe defaults: {e}");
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
    let listener = std::sync::Arc::new(endpoint);
    let server_endpoint = listener.clone();
    let server = std::thread::Builder::new()
        .name("local-ipc".into())
        .spawn(move || service.serve(&server_endpoint))?;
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
