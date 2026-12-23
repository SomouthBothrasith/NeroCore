//! A stand-in for the daemon with made-up apps, for pictures of the window.
//! It measures nothing and acts on nothing. Use temporary folders and a
//! session of its own, never the socket of a real daemon:
//!
//! ```sh
//! stage "$XDG_RUNTIME_DIR/nerocore" "$XDG_STATE_HOME/nerocore/incidents" &
//! echo critical >"$XDG_RUNTIME_DIR/nerocore/scene"
//! ```
//!
//! The scene is `normal`, `elevated`, `high`, `critical` or `emergency`, and
//! can change at any time. `light`, `guard`, `rules` and `record` may
//! follow it, for the light theme, a freeze guard that is on, automatic recovery
//! with rules and the record of a shortage that ended with a restart.
#[cfg(not(unix))]
fn main() {}

#[cfg(unix)]
fn main() {
    stage::run();
}

#[cfg(unix)]
mod stage {
    use nerocore_engine::{
        apps::{App, AppList},
        breakdown::{Figures, RamFolder, RamFolders, Report, breakdown},
        config::{Config, Theme},
        growth::GrowthFinding,
        incidents::{self, Cause, Line},
        metrics::{Metric, Sample, Unavailable},
        pressure::{Assessment, Confidence, Level},
        rules::Action,
        snapshot::{ProcessIdentity, ProcessMetrics, ProcessSnapshot, SystemMetrics},
    };
    use nerocore_ipc::{
        Event, HistoryPage, KillerStatus, Operation, Outcome, ProcessList, Record, Request,
        Response, Status, local::Endpoint, read_request, send_response,
    };
    use std::{
        fs,
        path::{Path, PathBuf},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    const TOTAL: u64 = 16 << 30;
    const MIB: u64 = 1 << 20;

    /// Name, processes, app memory, swap and file cache in MiB.
    const APPS: [(&str, u32, u64, u64, u64); 9] = [
        ("Web Browser", 14, 3412, 210, 640),
        ("Code Editor", 8, 1874, 120, 380),
        ("Photo Studio", 2, 964, 0, 510),
        ("desktop-shell", 1, 410, 30, 90),
        ("Music Player", 3, 402, 44, 70),
        ("Chat", 5, 356, 12, 60),
        ("Notes", 1, 142, 0, 24),
        ("Terminal", 4, 96, 0, 31),
        ("file-manager", 1, 78, 8, 40),
    ];

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    struct Scene {
        level: Level,
        available: u64,
        light: bool,
        guard: bool,
        rules: bool,
    }

    impl Scene {
        fn read(file: &Path) -> Self {
            let text = fs::read_to_string(file).unwrap_or_default();
            let has = |word| text.split_whitespace().any(|w| w == word);
            let (level, mib) = if has("emergency") {
                (Level::Emergency, 118)
            } else if has("critical") {
                (Level::Critical, 612)
            } else if has("high") {
                (Level::High, 1510)
            } else if has("elevated") {
                (Level::Elevated, 3280)
            } else {
                (Level::Normal, 7987)
            };
            Self {
                level,
                available: mib * MIB,
                light: has("light"),
                guard: has("guard"),
                rules: has("rules"),
            }
        }

        fn config(&self, saved: &Config) -> Config {
            let mut c = saved.clone();
            if self.light {
                c.ui.theme = Theme::Light;
            }
            if self.guard {
                c.guard.enabled = true;
                c.guard.dry_run = false;
            }
            if self.rules {
                c.automation.enabled = true;
                c.automation.dry_run = false;
                c.policy = Config::parse(
                    "version=1\n[policy]\nprotected=['/usr/bin/code-editor']\n[[policy.rules]]\nname='web-browser'\nexecutables=['/usr/bin/web-browser']\nsoft_mib=4096\nactions=['close']\n[[policy.rules]]\nname='photo-studio'\nexecutables=['/usr/bin/photo-studio']\nhard_mib=2048",
                )
                .unwrap()
                .policy;
            }
            c
        }

        fn status(&self, started: Instant, sequence: u64) -> Status {
            let used = TOTAL - self.available;
            let v = Metric::Value;
            let growth = if self.level == Level::Normal {
                0.3
            } else {
                18.4
            };
            let data = SystemMetrics {
                physical_total_bytes: v(TOTAL),
                used_bytes: v(used),
                available_bytes: v(self.available),
                utilization_bps: Metric::Value((used * 10_000 / TOTAL) as u16),
                swap_total_bytes: v(4 << 30),
                swap_used_bytes: v(614 * MIB),
                growth_bytes_per_second: Metric::Value((growth * MIB as f64) as i64),
                oom_kills_total: v(0),
                ..Default::default()
            };
            let reason = match self.level {
                Level::Normal => "No sustained shortage or paging stress.",
                Level::Elevated => "Elevated utilization with remaining RAM headroom.",
                Level::High => "High utilization with limited RAM headroom.",
                Level::Critical => "Available RAM is within the critical reserve.",
                Level::Emergency => "Exhausted headroom with corroborating pressure.",
            };
            let mut guard = nerocore_ipc::GuardStatus {
                enabled: self.guard,
                swap_percent: 10,
                ..Default::default()
            };
            if self.guard {
                guard.term_bytes = Some(655 * MIB);
                guard.kill_bytes = Some(328 * MIB);
            }
            Status {
                pressure: Some(Assessment {
                    level: self.level,
                    confidence: Confidence::High,
                    reason: reason.into(),
                    changed: false,
                    suggestion: self.level.suggestion().into(),
                }),
                forecast: Default::default(),
                contributors: Vec::new(),
                largest: Vec::new(),
                pid: 2412,
                sequence,
                uptime: Duration::from_secs(7260) + started.elapsed(),
                latest: Some(Sample {
                    collected_at: started.elapsed(),
                    data,
                }),
                sample_age: Some(Duration::from_millis(200)),
                collection_error: None,
                config_fallback: false,
                native_pressure_events: true,
                process_count: 214,
                process_age: Some(Duration::from_secs(2)),
                scan_error: None,
                truncated: false,
                interval_ms: 2000,
                scan_interval_ms: 15_000,
                guard,
                killers: KillerStatus {
                    tools: Metric::Value(Vec::new()),
                    kernel_kills: v(0),
                    last_kernel_kill: None,
                },
            }
        }

        fn memory(&self) -> Box<Report> {
            let v = |mib: u64| Metric::Value(mib * MIB);
            // Apps take what the shortage leaves of cache and free RAM.
            let left = self.available / MIB;
            let free = left * 23 / 100;
            let kernel = left * 8 / 100;
            let files = left - free - kernel;
            let mem = Figures {
                mem_total: TOTAL,
                anon_pages: v(16_384 - left - 1936),
                cached: v(files + 512 + 480),
                buffers: v(32),
                shmem: v(512),
                s_reclaimable: v(kernel),
                s_unreclaim: v(300),
                kernel_stack: v(40),
                page_tables: v(70),
                sec_page_tables: v(0),
                percpu: v(0),
                zswap: v(205),
                zram: v(0),
                mem_free: v(free),
                mem_available: v(left),
                free_lists: v(0),
                graphics: v(180),
                hugetlb: v(0),
            };
            let folder = |path: &str, mib: u64| RamFolder {
                path: path.into(),
                bytes: mib * MIB,
            };
            Box::new(Report {
                memory: breakdown(&mem),
                folders: Metric::Value(RamFolders {
                    largest: vec![folder("/tmp", 310), folder("/dev/shm", 140)],
                    omitted: 0,
                    unchecked: 0,
                }),
            })
        }

        fn scan(&self) -> ProcessList {
            let grown = 8397u64.saturating_sub(self.available / MIB).max(410) - 410;
            let mut apps = AppList::default();
            let mut rows: Vec<ProcessSnapshot> = Vec::new();
            let mut findings = Vec::new();
            for (n, (name, count, mib, swap, cache)) in APPS.into_iter().enumerate() {
                let mib = if n == 0 { mib + grown } else { mib };
                let program = name.to_lowercase().replace(' ', "-");
                let own = !name.contains('-');
                let unit = apps.apps.len() as u32;
                // The rest is added up from its processes, as in real scans.
                if own {
                    apps.apps.push(App {
                        unit: Some(format!("app-org.example.{program}.scope")),
                        app_bytes: Metric::Value(mib * MIB),
                        cache_bytes: Metric::Value(cache * MIB),
                        swap_bytes: Metric::Value(swap * MIB),
                        ..Default::default()
                    });
                }
                for i in 0..count {
                    let mut m = ProcessMetrics::new(4100 + n as u32 * 100 + i * 3);
                    m.start_ticks = Metric::Value(5000 + u64::from(m.pid));
                    m.name = Metric::Value(name.into());
                    m.executable = Metric::Value(format!("/usr/bin/{program}").into());
                    let part = 2 * u64::from(count - i) * mib / u64::from(count * (count + 1));
                    m.resident_bytes = Metric::Value(part * MIB);
                    m.private_bytes = Metric::Value(part * MIB * 4 / 5);
                    m.virtual_bytes = Metric::Value(part * MIB * 9);
                    m.swap_bytes = Metric::Value(swap * MIB / u64::from(count));
                    m.cpu_bps = Metric::Value(if i == 0 { 90 + n as u32 * 37 } else { 4 });
                    m.owner_id = Metric::Value("1000".into());
                    let growing = n == 0 && i == 0 && grown > 0;
                    m.growth_bytes_per_second = Metric::Value(if growing { 9 << 20 } else { 0 });
                    m.app = if own {
                        Metric::Value(unit)
                    } else {
                        Metric::Missing(Unavailable::Unsupported)
                    };
                    if growing && let Ok(identity) = m.identity() {
                        findings.push(GrowthFinding {
                            identity,
                            score: 80,
                            from_bytes: part * MIB / 3,
                            to_bytes: part * MIB,
                            elapsed_ms: 600_000,
                            explanation: "Grew steadily for 10 minutes".into(),
                        });
                    }
                    rows.push(Sample {
                        collected_at: Duration::ZERO,
                        data: m,
                    });
                }
            }
            apps.finish(&mut rows);
            ProcessList {
                budgets: Vec::new(),
                findings,
                rows,
                apps,
                age: Some(Duration::from_secs(2)),
                truncated: false,
                error: None,
            }
        }

        /// A day with one shortage in the last hour.
        fn history(&self) -> HistoryPage {
            let end = now();
            let mut page = HistoryPage {
                enabled: true,
                ..Default::default()
            };
            for ago in (0..24 * 60).rev() {
                let t = ago as f64;
                let short = (32..38).contains(&ago);
                let mut used = 47. + 5. * (t / 47.).sin() + 3. * (t / 13.).cos();
                if (30..42).contains(&ago) {
                    used = 94. - (t - 35.).abs() * 4.;
                }
                if ago < 6 && self.level > Level::Normal {
                    let now = 100. - self.available as f64 * 100. / TOTAL as f64;
                    used = now - t * (now - 60.) / 6.;
                }
                let level = match () {
                    () if short => Level::High,
                    () if ago < 2 => self.level,
                    () if used > 75. => Level::Elevated,
                    () => Level::Normal,
                };
                page.timeline.push_back(Record {
                    unix_seconds: end - ago * 60,
                    event: Event::Observation,
                    level,
                    before_bytes: None,
                    available_bytes: Some(((100. - used) / 100. * TOTAL as f64) as u64),
                    utilization_bps: Some((used * 100.) as u16),
                });
            }
            page.events.push_back(Record {
                unix_seconds: end - 36 * 60,
                event: Event::Growth {
                    identity: ProcessIdentity {
                        pid: 4100,
                        start_ticks: 9100,
                    },
                    score: 80,
                    from_bytes: 700 * MIB,
                    to_bytes: 2900 * MIB,
                    elapsed_ms: 600_000,
                },
                level: Level::High,
                before_bytes: None,
                available_bytes: Some(1400 * MIB),
                utilization_bps: Some(9100),
            });
            page
        }

        fn audit(&self) -> HistoryPage {
            let mut page = HistoryPage::default();
            if self.guard {
                page.events.push_back(Record {
                    unix_seconds: now() - 35 * 60,
                    event: Event::Recovery {
                        target: ProcessIdentity {
                            pid: 4100,
                            start_ticks: 9100,
                        },
                        action: Some(Action::Close),
                        outcome: Outcome::Rechecked,
                    },
                    level: Level::Critical,
                    before_bytes: Some(540 * MIB),
                    available_bytes: Some(3100 * MIB),
                    utilization_bps: None,
                });
            }
            page
        }
    }

    /// The PC restarted during a shortage yesterday.
    fn record(dir: &Path) {
        let v = Metric::Value;
        let id = now() - 20 * 3600;
        let mut lines = vec![Line::Start(incidents::Start {
            format: incidents::FORMAT,
            unix_seconds: id,
            cause: Cause::Pressure,
            boot_id: Some("another-boot".into()),
            daemon: env!("CARGO_PKG_VERSION").into(),
            total_bytes: v(TOTAL),
            swap_total_bytes: v(4 << 30),
        })];
        for i in 0..40 {
            lines.push(Line::Sample(incidents::Sample {
                unix_seconds: id + i * 5,
                level: if i < 24 {
                    Level::High
                } else {
                    Level::Emergency
                },
                available_bytes: v((1620 - i * 35 - (i % 5) * 9) * MIB),
                swap_used_bytes: v((400 + i * 80) * MIB),
                shared_bytes: v(300 * MIB),
            }));
        }
        let usage = |name: &str, mib: u64| incidents::Usage {
            name: Some(name.into()),
            app_bytes: mib * MIB,
            swap_bytes: v(0),
            estimate: false,
        };
        lines.push(Line::Apps(incidents::Figures {
            unix_seconds: id + 190,
            error: None,
            partial: false,
            largest: vec![
                usage("Photo Studio", 8192),
                usage("Web Browser", 3410),
                usage("Code Editor", 1790),
            ],
            growing: vec![incidents::Growth {
                name: Some("Photo Studio".into()),
                grown_bytes: 6170 * MIB,
                seconds: 240,
                new: false,
                estimate: false,
            }],
        }));
        let text: String = lines
            .iter()
            .map(|l| serde_json::to_string(l).unwrap() + "\n")
            .collect();
        fs::create_dir_all(dir).unwrap();
        fs::write(nerocore_platform::storage::incident_path(dir, id), text).unwrap();
    }

    fn rules(config: Config) -> Response {
        Response::Rules {
            policy: config.policy,
            automation: config.automation,
        }
    }

    pub fn run() {
        let mut args = std::env::args_os().skip(1).map(PathBuf::from);
        let (Some(dir), Some(incidents)) = (args.next(), args.next()) else {
            eprintln!("Usage: stage RUNTIME_FOLDER INCIDENT_FOLDER");
            return;
        };
        let file = dir.join("scene");
        let endpoint = Endpoint::bind(&dir).unwrap();
        if fs::read_to_string(&file).is_ok_and(|t| t.contains("record")) {
            record(&incidents);
        }
        let started = Instant::now();
        let mut saved = Config::default();
        loop {
            if !endpoint
                .wait_readable(Duration::from_secs(1))
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(mut stream) = endpoint.accept() else {
                continue;
            };
            let Ok(request) = read_request(&mut stream) else {
                continue;
            };
            let scene = Scene::read(&file);
            let config = scene.config(&saved);
            let answer = match request {
                Request::Status | Request::Subscribe => {
                    let sequence = started.elapsed().as_millis() as u64 / 2000 + 1;
                    Response::Status(Box::new(scene.status(started, sequence)))
                }
                Request::Processes => Response::Processes(scene.scan()),
                Request::History => Response::History(scene.history()),
                Request::Memory => Response::Memory(Metric::Value(scene.memory())),
                Request::Stop => Response::Stopping,
                Request::Control(op) => match *op {
                    Operation::Settings => Response::Settings(Box::new(config)),
                    Operation::Audit => Response::History(scene.audit()),
                    Operation::Preview => Response::Decisions(Vec::new()),
                    // As much as the window needs to go on.
                    Operation::Pause { paused, .. } => {
                        saved.automation.paused = paused;
                        rules(scene.config(&saved))
                    }
                    Operation::Protect {
                        path, protected, ..
                    } => {
                        saved.policy.protected.retain(|p| *p != path);
                        saved.policy.protected.extend(protected.then_some(path));
                        rules(scene.config(&saved))
                    }
                    Operation::Budget { .. } => Response::Budget(Default::default()),
                    Operation::Update { config, .. } => {
                        saved = (*config).clone();
                        Response::Settings(config)
                    }
                    _ => Response::Error("This is a stand-in for pictures.".into()),
                },
            };
            let _ = send_response(&mut stream, &answer);
        }
    }
}
