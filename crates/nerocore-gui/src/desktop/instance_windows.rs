//! Private GUI control roles use the same ACL and peer checks as the daemon.
use nerocore_platform::windows::pipe;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
pub const DASHBOARD: &str = "dashboard";
pub const AGENT: &str = "agent";

pub struct Instance {
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn line(stream: &mut pipe::Stream) -> io::Result<String> {
    let mut s = String::new();
    BufReader::new(stream.take(256)).read_line(&mut s)?;
    Ok(s.trim().to_owned())
}
pub fn acquire(
    _: &Path,
    name: &str,
    handler: impl Fn(&str) -> String + Send + 'static,
) -> io::Result<Option<Instance>> {
    let listener = match pipe::Listener::bind(name) {
        Ok(l) => l,
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied
                && send(Path::new(""), name, "ping").is_ok() =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let done = Arc::new(AtomicBool::new(false));
    let stop = done.clone();
    let thread = std::thread::Builder::new()
        .name(format!("{name}-commands"))
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok(mut stream) => {
                        if let Ok(cmd) = line(&mut stream) {
                            let _ = writeln!(stream, "{}", handler(&cmd));
                        }
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(75)),
                }
            }
        })?;
    Ok(Some(Instance {
        done,
        thread: Some(thread),
    }))
}
pub fn send(_: &Path, name: &str, cmd: &str) -> io::Result<String> {
    let (mut s, _) = pipe::connect(name)?;
    writeln!(s, "{cmd}")?;
    line(&mut s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_role_is_exclusive_and_can_reopen() {
        let name = format!("test-gui-{}", std::process::id());
        let dir = Path::new("");
        for _ in 0..2 {
            let held = acquire(dir, &name, |c| format!("got {c}"))
                .unwrap()
                .unwrap();
            assert!(acquire(dir, &name, |_| String::new()).unwrap().is_none());
            assert_eq!(send(dir, &name, "status").unwrap(), "got status");
            drop(held);
            assert!(send(dir, &name, "status").is_err());
        }
    }
}
