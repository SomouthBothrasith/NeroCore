//! Reads what a [diagnostics report] says about this computer. This can take
//! some seconds if systemd does not answer, so never call it while drawing.
//!
//! [diagnostics report]: nerocore_engine::diagnostics
use crate::{daemon, storage};
use nerocore_engine::diagnostics::{Local, folder_variables};

/// `pid` is the running daemon, if there is one.
pub fn local(paths: &storage::Paths, pid: Option<u32>) -> Local {
    let variable = |name: &str| {
        let value = std::env::var_os(name)?;
        Some(value.to_string_lossy().into_owned())
    };
    let service = pid.and_then(daemon::is_service);
    let path = |path: Option<std::path::PathBuf>| {
        path.map_or(String::new(), |p| p.to_string_lossy().into_owned())
    };
    let linux = |path: &str| {
        let text = cfg!(target_os = "linux").then(|| std::fs::read_to_string(path).ok());
        text.flatten()
    };
    Local {
        os_release: linux("/etc/os-release"),
        kernel: linux("/proc/sys/kernel/osrelease"),
        desktop: variable("XDG_CURRENT_DESKTOP"),
        session: variable("XDG_SESSION_TYPE"),
        home: path(directories::BaseDirs::new().map(|d| d.home_dir().to_owned())),
        program: path(std::env::current_exe().ok()),
        folders: folder_variables()
            .filter_map(|name| Some((name.to_owned(), variable(name)?)))
            .collect(),
        copies: daemon::other_copies().len(),
        service,
        direct_reason: (service == Some(false))
            .then(daemon::direct_reason)
            .flatten(),
        settings_file: paths.config.exists(),
        settings: storage::load(&paths.config).map_err(|e| e.to_string()),
        records: storage::incidents(&paths.incidents).ok().map(|r| r.len()),
    }
}
