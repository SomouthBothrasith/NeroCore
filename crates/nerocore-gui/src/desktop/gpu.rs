//! Laptops with an integrated and an NVIDIA GPU install two OpenGL vendors.
//! libglvnd loads every EGL vendor it finds, so the NVIDIA driver loads even
//! when Mesa drives every display. Offering the dashboard only Mesa's vendor
//! saves about 40 MiB in that case.
use nerocore_engine::config::GpuDrivers;
use std::{
    ffi::OsStr,
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

/// Set for a restarted dashboard: `display` with only Mesa's vendor, `all`
/// after that start failed.
const MARKER: &str = "NEROCORE_GPU_DRIVERS";
const VENDOR: &str = "__EGL_VENDOR_LIBRARY_FILENAMES";
/// Replaces the Mesa vendor file. Only for diagnosing the fallback.
const OVERRIDE: &str = "NEROCORE_EGL_VENDOR_FILE";
/// Variables through which the user chooses a GPU or GL vendor. Software
/// rendering is Mesa's, so `LIBGL_ALWAYS_SOFTWARE` is compatible.
const USER_CHOICES: [&str; 5] = [
    "DRI_PRIME",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__GLX_VENDOR_LIBRARY_NAME",
    "__EGL_VENDOR_LIBRARY_FILENAMES",
    "__EGL_VENDOR_LIBRARY_DIRS",
];
/// Kernel drivers of GPUs that Mesa renders on.
const MESA_KERNEL_DRIVERS: [&str; 5] = ["i915", "xe", "amdgpu", "radeon", "nouveau"];
const VENDOR_DIRS: [&str; 2] = ["/etc/glvnd/egl_vendor.d", "/usr/share/glvnd/egl_vendor.d"];

#[derive(Debug, PartialEq)]
struct Card {
    driver: String,
    connected: usize,
}

/// DRM cards under `root`, normally `/sys/class/drm`, with their kernel
/// driver and number of connected displays.
fn cards(root: &Path) -> Vec<Card> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let mut cards: Vec<_> = names
        .iter()
        .filter(|n| {
            n.strip_prefix("card")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|card| {
            let driver = fs::read_link(root.join(card).join("device/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let prefix = format!("{card}-");
            let connected = names
                .iter()
                .filter(|n| n.starts_with(&prefix))
                .filter(|n| {
                    fs::read_to_string(root.join(n).join("status"))
                        .is_ok_and(|s| s.trim() == "connected")
                })
                .count();
            (card.clone(), Card { driver, connected })
        })
        .collect();
    cards.sort_by(|a, b| a.0.cmp(&b.0));
    cards.into_iter().map(|(_, card)| card).collect()
}

/// Mesa's EGL vendor file, if another vendor is installed beside it.
fn mesa_vendor(dirs: &[&Path]) -> Option<PathBuf> {
    let files: Vec<PathBuf> = dirs
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new("json")))
        .collect();
    let mesa = files
        .iter()
        .find(|f| fs::read_to_string(f).is_ok_and(|t| t.contains("libEGL_mesa")))?;
    (files.len() > 1).then(|| mesa.clone())
}

/// The vendor file to restrict the dashboard to, or `None` for every driver.
/// Every connected display must be on a GPU that Mesa drives. An NVIDIA GPU
/// shows its connected displays only with kernel modesetting, so without it
/// the dashboard keeps every driver.
fn choose(
    setting: GpuDrivers,
    user_choice: bool,
    cards: &[Card],
    nvidia_modesetting: bool,
    mesa: Option<PathBuf>,
) -> Option<PathBuf> {
    if setting == GpuDrivers::All || user_choice {
        return None;
    }
    let mut displays = cards.iter().filter(|c| c.connected > 0).peekable();
    let mesa_displays = displays.peek().is_some()
        && displays.all(|c| MESA_KERNEL_DRIVERS.contains(&c.driver.as_str()));
    let nvidia_visible = nvidia_modesetting || cards.iter().all(|c| c.driver != "nvidia");
    if mesa_displays && nvidia_visible {
        mesa
    } else {
        None
    }
}

/// Restart once with only Mesa's EGL vendor when that is safe. Returns when
/// no restart is needed or the restart failed.
pub fn restrict(setting: impl FnOnce() -> GpuDrivers) {
    if std::env::var_os(MARKER).is_some() {
        return;
    }
    let user_choice = USER_CHOICES.iter().any(|v| std::env::var_os(v).is_some());
    let mesa = match std::env::var_os(OVERRIDE) {
        Some(file) => Some(PathBuf::from(file)),
        None => mesa_vendor(&VENDOR_DIRS.map(Path::new)),
    };
    let modesetting = fs::read_to_string("/sys/module/nvidia_drm/parameters/modeset")
        .is_ok_and(|s| s.trim() == "Y");
    let cards = cards(Path::new("/sys/class/drm"));
    let Some(vendor) = choose(setting(), user_choice, &cards, modesetting, mesa) else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let e = Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(VENDOR, vendor)
        .env(MARKER, "display")
        .exec();
    eprintln!("nerocore-gui: could not restart with only the display GPU's driver ({e})");
}

/// After a failed start with only Mesa's vendor, restart with every driver.
/// Returns when the start was not restricted or the restart failed.
pub fn fall_back(error: &dyn std::fmt::Display) {
    if std::env::var_os(MARKER).as_deref() != Some(OsStr::new("display")) {
        return;
    }
    eprintln!(
        "nerocore-gui: the window could not start with only the display GPU's driver ({error}). Retrying with every driver."
    );
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let e = Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env_remove(VENDOR)
        .env(MARKER, "all")
        .exec();
    eprintln!("nerocore-gui: restart failed ({e})");
}

/// Programs the dashboard starts get the user's driver choice, not its own.
pub fn clean(cmd: &mut Command) {
    clean_after(std::env::var_os(MARKER), cmd);
}

/// `marker` says how this process was started.
fn clean_after(marker: Option<std::ffi::OsString>, cmd: &mut Command) {
    match marker {
        Some(m) if m == "display" => {
            cmd.env_remove(VENDOR).env_remove(MARKER);
        }
        Some(_) => {
            cmd.env_remove(MARKER);
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(driver: &str, connected: usize) -> Card {
        Card {
            driver: driver.into(),
            connected,
        }
    }

    #[test]
    fn restricts_only_when_mesa_drives_every_display() {
        let mesa = || Some(PathBuf::from("/usr/share/glvnd/egl_vendor.d/50_mesa.json"));
        let d = GpuDrivers::Display;
        // This laptop: displays on Intel, NVIDIA without outputs.
        let hybrid = [card("nvidia", 0), card("i915", 2)];
        assert_eq!(choose(d, false, &hybrid, true, mesa()), mesa());
        assert_eq!(
            choose(
                d,
                false,
                &[card("amdgpu", 1), card("nvidia", 0)],
                true,
                mesa()
            ),
            mesa()
        );
        // A display on NVIDIA, or NVIDIA without modesetting, keeps every driver.
        assert_eq!(
            choose(
                d,
                false,
                &[card("i915", 1), card("nvidia", 1)],
                true,
                mesa()
            ),
            None
        );
        assert_eq!(choose(d, false, &hybrid, false, mesa()), None);
        assert_eq!(choose(d, false, &[card("nvidia", 1)], true, mesa()), None);
        // The user's choice, the setting, a missing second vendor, no
        // connected display or an unknown display driver keep every driver.
        assert_eq!(choose(d, true, &hybrid, true, mesa()), None);
        assert_eq!(choose(GpuDrivers::All, false, &hybrid, true, mesa()), None);
        assert_eq!(choose(d, false, &hybrid, true, None), None);
        assert_eq!(choose(d, false, &[card("i915", 0)], true, mesa()), None);
        assert_eq!(
            choose(d, false, &[card("simpledrm", 1)], true, mesa()),
            None
        );
        assert_eq!(choose(d, false, &[], true, mesa()), None);
    }

    #[test]
    fn reads_cards_and_vendors_from_their_directories() {
        let root = tempfile::tempdir().unwrap();
        let drm = root.path().join("drm");
        for (card, driver) in [("card0", "nvidia"), ("card1", "i915")] {
            let dir = root.path().join("drivers").join(driver);
            fs::create_dir_all(&dir).unwrap();
            fs::create_dir_all(drm.join(card).join("device")).unwrap();
            std::os::unix::fs::symlink(&dir, drm.join(card).join("device/driver")).unwrap();
        }
        for (port, status) in [
            ("card1-eDP-1", "connected"),
            ("card1-DP-1", "disconnected"),
            ("card1-HDMI-A-2", "connected\n"),
        ] {
            fs::create_dir_all(drm.join(port)).unwrap();
            fs::write(drm.join(port).join("status"), status).unwrap();
        }
        fs::create_dir_all(drm.join("renderD128")).unwrap();
        assert_eq!(cards(&drm), [card("nvidia", 0), card("i915", 2)]);
        assert!(cards(&root.path().join("missing")).is_empty());

        let vendors = root.path().join("vendors");
        fs::create_dir_all(&vendors).unwrap();
        let mesa = vendors.join("50_mesa.json");
        fs::write(&mesa, r#"{"ICD":{"library_path":"libEGL_mesa.so.0"}}"#).unwrap();
        assert_eq!(mesa_vendor(&[&vendors]), None, "Mesa alone gains nothing");
        fs::write(
            vendors.join("10_nvidia.json"),
            r#"{"ICD":{"library_path":"libEGL_nvidia.so.0"}}"#,
        )
        .unwrap();
        assert_eq!(
            mesa_vendor(&[&vendors, &root.path().join("missing")]),
            Some(mesa)
        );
    }

    #[test]
    fn started_programs_lose_only_the_dashboards_own_choice() {
        // The marker is absent in the test process, so nothing is removed.
        let mut cmd = Command::new("true");
        cmd.env(VENDOR, "/user/choice.json");
        clean(&mut cmd);
        assert!(cmd.get_envs().any(|(k, v)| k == VENDOR && v.is_some()));
        // A restricted dashboard chose the vendor itself. After the retry
        // with every driver, the vendor is the user's.
        for (marker, removed) in [("all", &[MARKER][..]), ("display", &[MARKER, VENDOR])] {
            let mut cmd = Command::new("true");
            clean_after(Some(marker.into()), &mut cmd);
            let gone = |name: &str| cmd.get_envs().any(|(k, v)| k == name && v.is_none());
            for name in [MARKER, VENDOR] {
                assert_eq!(gone(name), removed.contains(&name), "{marker} {name}");
            }
        }
    }
}
