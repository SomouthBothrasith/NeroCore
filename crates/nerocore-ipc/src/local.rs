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
/// The longest wait for each read and each write.
pub fn set_timeout(s: &mut Stream, timeout: Duration) -> io::Result<()> {
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(timeout))
}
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

/// The computer or this process has no room for another connection just now.
/// That must not end monitoring, least of all during a memory shortage.
pub fn short_of_resources(e: &io::Error) -> bool {
    use rustix::io::Errno;
    [Errno::MFILE, Errno::NFILE, Errno::NOBUFS, Errno::NOMEM]
        .iter()
        .any(|code| e.raw_os_error() == Some(code.raw_os_error()))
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

/// A connection to the endpoint of this user, without a request.
pub(crate) fn open(dir: &Path) -> io::Result<UnixStream> {
    check_dir(dir)?;
    let path = dir.join("daemon.sock");
    check_socket(&path)?;
    let s = UnixStream::connect(path)?;
    verify(&s)?;
    Ok(s)
}

pub fn connect(dir: &Path, request: Request) -> io::Result<UnixStream> {
    let mut s = open(dir)?;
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

    /// A daemon of another version. It answers only frames of its own version,
    /// always in that version, as every released one does. It returns what it
    /// was asked and removes its socket after a stop, unless it `hangs`.
    fn other(
        dir: &Path,
        version: u16,
        hangs: bool,
    ) -> std::thread::JoinHandle<Vec<serde_json::Value>> {
        use std::io::{Read, Write};
        let server = Endpoint::bind(dir).unwrap();
        std::thread::spawn(move || {
            let mut asked = Vec::new();
            loop {
                assert!(server.wait_readable(Duration::from_secs(10)).unwrap());
                let mut s = server.accept().unwrap();
                let mut size = [0; 4];
                s.read_exact(&mut size).unwrap();
                let mut data = vec![0; u32::from_be_bytes(size) as usize];
                s.read_exact(&mut data).unwrap();
                let frame: serde_json::Value = serde_json::from_slice(&data).unwrap();
                let stops = frame["version"] == version && frame["message"] == "stop";
                let answer = if stops {
                    r#""stopping""#
                } else {
                    r#"{"error":"invalid frame or unsupported IPC version"}"#
                };
                let answer = format!(r#"{{"version":{version},"message":{answer}}}"#);
                s.write_all(&(answer.len() as u32).to_be_bytes()).unwrap();
                s.write_all(answer.as_bytes()).unwrap();
                asked.push(frame);
                if stops {
                    if hangs {
                        std::thread::sleep(Duration::from_millis(400));
                    }
                    return asked;
                }
            }
        })
    }

    #[test]
    fn a_daemon_of_another_version_is_recognized_and_can_be_stopped() {
        use crate::{OtherVersion, VERSION, other_version, stop};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("run");
        for version in [7, 8, VERSION + 1] {
            let daemon = other(&dir, version, false);
            let e = query(&dir, Request::Status).unwrap_err();
            assert_eq!(other_version(&e), Some(OtherVersion(version)));
            let updated = "NeroCore was updated. Restart monitoring to finish.";
            assert_eq!(e.to_string() == updated, version < VERSION, "{e}");
            assert!(crate::daemon_runs(&dir));
            stop(&dir, Duration::from_secs(5)).unwrap();
            assert!(!running(&dir).unwrap());
            let asked = daemon.join().unwrap();
            let stops = |v: u16| serde_json::json!({"version": v, "message": "stop"});
            // After the two status requests above.
            assert_eq!(asked[2..], [stops(VERSION), stops(version)]);
        }
        let error = stop(&dir, Duration::from_secs(5)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);

        let daemon = other(&dir, 8, true);
        let error = stop(&dir, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        daemon.join().unwrap();
    }

    #[test]
    fn only_a_clear_confirmation_counts_as_a_stop() {
        use std::io::{Read, Write};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("run");
        // Each connection gets the next answer. No version is tried twice.
        for answers in [
            &[r#"{"version":9,"message":{"error":"busy"}}"#][..],
            &[r#"{"version":9,"message":"stopped"}"#],
            &["{"],
            &[
                r#"{"version":8,"message":{"error":"x"}}"#,
                r#"{"version":8,"message":{"error":"x"}}"#,
            ],
            &[
                r#"{"version":8,"message":{"error":"x"}}"#,
                r#"{"version":7,"message":"stopping"}"#,
            ],
        ] {
            let server = Endpoint::bind(&dir).unwrap();
            let daemon = std::thread::spawn(move || {
                for answer in answers {
                    assert!(server.wait_readable(Duration::from_secs(10)).unwrap());
                    let mut s = server.accept().unwrap();
                    let _ = s.read(&mut [0; 256]).unwrap();
                    s.write_all(&(answer.len() as u32).to_be_bytes()).unwrap();
                    s.write_all(answer.as_bytes()).unwrap();
                }
                server
            });
            let e = crate::stop(&dir, Duration::from_secs(5)).unwrap_err();
            assert!(
                e.to_string().contains("not acknowledged"),
                "{answers:?}: {e}"
            );
            let server = daemon.join().unwrap();
            assert!(
                !server.wait_readable(Duration::ZERO).unwrap(),
                "asked again"
            );
        }
    }
}
