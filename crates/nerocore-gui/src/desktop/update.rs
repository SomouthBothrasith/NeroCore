//! Finishing an update while the daemon of the old version still runs.
use super::*;

/// What the restart button asked so far.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Offer,
    Confirm,
}

impl App {
    /// The buttons beside the message that the daemon has another version.
    pub(super) fn offer_restart(&mut self, ui: &mut egui::Ui, step: Step) {
        if step == Step::Offer {
            if ui.button("Restart monitoring").clicked() {
                self.update = Some(Step::Confirm);
            }
            return;
        }
        ui.label("Monitoring stops for a few seconds. Settings and history are kept.");
        if ui.button("Restart now").clicked() {
            self.update = Some(Step::Offer);
            self.notify("Restarting monitoring…", false);
            self.act(Job::Restart);
        }
        if ui.button("Cancel").clicked() {
            self.update = Some(Step::Offer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{check_glyphs, click, frame, harness, loaded, painted, status};

    const SIZE: [f32; 2] = [1120., 764.];
    const UPDATED: &str = "NeroCore was updated. Restart monitoring to finish.";

    #[test]
    fn a_daemon_of_another_version_is_restarted_only_after_confirmation() {
        let (mut app, tx, jobs) = harness();
        let ctx = egui::Context::default();
        style(&ctx);
        loaded(&tx, 10);
        tx.send(Message::OtherVersion(UPDATED.into())).unwrap();
        let text = |app: &mut App| {
            let output = frame(&ctx, app, SIZE, vec![]);
            let text = painted(&output);
            check_glyphs(&ctx, &text);
            text
        };
        let press = |app: &mut App, label: &str| {
            let output = frame(&ctx, app, SIZE, vec![]);
            click(&ctx, app, &output, SIZE, label);
        };
        let restarts = || {
            jobs.try_iter()
                .filter(|j| matches!(j, Job::Restart | Job::Start | Job::Stop))
                .count()
        };
        for page in 0..5 {
            app.page = page;
            let text = text(&mut app);
            assert!(text.contains(UPDATED) && text.contains("Restart monitoring"));
            assert!(!text.contains("Start monitoring"), "{text}");
        }
        app.page = 4;
        assert!(!app.online());
        press(&mut app, "Restart monitoring");
        assert!(text(&mut app).contains("Settings and history are kept"));
        assert_eq!(restarts(), 0, "nothing before confirmation");
        press(&mut app, "Cancel");
        assert!(!text(&mut app).contains("Restart now"));
        // A repeated report does not take the question away.
        press(&mut app, "Restart monitoring");
        tx.send(Message::OtherVersion(UPDATED.into())).unwrap();
        text(&mut app);
        press(&mut app, "Restart now");
        assert_eq!(restarts(), 1);

        // The question belongs to that daemon only.
        press(&mut app, "Restart monitoring");
        tx.send(Message::Offline("Daemon unavailable.".into()))
            .unwrap();
        let offline = text(&mut app);
        assert!(offline.contains("Start monitoring") && !offline.contains("Restart now"));
        tx.send(Message::Sample(Box::new(status(2, 1)))).unwrap();
        assert!(!text(&mut app).contains("monitoring to finish"));
        assert!(app.online());
    }

    #[cfg(unix)]
    #[test]
    fn only_a_tray_that_runs_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("runtime");
        client::replace_agent(&dir);
        assert!(!dir.exists());
        let (tx, rx) = mpsc::channel();
        let agent = instance::acquire(&dir, instance::AGENT, move |command| {
            tx.send(command.to_owned()).unwrap();
            "ok".into()
        })
        .unwrap();
        // Ends when it is asked to, as the tray does.
        let tray = std::thread::spawn(move || {
            let commands: Vec<_> = rx.iter().take_while(|c| c != "quit").collect();
            drop(agent);
            commands
        });
        // No program lies beside this test that could take its place.
        client::replace_agent(&dir);
        assert_eq!(tray.join().unwrap(), ["ping"]);
        assert!(instance::send(&dir, instance::AGENT, "ping").is_err());
    }

    /// The worker against a daemon that answers like 0.2.0.
    #[cfg(unix)]
    #[test]
    fn the_worker_recognizes_the_old_daemon_and_stops_it_on_request() {
        use std::io::{Read, Write};
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("runtime");
        let endpoint = nerocore_ipc::local::Endpoint::bind(&dir).unwrap();
        let client = Client::new(egui::Context::default(), dir.clone(), dir.join("none"));
        let deadline = Instant::now() + Duration::from_secs(20);
        let answer = || {
            assert!(Instant::now() < deadline, "timed out");
            if !endpoint.wait_readable(Duration::from_millis(20)).unwrap() {
                return None;
            }
            let mut s = endpoint.accept().unwrap();
            let mut size = [0; 4];
            s.read_exact(&mut size).unwrap();
            let mut data = vec![0; u32::from_be_bytes(size) as usize];
            s.read_exact(&mut data).unwrap();
            let request = String::from_utf8(data).unwrap();
            let answer = if request == r#"{"version":8,"message":"stop"}"# {
                r#"{"version":8,"message":"stopping"}"#
            } else {
                r#"{"version":8,"message":{"error":"unsupported IPC version"}}"#
            };
            s.write_all(&(answer.len() as u32).to_be_bytes()).unwrap();
            s.write_all(answer.as_bytes()).unwrap();
            Some(request)
        };
        let mut told = Vec::new();
        while told.is_empty() {
            answer();
            // The reader of the incident records reports on its own.
            let messages = client.replies.try_iter();
            told.extend(messages.filter(|m| !matches!(m, Message::Records(_))));
        }
        assert!(matches!(&told[..], [Message::OtherVersion(s)] if s == UPDATED));

        // Starting must not put a second daemon beside it.
        client.jobs.send(Job::Start).unwrap();
        let refused = loop {
            assert!(answer().is_none_or(|r| !r.contains("stop")));
            if let Some(Message::Result(r)) = client.replies.try_iter().next() {
                break r;
            }
        };
        assert_eq!(refused, Err(UPDATED.into()));

        client.jobs.send(Job::Restart).unwrap();
        while answer().is_none_or(|r| r != r#"{"version":8,"message":"stop"}"#) {}
        drop(endpoint);
        // There is no daemon beside this test that could start.
        let result = loop {
            match client
                .replies
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
            {
                Message::Result(r) => break r,
                Message::Notice(s) => panic!("{s}"),
                _ => {}
            }
        };
        assert!(result.unwrap_err().contains("could not launch"));
    }
}
