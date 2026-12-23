//! What the colours must hold for everybody, in both themes.
use super::*;

const LEVELS: [Level; 5] = [
    Level::Normal,
    Level::Elevated,
    Level::High,
    Level::Critical,
    Level::Emergency,
];

/// The contrast of two colours as in WCAG 2, from 1 to 21.
pub fn contrast(a: Color, b: Color) -> f32 {
    let light = |c: Color| {
        let c = egui::Rgba::from(c);
        0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b() + 0.05
    };
    let (a, b) = (light(a), light(b));
    a.max(b) / a.min(b)
}

#[test]
fn every_text_colour_is_readable_on_every_surface() {
    for light in [false, true] {
        let p = Palette::new(light);
        for below in [p.bg, p.card, p.raised] {
            for ink in [p.text, p.dim, p.blue, p.green, p.yellow, p.red] {
                let ratio = contrast(ink, below);
                assert!(ratio >= 4.5, "{ink:?} on {below:?}: {ratio}");
            }
            let ratio = contrast(p.mark, below);
            assert!(ratio >= 3., "the focus on {below:?}: {ratio}");
        }
        for (ink, below) in [
            (p.on_accent, p.accent),
            (p.on_side, p.side),
            (p.side_dim, p.side),
            (p.text, p.hero),
            (p.dim, p.hero),
        ] {
            let ratio = contrast(ink, below);
            assert!(ratio >= 4.5, "{ink:?} on {below:?}: {ratio}");
        }
        // The sign and the name of the level, on the panel and on the page.
        for ink in LEVELS.iter().filter_map(|l| p.alarm(Some(*l))) {
            for below in [p.hero, p.bg] {
                let ratio = contrast(ink, below);
                assert!(ratio >= 4.5, "{ink:?} on {below:?}: {ratio}");
            }
        }
        for below in [p.bg, p.card] {
            assert!(contrast(p.edge, below) >= 3., "edges of controls");
        }
        for level in LEVELS {
            assert!(contrast(p.pressure(level), p.card) >= 3., "{level:?}");
        }
    }
}

/// The red of a button or a selection is not the red of danger.
#[test]
fn the_accent_is_not_the_colour_of_danger() {
    for light in [false, true] {
        let p = Palette::new(light);
        for accent in [p.accent, p.mark] {
            let heat = LEVELS.iter().filter_map(|l| p.alarm(Some(*l)));
            for danger in heat.chain([p.red, p.pressure(Level::Critical)]) {
                let d = ram::tests::seen(accent, danger);
                assert!(d >= 7., "{accent:?} and {danger:?} differ by {d}");
            }
        }
    }
}

#[test]
fn levels_stay_apart_for_colour_blind_people() {
    for light in [false, true] {
        let p = Palette::new(light);
        for (i, a) in LEVELS.iter().enumerate() {
            for b in &LEVELS[..i] {
                let d = ram::tests::distance(p.pressure(*a), p.pressure(*b));
                assert!(d >= 8., "{a:?} and {b:?} differ by {d}");
            }
        }
    }
}
