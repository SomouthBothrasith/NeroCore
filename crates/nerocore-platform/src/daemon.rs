//! Starts the daemon for every client. An installed copy on Linux runs as a
//! systemd user service, which restarts it after a crash. Everything else,
//! including development builds, starts the sibling binary directly.
#[cfg(target_os = "linux")]
use crate::linux::service;
use std::{
    io,
    path::PathBuf,
    process::{Child, Command, Stdio},
};

/// A daemon that was just started and may not answer yet.
pub enum Started {
    Direct(Child, PathBuf),
    #[cfg(target_os = "linux")]
    Service(service::Service),
}

/// Start the daemon that belongs to this executable. The caller checks first
/// that none is running. `prepare` adjusts the direct command only: a service
/// gets its environment from systemd.
pub fn start(prepare: impl FnOnce(&mut Command)) -> io::Result<Started> {
    let mut command = crate::background("nerocore-daemon")?;
    let exe = PathBuf::from(command.get_program());
    #[cfg(target_os = "linux")]
    if let Ok(service) = service::find(&exe, true) {
        service.start()?;
        return Ok(Started::Service(service));
    }
    prepare(&mut command);
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            io::Error::other(format!(
                "could not launch {} ({e}). Keep all NeroCore programs in the same folder",
                exe.display()
            ))
        })?;
    Ok(Started::Direct(child, exe))
}

impl Started {
    /// The PID that must answer, or `None` while systemd is still starting it.
    /// Fails if the daemon already exited.
    pub fn pid(&mut self) -> io::Result<Option<u32>> {
        match self {
            Self::Direct(child, exe) => match child.try_wait()? {
                Some(code) => Err(io::Error::other(format!(
                    "daemon exited during startup ({code}). Run {} in the foreground for details",
                    exe.display()
                ))),
                None => Ok(Some(child.id())),
            },
            #[cfg(target_os = "linux")]
            Self::Service(service) => service.pid(),
        }
    }

    /// Stop following the daemon. A long-lived client reaps a direct child in
    /// the background, so it never lingers as a zombie.
    pub fn detach(self) {
        match self {
            Self::Direct(mut child, _) => {
                std::thread::spawn(move || child.wait());
            }
            #[cfg(target_os = "linux")]
            Self::Service(_) => {}
        }
    }
}

/// Whether the daemon `pid` runs as the systemd user service. `None` when
/// that is unknown or the platform has no service.
pub fn is_service(pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    return service::contains(pid);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// Why `start` would launch the daemon directly. `None` when it would use the
/// service.
pub fn direct_reason() -> Option<String> {
    #[cfg(target_os = "linux")]
    return match crate::background("nerocore-daemon") {
        Ok(command) => service::find(command.get_program().as_ref(), false).err(),
        Err(e) => Some(e.to_string()),
    };
    #[cfg(not(target_os = "linux"))]
    Some("this platform has no NeroCore service".into())
}

/// Daemons of other installed copies, for example one in the home folder
/// beside one from a package. Which of them starts depends on `PATH` and on the
/// systemd unit in the home folder, so a user can run an old version.
pub fn other_copies() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Ok(command) = crate::background("nerocore-daemon") {
        let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin"));
        let folders = home
            .into_iter()
            .chain(["/usr/local/bin".into(), "/usr/bin".into()]);
        return copies(command.get_program().as_ref(), folders);
    }
    Vec::new()
}

#[cfg(target_os = "linux")]
fn copies(own: &std::path::Path, folders: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let own = own.canonicalize().ok();
    folders
        .map(|folder| folder.join("nerocore-daemon"))
        .filter(|path| path.canonicalize().is_ok_and(|p| Some(p) != own))
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn another_copy_is_found_but_not_a_link_to_this_one() {
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let path = dir.path().join(name);
            fs::create_dir(&path).unwrap();
            path
        };
        let folders = [folder("own"), folder("link"), folder("none")];
        let own = folders[0].join("nerocore-daemon");
        fs::write(&own, "").unwrap();
        symlink(&own, folders[1].join("nerocore-daemon")).unwrap();
        assert!(copies(&own, folders.iter().cloned()).is_empty());
        let other = folders[2].join("nerocore-daemon");
        fs::write(&other, "").unwrap();
        assert_eq!(copies(&own, folders.into_iter()), [other]);
    }
}
