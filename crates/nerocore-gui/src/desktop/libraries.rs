//! The window toolkit opens the display libraries itself. It panics without
//! some of them, such as libxkbcommon-x11. Checking first lets the dashboard
//! say what to install.
use std::ffi::{CStr, OsString};

const WAYLAND: [&CStr; 4] = [
    c"libwayland-client.so.0",
    c"libwayland-egl.so.1",
    c"libxkbcommon.so.0",
    c"libEGL.so.1",
];
/// OpenGL is not listed, because either libEGL or libGL is enough.
const X11: [&CStr; 7] = [
    c"libX11.so.6",
    c"libX11-xcb.so.1",
    c"libXcursor.so.1",
    c"libXi.so.6",
    c"libXrender.so.1",
    c"libxkbcommon.so.0",
    c"libxkbcommon-x11.so.0",
];

/// The libraries of the display that winit will choose, with its own rule.
fn needed(env: impl Fn(&str) -> Option<OsString>) -> &'static [&'static CStr] {
    let set = |name| env(name).is_some_and(|v| !v.is_empty());
    if set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET") {
        &WAYLAND
    } else if set("DISPLAY") {
        &X11
    } else {
        &[]
    }
}

/// A library that loads stays loaded, because the window needs it next.
fn loads(name: &CStr) -> bool {
    // SAFETY: `name` ends with a NUL byte. These are the same libraries the
    // window opens on this thread, so their initializers run either way.
    !unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY) }.is_null()
}

fn explain(names: &[&CStr], loads: impl Fn(&CStr) -> bool) -> Option<String> {
    let missing: Vec<_> = names
        .iter()
        .filter(|name| !loads(name))
        .map(|name| name.to_string_lossy())
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "The dashboard cannot open because these libraries are missing: {}. Install the packages that contain them. Monitoring does not need them.",
            missing.join(", ")
        )
    })
}

/// What to tell the user if the dashboard cannot open on this display.
pub fn missing() -> Option<String> {
    explain(needed(|name| std::env::var_os(name)), loads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_display_that_will_be_used() {
        let with = |vars: &'static [(&str, &str)]| {
            needed(move |name| {
                let (_, value) = vars.iter().find(|(k, _)| *k == name)?;
                Some(value.into())
            })
        };
        assert_eq!(with(&[("DISPLAY", ":0")]), X11);
        assert_eq!(
            with(&[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "wayland-0")]),
            WAYLAND
        );
        assert_eq!(with(&[("WAYLAND_SOCKET", "5")]), WAYLAND);
        assert_eq!(with(&[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "")]), X11);
        assert!(with(&[("DISPLAY", "")]).is_empty());
    }

    #[test]
    fn names_only_the_missing_libraries() {
        let text = explain(&X11, |name| !name.to_bytes().starts_with(b"libxkb")).unwrap();
        assert!(
            text.contains(": libxkbcommon.so.0, libxkbcommon-x11.so.0. Install"),
            "{text}"
        );
        assert_eq!(explain(&X11, |_| true), None);
        assert!(loads(c"libc.so.6"));
        assert!(!loads(c"libnerocore-does-not-exist.so.1"));
    }
}
