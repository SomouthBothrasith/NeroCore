//! Only this worker touches the monitoring socket. Never replay mutations on reconnect.
use super::*;
use nerocore_ipc::{Request, local::query};
use std::{
    process::Stdio,
    sync::mpsc::{self, Receiver, SyncSender},
};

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
    Stop,
    Start,
}
pub enum Message {
    Sample(Box<Status>),
    Config(Box<Config>),
    History(HistoryPage),
    Audit(HistoryPage),
    Scan(ProcessList),
    Budget(nerocore_ipc::Target, nerocore_engine::budget::Report),
    Result(Result<Response, String>),
    Offline(String),
    Notice(String),
}
pub struct Client {
    pub jobs: SyncSender<Job>,
    pub replies: Receiver<Message>,
}

/// Launch the daemon installed next to this executable, detached from the GUI.
pub fn start_daemon(dir: &Path) -> Result<(), String> {
    if matches!(query(dir, Request::Status), Ok(Response::Status(_))) {
        return Ok(());
    }
    let mut cmd = nerocore_platform::background("nerocore-daemon").map_err(|e| e.to_string())?;
    let exe = PathBuf::from(cmd.get_program());
    let mut child = cmd
        .env_clear_gpu_choice()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not launch {} ({e})", exe.display()))?;
    // Reap the child in the background so it never lingers as a zombie of the GUI.
    std::thread::spawn(move || child.wait());
    Ok(())
}

impl Client {
    pub fn new(ctx: egui::Context, dir: PathBuf) -> Self {
        let (jobs, rx) = mpsc::sync_channel(4);
        let (tx, replies) = mpsc::sync_channel(12);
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
            let mut refresh = true;
            let mut scan = Instant::now();
            let mut history = scan;
            let mut low = false;
            let (mut config, mut journal, mut audit) = (None, None, None);
            loop {
                match query(&dir, Request::Status) {
                    Ok(Response::Status(s)) => {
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
                    _ => {
                        if (last.take().is_some() || refresh)
                            && !send(Message::Offline(
                                "Daemon unavailable. Retrying automatically.".into(),
                            ))
                        {
                            return;
                        }
                        refresh = false;
                    }
                }
                if dirty.replace(false) {
                    ctx.request_repaint();
                }
                let delay = Duration::from_secs(if low { 5 } else { 2 });
                let reply = match rx.recv_timeout(delay) {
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
                    Ok(Job::Start) => match start_daemon(&dir) {
                        Ok(()) => {
                            // Give the new daemon a moment to bind before the next poll.
                            std::thread::sleep(Duration::from_millis(500));
                            Message::Notice("Starting monitoring…".into())
                        }
                        Err(e) => Message::Result(Err(e)),
                    },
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
        Self { jobs, replies }
    }
}
