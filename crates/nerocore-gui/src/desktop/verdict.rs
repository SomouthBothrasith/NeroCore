//! "Is my computer fine?": the answer at the top of the Dashboard, in one plain
//! sentence, what it means and what to do. It never promises that a step
//! prevents a freeze, and NeroCore never takes the step by itself.
use super::*;

/// What the answer depends on.
#[derive(Clone, Copy, Default)]
pub struct Facts<'a> {
    /// Monitoring answers and its figures are current.
    pub online: bool,
    /// The window asked for monitoring and has no answer yet.
    pub connecting: bool,
    pub level: Option<Level>,
    /// The evidence of the level was missing or too old.
    pub unsure: bool,
    pub available: Option<u64>,
    pub total: Option<u64>,
    /// The largest app and its size.
    pub largest: Option<(&'a str, u64, bool)>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Verdict {
    /// The one sentence.
    pub answer: &'static str,
    /// The figures behind it.
    pub because: String,
    pub todo: String,
}

pub fn verdict(f: Facts) -> Verdict {
    let level = f.level.filter(|_| f.online);
    let left = match (f.available, f.total) {
        (Some(a), Some(t)) => {
            let what = format!("{} of {} memory", size(Some(a)), size(Some(t)));
            Some(match level {
                Some(Level::Critical | Level::Emergency) => {
                    format!("Only {what} is still available.")
                }
                _ => format!("{what} is available for your apps."),
            })
        }
        _ => None,
    };
    let Some(level) = level else {
        let (answer, todo) = if f.connecting {
            ("Looking for monitoring…", "This takes a moment.")
        } else if f.online {
            ("Measuring your memory…", "This takes a few seconds.")
        } else {
            (
                "NeroCore is not watching right now.",
                "You get no warnings until monitoring runs again.",
            )
        };
        let because = match left {
            Some(left) if !f.online => format!("Last seen, not current: {left}"),
            left => left.unwrap_or_default(),
        };
        return Verdict {
            answer,
            because,
            todo: todo.into(),
        };
    };
    if f.unsure && level < Level::High {
        return Verdict {
            answer: "NeroCore cannot tell right now.",
            because: format!(
                "The last reading is uncertain. {}",
                left.unwrap_or_default()
            ),
            todo: "Wait a moment. If this stays, look at the details below.".into(),
        };
    }
    // A shortage can end faster than its level, and a program can wait for
    // memory while there is plenty. "Almost full" would be wrong for both.
    let room = matches!((f.available, f.total), (Some(a), Some(t)) if t > 0 && a >= t / 3);
    if room && level >= Level::High {
        return Verdict {
            answer: "There is room, but memory is still busy.",
            because: format!(
                "{} of {} memory is available for your apps.",
                size(f.available),
                size(f.total)
            ),
            todo: "Wait a moment. If this stays, close an app that you do not need.".into(),
        };
    }
    let answer = match level {
        Level::Normal => "Your computer is fine.",
        // Also reached with plenty of memory left, so it must not say "low".
        Level::Elevated => "Memory is busy, but there is still room.",
        Level::High => "Memory is running low.",
        Level::Critical => "Memory is almost full.",
        Level::Emergency => "There is almost no memory left.",
    };
    let mut because = left.unwrap_or_else(|| "The memory could not be measured.".into());
    if f.unsure {
        because += " The last reading is uncertain.";
    }
    let largest = f.largest.map_or(String::new(), |(name, bytes, estimate)| {
        let size = processes::app_size(Some(bytes), estimate);
        let name = processes::shorten(name, 40);
        format!(" The largest is {name} with {size}.")
    });
    let todo = match level {
        Level::Normal => "You do not have to do anything.".into(),
        Level::Elevated => {
            "You do not have to do anything now. Look here again before you open something big."
                .into()
        }
        Level::High => format!("Save your work. Then close an app that you do not need.{largest}"),
        Level::Critical => {
            format!("Save your work now. Then close an app that you do not need.{largest}")
        }
        Level::Emergency => format!(
            "Save your work now, then close an app. The computer can freeze, or Linux can close an app.{largest}"
        ),
    };
    Verdict {
        answer,
        because,
        todo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: [Level; 5] = [
        Level::Normal,
        Level::Elevated,
        Level::High,
        Level::Critical,
        Level::Emergency,
    ];

    fn facts(level: Level) -> Facts<'static> {
        Facts {
            online: true,
            level: Some(level),
            available: Some(1 << 30),
            total: Some(16 << 30),
            largest: Some(("Web Browser", 5 << 30, true)),
            ..Default::default()
        }
    }

    #[test]
    fn every_state_has_one_plain_sentence_of_its_own() {
        let mut all: Vec<_> = LEVELS.iter().map(|l| verdict(facts(*l))).collect();
        let offline = Facts {
            online: false,
            ..facts(Level::Critical)
        };
        all.push(verdict(offline));
        all.push(verdict(Facts {
            connecting: true,
            ..Default::default()
        }));
        all.push(verdict(Facts {
            online: true,
            ..Default::default()
        }));
        for (i, v) in all.iter().enumerate() {
            assert!(v.answer.len() < 45 && !v.todo.is_empty(), "{v:?}");
            let sentences = v.answer.matches(['.', '…']).count();
            assert!(sentences == 1 && v.answer.ends_with(['.', '…']), "{v:?}");
            assert!(all[..i].iter().all(|o| o.answer != v.answer), "{v:?}");
            // Words that only programmers know.
            let text = format!("{v:?}").to_lowercase();
            for word in [
                "pressure",
                "utilization",
                "commit",
                "psi",
                "daemon",
                "reserve",
            ] {
                assert!(!text.contains(word), "{word:?} in {v:?}");
            }
        }
    }

    #[test]
    fn only_a_shortage_asks_for_a_step_and_names_the_largest_app() {
        for level in LEVELS {
            let todo = verdict(facts(level)).todo;
            let asks = todo.contains("Save your work");
            assert_eq!(asks, level >= Level::High, "{todo}");
            assert_eq!(todo.contains("Web Browser with ~5.00 GiB"), asks);
        }
    }

    #[test]
    fn a_shortage_that_is_over_is_not_called_almost_full() {
        for level in [Level::High, Level::Critical, Level::Emergency] {
            let v = verdict(Facts {
                available: Some(2160 << 20),
                total: Some(3400 << 20),
                ..facts(level)
            });
            assert_eq!(v.answer, "There is room, but memory is still busy.");
            assert!(!v.because.contains("Only") && v.todo.contains("Wait"));
            // Unknown figures and a real shortage keep their warning.
            for available in [None, Some(500 << 20)] {
                let v = verdict(Facts {
                    available,
                    total: Some(3400 << 20),
                    ..facts(level)
                });
                assert!(v.todo.contains("Save your work"), "{v:?}");
            }
        }
    }

    #[test]
    fn old_figures_are_never_an_all_clear() {
        for level in LEVELS {
            let v = verdict(Facts {
                online: false,
                ..facts(level)
            });
            assert_eq!(v.answer, "NeroCore is not watching right now.");
            assert!(v.because.contains("not current"));
        }
        let unsure = Facts {
            unsure: true,
            ..facts(Level::Normal)
        };
        assert_eq!(verdict(unsure).answer, "NeroCore cannot tell right now.");
        let unsure = Facts {
            unsure: true,
            ..facts(Level::Critical)
        };
        let v = verdict(unsure);
        assert_eq!(v.answer, "Memory is almost full.");
        assert!(v.because.contains("uncertain"));
    }
}
