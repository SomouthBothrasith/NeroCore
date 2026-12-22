//! Same-user Unix transport. The lock serializes startup and stale socket cleanup.
use crate::{Request, Response, read_response, send_request};
use rustix::process::geteuid;
use std::{
    fs::{self, File},
    io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "expected private same-user IPC endpoint",
    )
}
fn check_dir(dir: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(dir)?;
    if !m.is_dir() || m.uid() != geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(denied());
    }
    Ok(())
}
fn check_socket(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.file_type().is_socket() || m.uid() != geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(denied());
    }
    Ok(())
}
fn authorize(uid: u32) -> io::Result<()> {
    if uid != geteuid().as_raw() {
        return Err(denied());
    }
    Ok(())
}
pub type Stream = UnixStream;
pub fn path(dir: &Path) -> PathBuf {
    dir.join("daemon.sock")
}
pub fn running(dir: &Path) -> io::Result<bool> {
    path(dir).try_exists()
}
pub fn verify(s: &UnixStream) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    authorize(rustix::net::sockopt::socket_peercred(s)?.uid.as_raw())?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: A connected Unix stream and writable uid/gid outputs.
        if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        authorize(uid)?;
    }
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))
}

pub struct Endpoint {
    socket: PathBuf,
    listener: UnixListener,
    _lock: File,
}

impl Endpoint {
    pub fn bind(dir: &Path) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        check_dir(dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("daemon.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let socket = dir.join("daemon.sock");
        match check_socket(&socket) {
            Ok(()) => fs::remove_file(&socket)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            socket,
            listener,
            _lock: lock,
        })
    }
    /// Sleep until a connection is pending or the caller needs to check for shutdown.
    /// Readiness is only a hint, so accept remains nonblocking.
    pub fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut fds = [PollFd::new(&self.listener, PollFlags::IN)];
        let timeout = Timespec::try_from(timeout).map_err(io::Error::other)?;
        poll(&mut fds, Some(&timeout))?;
        let flags = fds[0].revents();
        if flags.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
            return Err(io::Error::other("IPC listener unavailable"));
        }
        Ok(flags.contains(PollFlags::IN))
    }

    /// Returns a blocking stream. macOS and the BSDs copy the listener's
    /// nonblocking flag to accepted sockets, where reading a request that has
    /// not fully arrived would fail with `WouldBlock`.
    pub fn accept(&self) -> io::Result<UnixStream> {
        let (s, _) = self.listener.accept()?;
        s.set_nonblocking(false)?;
        verify(&s)?;
        Ok(s)
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

pub fn connect(dir: &Path, request: Request) -> io::Result<UnixStream> {
    check_dir(dir)?;
    let path = dir.join("daemon.sock");
    check_socket(&path)?;
    let mut s = UnixStream::connect(path)?;
    verify(&s)?;
    if request == Request::Subscribe {
        s.set_read_timeout(Some(Duration::from_secs(65)))?;
    }
    send_request(&mut s, request)?;
    Ok(s)
}

pub fn query(dir: &Path, request: Request) -> io::Result<Response> {
    match read_response(connect(dir, request)?)? {
        Response::Error(e) => Err(io::Error::other(e)),
        result => Ok(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_request;
    #[test]
    fn permissions_peer_and_rebind() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("run");
        assert!(authorize(geteuid().as_raw() ^ 1).is_err());
        for _ in 0..2 {
            let server = Endpoint::bind(&dir).unwrap();
            assert!(Endpoint::bind(&dir).is_err());
            assert_eq!(
                fs::metadata(dir.join("daemon.sock")).unwrap().mode() & 0o777,
                0o600
            );
            assert!(!server.wait_readable(Duration::from_millis(1)).unwrap());
            let _client = connect(&dir, Request::Processes).unwrap();
            assert!(server.wait_readable(Duration::from_secs(1)).unwrap());
            assert_eq!(
                read_request(server.accept().unwrap()).unwrap(),
                Request::Processes
            );
            assert!(!server.wait_readable(Duration::ZERO).unwrap());
        }
        assert!(!crate::daemon_runs(&dir));
        // What a crash leaves behind.
        drop(UnixListener::bind(dir.join("daemon.sock")).unwrap());
        fs::set_permissions(dir.join("daemon.sock"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(running(&dir).unwrap() && !crate::daemon_runs(&dir));
        // It accepts, but never answers.
        let _server = Endpoint::bind(&dir).unwrap();
        assert!(crate::daemon_runs(&dir));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Endpoint::bind(&dir).is_err());
    }

    #[test]
    fn accepted_streams_wait_for_requests() {
        use std::io::Read;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("run");
        let server = Endpoint::bind(&dir).unwrap();
        // Connect without sending, as a client whose request is still in flight.
        let _client = UnixStream::connect(dir.join("daemon.sock")).unwrap();
        assert!(server.wait_readable(Duration::from_secs(1)).unwrap());
        let mut stream = server.accept().unwrap();
        let timeout = Duration::from_millis(200);
        stream.set_read_timeout(Some(timeout)).unwrap();
        let start = std::time::Instant::now();
        assert!(stream.read(&mut [0; 1]).is_err());
        assert!(
            start.elapsed() >= timeout / 2,
            "a nonblocking stream fails at once"
        );
    }
}
