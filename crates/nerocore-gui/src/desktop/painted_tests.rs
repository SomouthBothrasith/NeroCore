//! The contrast of every text that is really painted, on every page and in every
//! state of the window.
use super::{colour_tests::contrast, tests::everywhere, *};
use eframe::egui::epaint::Shape;

fn over(below: Color, above: Color) -> Color {
    let a = f32::from(above.a()) / 255.;
    let mix = |b: u8, a_: u8| (f32::from(b) * (1. - a) + f32::from(a_)).round().min(255.) as u8;
    Color::from_rgb(
        mix(below.r(), above.r()),
        mix(below.g(), above.g()),
        mix(below.b(), above.b()),
    )
}

/// Each text with its size, its colour and what is painted below its middle.
fn texts(out: &egui::FullOutput) -> Vec<(String, f32, Color, Color)> {
    type Holds<'a> = Box<dyn Fn(egui::Pos2) -> bool + 'a>;
    let mut fills: Vec<(Holds, Color)> = Vec::new();
    let mut found = Vec::new();
    fn flat<'a>(shape: &'a Shape, clip: egui::Rect, all: &mut Vec<(&'a Shape, egui::Rect)>) {
        match shape {
            Shape::Vec(v) => v.iter().for_each(|s| flat(s, clip, all)),
            s => all.push((s, clip)),
        }
    }
    let mut shapes = Vec::new();
    for s in &out.shapes {
        flat(&s.shape, s.clip_rect, &mut shapes);
    }
    for (shape, clip) in shapes {
        match shape {
            Shape::Rect(r) if r.fill.a() > 0 && r.blur_width == 0. => {
                let rect = r.rect.intersect(clip);
                fills.push((Box::new(move |at| rect.contains(at)), r.fill));
            }
            Shape::Circle(c) if c.fill.a() > 0 => {
                fills.push((Box::new(|at| at.distance(c.center) < c.radius), c.fill));
            }
            Shape::Path(p) if p.closed && p.fill.a() > 0 => {
                let line: Vec<_> = p.points.iter().map(|p| (p.x, p.y)).collect();
                let holds = move |at: egui::Pos2| seal::inside((at.x, at.y), &line);
                fills.push((Box::new(holds), p.fill));
            }
            Shape::Text(t) => {
                let rect = t.visual_bounding_rect();
                let seen = rect.intersect(clip);
                if seen.height() < rect.height() * 0.6 || seen.width() < 1. {
                    continue;
                }
                let below = fills
                    .iter()
                    .filter(|f| (f.0)(seen.center()))
                    .fold(Color::BLACK, |below, f| over(below, f.1));
                let rows = t.galley.rows.iter();
                let vertices = rows.flat_map(|r| &r.visuals.mesh.vertices);
                let mut inks: Vec<_> = vertices
                    .map(|v| match (t.override_text_color, v.color) {
                        (Some(color), _) => color,
                        (None, Color::PLACEHOLDER) => t.fallback_color,
                        (None, color) => color,
                    })
                    .collect();
                inks.dedup();
                // A control that cannot be used is faint on purpose.
                inks.retain(|c| c.a() == 255 && t.opacity_factor > 0.99);
                let text = &t.galley.job.text;
                let sizes = t.galley.job.sections.iter().map(|s| s.format.font_id.size);
                let size = sizes.fold(f32::INFINITY, f32::min);
                found.extend(inks.into_iter().map(|c| (text.clone(), size, c, below)));
            }
            _ => {}
        }
    }
    found
}

#[test]
fn every_text_is_readable_on_its_surface_in_both_themes() {
    let mut count = 0;
    everywhere([1120., 2600.], |place, _, out| {
        for (text, size, color, below) in texts(out) {
            count += 1;
            let ratio = contrast(color, below);
            let least = if size >= 24. { 3. } else { 4.5 };
            assert!(
                ratio >= least,
                "{text:?} on {place}: {color:?} on {below:?} has {ratio:.2}"
            );
        }
    });
    assert!(count > 2000, "{count} texts");
}
