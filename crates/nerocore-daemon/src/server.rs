use crate::monitor::Shared;
use nerocore_engine::{config::Monitor, metrics::Metric};
use nerocore_ipc::local::Stream;
#[cfg(unix)]
use nerocore_ipc::local::short_of_resources;
use nerocore_ipc::{
    KillerStatus, ProcessList, Request, Response, Status, confirm_stop, local::Endpoint, receive,
    refuse, send_response,
};
use nerocore_platform::native::now;
use std::{
    io,
    net::Shutdown,
    sync::{Arc, Mutex, atomic::Ordering},
    thread::{self, JoinHandle},
    time::Duration,
};

/// Before trying again when a connection could not be accepted.
#[cfg(unix)]
const BUSY_WAIT: Duration = Duration::from_millis(100);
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
        let (version, request) = match receive(&mut stream) {
            Ok(r) => r,
            Err(e) => return refuse(stream, &e),
        };
        match request {
            Request::Control(op) => {
                let result = self
                    .control
                    .lock()
                    .map_err(|_| "recovery unavailable".to_string())
                    .and_then(|mut c| c.handle(&self.shared, *op))
                    .unwrap_or_else(Response::Error);
                send_response(stream, &result)
            }
            Request::History => {
                send_response(stream, &Response::History(self.shared.journal.get()?))
            }
            Request::Memory => {
                let report = match nerocore_platform::native::memory_report() {
                    Ok(report) => Metric::Value(Box::new(report)),
                    Err(reason) => Metric::Missing(reason),
                };
                send_response(stream, &Response::Memory(report))
            }
            Request::Status => send_response(stream, &Response::Status(Box::new(self.status()?))),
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
                send_response(stream, &Response::Processes(list))
            }
            Request::Subscribe => {
                // Nonblocking permits, automatically returned on disconnect or error.
                let Some(_slot) = self.subscriptions.iter().find_map(|s| s.try_lock().ok()) else {
                    return send_response(
                        stream,
                        &Response::Error(
                            "subscription limit reached; close another monitor and retry".into(),
                        ),
                    );
                };
                while !self.shared.stop.load(Ordering::Relaxed) {
                    let status = self.status()?;
                    let sent = status.sequence;
                    send_response(&mut stream, &Response::Status(Box::new(status)))?;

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
                confirm_stop(stream, version)?;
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
            match endpoint.accept() {
                Ok(client) => {
                    if workers.len() >= MAX_CLIENTS {
                        continue;
                    }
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
