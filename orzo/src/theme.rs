//! Embedded typography and shared styling for both Orzo windows.
use crate::ACCENT;
use bevy::prelude::*;
use bevy_egui::{
    EguiContext,
    egui::{self, Color32, FontFamily, FontId, RichText, TextStyle},
};

pub fn initialize(mut contexts: Query<&mut EguiContext, Added<EguiContext>>) {
    for mut ctx in &mut contexts {
        install(ctx.get_mut());
    }
}

fn icon_family() -> FontFamily {
    FontFamily::Name("Font Awesome".into())
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (family, name, bytes) in [
        (
            FontFamily::Proportional,
            "Inter",
            include_bytes!("../fonts/InterVariable.ttf").as_slice(),
        ),
        (
            FontFamily::Monospace,
            "Fira Mono",
            include_bytes!("../fonts/FiraMono-Medium.ttf").as_slice(),
        ),
        (
            icon_family(),
            "FA Solid",
            include_bytes!("../fonts/fa_solid_7.otf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), egui::FontData::from_static(bytes).into());
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, name.into());
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|style| {
        style.text_styles.extend([
            (TextStyle::Heading, FontId::proportional(18.)),
            (TextStyle::Body, FontId::proportional(14.)),
            (TextStyle::Button, FontId::proportional(14.)),
            (TextStyle::Small, FontId::proportional(12.)),
            (TextStyle::Monospace, FontId::monospace(13.)),
        ]);
        style.spacing.item_spacing = egui::vec2(8., 6.);
        style.spacing.button_padding = egui::vec2(8., 5.);
        style.spacing.interact_size.y = 25.;
        style.spacing.window_margin = egui::Margin::same(16);
        let v = &mut style.visuals;
        let rgb = Color32::from_rgb;
        v.panel_fill = rgb(21, 20, 18);
        v.window_fill = v.panel_fill;
        v.extreme_bg_color = rgb(8, 8, 7);
        v.faint_bg_color = rgb(29, 27, 23);
        v.window_stroke.color = rgb(80, 67, 42);
        v.widgets.noninteractive.bg_stroke.color = rgb(66, 58, 43);
        v.widgets.noninteractive.fg_stroke.color = rgb(226, 220, 206);
        v.widgets.inactive.fg_stroke.color = rgb(241, 235, 218);
        v.widgets.inactive.bg_fill = rgb(66, 60, 47);
        v.widgets.inactive.weak_bg_fill = rgb(47, 43, 35);
        v.widgets.hovered.weak_bg_fill = rgb(70, 57, 31);
        v.widgets.hovered.bg_fill = rgb(96, 74, 34);
        v.widgets.hovered.fg_stroke.color = ACCENT;
        v.widgets.hovered.bg_stroke.color = rgb(170, 132, 59);
        v.widgets.active.fg_stroke.color = ACCENT;
        v.widgets.active.bg_stroke.color = ACCENT;
        v.widgets.active.bg_fill = rgb(92, 69, 25);
        v.widgets.active.weak_bg_fill = rgb(92, 69, 25);
        v.selection.bg_fill = rgb(82, 61, 20);
        v.selection.stroke.color = ACCENT;
        v.hyperlink_color = ACCENT;
    });
}

// Keep private-use characters out of the regular font stack and scene labels.
pub mod fa {
    pub const CUBE: char = '\u{f1b2}';
    pub const CUBES: char = '\u{f1b3}';
    pub const LAYERS: char = '\u{f5fd}';
    pub const SLIDERS: char = '\u{f1de}';
    pub const EXPAND: char = '\u{f065}';
    pub const PLUG: char = '\u{f1e6}';
    pub const NETWORK: char = '\u{f6ff}';
    pub const HISTORY: char = '\u{f1da}';
    pub const RETRY: char = '\u{f2f9}';
    pub const CLOSE: char = '\u{f00d}';
    pub const USERS: char = '\u{f0c0}';
    pub const DISPLAY: char = '\u{f108}';
    pub const COMPASS: char = '\u{f14e}';
    pub const MOVE: char = '\u{f0b2}';
    pub const BOLT: char = '\u{f0e7}';
    pub const GEARS: char = '\u{f085}';
    pub const DOWN: char = '\u{f078}';
    pub const RIGHT: char = '\u{f054}';
    pub const NODE: char = '\u{f111}';
    pub const GAUGE: char = '\u{f624}';
    pub const DOWNLOAD: char = '\u{f019}';
}

pub fn icon(glyph: char) -> RichText {
    RichText::new(glyph.to_string())
        .family(icon_family())
        .size(13.)
}
pub fn heading(text: &str) -> RichText {
    RichText::new(text).variation(b"wght", 650.).strong()
}
pub fn section(ui: &mut egui::Ui, glyph: char, label: &str) {
    ui.horizontal(|ui| {
        ui.label(icon(glyph).color(ACCENT));
        ui.label(heading(label));
    });
}

#[test]
fn bundled_icons_render() {
    use fa::*;
    let ctx = egui::Context::default();
    install(&ctx);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        for glyph in [
            CUBE, CUBES, LAYERS, SLIDERS, EXPAND, PLUG, NETWORK, HISTORY, RETRY, CLOSE, USERS,
            DISPLAY, COMPASS, MOVE, BOLT, GEARS, DOWN, RIGHT, NODE, GAUGE, DOWNLOAD,
        ] {
            ui.label(icon(glyph));
            assert!(
                ui.fonts_mut(|f| f
                    .fonts
                    .font(&icon_family())
                    .characters()
                    .contains_key(&glyph)),
                "Missing {glyph:?}"
            );
        }
    });
    output.textures_delta.clear();
}
