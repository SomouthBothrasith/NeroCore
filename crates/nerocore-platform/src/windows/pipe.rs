//! Local byte streams. Keep a listening instance alive so the name cannot
//! be reclaimed between clients. Never use the Windows default pipe ACL.
use super::*;
use std::{
    io::{Read, Write},
    net::Shutdown,
    ptr::null,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use windows_sys::Win32::{
    Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    },
    Storage::FileSystem::*,
    System::{Pipes::*, RemoteDesktop::ProcessIdToSessionId},
};

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn session(pid: u32) -> io::Result<u32> {
    let mut n = 0;
    // SAFETY: The function writes one session identifier.
    check(unsafe { ProcessIdToSessionId(pid, &mut n) })?;
    Ok(n)
}
pub fn name(role: &str) -> io::Result<String> {
    if role.is_empty() || !role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(format!(
        r"\\.\pipe\NeroCore-{}-{}-{role}",
        owner()?,
        session(std::process::id())?
    ))
}
fn verify(h: HANDLE, server: bool) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: The handle is connected, and the output PID is writable.
    check(unsafe {
        if server {
            GetNamedPipeClientProcessId(h, &mut pid)
        } else {
            GetNamedPipeServerProcessId(h, &mut pid)
        }
    })?;
    let peer = process(pid)?;
    authorize(
        (&owner()?, session(std::process::id())?),
        (&sid(peer.as_raw_handle())?, session(pid)?),
    )?;
    Ok(pid)
}
fn authorize(local: (&str, u32), peer: (&str, u32)) -> io::Result<()> {
    if local.0.is_empty() || local != peer {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}
fn create(role: &str, first: bool) -> io::Result<OwnedHandle> {
    let path = wide(&name(role)?);
    let acl = wide(&format!("D:P(A;;GA;;;{})", owner()?));
    let mut descriptor = null_mut();
    // SAFETY: acl is NUL-terminated and the descriptor is allocated by the API.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    })?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let flags = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: The name and security descriptor live through pipe creation.
    let result = handle(unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            flags,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            65536,
            8192,
            0,
            &attrs,
        )
    });
    // SAFETY: LocalFree releases exactly the descriptor allocated above.
    unsafe { LocalFree(descriptor) };
    result
}

pub struct Listener {
    role: String,
    next: Mutex<OwnedHandle>,
}
impl Listener {
    pub fn bind(role: &str) -> io::Result<Self> {
        Ok(Self {
            role: role.into(),
            next: Mutex::new(create(role, true)?),
        })
    }
    pub fn accept(&self) -> io::Result<Stream> {
        let mut next = self
            .next
            .lock()
            .map_err(|_| io::Error::other("Pipe listener failed"))?;
        // SAFETY: Synchronous PIPE_NOWAIT connection, no overlapped state.
        if unsafe { ConnectNamedPipe(next.as_raw_handle(), null_mut()) } != 0 {
            // A nonblocking success only transitions a disconnected instance to listening.
            return Err(io::ErrorKind::WouldBlock.into());
        } else {
            let e = io::Error::last_os_error();
            match e.raw_os_error().map(|x| x as u32) {
                Some(ERROR_PIPE_CONNECTED) => {}
                Some(ERROR_PIPE_LISTENING) => return Err(io::ErrorKind::WouldBlock.into()),
                Some(ERROR_NO_DATA) => {
                    *next = create(&self.role, false)?;
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                _ => return Err(e),
            }
        }
        let h = std::mem::replace(&mut *next, create(&self.role, false)?);
        verify(h.as_raw_handle(), true)
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        Ok(Stream::new(h))
    }
}

pub fn available(role: &str) -> bool {
    let Ok(path) = name(role) else {
        return false;
    };
    // SAFETY: The temporary UTF-16 name survives this nonblocking probe.
    unsafe { WaitNamedPipeW(wide(&path).as_ptr(), NMPWAIT_NOWAIT) != 0 }
}
pub fn connect(role: &str) -> io::Result<(Stream, u32)> {
    let path = wide(&name(role)?);
    let deadline = Instant::now() + Duration::from_secs(2);
    let h = loop {
        // SAFETY: A local NUL-terminated name. Identification-only SQOS prevents
        // a server from using the client's credentials for impersonation.
        let file = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        match handle(file) {
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10))
            }
            other => break other?,
        }
    };
    let pid = verify(h.as_raw_handle(), false)?;
    let mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
    // SAFETY: Pipe is open for writing attributes. No optional outputs requested.
    check(unsafe { SetNamedPipeHandleState(h.as_raw_handle(), &mode, null(), null()) })?;
    Ok((Stream::new(h), pid))
}
pub struct Stream {
    h: Arc<OwnedHandle>,
    closed: Arc<AtomicBool>,
    timeout: Duration,
}
impl Stream {
    fn new(h: OwnedHandle) -> Self {
        Self {
            h: Arc::new(h),
            closed: Default::default(),
            timeout: Duration::from_secs(2),
        }
    }
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            h: self.h.clone(),
            closed: self.closed.clone(),
            timeout: self.timeout,
        })
    }
    pub fn shutdown(&self, _: Shutdown) -> io::Result<()> {
        self.closed.store(true, Ordering::Release);
        Ok(())
    }
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }
    fn transfer(&self, n: usize, f: impl Fn(HANDLE, u32, &mut u32) -> i32) -> io::Result<usize> {
        if n == 0 {
            return Ok(0);
        }
        let end = Instant::now() + self.timeout;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let mut done = 0;
            if f(self.h.as_raw_handle(), n.min(32768) as u32, &mut done) != 0 {
                if done > 0 {
                    return Ok(done as usize);
                }
            } else {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_NO_DATA as i32) {
                    return Err(e);
                }
            }
            if Instant::now() >= end {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let buf = b.as_mut_ptr();
        self.transfer(b.len(), |h, n, done| {
            // SAFETY: Synchronous operation, n never exceeds the borrowed output buffer.
            unsafe { ReadFile(h, buf, n, done, null_mut()) }
        })
    }
}
impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.transfer(b.len(), |h, n, done| {
            // SAFETY: Synchronous operation, n never exceeds the borrowed input.
            unsafe { WriteFile(h, b.as_ptr(), n, done, null_mut()) }
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_wrong_account_session_and_role() {
        let me = ("S-1-5-21-100", 1);
        for peer in [("S-1-5-21-101", 1), (me.0, 2), ("", 1)] {
            assert_eq!(
                authorize(me, peer).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert!(name(r"other\role").is_err());
    }

    #[test]
    fn private_pipe_reconnects_and_excludes_a_second_listener() {
        let role = format!("test-{}", std::process::id());
        let listener = Listener::bind(&role).unwrap();
        assert!(Listener::bind(&role).is_err());
        assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        for _ in 0..2 {
            let (mut client, pid) = connect(&role).unwrap();
            assert_eq!(pid, std::process::id());
            let mut server = listener.accept().unwrap();
            client.write_all(b"ping").unwrap();
            let mut buf = [0; 4];
            server.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"ping");
            server.write_all(b"pong").unwrap();
            client.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"pong");
        }
        drop(listener);
        assert!(Listener::bind(&role).is_ok());
    }
}
