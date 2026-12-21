use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle};

pub const BG: Color32 = Color32::from_rgb(0x0C, 0x0D, 0x12);
pub const CARD: Color32 = Color32::from_rgb(0x15, 0x17, 0x1F);
pub const CARD_HOVER: Color32 = Color32::from_rgb(0x1C, 0x1F, 0x2A);
pub const FIELD: Color32 = Color32::from_rgb(0x1E, 0x21, 0x2C);
pub const BORDER: Color32 = Color32::from_rgb(0x26, 0x29, 0x36);
pub const TEXT: Color32 = Color32::from_rgb(0xEC, 0xEE, 0xF4);
pub const MUTED: Color32 = Color32::from_rgb(0x8B, 0x91, 0xA5);
pub const ACCENT: Color32 = Color32::from_rgb(0x5B, 0x7C, 0xFF);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x74, 0x90, 0xFF);
pub const GREEN: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);
pub const RED: Color32 = Color32::from_rgb(0xF4, 0x5B, 0x69);
pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0xB0, 0x4C);

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::new(22.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(14.5, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(12.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(10.0, 10.0);
        style.spacing.button_padding = egui::vec2(14.0, 8.0);
        style.spacing.interact_size.y = 34.0;
        style.spacing.combo_height = 300.0;

        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.extreme_bg_color = FIELD;
        v.faint_bg_color = CARD_HOVER;
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(14);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(120) };
        v.popup_shadow = Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(110) };
        v.selection.bg_fill = ACCENT.gamma_multiply(0.55);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.hyperlink_color = ACCENT_HOVER;
        v.override_text_color = None;

        let r = CornerRadius::same(10);
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = CARD;
        w.noninteractive.weak_bg_fill = CARD;
        w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.corner_radius = r;
        for (wv, fill, stroke) in [
            (&mut w.inactive, FIELD, BORDER),
            (&mut w.hovered, CARD_HOVER, Color32::from_rgb(0x3A, 0x3F, 0x52)),
            (&mut w.active, Color32::from_rgb(0x24, 0x28, 0x36), ACCENT),
            (&mut w.open, FIELD, ACCENT),
        ] {
            wv.bg_fill = fill;
            wv.weak_bg_fill = fill;
            wv.bg_stroke = Stroke::new(1.0, stroke);
            wv.fg_stroke = Stroke::new(1.0, TEXT);
            wv.corner_radius = r;
            wv.expansion = 0.0;
        }
    });
}

pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(22))
        .shadow(Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(70) })
}

/// Stable, pleasant color for an avatar based on a name.
pub fn avatar_color(name: &str) -> Color32 {
    const PALETTE: [Color32; 6] = [
        Color32::from_rgb(0x5B, 0x7C, 0xFF),
        Color32::from_rgb(0x9B, 0x6B, 0xFF),
        Color32::from_rgb(0x2D, 0xB8, 0xA8),
        Color32::from_rgb(0xF0, 0x8A, 0x4B),
        Color32::from_rgb(0xE0, 0x5C, 0x9A),
        Color32::from_rgb(0x3F, 0xA9, 0xF5),
    ];
    let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    PALETTE[(h as usize) % PALETTE.len()]
}
