//! One dashboard and one desktop agent per user. Each holds a lock and a
//! private same-user socket that accepts one short text command per connection.
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub const DASHBOARD: &str = "dashboard";
pub const AGENT: &str = "agent";

fn private_dir(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let m = fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "runtime directory is not private to this user",
        ));
    }
    Ok(())
}

fn same_user(s: &UnixStream) -> io::Result<()> {
    nerocore_ipc::local::verify(s)?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    s.set_write_timeout(Some(Duration::from_secs(1)))
}

fn read_line(s: &UnixStream) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(io::Read::take(s, 256)).read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

pub struct Instance {
    socket: PathBuf,
    _lock: File,
}

impl Drop for Instance {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

/// Returns `None` when another process already holds this role.
pub fn acquire(
    dir: &Path,
    name: &str,
    handler: impl Fn(&str) -> String + Send + 'static,
) -> io::Result<Option<Instance>> {
    private_dir(dir)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join(format!("{name}.lock")))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }
    let socket = dir.join(format!("{name}.sock"));
    match fs::remove_file(&socket) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    std::thread::Builder::new()
        .name(format!("{name}-commands"))
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else {
                    // Back off on short-lived file descriptor exhaustion.
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                if same_user(&stream).is_err() {
                    continue;
                }
                if let Ok(cmd) = read_line(&stream) {
                    let reply = handler(&cmd);
                    let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
                }
            }
        })?;
    Ok(Some(Instance {
        socket,
        _lock: lock,
    }))
}

/// Send one command to a running role and return its reply.
pub fn send(dir: &Path, name: &str, cmd: &str) -> io::Result<String> {
    let s = UnixStream::connect(dir.join(format!("{name}.sock")))?;
    same_user(&s)?;
    (&s).write_all(format!("{cmd}\n").as_bytes())?;
    read_line(&s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_holder_per_role_and_commands_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("run");
        let first = acquire(&dir, "agent", |c| format!("got {c}")).unwrap();
        assert!(first.is_some());
        assert!(acquire(&dir, "agent", |_| String::new()).unwrap().is_none());
        assert_eq!(send(&dir, "agent", "status").unwrap(), "got status");
        drop(first);
        assert!(send(&dir, "agent", "status").is_err());
        assert!(acquire(&dir, "agent", |_| String::new()).unwrap().is_some());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(acquire(&dir, "dashboard", |_| String::new()).is_err());
    }
}
