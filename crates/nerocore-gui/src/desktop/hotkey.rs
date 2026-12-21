//! Global emergency hotkey through an X11 passive key grab. Wayland offers no
//! portable global shortcut API, so there the user binds `--run-recovery` in
//! the compositor instead.
use nerocore_engine::config::{ALT, CTRL, SHIFT, SUPER, hotkey};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{ConnectionExt, GrabMode, ModMask},
    },
};

pub fn available() -> Result<(), String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s == "wayland")
    {
        return Err("Global hotkeys are unavailable on Wayland. Bind `nerocore-gui --run-recovery` to a shortcut in your compositor instead.".into());
    }
    if std::env::var_os("DISPLAY").is_none() {
        return Err("No X11 display, so the emergency hotkey is unavailable.".into());
    }
    Ok(())
}

/// X11 keysyms for the canonical keys accepted by [`hotkey`].
pub fn keysyms(key: &str) -> Vec<u32> {
    let b = key.as_bytes();
    match (b.len(), b.first()) {
        (1, Some(c)) if c.is_ascii_uppercase() => vec![*c as u32 + 0x20, *c as u32],
        (1, Some(c)) if c.is_ascii_digit() => vec![*c as u32],
        _ => key[1..]
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=12).contains(n))
            .map(|n| vec![0xffbe + n - 1])
            .unwrap_or_default(),
    }
}

fn mask(mods: u8) -> ModMask {
    let mut m = ModMask::from(0u16);
    for (bit, x) in [
        (SHIFT, ModMask::SHIFT),
        (CTRL, ModMask::CONTROL),
        (ALT, ModMask::M1),
        (SUPER, ModMask::M4),
    ] {
        if mods & bit != 0 {
            m |= x;
        }
    }
    m
}

/// Grab the shortcut on the root window and call `on_press` for each press.
pub fn listen(spec: &str, on_press: impl Fn() + Send + 'static) -> Result<(), String> {
    available()?;
    let (mods, key) = hotkey(spec)?;
    let (conn, screen) = x11rb::connect(None).map_err(|e| format!("X11 connection failed: {e}"))?;
    let setup = conn.setup();
    let root = setup.roots[screen].root;
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let err = |e: &dyn std::fmt::Display| format!("Hotkey registration failed: {e}");
    let map = conn
        .get_keyboard_mapping(min, max - min + 1)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|e| err(&e))?;
    let wanted = keysyms(&key);
    let per = map.keysyms_per_keycode.max(1) as usize;
    let code = map
        .keysyms
        .chunks(per)
        .position(|syms| syms.iter().any(|s| wanted.contains(s)))
        .map(|i| min + i as u8)
        .ok_or_else(|| format!("No key on this keyboard layout produces {key}"))?;
    let base = mask(mods);
    // Also grab with Caps Lock and Num Lock, which X11 reports as modifiers.
    for extra in [0u16, 2, 16, 18] {
        conn.grab_key(
            true,
            root,
            base | ModMask::from(extra),
            code,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .map_err(|e| err(&e))?
        .check()
        .map_err(|_| format!("{spec} is already used by another application"))?;
    }
    conn.flush().map_err(|e| err(&e))?;
    std::thread::Builder::new()
        .name("hotkey".into())
        .spawn(move || {
            while let Ok(event) = conn.wait_for_event() {
                if let Event::KeyPress(e) = event
                    && e.detail == code
                {
                    on_press();
                }
            }
        })
        .map_err(|e| err(&e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_map_to_keysyms() {
        assert_eq!(keysyms("M"), [0x6d, 0x4d]);
        assert_eq!(keysyms("7"), [0x37]);
        assert_eq!(keysyms("F1"), [0xffbe]);
        assert_eq!(keysyms("F12"), [0xffc9]);
        assert!(keysyms("F13").is_empty());
        assert_eq!(u16::from(mask(CTRL | ALT)), 4 | 8);
    }
}
