//! The installed apps, from the desktop entries in the application folders.
//! Any program can write such a file, so everything about them is bounded. This
//! reads from disk and must not run where a delay matters.
use nerocore_engine::entry::{MAX_FILE, Session, base, parse, program};
use rustix::fs::{Access, access};
use std::{
    collections::HashSet,
    env,
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Files and folders that are looked at, in all application folders together.
const MAX_SEEN: usize = 20_000;
const MAX_APPS: usize = 4_000;
/// Bytes read from all files together.
const MAX_TOTAL: usize = 64 << 20;
/// Wine nests its folders this deep.
const MAX_DEPTH: usize = 8;
/// NeroCore cannot limit itself: a second copy only shows the first one.
const OWN_ID: &str = "org.nerocore.NeroCore.desktop";

/// An app that could be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// The desktop file ID, such as `org.gnome.Maps.desktop`.
    pub id: String,
    pub name: String,
    /// The name in the user's language, if there is one.
    pub local_name: Option<String>,
    /// The program and its arguments, or why there is none.
    pub command: Result<Vec<String>, String>,
    pub folder: Option<PathBuf>,
    /// It has no window of its own.
    pub terminal: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Apps {
    /// Sorted by name.
    pub apps: Vec<App>,
    /// Files that could not be read or whose program is missing.
    pub unusable: usize,
    /// There were too many files.
    pub truncated: bool,
}

/// Where to look, from the environment.
pub struct Places {
    /// Application folders. The first file with an ID counts.
    pub folders: Vec<PathBuf>,
    /// The folders in `PATH`.
    pub path: Vec<PathBuf>,
    pub session: Session,
}

impl Places {
    pub fn current() -> Self {
        Self::from(|name| env::var(name).ok().filter(|v| !v.is_empty()))
    }

    fn from(var: impl Fn(&str) -> Option<String>) -> Self {
        // Relative paths do not count.
        let split = |list: &str| -> Vec<PathBuf> {
            let paths = env::split_paths(list);
            paths.filter(|p| p.is_absolute()).collect()
        };
        let home = var("HOME").map(PathBuf::from).filter(|p| p.is_absolute());
        let data = var("XDG_DATA_HOME").map(PathBuf::from);
        let data = data
            .filter(|p| p.is_absolute())
            .or_else(|| Some(home.as_ref()?.join(".local/share")));
        let mut folders: Vec<PathBuf> = data.into_iter().collect();
        let shared = var("XDG_DATA_DIRS").unwrap_or_default();
        let mut shared = split(&shared);
        if shared.is_empty() {
            shared = ["/usr/local/share", "/usr/share"].map(Into::into).into();
        }
        folders.extend(shared);
        // Sessions normally list these. Some desktops start without them.
        folders.extend(home.map(|h| h.join(".local/share/flatpak/exports/share")));
        folders
            .extend(["/var/lib/flatpak/exports/share", "/var/lib/snapd/desktop"].map(Into::into));
        let mut known = HashSet::new();
        folders.retain(|f| known.insert(f.clone()));
        Self {
            folders: folders.iter().map(|f| f.join("applications")).collect(),
            path: split(&var("PATH").unwrap_or_default()),
            session: Session {
                locale: ["LC_ALL", "LC_MESSAGES", "LANG"]
                    .into_iter()
                    .find_map(&var)
                    .unwrap_or_default(),
                desktops: var("XDG_CURRENT_DESKTOP")
                    .unwrap_or_default()
                    .split(':')
                    .filter(|d| !d.is_empty())
                    .map(str::to_owned)
                    .collect(),
            },
        }
    }

    /// The file that a program name means.
    pub(super) fn find(&self, program: &str) -> Option<PathBuf> {
        let usable = |p: &PathBuf| p.is_file() && access(p, Access::EXEC_OK).is_ok();
        if program.contains('/') {
            return Some(PathBuf::from(program)).filter(|p| p.is_absolute() && usable(p));
        }
        self.path.iter().map(|d| d.join(program)).find(usable)
    }

    /// Every app that belongs in the user's menu.
    pub fn apps(&self) -> Apps {
        let mut search = Search {
            places: self,
            found: Apps::default(),
            ids: HashSet::new(),
            seen: 0,
            bytes: 0,
        };
        for folder in &self.folders {
            search.folder(folder, "", &mut Vec::new());
        }
        let mut found = search.found;
        found
            .apps
            .sort_by_cached_key(|a| (a.name.to_lowercase(), a.id.clone()));
        found
    }
}

struct Search<'a> {
    places: &'a Places,
    found: Apps,
    /// A file hides those with the same ID in later folders, even if it is
    /// broken or says that the app is deleted.
    ids: HashSet<String>,
    seen: usize,
    bytes: usize,
}

impl Search<'_> {
    /// `above` identifies the folders around this one, to notice a loop.
    fn folder(&mut self, dir: &Path, prefix: &str, above: &mut Vec<(u64, u64)>) {
        let Ok(meta) = fs::metadata(dir) else { return };
        let own = (meta.dev(), meta.ino());
        if !meta.is_dir() || above.contains(&own) {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            self.seen += 1;
            if self.seen > MAX_SEEN {
                self.found.truncated = true;
                break;
            }
            names.extend(entry.file_name().into_string());
        }
        names.sort_unstable();
        above.push(own);
        for name in names {
            let path = dir.join(&name);
            let id = format!("{prefix}{name}");
            if name.ends_with(".desktop") {
                self.file(&path, id);
            } else if above.len() < MAX_DEPTH {
                self.folder(&path, &format!("{id}-"), above);
            }
        }
        above.pop();
    }

    fn file(&mut self, path: &Path, id: String) {
        if id == OWN_ID || self.ids.contains(&id) {
            return;
        }
        if self.found.apps.len() >= MAX_APPS || self.bytes >= MAX_TOTAL {
            self.found.truncated = true;
            return;
        }
        let Some(text) = read(path) else {
            self.found.unusable += 1;
            self.ids.insert(id);
            return;
        };
        self.bytes += text.len();
        match parse(&text, &self.places.session) {
            Ok(Some(entry)) => {
                let installed = |p: &str| self.places.find(p).is_some();
                if !entry.try_exec.as_deref().is_none_or(installed) {
                    // The rules say to ignore it: the app is not installed.
                } else {
                    let command = entry.command(&path.to_string_lossy());
                    if command.as_ref().is_ok_and(|c| !installed(&c[0])) {
                        self.found.unusable += 1;
                    } else {
                        self.found.apps.push(App {
                            id: id.clone(),
                            name: entry.name,
                            local_name: entry.local_name,
                            command,
                            folder: entry.folder.map(PathBuf::from),
                            terminal: entry.terminal,
                        });
                    }
                }
            }
            Ok(None) => {}
            Err(_) => self.found.unusable += 1,
        }
        self.ids.insert(id);
    }
}

/// The text of a regular file of a sane size. Links are followed, because
/// Flatpak and Nix only install links, but never to a device or a pipe.
fn read(path: &Path) -> Option<String> {
    let regular = |file: &fs::Metadata| file.is_file() && file.len() <= MAX_FILE as u64;
    if !fs::metadata(path).is_ok_and(|m| regular(&m)) {
        return None;
    }
    // It can be replaced before it is opened, so do not wait for a pipe.
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    if !file.metadata().is_ok_and(|m| regular(&m)) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FILE {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Programs that run many different apps, so that a running one says nothing.
const SHARED: [&str; 18] = [
    "bash",
    "dash",
    "electron",
    "env",
    "flatpak",
    "gapplication",
    "gjs",
    "java",
    "node",
    "perl",
    "python",
    "ruby",
    "sh",
    "snap",
    "systemctl",
    "wine",
    "xdg-open",
    "zsh",
];

/// Whether a copy of `app` seems to run already: a process of the user with
/// the same program, or a systemd unit with the app's ID.
pub fn running(app: &App, places: &Places) -> bool {
    let program = app.command.as_ref().ok().and_then(|c| program(c));
    let program = program.filter(|p| {
        let name = base(p).trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'));
        !SHARED.contains(&name)
    });
    let file = program
        .and_then(|p| places.find(p))
        .and_then(|p| fs::canonicalize(p).ok());
    let id = app.id.trim_end_matches(".desktop");
    let parent = super::control::scope_parent();
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().as_encoded_bytes()[0].is_ascii_digit())
        .any(|e| {
            let dir = e.path();
            // Only the user's own processes let their program be read.
            let Ok(exe) = fs::read_link(dir.join("exe")) else {
                return false;
            };
            let exe = exe.to_string_lossy();
            let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
            // A script in /usr/bin often starts a program of the same name.
            if program.is_some_and(|p| base(p) == base(exe))
                || file.as_deref() == Some(Path::new(exe))
            {
                return true;
            }
            let cgroup = fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
            super::control::unified_path(cgroup.trim_end())
                .and_then(|p| p.strip_prefix(&parent))
                .is_some_and(|unit| unit_is_for(unit, id))
        })
}

/// Desktops name units `app-LAUNCHER-ID-NUMBER.scope` or `app-ID@NUMBER.service`,
/// with every hyphen inside a part escaped.
fn unit_is_for(unit: &str, id: &str) -> bool {
    let unit = unit.split('/').next().unwrap_or(unit);
    // Opened by NeroCore itself.
    if let Some(rest) = unit.strip_prefix("nerocore-run-") {
        let name = super::open::scope_name(id);
        return name.is_some_and(|n| rest.strip_prefix(&n).is_some_and(|r| r.starts_with('-')));
    }
    let Some(rest) = unit.strip_prefix("app-") else {
        return false;
    };
    let id = id.replace('-', r"\x2d");
    rest.split(['-', '@']).any(|part| part == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Test {
        dir: tempfile::TempDir,
        places: Places,
    }

    impl Test {
        /// Two application folders and one program folder with `app`.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let folders = ["home", "system"].map(|n| dir.path().join(n)).to_vec();
            let bin = dir.path().join("bin");
            for d in folders.iter().chain([&bin]) {
                fs::create_dir(d).unwrap();
            }
            fs::write(bin.join("app"), "").unwrap();
            fs::set_permissions(bin.join("app"), fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(bin.join("plain"), "").unwrap();
            let places = Places {
                folders,
                path: vec![bin],
                session: Session::default(),
            };
            Self { dir, places }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        fn write(&self, name: &str, body: &str) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("[Desktop Entry]\nType=Application\n{body}\n")).unwrap();
        }
        /// IDs with names, and the number of unusable files.
        fn list(&self) -> (Vec<String>, usize) {
            let found = self.places.apps();
            assert!(!found.truncated);
            let apps = found.apps.iter().map(|a| format!("{} {}", a.id, a.name));
            (apps.collect(), found.unusable)
        }
    }

    #[test]
    fn earlier_folders_replace_and_hide_later_ones() {
        let t = Test::new();
        t.write("system/a.desktop", "Name=Old\nExec=app");
        t.write("home/a.desktop", "Name=New\nExec=app");
        t.write("system/b.desktop", "Name=Deleted\nExec=app");
        t.write("home/b.desktop", "Hidden=true");
        t.write("system/c.desktop", "Name=Not in the menu\nExec=app");
        t.write("home/c.desktop", "Name=C\nExec=app\nNoDisplay=true");
        // A broken file must not bring back what it replaced.
        t.write("system/d.desktop", "Name=D\nExec=app");
        t.write("home/d.desktop", "Exec=app");
        // Nor must one that cannot be read. People hide apps like this.
        t.write("system/g.desktop", "Name=G\nExec=app");
        symlink("/dev/null", t.path("home/g.desktop")).unwrap();
        // A file in a folder has the folder in its ID.
        t.write("system/kde/e.desktop", "Name=E\nExec=app");
        t.write("home/kde-e.desktop", "Name=Own E\nExec=app");
        t.write("system/x/y/f.desktop", "Name=F\nExec=app");
        t.write("system/readme.txt", "Name=G\nExec=app");
        t.write("home/org.nerocore.NeroCore.desktop", "Name=N\nExec=app");
        let expected = ["x-y-f.desktop F", "a.desktop New", "kde-e.desktop Own E"];
        assert_eq!(t.list(), (expected.map(String::from).to_vec(), 2));
    }

    #[test]
    fn apps_that_are_not_installed_are_left_out() {
        let t = Test::new();
        for (name, body) in [
            ("a", "Exec=app\nTryExec=app"),
            ("b", "Exec=app\nTryExec=missing"),
            ("c", "Exec=app\nTryExec=plain"),
            ("d", "Exec=app\nTryExec=/missing/app"),
            ("e", "Exec=missing"),
            ("f", "Exec=/missing/app"),
        ] {
            t.write(
                &format!("home/{name}.desktop"),
                &format!("Name={name}\n{body}"),
            );
        }
        assert_eq!(t.list(), (vec!["a.desktop a".into()], 2));
        // These cannot be opened, but are explained to the user.
        t.write("home/a.desktop", "Name=a\nExec=app \"");
        let app = t.places.apps().apps.remove(0);
        assert!(app.command.unwrap_err().contains("not closed"));
    }

    #[test]
    fn only_regular_files_of_a_sane_size_are_read() {
        let t = Test::new();
        t.write("target", "Name=Linked\nExec=app");
        symlink(t.path("target"), t.path("home/link.desktop")).unwrap();
        // These would block, never end or fill the RAM.
        let fifo = t.path("home/fifo.desktop");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR,
            0,
        )
        .unwrap();
        symlink("/dev/zero", t.path("home/zero.desktop")).unwrap();
        symlink("/missing", t.path("home/gone.desktop")).unwrap();
        fs::create_dir(t.path("home/dir.desktop")).unwrap();
        t.write(
            "home/big.desktop",
            &format!("Name=Big\nExec=app\n#{}", "x".repeat(MAX_FILE)),
        );
        fs::write(
            t.path("home/bytes.desktop"),
            b"[Desktop Entry]\nName=\xff\xfe",
        )
        .unwrap();
        // A folder that contains itself.
        fs::create_dir(t.path("home/sub")).unwrap();
        symlink(t.path("home"), t.path("home/sub/loop")).unwrap();
        assert_eq!(t.list(), (vec!["link.desktop Linked".into()], 6));
    }

    #[test]
    fn the_number_of_files_is_bounded() {
        let t = Test::new();
        for i in 0..MAX_APPS + 5 {
            t.write(&format!("home/{i}.desktop"), "Name=a\nExec=app");
        }
        let found = t.places.apps();
        assert!(found.truncated);
        assert_eq!(found.apps.len(), MAX_APPS);
    }

    #[test]
    fn folders_come_from_the_environment() {
        let places = |vars: &[(&str, &str)]| {
            Places::from(|name| {
                let (_, v) = vars.iter().find(|(n, _)| *n == name)?;
                Some((*v).to_owned())
            })
        };
        let paths = |p: &Places| -> Vec<String> {
            let text = |f: &PathBuf| f.display().to_string();
            p.folders.iter().map(text).collect()
        };
        let p = places(&[("HOME", "/h")]);
        assert_eq!(
            paths(&p),
            [
                "/h/.local/share/applications",
                "/usr/local/share/applications",
                "/usr/share/applications",
                "/h/.local/share/flatpak/exports/share/applications",
                "/var/lib/flatpak/exports/share/applications",
                "/var/lib/snapd/desktop/applications",
            ]
        );
        let p = places(&[
            ("HOME", "/h"),
            ("XDG_DATA_HOME", "/d"),
            (
                "XDG_DATA_DIRS",
                "relative:/var/lib/flatpak/exports/share::/s",
            ),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
            ("LANG", "de_DE.UTF-8"),
            ("LC_MESSAGES", "fr_FR"),
            ("PATH", "/a::b:/c"),
        ]);
        assert_eq!(
            paths(&p)[..4],
            [
                "/d/applications",
                "/var/lib/flatpak/exports/share/applications",
                "/s/applications",
                "/h/.local/share/flatpak/exports/share/applications",
            ]
        );
        assert_eq!(p.folders.len(), 5, "no folder twice");
        assert_eq!(p.session.desktops, ["ubuntu", "GNOME"]);
        assert_eq!(p.session.locale, "fr_FR");
        assert_eq!(p.path, [PathBuf::from("/a"), "/c".into()]);
    }

    #[test]
    fn a_running_copy_is_recognized() {
        let t = Test::new();
        let app = |id: &str, exec: &[&str]| App {
            id: id.into(),
            name: "x".into(),
            local_name: None,
            command: Ok(exec.iter().map(|w| (*w).to_owned()).collect()),
            folder: None,
            terminal: false,
        };
        // This test itself runs, under any path that leads to it.
        let own = env::current_exe().unwrap();
        let link = t.path("bin/other-name");
        symlink(&own, &link).unwrap();
        let is = |exec: &[&str]| running(&app("nerocore-test-x.desktop", exec), &t.places);
        assert!(is(&[own.to_str().unwrap()]));
        assert!(is(&["env", "A=b", "other-name"]));
        assert!(!is(&["app"]));
        // Many apps run in these.
        assert!(!is(&["sh", "x"]) && !is(&["/usr/bin/python3.14", "x"]));

        for (unit, id, expected) in [
            ("app-niri-kitty-485.scope", "kitty", true),
            (r"app-gnome-my\x2dapp-485.scope", "my-app", true),
            ("app-org.kde.konsole@ab12.service", "org.kde.konsole", true),
            ("app-flatpak-org.x.Y-12.scope/sub", "org.x.Y", true),
            (r"app-gnome-my\x2dapp-485.scope", "app", false),
            ("app-niri-kitty-485.scope", "kit", false),
            ("kitty-485.scope", "kitty", false),
            ("nerocore-run-org.x.Y-12-ab.scope", "org.x.Y", true),
            ("nerocore-run-org.x.Yz-12-ab.scope", "org.x.Y", false),
        ] {
            assert_eq!(unit_is_for(unit, id), expected, "{unit} {id}");
        }
    }
}
