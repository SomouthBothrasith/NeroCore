use directories::ProjectDirs;
use nerocore_engine::config::Config;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub struct Paths {
    pub config: PathBuf,
    pub logs: PathBuf,
    pub history: PathBuf,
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
            runtime: dirs
                .runtime_dir()
                .map(Path::to_owned)
                .unwrap_or_else(|| dirs.cache_dir().join("run")),
        })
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
