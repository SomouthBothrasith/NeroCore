//! The look of the window: every colour, size and shared shape in one place.
use super::*;

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub card: Color,
    pub raised: Color,
    /// Lines that only divide.
    pub border: Color,
    /// The edge of a control.
    #[allow(dead_code)]
    pub edge: Color,
    pub text: Color,
    pub dim: Color,
    /// Measured figures, links and switches that are on.
    pub blue: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
    /// The bar with the pages.
    pub side: Color,
    /// The main button, and the text on it.
    pub accent: Color,
    pub on_accent: Color,
    /// The accent as a line: the selection and the keyboard focus.
    pub mark: Color,
    /// The ground of a selected line.
    pub chosen: Color,
    /// A panel during a real shortage, and the text on it.
    #[allow(dead_code)]
    pub alarm: Color,
    #[allow(dead_code)]
    pub on_alarm: Color,
    /// [`Level`] in order. Only for marks beside the name of the level.
    levels: [Color; 5],
    /// The groups of RAM in the order of [`Kind`]. Every pair stays apart for
    /// people with red-green colour blindness, which a test checks.
    pub ram: [Color; 9],
}

impl Palette {
    pub fn new(light: bool) -> Self {
        let [bg, card, raised, border, edge, text, dim] = if light {
            [
                0xf2f5fa, 0xffffff, 0xe6edfa, 0xd5dce8, 0x74777a, 0x182133, 0x536177,
            ]
        } else {
            [
                0x101114, 0x1b1e24, 0x252b37, 0x30343d, 0x6b7a84, 0xf1f3f5, 0xa5adba,
            ]
        }
        .map(rgb);
        let [blue, green, yellow, red] = if light {
            [0x315dc4, 0x08744c, 0x966000, 0xb92740]
        } else {
            [0x86a7ff, 0x42d392, 0xf5bd4a, 0xff747e]
        }
        .map(rgb);
        let side = rgb(if light { 0xffffff } else { 0x15171b });
        let [alarm, on_alarm] = [0xb92740, 0xffffff].map(rgb);
        let ram = if light {
            [
                0x315dc4, 0x58290a, 0x4e186c, 0x913f82, 0x7b8798, 0x6cba96, 0xc9d1de, 0x21763c,
                0xa09600,
            ]
        } else {
            [
                0x86a7ff, 0x9d5c36, 0x8754ab, 0xb76c84, 0x99a2b0, 0x78d2e4, 0x4a5160, 0x89da9b,
                0xe7bf4a,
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
            accent: blue,
            on_accent: card,
            mark: blue,
            chosen: blue.gamma_multiply(0.22),
            alarm,
            on_alarm,
            levels: [green, yellow, yellow, red, red],
            ram,
        }
    }
    pub fn ram(self, kind: Kind) -> Color {
        self.ram[kind as usize]
    }
    pub fn pressure(self, l: Level) -> Color {
        self.levels[l as usize]
    }
    pub fn card(self) -> egui::Frame {
        egui::Frame::new()
            .fill(self.card)
            .inner_margin(16)
            .corner_radius(10)
            .stroke((1., self.border))
    }

    pub fn paint(self, ctx: &egui::Context, light: bool) {
        let mut v = if light {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        v.panel_fill = self.bg;
        v.window_fill = self.card;
        v.extreme_bg_color = self.bg;
        v.faint_bg_color = self.raised;
        v.widgets.inactive.bg_fill = self.raised;
        v.widgets.inactive.weak_bg_fill = self.raised;
        v.widgets.noninteractive.bg_stroke.color = self.border;
        v.override_text_color = Some(self.text);
        v.selection.bg_fill = self.blue.gamma_multiply(0.23);
        v.selection.stroke.color = self.mark;
        v.hyperlink_color = self.blue;
        ctx.set_visuals(v);
    }
}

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
        s.spacing.item_spacing = Vec2::new(10., 9.);
        s.spacing.button_padding = Vec2::new(10., 6.);
        s.animation_time = 0.08;
    });
}
