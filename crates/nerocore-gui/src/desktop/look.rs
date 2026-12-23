//! The look of the window: every colour, size and shared shape in one place.
use super::*;
use eframe::egui::{Align2, FontId, Frame, Margin, Response, Sense, Stroke, vec2};

// Every size needs its own glyphs in memory, so there are only a few.
/// Titles of pages and the answer on the Dashboard.
pub const DISPLAY: f32 = 28.;
/// The answer on the Dashboard.
pub const ANSWER: f32 = 38.;
/// The same during a shortage.
pub const LOUD: f32 = 46.;
/// Titles of dialogs, and answers in a card.
pub const HEAD: f32 = 22.;
/// Titles of cards, and signs.
pub const TITLE: f32 = 18.;
pub const BODY: f32 = 14.5;
/// Labels in charts and tables, and the smallest text there is.
pub const SMALL: f32 = 12.5;
/// The least height of anything that can be clicked.
pub const TARGET: f32 = 32.;
const ROUND: u8 = 3;

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub card: Color,
    pub raised: Color,
    /// Lines that only divide.
    pub border: Color,
    /// The edge of a control.
    pub edge: Color,
    pub text: Color,
    pub dim: Color,
    /// Measured figures, links and switches that are on.
    pub blue: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
    /// The rail with the pages, and the text on it.
    pub side: Color,
    pub on_side: Color,
    pub side_dim: Color,
    pub side_warn: Color,
    /// The ground of the answer on the Dashboard while all is well.
    pub hero: Color,
    /// The main button, and the text on it.
    pub accent: Color,
    pub on_accent: Color,
    /// The accent as a line: the selection and the keyboard focus.
    pub mark: Color,
    /// High, Critical and Emergency, dark enough for text by day.
    heat: [Color; 3],
    /// [`Level`] in order. Only for marks beside the name of the level.
    levels: [Color; 5],
    /// The groups of RAM in the order of [`Kind`]. Every pair stays apart for
    /// people with red-green colour blindness, which a test checks.
    pub ram: [Color; 9],
}

impl Palette {
    /// Dark: black surfaces with a cold sheen. Light: warm paper with dark ink.
    /// Both have one deep red, for what is selected, what has the keyboard and
    /// the main button. Measured figures are blue-green. Danger is another,
    /// brighter red, always with a sign and words, and only a real shortage
    /// fills a panel with it, so that a healthy screen is never like an alarm.
    pub fn new(light: bool) -> Self {
        let [bg, card, raised, border, edge, text, dim] = if light {
            [
                0xf6f1e4, 0xfffdf7, 0xe6dfcd, 0xd3cab4, 0x7a746a, 0x14110d, 0x57514a,
            ]
        } else {
            [
                0x0c0c0e, 0x161618, 0x242428, 0x303035, 0x7d7d84, 0xf4efe4, 0xb0aca4,
            ]
        }
        .map(rgb);
        let [blue, green, yellow, red] = if light {
            [0x35302a, 0x1f6347, 0x6f5200, 0x993b00]
        } else {
            [0xd8d2c5, 0x93d3b4, 0xf2cf5c, 0xff9466]
        }
        .map(rgb);
        // The rail is black by day too.
        let [side, on_side, side_dim, hero] = if light {
            [0x17130f, 0xf4efe4, 0xb5b0a6, 0xfffdf7]
        } else {
            [0x161618, 0xf4efe4, 0xb0aca4, 0x050506]
        }
        .map(rgb);
        let [accent, on_accent, mark] =
            [0xc8102e, 0xfff6ee, if light { 0xc8102e } else { 0xe8344e }].map(rgb);
        let levels = if light {
            [0x2a2622, 0xa88400, 0xa85200, 0x8a2a00, 0x5b2490]
        } else {
            [0xd8d2c5, 0xf2cf3a, 0xf59a1c, 0xf4562a, 0xb878dc]
        }
        .map(rgb);
        let heat = if light {
            [0x9a5200, 0xa63c00, 0x9a2a10]
        } else {
            [0xf7b32b, 0xff8a1f, 0xff6a3a]
        }
        .map(rgb);
        let ram = if light {
            [
                0x1b5e6d, 0x6f4113, 0x3e2a59, 0x8e479f, 0x7e898e, 0x4f86ca, 0xd2cabc, 0x7ab49a,
                0xb29a34,
            ]
        } else {
            [
                0x86c5cf, 0xac7a44, 0x684c86, 0xb292dd, 0x8f949c, 0x4b7eb5, 0x334348, 0xefe8d3,
                0xddb85d,
            ]
        }
        .map(rgb);
        Self {
            bg,
            card,
            raised,
            border,
            edge,
            text,
            dim,
            blue,
            green,
            yellow,
            red,
            side,
            on_side,
            side_dim,
            side_warn: rgb(0xf7b32b),
            hero,
            accent,
            on_accent,
            mark,
            heat,
            levels,
            ram,
        }
    }
    pub fn ram(self, kind: Kind) -> Color {
        self.ram[kind as usize]
    }
    pub fn pressure(self, l: Level) -> Color {
        self.levels[l as usize]
    }
    /// The colour of a warning: the ring of the gauge, the sign and the level.
    /// Never the ground of anything.
    pub fn alarm(self, level: Option<Level>) -> Option<Color> {
        match level? {
            Level::Normal | Level::Elevated => None,
            Level::High => Some(self.heat[0]),
            Level::Critical => Some(self.heat[1]),
            Level::Emergency => Some(self.heat[2]),
        }
    }
    pub fn card(self) -> Frame {
        Frame::new()
            .fill(self.card)
            .inner_margin(Margin::symmetric(20, 16))
            .corner_radius(ROUND)
    }
    pub fn dialog(self) -> Frame {
        self.card()
            .inner_margin(Margin::symmetric(24, 20))
            .corner_radius(ROUND)
            .shadow(egui::Shadow {
                offset: [0, 8],
                blur: 28,
                spread: 0,
                color: Color::from_black_alpha(110),
            })
    }

    pub fn paint(self, ctx: &egui::Context, light: bool) {
        let mut v = if light {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        v.panel_fill = self.bg;
        v.window_fill = self.card;
        v.window_stroke = Stroke::new(1_f32, self.border);
        v.window_corner_radius = ROUND.into();
        v.menu_corner_radius = ROUND.into();
        v.extreme_bg_color = self.bg;
        v.faint_bg_color = self.raised.gamma_multiply(0.5);
        v.override_text_color = Some(self.text);
        v.selection.bg_fill = self.raised.lerp_to_gamma(self.text, 0.12);
        v.selection.stroke = Stroke::new(1.5_f32, self.mark);
        v.hyperlink_color = self.blue;
        v.weak_text_color = Some(self.dim);
        v.disabled_alpha = 0.55;
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1_f32, self.border);
        // Keyboard focus looks like "active".
        let lift = |t: f32| self.raised.lerp_to_gamma(self.text, t);
        for (state, fill, edge) in [
            (&mut w.inactive, self.raised, Stroke::new(1_f32, self.edge)),
            (&mut w.open, self.raised, Stroke::new(1_f32, self.edge)),
            (&mut w.hovered, lift(0.1), Stroke::new(1_f32, self.text)),
            (&mut w.active, lift(0.16), Stroke::new(2_f32, self.mark)),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = edge;
            state.fg_stroke = Stroke::new(1.5_f32, self.text);
            state.corner_radius = ROUND.into();
            state.expansion = 0.;
        }
        ctx.set_visuals(v);
    }
}

#[cfg(test)]
#[path = "colour_tests.rs"]
mod colour_tests;

/// Install the fonts. Doing it again empties the font atlas and the text
/// layout cache, which the next frames refill with the glyphs they draw.
pub fn fonts(ctx: &egui::Context, generation: u32) {
    // egui ignores identical definitions. Alternate the internal face name
    // so the next frame discards both the atlas and cached text layouts.
    let name = if generation.is_multiple_of(2) {
        "Ubuntu"
    } else {
        "Ubuntu-Light"
    };
    let mut fonts = egui::FontDefinitions::empty();
    let text = egui::FontData::from_static(epaint_default_fonts::UBUNTU_LIGHT);
    fonts.font_data.insert(name.into(), text.into());
    for family in fonts.families.values_mut() {
        family.push(name.into());
    }
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);
}

pub fn style(ctx: &egui::Context) {
    fonts(ctx, 0);
    ctx.all_styles_mut(|s| {
        use egui::TextStyle::{Body, Button, Heading, Small};
        for (style, size) in [
            (Small, SMALL),
            (Body, BODY),
            (Button, BODY),
            (Heading, TITLE),
        ] {
            s.text_styles.insert(style, FontId::proportional(size));
        }
        s.spacing.item_spacing = vec2(10., 8.);
        s.spacing.button_padding = vec2(12., 6.);
        s.spacing.interact_size = vec2(40., TARGET);
        s.spacing.icon_width = 18.;
        s.spacing.icon_width_inner = 11.;
        s.spacing.combo_height = 400.;
        s.animation_time = 0.08;
    });
}

pub fn title(text: impl Into<String>) -> Text {
    Text::new(text).size(TITLE).strong()
}

/// The button for what most people want next. There is at most one in sight.
pub fn primary(p: Palette, text: &str) -> egui::Button<'static> {
    egui::Button::new(Text::new(text).color(p.on_accent)).fill(p.accent)
}

/// A field for one line of text. The hint is an example, not a value.
pub fn field<'a>(p: Palette, text: &'a mut String, hint: &str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(text)
        .margin(Margin::symmetric(10, 7))
        .hint_text(Text::new(hint).color(p.dim).italics())
}

/// Something to know now, on the ground of the page: a sign, words and what
/// can be done about it.
pub fn notice(ui: &mut Ui, color: Color, sign: &str, body: impl FnOnce(&mut Ui)) {
    ui.horizontal_top(|ui| {
        // In the middle of the first line, which is as high as a button.
        let line = 3. + ui.spacing().interact_size.y;
        ui.allocate_ui_with_layout(
            Vec2::new(HEAD, line + 3.),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| ui.label(Text::new(sign).size(HEAD).color(color)),
        );
        ui.vertical(|ui| {
            ui.add_space(3.);
            ui.horizontal_wrapped(body);
        });
    });
}

/// Whether the window is too narrow for a panel beside the page. What is in the
/// panel then stands above the page or below it.
pub fn compact(ctx: &egui::Context) -> bool {
    ctx.content_rect().width() < 960.
}

/// The panel beside a page: what the page is about, always in sight.
pub fn panel(
    ctx: &egui::Context,
    p: Palette,
    left: bool,
    id: &str,
    width: f32,
    body: impl FnOnce(&mut Ui),
) {
    let side = if left {
        egui::SidePanel::left(egui::Id::new(id))
    } else {
        egui::SidePanel::right(egui::Id::new(id))
    };
    side.exact_width(width)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(p.hero))
        .show(ctx, |ui| {
            let margin = Margin::symmetric(28, 24);
            egui::ScrollArea::vertical()
                .id_salt(id)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    Frame::new().inner_margin(margin).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        body(ui);
                    });
                });
        });
}

/// A part of a page with a title and a note. Space divides it from the others,
/// not a box.
pub fn section(ui: &mut Ui, p: Palette, name: &str, note: &str, body: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.set_width(ui.available_width());
        ui.label(Text::new(name).size(HEAD));
        if !note.is_empty() {
            ui.scope(|ui| {
                ui.set_max_width(ui.available_width().min(760.));
                ui.colored_label(p.dim, note);
            });
        }
        ui.add_space(4.);
        body(ui);
        ui.add_space(26.);
    });
}

/// A line that opens and closes something below it, with the whole width as
/// its target. It is remembered until the window closes.
pub fn fold(
    ui: &mut Ui,
    p: Palette,
    id: &str,
    [name, note]: [&str; 2],
    body: impl FnOnce(&mut Ui),
) {
    let id = fold_id(id);
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or_default();
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), TARGET));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, name)
    });
    if response.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
    }
    row_back(ui, p, rect, &response, false);
    let caret = if open {
        icon::CARET_DOWN
    } else {
        icon::CARET_RIGHT
    };
    let at = rect.left_center() + vec2(8., 0.);
    let painter = ui.painter_at(rect);
    let used = painter.text(
        at,
        Align2::LEFT_CENTER,
        format!("{caret}  {name}"),
        FontId::proportional(BODY),
        p.text,
    );
    let at = egui::pos2(used.right() + 14., rect.center().y);
    let font = FontId::proportional(SMALL);
    painter.text(at, Align2::LEFT_CENTER, note, font, p.dim);
    if open {
        Frame::new()
            .inner_margin(Margin {
                left: 28,
                top: 2,
                bottom: 6,
                right: 0,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                body(ui);
            });
    }
}

pub fn fold_id(id: &str) -> egui::Id {
    egui::Id::new(("fold", id))
}

/// Numbers that few people change, out of the way until they are wanted.
pub fn tuning(ui: &mut Ui, p: Palette, id: &str, note: &str, rows: impl FnOnce(&mut Ui)) {
    fold(ui, p, id, ["Fine tuning", note], |ui| {
        egui::Grid::new(id)
            .num_columns(2)
            .spacing([24., 4.])
            .show(ui, rows);
    });
}

/// The background of a line that can be clicked, and that something below it is
/// open.
pub fn row_back(ui: &Ui, p: Palette, rect: egui::Rect, response: &Response, open: bool) {
    let painter = ui.painter();
    if open {
        painter.rect_filled(rect, 0., p.raised);
    } else if response.hovered() {
        painter.rect_filled(rect, 0., p.raised.gamma_multiply(0.7));
    }
    if response.has_focus() {
        let stroke = Stroke::new(2_f32, p.mark);
        painter.rect_stroke(rect, 0., stroke, egui::StrokeKind::Inside);
    }
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
}

/// The same for the one that is selected: a crimson field. Its text must have
/// the colour `on_accent`.
pub fn row_chosen(ui: &Ui, p: Palette, rect: egui::Rect, response: &Response) {
    ui.painter().rect_filled(rect, 0., p.accent);
    if response.has_focus() {
        let stroke = Stroke::new(2_f32, p.text);
        ui.painter()
            .rect_stroke(rect, 0., stroke, egui::StrokeKind::Inside);
    }
}

/// A switch with its label. Its position and a word say whether it is on.
pub fn switch(ui: &mut Ui, p: Palette, on: &mut bool, label: &str) -> Response {
    let font = FontId::proportional(BODY);
    let wrap = (ui.available_width() - 62.).max(60.);
    let text = ui.painter().layout(label.into(), font, p.text, wrap);
    let size = vec2(58. + text.size().x, text.size().y.max(TARGET));
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let enabled = ui.is_enabled();
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, *on, label)
    });
    let track = egui::Rect::from_center_size(rect.left_center() + vec2(22., 0.), vec2(40., 22.));
    let (fill, knob) = if *on {
        (p.accent, p.on_accent)
    } else {
        (p.bg, p.dim)
    };
    let edge = if response.has_focus() {
        Stroke::new(2_f32, p.text)
    } else if *on {
        Stroke::new(1_f32, p.accent)
    } else {
        Stroke::new(1_f32, if response.hovered() { p.text } else { p.edge })
    };
    let painter = ui.painter();
    painter.rect(track, 11., fill, edge, egui::StrokeKind::Inside);
    let x = if *on {
        track.right() - 11.
    } else {
        track.left() + 11.
    };
    let c = egui::pos2(x, track.center().y);
    painter.circle_filled(c, 7., knob);
    if *on {
        // A tick, so that "on" is not only a side and a colour.
        let tick = [(-3., 0.), (-1., 2.5), (3.2, -2.5)].map(|(x, y)| c + vec2(x, y));
        painter.add(egui::Shape::line(
            tick.to_vec(),
            Stroke::new(1.6_f32, p.accent),
        ));
    }
    let at = egui::pos2(rect.left() + 54., rect.center().y - text.size().y / 2.);
    painter.galley(at, text, p.text);
    response
}

/// A switch with what it does in plain words below.
pub fn explained(ui: &mut Ui, p: Palette, value: &mut bool, label: &str, why: &str) {
    switch(ui, p, value, label);
    note_below(ui, p, why);
}

fn note_below(ui: &mut Ui, p: Palette, why: &str) {
    ui.add_space(-6.);
    ui.horizontal_top(|ui| {
        ui.add_space(44.);
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width().min(660.));
            ui.colored_label(p.dim, why);
        });
    });
    ui.add_space(4.);
}

/// A line of a two-column grid with a number.
pub fn number<T: egui::emath::Numeric>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
    suffix: &str,
    help: &str,
) {
    let dim = ui.visuals().weak_text_color();
    // The numbers of all groups are below each other, also in a small window.
    let room = (ui.ctx().content_rect().width() - 330.).clamp(230., 430.);
    ui.vertical(|ui| {
        ui.set_width(room);
        ui.spacing_mut().item_spacing.y = 0.;
        ui.add_space(6.);
        ui.label(label);
        if !help.is_empty() {
            ui.label(Text::new(help).small().color(dim));
        }
    });
    let size = vec2(96., TARGET);
    ui.add_sized(
        size,
        egui::DragValue::new(value).range(range).suffix(suffix),
    );
    ui.end_row();
}

/// One of several things to choose from. The chosen one is a crimson field.
pub fn choice(ui: &mut Ui, p: Palette, on: bool, enabled: bool, name: &str) -> Response {
    let text = Text::new(name).color(if on { p.on_accent } else { p.dim });
    let button = egui::Button::new(text)
        .fill(if on { p.accent } else { Color::TRANSPARENT })
        .stroke(Stroke::NONE);
    let r = ui.add_enabled(enabled, button);
    r.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, enabled, on, name)
    });
    if r.has_focus() {
        let stroke = Stroke::new(2_f32, p.text);
        ui.painter()
            .rect_stroke(r.rect, ROUND, stroke, egui::StrokeKind::Inside);
    }
    r
}

/// One choice of several, side by side. Returns the new one.
pub fn tabs(ui: &mut Ui, p: Palette, names: &[&str], at: usize) -> Option<usize> {
    let mut chosen = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(4., 4.);
        for (i, name) in names.iter().enumerate() {
            if choice(ui, p, i == at, true, name).clicked() {
                chosen = Some(i);
            }
        }
    });
    chosen
}

/// The same below each other, with large lines from edge to edge of a panel.
pub fn list(ui: &mut Ui, p: Palette, names: &[&str], at: usize) -> Option<usize> {
    let mut chosen = None;
    ui.spacing_mut().item_spacing.y = 0.;
    for (i, name) in names.iter().enumerate() {
        let size = vec2(ui.available_width(), 48.);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let wide = rect.expand2(vec2(28., 0.));
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, i == at, *name)
        });
        if i == at {
            row_chosen(ui, p, wide, &response);
        } else {
            row_back(ui, p, wide, &response, false);
        }
        ui.painter().text(
            rect.left_center(),
            Align2::LEFT_CENTER,
            name,
            FontId::proportional(TITLE),
            if i == at { p.on_accent } else { p.text },
        );
        if response.clicked() {
            chosen = Some(i);
        }
    }
    chosen
}

#[cfg(test)]
#[path = "painted_tests.rs"]
mod painted_tests;
#[cfg(test)]
#[path = "look_tests.rs"]
mod tests;
