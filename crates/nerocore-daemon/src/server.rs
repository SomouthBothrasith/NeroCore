use crate::monitor::Shared;
use nerocore_engine::{config::Monitor, metrics::Metric};
#[cfg(unix)]
use nerocore_ipc::local::short_of_resources;
use nerocore_ipc::local::{Stream, set_timeout};
use nerocore_ipc::{
    KillerStatus, Operation, ProcessList, Request, Response, Status, confirm_stop, local::Endpoint,
    receive, refuse, send_response,
};
use nerocore_platform::native::now;
use std::{
    io,
    net::Shutdown,
    sync::{Arc, Mutex, atomic::Ordering},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// For a whole request, however it is cut up. A client that sends slowly must
/// not keep others from pausing.
const REQUEST_TIME: Duration = Duration::from_secs(2);
/// For a whole answer, which can have several megabytes.
const ANSWER_TIME: Duration = Duration::from_secs(10);

/// A connection that has to be done at a certain time.
struct Timed<'a> {
    stream: &'a mut Stream,
    until: Instant,
}

impl<'a> Timed<'a> {
    fn new(stream: &'a mut Stream, time: Duration) -> Self {
        Self {
            stream,
            until: Instant::now() + time,
        }
    }

    fn limit(&mut self) -> io::Result<()> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // The limit for one step stays, so that a client that does not read
        // is still noticed early.
        set_timeout(self.stream, left.min(REQUEST_TIME))
    }
}

impl io::Read for Timed<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.limit()?;
        self.stream.read(buffer)
    }
}

impl io::Write for Timed<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.limit()?;
        self.stream.write(buffer)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn answer(stream: &mut Stream, response: &Response) -> io::Result<()> {
    send_response(Timed::new(stream, ANSWER_TIME), response)
}

/// Before trying again when a connection could not be accepted.
#[cfg(unix)]
const BUSY_WAIT: Duration = Duration::from_millis(100);
/// Before looking again for a free place for the next client.
const FULL_WAIT: Duration = Duration::from_millis(20);
const MAX_CLIENTS: usize = 6;
// Leave capacity for short requests, including a pause or shutdown
// while another client is still sending its request.
const MAX_SUBSCRIPTIONS: usize = MAX_CLIENTS - 2;

#[derive(Clone)]
pub struct Service {
    control: crate::control::Handle,
    shared: Shared,
    subscriptions: Arc<[Mutex<()>; MAX_SUBSCRIPTIONS]>,
    started: Duration,
    fallback: bool,
    normal_ms: u64,
    scan_ms: u64,
}

impl Service {
    pub fn new(
        control: crate::control::Handle,
        shared: Shared,
        m: &Monitor,
        fallback: bool,
    ) -> Self {
        Self {
            control,
            shared,
            started: now(),
            subscriptions: Arc::default(),
            fallback,
            normal_ms: m.normal_interval_ms,
            scan_ms: m.process_interval_ms,
        }
    }

    fn status(&self) -> io::Result<Status> {
        let at = now();
        let batch = self
            .shared
            .processes
            .lock()
            .map_err(|_| io::Error::other("scanner unavailable"))?
            .clone();
        let fresh = batch.error.is_none()
            && batch
                .at
                .is_some_and(|t| at.saturating_sub(t) <= Duration::from_millis(self.scan_ms * 2));
        let (contributors, largest) = if fresh {
            (batch.contributors.clone(), batch.largest.clone())
        } else {
            Default::default()
        };
        let state = self
            .shared
            .state
            .lock()
            .map_err(|_| io::Error::other("sampler unavailable"))?;
        let latest = state.history.back().copied();
        let current = latest.is_some_and(|s| {
            s.current(at, Duration::from_millis(self.normal_ms * 2))
                .is_ok()
        });
        Ok(Status {
            pressure: if current {
                state.pressure.clone()
            } else {
                None
            },
            forecast: if current {
                state.forecast
            } else {
                Default::default()
            },
            contributors,
            largest,
            pid: std::process::id(),
            sequence: state.sequence,
            uptime: at.saturating_sub(self.started),
            sample_age: latest.map(|s| at.saturating_sub(s.collected_at)),
            latest,
            collection_error: state.error,
            config_fallback: self.fallback,
            native_pressure_events: state.native_events,
            process_count: batch.rows.len(),
            process_age: batch.at.map(|t| at.saturating_sub(t)),
            scan_error: batch.error,
            truncated: batch.truncated,
            interval_ms: self.normal_ms,
            scan_interval_ms: self.scan_ms,
            guard: self
                .shared
                .guard
                .lock()
                .map_err(|_| io::Error::other("guard state unavailable"))?
                .clone(),
            killers: KillerStatus {
                tools: batch.killers.clone(),
                kernel_kills: state.kernel_kills.0,
                last_kernel_kill: state.kernel_kills.1,
            },
        })
    }

    fn handle(&self, mut stream: Stream) -> io::Result<()> {
        let (version, request) = match receive(Timed::new(&mut stream, REQUEST_TIME)) {
            Ok(r) => r,
            Err(e) => return refuse(Timed::new(&mut stream, ANSWER_TIME), &e),
        };
        match request {
            Request::Control(op) => {
                // Saving can wait for a slow disk, most of all when memory is
                // short. The guard must not go on meanwhile.
                let pause = matches!(*op, Operation::Pause { paused: true, .. });
                let hold = || {
                    if pause
                        && let Ok(mut plan) = self.shared.guard_plan.lock()
                        && let Some(plan) = plan.as_mut()
                    {
                        plan.paused = true;
                    }
                };
                hold();
                let result = self
                    .control
                    .lock()
                    .map_err(|_| "recovery unavailable".to_string())
                    .and_then(|mut c| {
                        // The recovery worker may have published the old
                        // settings while this request waited for the lock.
                        hold();
                        c.handle(&self.shared, *op)
                    })
                    .unwrap_or_else(Response::Error);
                answer(&mut stream, &result)
            }
            Request::History => answer(&mut stream, &Response::History(self.shared.journal.get()?)),
            Request::Memory => {
                let report = match nerocore_platform::native::memory_report() {
                    Ok(report) => Metric::Value(Box::new(report)),
                    Err(reason) => Metric::Missing(reason),
                };
                answer(&mut stream, &Response::Memory(report))
            }
            Request::Status => answer(&mut stream, &Response::Status(Box::new(self.status()?))),
            Request::Processes => {
                let batch = self
                    .shared
                    .processes
                    .lock()
                    .map_err(|_| io::Error::other("scanner unavailable"))?
                    .clone();
                let list = ProcessList {
                    budgets: batch.budgets.clone(),
                    rows: batch.rows.clone(),
                    apps: batch.apps.clone(),
                    findings: batch.findings.clone(),
                    age: batch.at.map(|at| now().saturating_sub(at)),
                    truncated: batch.truncated,
                    error: batch.error,
                };
                answer(&mut stream, &Response::Processes(list))
            }
            Request::Subscribe => {
                // Nonblocking permits, automatically returned on disconnect or error.
                let Some(_slot) = self.subscriptions.iter().find_map(|s| s.try_lock().ok()) else {
                    return answer(
                        &mut stream,
                        &Response::Error(
                            "subscription limit reached; close another monitor and retry".into(),
                        ),
                    );
                };
                while !self.shared.stop.load(Ordering::Relaxed) {
                    let status = self.status()?;
                    let sent = status.sequence;
                    answer(&mut stream, &Response::Status(Box::new(status)))?;

                    // A new sample may already have arrived during the write.
                    // Never keep the state lock during socket I/O.
                    let state = self
                        .shared
                        .state
                        .lock()
                        .map_err(|_| io::Error::other("sampler unavailable"))?;
                    let _updated = self
                        .shared
                        .published
                        .wait_while(state, |s| {
                            s.sequence == sent && !self.shared.stop.load(Ordering::Relaxed)
                        })
                        .map_err(|_| io::Error::other("sampler unavailable"))?;
                }
                Ok(())
            }
            Request::Stop => {
                confirm_stop(Timed::new(&mut stream, ANSWER_TIME), version)?;
                self.shared.stop.store(true, Ordering::Relaxed);
                Ok(())
            }
        }
    }

    pub fn serve(self, endpoint: &Endpoint) -> io::Result<()> {
        let mut workers: Vec<(Stream, JoinHandle<()>)> = Vec::new();
        let result = loop {
            if self.shared.stop.load(Ordering::Relaxed) {
                break Ok(());
            }
            #[cfg(unix)]
            let ready = match endpoint.wait_readable(Duration::from_millis(250)) {
                Ok(ready) => ready,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if short_of_resources(&e) => {
                    thread::sleep(BUSY_WAIT);
                    continue;
                }
                Err(e) => break Err(e),
            };
            // Release finished workers' sockets even on an idle timeout.
            workers.retain(|(_, w)| !w.is_finished());
            #[cfg(unix)]
            if !ready || self.shared.stop.load(Ordering::Relaxed) {
                continue;
            }
            if workers.len() >= MAX_CLIENTS {
                // The next client waits until one is done. It can be a pause,
                // which must not be turned away.
                thread::sleep(FULL_WAIT);
                continue;
            }
            match endpoint.accept() {
                Ok(client) => {
                    let service = self.clone();
                    let Ok(control) = client.try_clone() else {
                        continue;
                    };
                    if let Ok(handle) =
                        thread::Builder::new()
                            .name("ipc-client".into())
                            .spawn(move || {
                                // Disconnects, malformed input and timeouts affect only this session.
                                let _ = service.handle(client);
                            })
                    {
                        workers.push((control, handle));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    #[cfg(windows)]
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::PermissionDenied
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    continue;
                }
                #[cfg(unix)]
                Err(e) if short_of_resources(&e) => thread::sleep(BUSY_WAIT),
                Err(e) => break Err(e),
            }
        };
        // Synchronize with the predicate check so a subscriber cannot miss
        // shutdown even if no further sample is published.
        {
            let _state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.stop.store(true, Ordering::Relaxed);
            self.shared.published.notify_all();
        }
        for (stream, handle) in workers {
            let _ = stream.shutdown(Shutdown::Both);
            let _ = handle.join();
        }
        result
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nerocore_engine::config::Config;
    use nerocore_ipc::{Operation, read_response, send_request};
    use nerocore_platform::storage::Paths;
    use std::{io::Write, os::unix::net::UnixStream, time::Instant};

    fn service(dir: &std::path::Path) -> Service {
        let paths = Paths {
            config: dir.join("config.toml"),
            logs: dir.join("logs"),
            history: dir.join("history"),
            incidents: dir.join("incidents"),
            runtime: dir.join("run"),
        };
        let config = Config::default();
        let control = crate::control::Controller::native(&paths, config.clone());
        Service::new(control, Shared::default(), &config.monitor, false)
    }

    #[test]
    fn a_client_that_sends_slowly_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path());
        let (mut client, server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let sender = thread::spawn(move || {
            let _ = client.write_all(&60_000u32.to_be_bytes());
            for _ in 0..12 {
                // Often enough for a limit that starts again with each byte.
                let _ = client.write_all(b" ");
                thread::sleep(Duration::from_millis(500));
            }
        });
        let start = Instant::now();
        let _ = service.handle(server);
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "{:?}",
            start.elapsed()
        );
        sender.join().unwrap();
    }

    #[test]
    fn a_pause_reaches_the_guard_while_the_settings_are_busy() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path());
        let shared = service.shared.clone();
        let plan = |paused| {
            Some(crate::guard::Plan {
                guard: Default::default(),
                paused,
                policy: Default::default(),
            })
        };
        *shared.guard_plan.lock().unwrap() = plan(false);
        // As while the recovery worker waits for a slow disk.
        let control = service.control.clone();
        let busy = control.lock().unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        let worker = thread::spawn(move || service.handle(server));
        let pause = Operation::Pause {
            paused: true,
            confirmed: false,
        };
        send_request(&mut client, Request::Control(Box::new(pause))).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while *shared.guard_plan.lock().unwrap() != plan(true) {
            assert!(Instant::now() < deadline, "the guard still runs");
            thread::sleep(Duration::from_millis(5));
        }
        drop(busy);
        let Response::Rules { automation, .. } = read_response(&mut client).unwrap() else {
            panic!()
        };
        assert!(automation.paused);
        worker.join().unwrap().unwrap();
    }

    /// The settings file is a pipe here, so that reading it blocks like a disk
    /// that does not answer.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pause_holds_when_the_old_settings_are_published_once_more() {
        let dir = tempfile::tempdir().unwrap();
        let service = service(dir.path());
        let shared = service.shared.clone();
        let plan = |paused| {
            Some(crate::guard::Plan {
                guard: Default::default(),
                paused,
                policy: Default::default(),
            })
        };
        let wait = |paused| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while *shared.guard_plan.lock().unwrap() != plan(paused) {
                assert!(Instant::now() < deadline, "the guard still runs");
                thread::sleep(Duration::from_millis(5));
            }
        };
        *shared.guard_plan.lock().unwrap() = plan(false);
        let config = dir.path().join("config.toml");
        let made = std::process::Command::new("mkfifo").arg(&config).status();
        assert!(made.unwrap().success());
        let control = service.control.clone();
        let busy = control.lock().unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        let worker = thread::spawn(move || service.handle(server));
        let pause = Operation::Pause {
            paused: true,
            confirmed: false,
        };
        send_request(&mut client, Request::Control(Box::new(pause))).unwrap();
        wait(true);
        // The recovery worker publishes what it knew before the request.
        *shared.guard_plan.lock().unwrap() = plan(false);
        drop(busy);
        wait(true);
        assert!(!worker.is_finished(), "the settings file did not block");
        // Let it end: this reader sees an empty file, and later ones no pipe.
        let writer = std::fs::OpenOptions::new().write(true).open(&config);
        std::fs::remove_file(&config).unwrap();
        drop(writer);
        let _ = read_response(&mut client);
        let _ = worker.join();
    }
}
