use directories::ProjectDirs;
use nerocore_engine::{
    config::Config,
    incident_report::{IncidentReport, outcome},
    incidents::Line,
};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub struct Paths {
    pub config: PathBuf,
    pub logs: PathBuf,
    pub history: PathBuf,
    /// Incident records, the only files with app names.
    pub incidents: PathBuf,
    pub runtime: PathBuf,
}

impl Paths {
    pub fn discover() -> io::Result<Self> {
        let dirs = ProjectDirs::from("org", "NeroCore", "nerocore")
            .ok_or_else(|| io::Error::other("no per-user storage directory"))?;
        let state = dirs.state_dir().unwrap_or(dirs.data_local_dir());
        Ok(Self {
            config: dirs.config_dir().join("config.toml"),
            logs: state.join("logs"),
            history: state.join("history"),
            incidents: state.join("incidents"),
            runtime: dirs
                .runtime_dir()
                .map(Path::to_owned)
                .unwrap_or_else(|| dirs.cache_dir().join("run")),
        })
    }
}

/// One file of the incident folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncidentFile {
    /// Unix time of its start, unique in the folder.
    pub id: u64,
    pub path: PathBuf,
    pub bytes: u64,
}

pub fn incident_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("incident-{id}.jsonl"))
}

/// The incident records in `dir`, the oldest first. Other files are ignored.
pub fn incidents(dir: &Path) -> io::Result<Vec<IncidentFile>> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err(io::Error::other("invalid incident directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let id = name
            .strip_prefix("incident-")
            .and_then(|s| s.strip_suffix(".jsonl"))
            .and_then(|s| s.parse::<u64>().ok());
        let Some(id) = id.filter(|id| incident_path(dir, *id) == entry.path()) else {
            continue;
        };
        // It may have been deleted since it was listed.
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        files.push(IncidentFile {
            id,
            path: entry.path(),
            bytes: metadata.len(),
        });
    }
    files.sort_by_key(|f| f.id);
    Ok(files)
}

/// The most incident records that are kept, and the most bytes of one.
pub const MAX_INCIDENTS: usize = 20;
pub const MAX_INCIDENT: u64 = 256 * 1024;

/// Read a file of the incident folder. Whatever is in the folder, this never
/// reads more than twice the size of the largest record.
pub fn read_incident_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(2 * MAX_INCIDENT)
        .read_to_end(&mut data)?;
    Ok(data)
}

/// The lines of a record. Damaged ones are skipped, such as one that is just
/// being written.
pub fn parse_incident(data: &[u8]) -> Vec<Line> {
    data.split(|b| *b == b'\n')
        .filter_map(|l| serde_json::from_slice(l).ok())
        .collect()
}

/// Explain one record. `None` if nothing in it can be read. Clients call this
/// themselves, so that it also works without a daemon and never disturbs one.
pub fn incident_report(
    file: &IncidentFile,
    daemon_runs: bool,
) -> io::Result<Option<IncidentReport>> {
    let lines = parse_incident(&read_incident_file(&file.path)?);
    if lines.is_empty() {
        return Ok(None);
    }
    let ended = outcome(&lines, crate::boot_id().as_deref(), daemon_runs);
    Ok(Some(IncidentReport::new(file.id, &lines, ended)))
}

/// The newest records, the newest first.
pub fn newest_incidents(dir: &Path) -> io::Result<Vec<IncidentFile>> {
    let mut files = incidents(dir)?;
    files.reverse();
    files.truncate(MAX_INCIDENTS);
    Ok(files)
}

const DISMISSED: &str = "dismissed.json";

/// Records that the user does not want to be told about again.
pub fn dismissed(dir: &Path) -> Vec<u64> {
    let read = || {
        let mut data = Vec::new();
        let file = fs::File::open(dir.join(DISMISSED)).ok()?;
        file.take(4096).read_to_end(&mut data).ok()?;
        serde_json::from_slice(&data).ok()
    };
    read().unwrap_or_default()
}

/// Replace that list. Nothing is created if the records were deleted.
pub fn dismiss(dir: &Path, ids: &[u64]) -> io::Result<()> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other("invalid incident directory"));
    }
    let ids = &ids[..ids.len().min(MAX_INCIDENTS)];
    let data = serde_json::to_vec(ids)?;
    atomic_write(&dir.join(DISMISSED), |f| f.write_all(&data))
}

/// Delete copies that [`atomic_write`] left behind in a crash. Never call this
/// while the daemon may be writing, unless the records are to be deleted.
pub fn delete_copies(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".tmp") {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Delete all incident records and return their number. This is safe while the
/// daemon runs: it never writes to a record that is gone.
pub fn delete_incidents(dir: &Path) -> io::Result<usize> {
    let mut deleted = 0;
    for file in incidents(dir)? {
        match fs::remove_file(file.path) {
            Ok(()) => deleted += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    match fs::remove_file(dir.join(DISMISSED)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    match delete_copies(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(deleted),
    }
}

pub fn load(path: &Path) -> io::Result<Config> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => return Err(e),
    };
    parse_file(file)
}

/// Import requires an existing file. A missing file must never reset a draft.
pub fn import(path: &Path) -> io::Result<Config> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::other("configuration must be a regular file"));
    }
    parse_file(fs::File::open(path)?)
}
fn parse_file(file: fs::File) -> io::Result<Config> {
    let mut text = String::new();
    file.take(65537).read_to_string(&mut text)?;
    if text.len() > 65536 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "config exceeds 64 KiB",
        ));
    }
    Config::parse(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Retain the original file and expose the failure to the caller.
pub fn load_or_safe(path: &Path) -> (Config, Option<io::Error>) {
    match load(path) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

pub fn save(path: &Path, config: &Config) -> io::Result<()> {
    let text = config.encode().map_err(io::Error::other)?;
    if text.len() > 65536 {
        return Err(io::Error::other("config exceeds 64 KiB"));
    }
    // Refuse to overwrite a damaged configuration. Recovery is explicit.
    load(path)?;
    atomic_write(path, |f| f.write_all(text.as_bytes()))
}

pub fn atomic_write(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    write(tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_and_invalid_updates_preserve_previous_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut c = load(&path).unwrap();
        assert_eq!(c, Config::default());
        c.ui.start_minimized = true;
        save(&path, &c).unwrap();
        let failed = atomic_write(&path, |f| {
            f.write_all(b"version=1\n[automation]\nenabled=true")?;
            Err(io::Error::other("interrupted"))
        });
        assert!(failed.is_err());
        let mut bad = c.clone();
        bad.automation.enabled = true;
        bad.monitor.high_interval_ms = 0;
        assert!(save(&path, &bad).is_err());
        assert_eq!(load(&path).unwrap(), c);
    }

    #[test]
    fn import_bounds_input_and_requires_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings");
        assert!(import(&path).is_err());
        assert!(import(dir.path()).is_err());
        fs::write(&path, vec![b' '; 65537]).unwrap();
        assert_eq!(
            import(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(load(&path).is_err());
    }

    #[test]
    fn deleting_incidents_touches_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("incidents");
        assert_eq!(delete_incidents(&root).unwrap(), 0);
        fs::create_dir(&root).unwrap();
        let keep = [
            "state.json",
            "incident-07.jsonl",
            "incident-x.jsonl",
            "note",
        ];
        for name in keep {
            fs::write(root.join(name), "x").unwrap();
        }
        fs::create_dir(incident_path(&root, 3)).unwrap();
        for id in [20, 7] {
            fs::write(incident_path(&root, id), "12345").unwrap();
        }
        dismiss(&root, &[7]).unwrap();
        assert_eq!(dismissed(&root), [7]);
        // A copy that was being written during a crash. It has names, too.
        fs::write(root.join(".tmpAbC"), "x").unwrap();
        let files = incidents(&root).unwrap();
        assert_eq!(files.iter().map(|f| f.id).collect::<Vec<_>>(), [7, 20]);
        assert_eq!(files[0].bytes, 5);
        assert_eq!(delete_incidents(&root).unwrap(), 2);
        assert!(!root.join(".tmpAbC").exists() && !root.join(DISMISSED).exists());
        assert!(incidents(&root).unwrap().is_empty());
        assert!(keep.iter().all(|name| root.join(name).exists()));
        assert!(incidents(&root.join("note")).is_err());
    }

    #[test]
    fn records_are_read_within_limits_and_without_damaged_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let sample = r#"{"sample":{"unix_seconds":7,"level":"High","available_bytes":{"Value":5},"swap_used_bytes":{"Missing":"Io"},"shared_bytes":{"Value":1}}}"#;
        for id in 1..=30 {
            let text = format!("not json\n{sample}\n{{\"sample\":{{\"unix_se");
            fs::write(incident_path(root, id), text).unwrap();
        }
        fs::write(incident_path(root, 40), "nothing").unwrap();
        // Written by something else. Only the start is read.
        let mut huge = format!("{sample}\n").repeat(9000);
        huge.push_str(&sample.replace(":5}", ":1}"));
        assert!(huge.len() as u64 > 2 * MAX_INCIDENT);
        fs::write(incident_path(root, 41), &huge).unwrap();
        let files = newest_incidents(root).unwrap();
        assert_eq!(files.len(), MAX_INCIDENTS);
        assert_eq!((files[0].id, files[2].id), (41, 30));
        let read = |i: usize| incident_report(&files[i], false).unwrap();
        assert_eq!(read(0).unwrap().lowest.unwrap().available_bytes, 5);
        assert!(read(1).is_none());
        let one = read(2).unwrap();
        assert_eq!((one.id, one.last, one.chart.len()), (30, 7, 1));
        fs::remove_file(&files[2].path).unwrap();
        assert!(incident_report(&files[2], false).is_err());

        assert!(newest_incidents(&root.join("none")).unwrap().is_empty());
        assert!(dismissed(root).is_empty());
        assert!(dismiss(&root.join("none"), &[1]).is_err());
        assert!(!root.join("none").exists());
        fs::write(root.join(DISMISSED), "[1,").unwrap();
        assert!(dismissed(root).is_empty());
        dismiss(root, &(0..99).collect::<Vec<_>>()).unwrap();
        assert_eq!(dismissed(root).len(), MAX_INCIDENTS);
    }

    #[test]
    fn corrupt_input_is_retained() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[invalid").unwrap();
        let (config, error) = load_or_safe(&path);
        assert!(error.is_some());
        assert_eq!(config, Config::default());
        assert!(save(&path, &config).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "[invalid");
    }
}
