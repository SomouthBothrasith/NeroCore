//! Only this worker touches the monitoring socket. Never replay mutations on reconnect.
use super::*;
use nerocore_ipc::{Request, local::query, other_version};
use nerocore_platform::daemon::Started;
use std::sync::mpsc::{self, Receiver, SyncSender};

/// How long a new daemon may take to answer.
const START_TIME: Duration = Duration::from_secs(10);

/// What tells two history pages apart without keeping a copy. Pages only
/// gain records at the end and lose them at the start, and every change
/// moves an end, a length or a flag.
type Signature = (
    bool,
    bool,
    u64,
    [(usize, Option<Record>, Option<Record>); 2],
);

fn signature(h: &HistoryPage) -> Signature {
    let ends =
        |q: &std::collections::VecDeque<Record>| (q.len(), q.front().copied(), q.back().copied());
    (
        h.enabled,
        h.persistence_error,
        h.dropped,
        [ends(&h.timeline), ends(&h.events)],
    )
}

pub enum Job {
    Action(Operation),
    Refresh,
    /// Ask where all RAM is. Without `soon`, the answer comes with the next
    /// poll, which usually draws a frame anyway.
    Memory {
        soon: bool,
    },
    Stop,
    Start,
    /// Replace the daemon, also one of another version. Confirmed by the user.
    Restart,
}
pub enum Message {
    Sample(Box<Status>),
    Config(Box<Config>),
    History(HistoryPage),
    Audit(HistoryPage),
    Scan(ProcessList),
    Budget(nerocore_ipc::Target, nerocore_engine::budget::Report),
    Result(Result<Response, String>),
    /// When the answer arrived. `None` means that the daemon did not answer.
    Memory(
        Instant,
        Option<Metric<Box<nerocore_engine::breakdown::Report>>>,
    ),
    Records(records::Records),
    Offline(String),
    /// A daemon runs, but it has another version. The text says what to do.
    OtherVersion(String),
    Notice(String),
}
pub struct Client {
    pub jobs: SyncSender<Job>,
    /// The reader of the incident records, which does not use the socket.
    pub records: SyncSender<records::Ask>,
    pub replies: Receiver<Message>,
}

/// Start this installation's daemon, detached from the GUI. It may not answer
/// yet.
pub fn start_daemon(dir: &Path) -> Result<(), String> {
    if let Some(started) = launch(dir)? {
        started.detach();
    }
    Ok(())
}

/// `None` when a daemon runs already.
fn launch(dir: &Path) -> Result<Option<Started>, String> {
    match query(dir, Request::Status) {
        Ok(Response::Status(_)) => return Ok(None),
        // A second daemon could not start beside it.
        Err(e) if other_version(&e).is_some() => return Err(e.to_string()),
        _ => {}
    }
    nerocore_platform::daemon::start(|command| {
        command.env_clear_gpu_choice();
    })
    .map(Some)
    .map_err(|e| e.to_string())
}

/// Start the daemon and wait until it answers, or say why it does not.
fn start_and_wait(dir: &Path) -> Result<(), String> {
    let Some(mut started) = launch(dir)? else {
        return Ok(());
    };
    let deadline = Instant::now() + START_TIME;
    let result = loop {
        if matches!(query(dir, Request::Status), Ok(Response::Status(_))) {
            break Ok(());
        }
        if let Err(e) = started.pid() {
            break Err(e.to_string());
        }
        if Instant::now() >= deadline {
            break Err(
                "Monitoring was started but does not answer. Run 'nerocore doctor' for details."
                    .into(),
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    started.detach();
    result
}

/// Stop the running daemon and start this installation's one.
fn restart_daemon(dir: &Path) -> Result<(), String> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    match nerocore_ipc::stop(dir, Duration::from_secs(10)) {
        // It has stopped by itself since the question was asked.
        Err(e) if !matches!(e.kind(), NotFound | ConnectionRefused) => return Err(refusal(&e)),
        _ => {}
    }
    start_and_wait(dir)?;
    replace_agent(dir);
    Ok(())
}

/// Replace a tray that runs. After an update it is still the old one, which
/// cannot talk to the new daemon.
pub(super) fn replace_agent(dir: &Path) {
    let runs = || instance::send(dir, instance::AGENT, "ping").is_ok();
    if runs() {
        let _ = instance::send(dir, instance::AGENT, "quit");
        let deadline = Instant::now() + Duration::from_secs(3);
        while runs() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        ensure_agent(dir);
    }
}

impl Client {
    pub fn new(ctx: egui::Context, dir: PathBuf, incidents: PathBuf) -> Self {
        let (jobs, rx) = mpsc::sync_channel(4);
        let (tx, replies) = mpsc::sync_channel(12);
        let records = records::watch(ctx.clone(), incidents, dir.clone(), tx.clone());
        std::thread::spawn(move || {
            // Messages are batched: the UI is woken once per poll, and only
            // when something changed, so an idle window draws no frames.
            let dirty = std::cell::Cell::new(false);
            let send = |msg| {
                dirty.set(true);
                tx.send(msg).is_ok()
            };
            let call = |op| query(&dir, Request::Control(Box::new(op)));
            let mut last = None;
            // The version problem that was reported last.
            let mut other = None;
            let mut refresh = true;
            let mut scan = Instant::now();
            let mut history = scan;
            let mut low = false;
            let mut memory = false;
            let (mut config, mut journal, mut audit) = (None, None, None);
            loop {
                match query(&dir, Request::Status) {
                    Ok(Response::Status(s)) => {
                        other = None;
                        let restarted =
                            last.is_none_or(|(pid, seq, _)| pid != s.pid || seq > s.sequence);
                        let stale = !fresh(&s, Duration::ZERO);
                        let switched = last != Some((s.pid, s.sequence, stale));
                        last = Some((s.pid, s.sequence, stale));
                        let interval = s.scan_interval_ms;
                        if (switched || refresh) && !send(Message::Sample(s)) {
                            return;
                        }
                        if refresh || restarted || Instant::now() >= history {
                            if let Ok(Response::Settings(c)) = call(Operation::Settings) {
                                low = c.ui.low_resource;
                                if (refresh || config.as_ref() != Some(&c))
                                    && !send(Message::Config(c.clone()))
                                {
                                    return;
                                }
                                config = Some(c);
                            }
                            if let Ok(Response::History(h)) = query(&dir, Request::History)
                                && (refresh || journal != Some(signature(&h)))
                            {
                                journal = Some(signature(&h));
                                send(Message::History(h));
                            }
                            if let Ok(Response::History(a)) = call(Operation::Audit)
                                && (refresh || audit != Some(signature(&a)))
                            {
                                audit = Some(signature(&a));
                                send(Message::Audit(a));
                            }
                            history = Instant::now() + Duration::from_secs(12);
                        }
                        if refresh || restarted || Instant::now() >= scan {
                            if let Ok(Response::Processes(p)) = query(&dir, Request::Processes) {
                                send(Message::Scan(p));
                            }
                            scan = Instant::now() + Duration::from_millis(interval.max(2000));
                        }
                        refresh = false;
                    }
                    answer => {
                        let now = answer.err().as_ref().and_then(other_version);
                        let changed = std::mem::replace(&mut other, now) != now;
                        if (last.take().is_some() || refresh || changed)
                            && !send(now.map_or_else(
                                || {
                                    Message::Offline(
                                        "Daemon unavailable. Retrying automatically.".into(),
                                    )
                                },
                                |v| Message::OtherVersion(v.to_string()),
                            ))
                        {
                            return;
                        }
                        refresh = false;
                    }
                }
                if std::mem::take(&mut memory) {
                    // Without a daemon, `last` is empty.
                    let answer = match last.map(|_| query(&dir, Request::Memory)) {
                        Some(Ok(Response::Memory(m))) => Some(m),
                        _ => None,
                    };
                    if !send(Message::Memory(Instant::now(), answer)) {
                        return;
                    }
                }
                if dirty.replace(false) {
                    ctx.request_repaint();
                }
                let delay = Duration::from_secs(if low { 5 } else { 2 });
                let until = Instant::now() + delay;
                let job = loop {
                    match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                        Ok(Job::Memory { soon: false }) => memory = true,
                        job => break job,
                    }
                };
                let reply = match job {
                    Ok(Job::Action(Operation::Budget { target })) => match call(Operation::Budget {
                        target: target.clone(),
                    }) {
                        Ok(Response::Budget(report)) => Message::Budget(target, report),
                        other => Message::Result(other.map_err(|e| refusal(&e))),
                    },
                    Ok(Job::Action(op)) => Message::Result(call(op).map_err(|e| refusal(&e))),
                    Ok(Job::Stop) => {
                        Message::Result(query(&dir, Request::Stop).map_err(|e| refusal(&e)))
                    }
                    // The next poll shows that it runs.
                    Ok(Job::Start) => match start_and_wait(&dir) {
                        Ok(()) => {
                            refresh = true;
                            continue;
                        }
                        Err(e) => Message::Result(Err(e)),
                    },
                    Ok(Job::Restart) => match restart_daemon(&dir) {
                        Ok(()) => {
                            refresh = true;
                            continue;
                        }
                        Err(e) => Message::Result(Err(e)),
                    },
                    Ok(Job::Memory { .. }) => {
                        memory = true;
                        continue;
                    }
                    Ok(Job::Refresh) => {
                        refresh = true;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(_) => continue,
                };
                if !send(reply) {
                    return;
                }
                refresh = true;
            }
        });
        Self {
            jobs,
            records,
            replies,
        }
    }
}
