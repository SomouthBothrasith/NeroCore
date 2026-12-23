//! How many of the open apps the freeze guard could end now, in words.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// The guard could end at least one of its processes.
    CanEnd,
    /// It could, but the settings protect the app.
    Protected,
    /// The desktop did not start it in a group that the guard may end.
    OutOfReach,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub how: How,
}

/// The apps of the menu that run now, sorted by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reach {
    pub apps: Vec<App>,
}

/// The most names in one sentence.
const NAMED: usize = 8;

impl Reach {
    pub fn names(&self, how: How) -> Vec<&str> {
        let apps = self.apps.iter().filter(|a| a.how == how);
        apps.map(|a| a.name.as_str()).collect()
    }

    /// Short sentences, the most important first.
    pub fn lines(&self) -> Vec<String> {
        let (can, all) = (self.names(How::CanEnd).len(), self.apps.len());
        if all == 0 {
            return vec!["No app from your menu is open that the guard could end.".into()];
        }
        let mut lines = vec![match can {
            0 => format!("It could end none of your {all} open apps now."),
            _ if can == all => format!("It could end each of your {all} open apps now."),
            _ => format!("It could end {can} of your {all} open apps now."),
        }];
        if all == 1 {
            lines[0] = match can {
                0 => "It could not end your open app now.".into(),
                _ => "It could end your open app now.".into(),
            };
        }
        let out = self.names(How::OutOfReach);
        if !out.is_empty() {
            lines.push(format!(
                "Out of its reach, with everything that runs in them: {}. Your desktop does not start them in a systemd scope of their own.",
                list(&out)
            ));
        }
        let protected = self.names(How::Protected);
        if !protected.is_empty() {
            lines.push(format!("Protected by your settings: {}.", list(&protected)));
        }
        lines
    }
}

fn list(names: &[&str]) -> String {
    let clean = |n: &&str| -> String {
        let name = n.chars().filter(|c| !c.is_control());
        name.take(40).collect()
    };
    let shown: Vec<String> = names.iter().take(NAMED).map(clean).collect();
    match names.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(apps: &[(&str, How)]) -> String {
        let apps = apps.iter().map(|(name, how)| App {
            name: (*name).into(),
            how: *how,
        });
        Reach {
            apps: apps.collect(),
        }
        .lines()
        .join(" ")
    }

    #[test]
    fn partial_cover_is_said_plainly() {
        use How::*;
        let text = lines(&[
            ("Calc", CanEnd),
            ("Files", OutOfReach),
            ("Notes", Protected),
            ("Terminal", OutOfReach),
        ]);
        assert!(text.starts_with("It could end 1 of your 4 open apps now. Out of its reach"));
        assert!(text.contains("in them: Files, Terminal. Your desktop"));
        assert!(text.ends_with("Protected by your settings: Notes."));
        assert!(lines(&[]).starts_with("No app from your menu is open"));
        let one = [("Files\u{1b}[2J", OutOfReach)];
        assert!(lines(&one).starts_with("It could not end your open app now."));
        assert!(!lines(&one).contains('\u{1b}'));
        let all = [("A", CanEnd), ("B", CanEnd)];
        assert_eq!(lines(&all), "It could end each of your 2 open apps now.");
        let none: Vec<_> = (0..20).map(|_| ("X", OutOfReach)).collect();
        let text = lines(&none);
        assert!(text.starts_with("It could end none of your 20 open apps now."));
        assert!(text.contains("X and 12 more."));
    }
}
