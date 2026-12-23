//! The NeroCore mark: a sealing circle of two interlocked squares around a
//! four-point star. `packaging/linux/org.nerocore.NeroCore.svg` is the full
//! application icon. This module draws the same geometry without an image
//! decoder: vector shapes for the sidebar and small rasters for the window
//! and tray icons.
//!
//! Lengths are fractions of the seal's outer ring radius unless noted.
use std::f32::consts::TAU;

/// Inner ring, and the circle the square corners lock onto.
const RING: f32 = 0.875;
const SQUARE: f32 = 0.6875;
const CORE_RING: f32 = 0.354;
const STAR_OUT: f32 = 0.29;
const STAR_IN: f32 = 0.094;

/// Clockwise from 12 o'clock, in screen coordinates where y grows downward.
fn polar(r: f32, turn: f32) -> (f32, f32) {
    let a = turn * TAU;
    (r * a.sin(), -r * a.cos())
}

/// A four-point star, tips first, starting at the top.
pub fn star(outer: f32, inner: f32) -> [(f32, f32); 8] {
    std::array::from_fn(|i| polar(if i % 2 == 0 { outer } else { inner }, i as f32 / 8.))
}

fn square(r: f32, turn: f32) -> [(f32, f32); 4] {
    std::array::from_fn(|i| polar(r, turn + i as f32 / 4.))
}

pub fn inside(p: (f32, f32), poly: &[(f32, f32)]) -> bool {
    let mut odd = false;
    for (i, &a) in poly.iter().enumerate() {
        let b = poly[(i + 1) % poly.len()];
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) / (b.1 - a.1) * (b.0 - a.0) {
            odd = !odd;
        }
    }
    odd
}

fn outline_distance(p: (f32, f32), poly: &[(f32, f32)]) -> f32 {
    let mut best = f32::MAX;
    for (i, &a) in poly.iter().enumerate() {
        let b = poly[(i + 1) % poly.len()];
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let t = (((p.0 - a.0) * ex + (p.1 - a.1) * ey) / (ex * ex + ey * ey)).clamp(0., 1.);
        best = best.min((p.0 - a.0 - t * ex).hypot(p.1 - a.1 - t * ey));
    }
    best
}

pub fn in_star(p: (f32, f32), outer: f32, inner: f32) -> bool {
    inside(p, &star(outer, inner))
}

/// Straight RGBA, 0..1.
pub type Rgba = [f32; 4];

pub fn hex(n: u32, alpha: f32) -> Rgba {
    let c = |s: u32| ((n >> s) & 0xff) as f32 / 255.;
    [c(16), c(8), c(0), alpha]
}

fn over(dst: Rgba, src: Rgba) -> Rgba {
    let a = src[3] + dst[3] * (1. - src[3]);
    if a <= 0. {
        return [0.; 4];
    }
    let mix = |i: usize| (src[i] * src[3] + dst[i] * dst[3] * (1. - src[3])) / a;
    [mix(0), mix(1), mix(2), a]
}

fn lerp(a: Rgba, b: Rgba, t: f32) -> Rgba {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0., 1.))
}

/// Renders `shade` at 4×4 samples per pixel. Coordinates run from -1 to 1
/// across the image. Returns ARGB bytes in row order, as the tray expects.
pub fn raster(size: i32, shade: impl Fn((f32, f32)) -> Rgba) -> Vec<u8> {
    const N: i32 = 4;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4];
            for sy in 0..N {
                for sx in 0..N {
                    let u =
                        |v: i32, s: i32| ((v * N + s) as f32 + 0.5) / (size * N) as f32 * 2. - 1.;
                    let c = shade((u(x, sx), u(y, sy)));
                    for i in 0..3 {
                        acc[i] += c[i] * c[3];
                    }
                    acc[3] += c[3];
                }
            }
            let n = (N * N) as f32;
            let a = acc[3] / n;
            let ch = |i: usize| {
                if a > 0. {
                    (acc[i] / n / a * 255.).round() as u8
                } else {
                    0
                }
            };
            out.extend_from_slice(&[(a * 255.).round() as u8, ch(0), ch(1), ch(2)]);
        }
    }
    out
}

/// The application icon: the seal on a dark rounded tile, drawn with
/// strokes heavy enough to survive 32 to 64 pixels.
pub fn app_icon(size: i32) -> Vec<u8> {
    let ink = hex(0xf4efe4, 1.);
    let lock = hex(0xe8344e, 1.);
    let squares = [square(SQUARE, 0.), square(SQUARE, 1. / 8.)];
    let star = star(STAR_OUT, STAR_IN);
    // The tile spans 232 of the SVG's 256 units and the ring radius is 96.
    let tile = 232. / 256.;
    let ring = 96. / 128.;
    raster(size, |(x, y)| {
        let (cx, cy) = (x.abs() - (tile - 0.453), y.abs() - (tile - 0.453));
        let corner = cx.max(0.).hypot(cy.max(0.)) + cx.max(cy).min(0.) - 0.453;
        if corner > 0. {
            return [0.; 4];
        }
        let t = (x + y + 2.) / 4.;
        let mut px = lerp(hex(0x1c1c20, 1.), hex(0x050506, 1.), t);
        let d = x.hypot(y);
        px = over(px, hex(0xc8102e, 0.35 * (1. - d / 0.9).max(0.)));
        // Seal coordinates: outer ring radius 1.
        let p = (x / ring, y / ring);
        let r = d / ring;
        let w = 0.055;
        let stroke = |dist: f32, width: f32| dist.abs() < width / 2.;
        if stroke(r - 1., w * 1.3) || stroke(r - RING, w * 0.8) || stroke(r - CORE_RING, w * 0.6) {
            px = over(px, ink);
        }
        // A ring of twenty dots stands in for the SVG's runes.
        let slot = ((p.0.atan2(-p.1) / TAU).rem_euclid(1.) * 20.).fract() - 0.5;
        if (slot * TAU / 20. * r).hypot(r - (RING + SQUARE) / 2.) < 0.045 {
            px = over(px, hex(0xf4efe4, 0.75));
        }
        if squares.iter().any(|s| outline_distance(p, s) < w / 2.) {
            px = over(px, ink);
        }
        for i in 0..8 {
            let c = polar(SQUARE, i as f32 / 8.);
            if (p.0 - c.0).hypot(p.1 - c.1) < 0.075 {
                px = over(px, lock);
            }
        }
        px = over(px, hex(0xe8344e, 0.7 * (1. - r / 0.5).max(0.).powi(2)));
        if inside(p, &star) {
            let core = lerp(hex(0xffffff, 1.), hex(0xf6b5b0, 1.), r / (STAR_OUT * 0.6));
            px = over(
                px,
                lerp(
                    core,
                    hex(0xc8102e, 1.),
                    (r - STAR_OUT * 0.6) / (STAR_OUT * 0.4),
                ),
            );
        }
        px
    })
}

/// Paints the mark, without a tile, centered on `center`.
pub fn paint(painter: &eframe::egui::Painter, center: eframe::egui::Pos2, radius: f32, dark: bool) {
    use eframe::egui::{Color32, Shape, Stroke, pos2};
    let [ink, lock, core, heart] = if dark {
        [0xf4efe4, 0xe8344e, 0xe8344e, 0xffffff]
    } else {
        [0x14110d, 0xc8102e, 0xc8102e, 0xffe3de]
    }
    .map(|n| Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8));
    let at = |(x, y): (f32, f32)| pos2(center.x + x * radius, center.y + y * radius);
    let line = (radius / 11.).max(1.);
    painter.circle_stroke(center, radius - line / 2., Stroke::new(line * 1.3, ink));
    painter.circle_stroke(center, radius * RING, Stroke::new(line * 0.7, ink));
    painter.circle_stroke(
        center,
        radius * CORE_RING,
        Stroke::new(line * 0.6, ink.gamma_multiply(0.8)),
    );
    for turn in [0., 1. / 8.] {
        let points = square(SQUARE, turn).map(at).to_vec();
        painter.add(Shape::closed_line(points, Stroke::new(line, ink)));
    }
    for i in 0..8 {
        painter.circle_filled(at(polar(SQUARE, i as f32 / 8.)), line * 1.1, lock);
    }
    // The star is concave. Four convex kites and the square between their
    // inner corners cover it without antialiasing seams.
    let fill = |outer: f32, inner: f32, color: Color32| {
        let s = star(outer, inner).map(at);
        for tip in [0, 2, 4, 6] {
            let kite = vec![s[tip], s[(tip + 1) % 8], center, s[(tip + 7) % 8]];
            painter.add(Shape::convex_polygon(kite, color, Stroke::NONE));
        }
        painter.add(Shape::convex_polygon(
            vec![s[1], s[3], s[5], s[7]],
            color,
            Stroke::NONE,
        ));
    };
    fill(STAR_OUT, STAR_IN, core);
    fill(STAR_OUT * 0.5, STAR_IN * 0.5, heart);
}

/// The look of [`gauge`].
pub struct Ink {
    /// The part of the ring for the RAM in use, and the rest of it.
    pub band: eframe::egui::Color32,
    pub track: eframe::egui::Color32,
    /// The disc inside the ring.
    pub disc: eframe::egui::Color32,
    /// The two squares, on which the figure is written.
    pub plate: eframe::egui::Color32,
    /// The small locks around the squares.
    pub locks: eframe::egui::Color32,
    /// The width of the ring, as a part of the radius.
    pub width: f32,
    /// The ring breaks into this many parts. None if 0.
    pub parts: usize,
}

/// The seal as a large gauge: its outer ring fills with the RAM in use, 0 to 1,
/// around a disc with the two squares.
pub fn gauge(
    painter: &eframe::egui::Painter,
    center: eframe::egui::Pos2,
    radius: f32,
    ink: &Ink,
    used: f32,
) {
    use eframe::egui::{Shape, Stroke, pos2};
    let at = |(x, y): (f32, f32)| pos2(center.x + x * radius, center.y + y * radius);
    let middle = 1. - ink.width / 2.;
    let arc = |from: f32, to: f32, color| {
        let steps = ((to - from) * 120.).ceil().max(1.) as usize;
        let part = (0..=steps).map(|i| {
            let turn = from + (to - from) * i as f32 / steps as f32;
            at(polar(middle, turn))
        });
        let stroke = Stroke::new(radius * ink.width, color);
        painter.add(Shape::line(part.collect(), stroke));
    };
    let used = used.clamp(0.004, 1.);
    if ink.parts == 0 {
        arc(0., 1., ink.track);
        arc(0., used, ink.band);
    }
    for i in 0..ink.parts {
        let turn = |i: usize| i as f32 / ink.parts as f32;
        let (from, to) = (turn(i), turn(i + 1) - 0.012);
        arc(from, to, ink.track);
        if used > from {
            arc(from, to.min(used), ink.band);
        }
    }
    let disc = 1. - ink.width - 0.035;
    painter.circle_filled(center, radius * disc, ink.disc);
    for turn in [0., 1. / 8.] {
        let points = square(disc * 0.93, turn).map(at).to_vec();
        painter.add(Shape::convex_polygon(points, ink.plate, Stroke::NONE));
    }
    for i in 0..8 {
        // Between the corners, on the disc.
        let at = at(polar(disc * 0.86, (i as f32 + 0.5) / 8.));
        painter.circle_filled(at, radius * 0.022, ink.locks);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_alternates_tips_and_valleys() {
        let s = star(1., 0.25);
        assert!((s[0].1 + 1.).abs() < 1e-6, "first tip points up");
        assert!((s[2].0 - 1.).abs() < 1e-6, "second tip points right");
        assert!(in_star((0., 0.), 1., 0.25));
        assert!(in_star((0., -0.9), 1., 0.25));
        assert!(!in_star((0.5, -0.5), 1., 0.25), "valleys stay empty");
    }

    #[test]
    fn app_icon_is_a_rounded_tile_with_a_bright_core() {
        let n = 64;
        let px = app_icon(n);
        let at = |x: i32, y: i32| {
            let i = ((y * n + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        assert_eq!(at(0, 0)[0], 0, "rounded corners are transparent");
        assert_eq!(at(32, 8)[0], 255, "the tile is opaque");
        let core = at(32, 32);
        assert!(
            core[1] > 220 && core[2] > 200 && core[3] > 220,
            "core {core:?}"
        );
    }
}
