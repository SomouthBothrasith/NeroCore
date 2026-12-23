//! Which of the open apps the freeze guard could end now. This is for people
//! who ask, and it reads from disk. The guard itself never uses it.
use super::{
    control::Guard,
    entries::{Places, Process, Signs, processes},
};
use crate::control::GuardSystem;
use crate::reach::{App, How, Reach};
use nerocore_engine::rules::Policy;
use std::collections::{HashMap, HashSet};

/// The apps of the user's menu that run now. NeroCore is not among them.
pub fn reach(policy: &Policy) -> Result<Reach, String> {
    let places = Places::current();
    let menu = places.apps();
    let signs: Vec<(&str, Signs)> = menu
        .apps
        .iter()
        .map(|a| {
            let name = a.local_name.as_deref().unwrap_or(&a.name);
            (name, Signs::new(a, &places))
        })
        .collect();
    let mut candidates = Vec::new();
    Guard::default().candidates(&mut candidates)?;
    let endable: HashMap<u32, bool> = candidates
        .iter()
        .map(|c| (c.identity.pid, policy.protected_path(&c.executable)))
        .collect();
    let running: Vec<Process> = processes().collect();
    Ok(sort(&signs, &running, &endable))
}

/// `endable` has every process that the guard may end by itself, and whether
/// the settings protect it.
fn sort(signs: &[(&str, Signs)], running: &[Process], endable: &HashMap<u32, bool>) -> Reach {
    // Several menu entries can start the same program, such as the parts of
    // an office suite. The one that its unit is named after counts.
    let mut taken = HashSet::new();
    let mut apps = Vec::new();
    for by_unit in [true, false] {
        for (name, signs) in signs {
            let own: Vec<&Process> = running
                .iter()
                .filter(|p| !taken.contains(&p.pid))
                .filter(|p| signs.fit(p))
                .collect();
            if own.is_empty() || by_unit && !own.iter().any(|p| signs.named(p)) {
                continue;
            }
            taken.extend(own.iter().map(|p| p.pid));
            let states: Vec<bool> = own
                .iter()
                .filter_map(|p| endable.get(&p.pid).copied())
                .collect();
            apps.push(App {
                name: (*name).to_owned(),
                how: if states.contains(&false) {
                    How::CanEnd
                } else if states.is_empty() {
                    How::OutOfReach
                } else {
                    How::Protected
                },
            });
        }
    }
    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    Reach { apps }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::entries;

    fn entry(id: &str, name: &str, program: &str) -> entries::App {
        entries::App {
            id: format!("{id}.desktop"),
            name: name.into(),
            local_name: None,
            command: Ok(vec![program.into()]),
            folder: None,
            terminal: false,
        }
    }

    #[test]
    fn every_open_app_is_counted_once_and_only_those_in_reach_can_end() {
        let menu = [
            entry("org.x.Calc", "Calc", "calc"),
            entry("org.x.Files", "Files", "files"),
            entry("org.x.Office", "Office", "office"),
            entry("org.x.Sheets", "Sheets", "office"),
            entry("org.x.Notes", "Notes", "notes"),
            entry("org.x.Closed", "Closed", "closed"),
            // Many apps share this program, so it says nothing.
            entry("org.x.Script", "Script", "python3"),
        ];
        let places = Places {
            folders: vec![],
            path: vec![],
            session: Default::default(),
        };
        let signs: Vec<(&str, Signs)> = menu
            .iter()
            .map(|a| (a.name.as_str(), Signs::new(a, &places)))
            .collect();
        let process = |pid, exe: &str, unit: Option<&str>| Process {
            pid,
            exe: exe.into(),
            unit: unit.map(Into::into),
        };
        let running = [
            process(10, "/usr/bin/calc", Some("app-gnome-org.x.Calc-10.scope")),
            process(20, "/usr/bin/files", None),
            process(30, "/opt/office", Some("app-org.x.Sheets@1.service")),
            process(40, "/usr/bin/notes", Some("app-gnome-org.x.Notes-40.scope")),
            process(
                41,
                "/usr/bin/helper",
                Some("app-gnome-org.x.Notes-40.scope"),
            ),
            process(50, "/usr/bin/python3", None),
        ];
        let endable = HashMap::from([(10, false), (40, true), (99, false)]);
        let found = sort(&signs, &running, &endable);
        let found: Vec<_> = found
            .apps
            .iter()
            .map(|a| (a.name.as_str(), a.how))
            .collect();
        assert_eq!(
            found,
            [
                ("Calc", How::CanEnd),
                ("Files", How::OutOfReach),
                ("Notes", How::Protected),
                ("Sheets", How::OutOfReach),
            ]
        );
    }
}
