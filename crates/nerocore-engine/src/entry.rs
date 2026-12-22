//! Desktop entries, the files that describe installed apps. This follows the
//! freedesktop.org Desktop Entry Specification. The files are untrusted input,
//! and a command line from one is never given to a shell.

/// Longest file that is read. Files with many translations reach 40 KiB.
pub const MAX_FILE: usize = 512 << 10;
/// Longest command line, path or list.
const MAX_VALUE: usize = 8 << 10;
/// Longest app name, in characters. Longer ones are cut.
const MAX_NAME: usize = 120;

/// An app that belongs in the user's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The name without translation.
    pub name: String,
    /// The name in the user's language, if the file has one.
    pub local_name: Option<String>,
    pub icon: String,
    /// The command line. `None` if only D-Bus can start the app.
    pub exec: Option<String>,
    /// A program that must be installed, or the entry does not count.
    pub try_exec: Option<String>,
    /// The folder to start in.
    pub folder: Option<String>,
    pub terminal: bool,
}

/// The session that decides about translations and hidden entries.
#[derive(Debug, Clone, Default)]
pub struct Session {
    /// Such as `de_AT.UTF-8@euro`.
    pub locale: String,
    /// The names in `XDG_CURRENT_DESKTOP`.
    pub desktops: Vec<String>,
}

impl Session {
    /// The suffixes of translated keys, best first.
    fn suffixes(&self) -> Vec<String> {
        let (rest, modifier) = match self.locale.split_once('@') {
            Some((rest, m)) => (rest, Some(m)),
            None => (self.locale.as_str(), None),
        };
        let rest = rest.split('.').next().unwrap_or_default();
        let (lang, country) = match rest.split_once('_') {
            Some((lang, c)) => (lang, Some(c)),
            None => (rest, None),
        };
        if matches!(lang, "" | "C" | "POSIX") {
            return Vec::new();
        }
        let mut all = Vec::new();
        if let Some(c) = country {
            all.extend(modifier.map(|m| format!("{lang}_{c}@{m}")));
            all.push(format!("{lang}_{c}"));
        }
        all.extend(modifier.map(|m| format!("{lang}@{m}")));
        all.push(lang.to_owned());
        all
    }
}

/// Read a desktop entry. `Ok(None)` is a valid file that is not an app in the
/// user's menu: hidden, for another desktop, or a link. It still replaces
/// files with the same ID in later folders.
pub fn parse(text: &str, session: &Session) -> Result<Option<Entry>, String> {
    let keys = keys(text)?;
    // The last one counts, as in GLib. The specification allows only one.
    let raw = |name: &str| keys.iter().rev().find(|(k, _)| *k == name).map(|(_, v)| *v);
    let long = |name: &str| format!("the value of {name} is too long");
    let value = |name: &str| match raw(name) {
        Some(v) if v.len() > MAX_VALUE => Err(long(name)),
        v => Ok(v.map(unescape)),
    };
    let flag = |name| raw(name).is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    // A deleted entry may have no other key.
    if flag("Hidden") {
        return Ok(None);
    }
    match raw("Type") {
        Some("Application") => {}
        Some(_) => return Ok(None),
        None => return Err("it has no Type".into()),
    }
    if flag("NoDisplay") {
        return Ok(None);
    }
    let list = |name: &str| value(name).map(|v| v.map(|v| items(&v)));
    let (only, not) = (list("OnlyShowIn")?, list("NotShowIn")?);
    if !shown(&session.desktops, only.as_deref(), not.as_deref()) {
        return Ok(None);
    }
    let name = readable(raw("Name").unwrap_or_default());
    if name.is_empty() {
        return Err("it has no Name".into());
    }
    let local_name = session
        .suffixes()
        .iter()
        .find_map(|s| raw(&format!("Name[{s}]")))
        .map(readable)
        .filter(|n| !n.is_empty() && *n != name);
    let filled = |name| value(name).map(|v| v.filter(|v| !v.is_empty()));
    let exec = filled("Exec")?;
    if exec.is_none() && !flag("DBusActivatable") {
        return Err("it has no Exec".into());
    }
    Ok(Some(Entry {
        name,
        local_name,
        icon: value("Icon")?.unwrap_or_default(),
        exec,
        try_exec: filled("TryExec")?,
        folder: filled("Path")?,
        terminal: flag("Terminal"),
    }))
}

/// The keys of the main group, which must come first.
fn keys(text: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    if lines.next() != Some("[Desktop Entry]") {
        return Err("it does not start with [Desktop Entry]".into());
    }
    lines
        .take_while(|l| !l.starts_with('['))
        .map(|l| {
            let (key, value) = l.split_once('=').ok_or("a line has no '='")?;
            Ok((key.trim_end(), value.trim_start()))
        })
        .collect()
}

/// Undo the escapes of a string value. An unknown one stays as it is.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => out.extend(['\\', other]),
            None => out.push('\\'),
        }
    }
    out
}

/// Desktop names never contain a semicolon, so escaped ones do not matter.
fn items(list: &str) -> Vec<String> {
    list.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The first desktop in either list decides.
fn shown(desktops: &[String], only: Option<&[String]>, not: Option<&[String]>) -> bool {
    for desktop in desktops {
        if only.is_some_and(|l| l.contains(desktop)) {
            return true;
        }
        if not.is_some_and(|l| l.contains(desktop)) {
            return false;
        }
    }
    only.is_none()
}

/// A name in one line, without characters that hide or reorder text.
fn readable(value: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let clean: String = unescape(value)
        .chars()
        .map(|c| if hidden(c) { ' ' } else { c })
        .take(MAX_NAME)
        .collect();
    clean.trim().to_owned()
}

/// The arguments in a command line. Quotes are read as GLib and KDE do, which
/// is more than the specification allows: single quotes, quotes inside an
/// argument and a backslash outside quotes. Everything else, such as `$`, `>`
/// and `*`, has no meaning.
fn split(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => words.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => return Err("a quote in its command is not closed".into()),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.peek() {
                            Some('"' | '`' | '$' | '\\') => word.extend(chars.next()),
                            _ => word.push('\\'),
                        },
                        Some(c) => word.push(c),
                        None => return Err("a quote in its command is not closed".into()),
                    }
                }
            }
            '\\' => match chars.next() {
                Some(c) => word.get_or_insert_default().push(c),
                None => return Err("its command ends with a backslash".into()),
            },
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Ok(words)
}

impl Entry {
    /// The program and its arguments, for a start without files. `file` is the
    /// path of the desktop entry.
    pub fn command(&self, file: &str) -> Result<Vec<String>, String> {
        let exec = self.exec.as_deref();
        let exec = exec.ok_or("only the session bus can start it, outside of a limit")?;
        let mut command = Vec::new();
        for word in split(exec)? {
            if word == "%i" {
                if !self.icon.is_empty() {
                    command.extend(["--icon".to_owned(), self.icon.clone()]);
                }
                continue;
            }
            let expanded = self.expand(&word, file)?;
            // An argument that was only a code for files disappears.
            if !expanded.is_empty() || word.is_empty() {
                command.push(expanded);
            }
        }
        match command.first().map(String::as_str) {
            None | Some("") => Err("its command is empty".into()),
            Some(p) if p.contains('=') => Err("its command does not start with a program".into()),
            Some(p) if p.contains('/') && !p.starts_with('/') => {
                Err("the path of its program is not complete".into())
            }
            Some(_) => Ok(command),
        }
    }

    fn expand(&self, word: &str, file: &str) -> Result<String, String> {
        let mut out = String::with_capacity(word.len());
        let mut chars = word.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('%') => out.push('%'),
                Some('c') => out.push_str(self.local_name.as_deref().unwrap_or(&self.name)),
                Some('k') => out.push_str(file),
                // No files are opened. The second line is outdated codes.
                Some('f' | 'F' | 'u' | 'U') => {}
                Some('d' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                _ => return Err("its command has an unknown % code".into()),
            }
        }
        Ok(out)
    }
}

/// The program in `command`, after an `env` with variables. `None` if `env`
/// has options.
pub fn program(command: &[String]) -> Option<&str> {
    let mut words = command.iter().map(String::as_str);
    let first = words.next()?;
    if base(first) != "env" {
        return Some(first);
    }
    words
        .find(|w| !w.contains('='))
        .filter(|w| !w.starts_with('-'))
}

/// The last part of a path.
pub fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `Flatpak` or `Snap`, which start every app in a scope of its own.
pub fn sandbox(command: &[String]) -> Option<&'static str> {
    let program = program(command)?;
    match base(program) {
        "flatpak" => Some("Flatpak"),
        "snap" => Some("Snap"),
        _ if program.starts_with("/snap/bin/")
            || program.starts_with("/var/lib/snapd/snap/bin/") =>
        {
            Some("Snap")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(locale: &str, desktops: &[&str]) -> Session {
        Session {
            locale: locale.into(),
            desktops: desktops.iter().map(|d| (*d).into()).collect(),
        }
    }

    fn read(body: &str) -> Result<Option<Entry>, String> {
        let text = format!("[Desktop Entry]\nType=Application\nName=App\n{body}\n");
        parse(&text, &session("", &["niri"]))
    }

    fn command(exec: &str) -> Result<Vec<String>, String> {
        let entry = read(&format!("Icon=pic\nExec={exec}")).unwrap().unwrap();
        entry.command("/x/app.desktop")
    }

    #[test]
    fn quotes_spaces_and_escapes_follow_the_rules() {
        for (exec, expected) in [
            ("app", &["app"][..]),
            ("app  -a \t b ", &["app", "-a", "b"]),
            (r#""/opt/My App/app" "a b""#, &["/opt/My App/app", "a b"]),
            (r#"app "" x"#, &["app", "", "x"]),
            // The value is unescaped once before the quotes are read.
            (
                r#"app "\\$HOME \\`id\\` \\"q\\" \\\\""#,
                &["app", "$HOME `id` \"q\" \\"],
            ),
            (r#"app "\$HOME""#, &["app", "$HOME"]),
            (r#"app a\sb"#, &["app", "a", "b"]),
            // Wine writes entries like this one.
            (
                r#"env WINEPREFIX="/home/a b/.wine" wine C:\\\\Program\\ Files\\\\x.exe"#,
                &[
                    "env",
                    "WINEPREFIX=/home/a b/.wine",
                    "wine",
                    r"C:\Program Files\x.exe",
                ],
            ),
            (
                "sh -c 'echo \"$1\" \\n' x",
                &["sh", "-c", "echo \"$1\" \n", "x"],
            ),
            // Without a shell these are plain text.
            (
                "app $HOME ~ * > /tmp/x | id; `id` & #a $(id)",
                &[
                    "app", "$HOME", "~", "*", ">", "/tmp/x", "|", "id;", "`id`", "&", "#a", "$(id)",
                ],
            ),
            ("app é日", &["app", "é日"]),
        ] {
            assert_eq!(command(exec).unwrap(), expected, "{exec}");
        }
        for (exec, reason) in [
            ("app \"a", "not closed"),
            ("app 'a", "not closed"),
            (r"app a\\", "backslash"),
            ("\"\"", "empty"),
            ("%f", "empty"),
            ("A=b app", "does not start with a program"),
            ("bin/app", "not complete"),
        ] {
            let error = command(exec).unwrap_err();
            assert!(error.contains(reason), "{exec}: {error}");
        }
    }

    #[test]
    fn codes_are_replaced_for_a_start_without_files() {
        for (exec, expected) in [
            ("app %f %F %u %U", &["app"][..]),
            ("app \"%u\" --file=%f", &["app", "--file="]),
            ("app %d %D %n %N %v %m x", &["app", "x"]),
            ("app 100%% %%f \"%%U\"", &["app", "100%", "%f", "%U"]),
            (
                "app %i --caption %c",
                &["app", "--icon", "pic", "--caption", "App"],
            ),
            ("app %k", &["app", "/x/app.desktop"]),
            (
                "/usr/bin/flatpak run --command=x org.x.Y @@u %U @@",
                &[
                    "/usr/bin/flatpak",
                    "run",
                    "--command=x",
                    "org.x.Y",
                    "@@u",
                    "@@",
                ],
            ),
        ] {
            assert_eq!(command(exec).unwrap(), expected, "{exec}");
        }
        for exec in ["app %x", "app 50%", "app %20", "app a%i", "app %é"] {
            assert!(command(exec).unwrap_err().contains("% code"), "{exec}");
        }
        // A name is one argument, whatever it contains.
        let entry = Entry {
            name: "a b\" %f".into(),
            icon: String::new(),
            ..read("Exec=app %i %c").unwrap().unwrap()
        };
        assert_eq!(entry.command("").unwrap(), ["app", "a b\" %f"]);
    }

    #[test]
    fn hidden_apps_are_left_out() {
        let shown = |body: &str| read(&format!("Exec=app\n{body}")).unwrap().is_some();
        assert!(shown(""));
        assert!(shown("Hidden=false\nNoDisplay=false\nTerminal=true"));
        for body in [
            "Hidden=true",
            "NoDisplay=true",
            "NoDisplay = true ",
            "Hidden=1",
        ] {
            assert!(!shown(body), "{body}");
        }
        assert!(shown("OnlyShowIn=GNOME;niri;") && !shown("OnlyShowIn=GNOME;KDE;"));
        assert!(!shown("NotShowIn=niri;") && shown("NotShowIn=KDE"));
        assert!(!shown("OnlyShowIn="));
        // The first desktop that is mentioned decides.
        let body =
            "[Desktop Entry]\nType=Application\nName=A\nExec=a\nOnlyShowIn=GNOME\nNotShowIn=ubuntu";
        let at = |desktops: &[&str]| parse(body, &session("", desktops)).unwrap().is_some();
        assert!(at(&["GNOME", "ubuntu"]) && !at(&["ubuntu", "GNOME"]) && !at(&[]));
        // A deleted entry needs no other key. A link is not an app.
        let none = Session::default();
        assert_eq!(parse("[Desktop Entry]\nHidden=true", &none), Ok(None));
        assert_eq!(
            parse("[Desktop Entry]\nType=Link\nName=x\nURL=y", &none),
            Ok(None)
        );
    }

    #[test]
    fn broken_files_are_refused() {
        let none = Session::default();
        for (text, reason) in [
            ("", "[Desktop Entry]"),
            (
                "Name=x\n[Desktop Entry]\nType=Application",
                "[Desktop Entry]",
            ),
            ("[Other]\n[Desktop Entry]", "[Desktop Entry]"),
            ("[Desktop Entry]\nName=x\nExec=x", "Type"),
            ("[Desktop Entry]\nType=Application\nExec=x", "Name"),
            ("[Desktop Entry]\nType=Application\nName= \nExec=x", "Name"),
            ("[Desktop Entry]\nType=Application\nName=x", "Exec"),
            ("[Desktop Entry]\nType=Application\nName=x\nExec=", "Exec"),
            ("[Desktop Entry]\nType=Application\nnonsense", "'='"),
        ] {
            let error = parse(text, &none).unwrap_err();
            assert!(error.contains(reason), "{text:?}: {error}");
        }
        let long = "x".repeat(MAX_VALUE + 1);
        for key in ["Exec", "TryExec", "Path", "Icon", "OnlyShowIn"] {
            let error = read(&format!("Exec=x\n{key}={long}")).unwrap_err();
            assert!(error.contains(key), "{error}");
        }
    }

    #[test]
    fn other_groups_comments_and_spaces_do_not_matter() {
        let entry = read(
            "# comment\nExec = app --new \nTryExec=app\nPath=/srv/a b\nTerminal=true\nActions=x\n\n[Desktop Action x]\nExec=other\nNoDisplay=true",
        );
        let entry = entry.unwrap().unwrap();
        assert_eq!(entry.exec.as_deref(), Some("app --new"));
        assert_eq!(entry.try_exec.as_deref(), Some("app"));
        assert_eq!(entry.folder.as_deref(), Some("/srv/a b"));
        assert!(entry.terminal);
        // D-Bus alone can start this one, so there is nothing to limit.
        let entry = read("DBusActivatable=true").unwrap().unwrap();
        assert!(entry.command("").unwrap_err().contains("session bus"));
        assert!(
            read("DBusActivatable=true\nExec=app")
                .unwrap()
                .unwrap()
                .command("")
                .is_ok()
        );
    }

    #[test]
    fn names_are_translated_and_made_safe() {
        let text = "[Desktop Entry]\nType=Application\nExec=x\nName=Files\nName[de]=Dateien\nName[de_AT]=Ordner\nName[sr@latin]=Datoteke\nName[sr]=Фајлови";
        let name = |locale| {
            let entry = parse(text, &session(locale, &[])).unwrap().unwrap();
            assert_eq!(entry.name, "Files");
            entry.local_name
        };
        assert_eq!(name("de_AT.UTF-8").as_deref(), Some("Ordner"));
        assert_eq!(name("de_DE.UTF-8@euro").as_deref(), Some("Dateien"));
        assert_eq!(name("sr_RS@latin").as_deref(), Some("Datoteke"));
        assert_eq!(name("sr").as_deref(), Some("Фајлови"));
        for locale in ["", "C", "C.UTF-8", "POSIX", "fr_FR.UTF-8"] {
            assert_eq!(name(locale), None, "{locale}");
        }
        assert_eq!(readable("a\\nb\u{202e}c\u{7}"), "a b c");
        assert_eq!(readable(&"x".repeat(5000)).len(), MAX_NAME);
    }

    #[test]
    fn sandboxes_and_programs_are_recognized() {
        let words = |line: &str| split(line).unwrap();
        for (line, expected, kind) in [
            (
                "/usr/bin/flatpak run org.x.Y",
                "/usr/bin/flatpak",
                Some("Flatpak"),
            ),
            (
                "env BAMF_DESKTOP_FILE_HINT=/x.desktop /snap/bin/firefox",
                "/snap/bin/firefox",
                Some("Snap"),
            ),
            ("env A=b app --flatpak", "app", None),
            ("app", "app", None),
        ] {
            let command = words(line);
            assert_eq!(program(&command), Some(expected));
            assert_eq!(sandbox(&command), kind, "{line}");
        }
        assert_eq!(program(&words("env -i app")), None);
        assert_eq!(base("/usr/bin/app"), "app");
    }
}
