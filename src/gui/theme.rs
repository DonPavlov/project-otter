use egui::{Color32, CornerRadius, Margin, Stroke, Style, Visuals};

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub rail: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warn: Color32,
    pub warn_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub kondoo: Color32,
    pub kondoo_soft: Color32,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(13, 17, 23),
            rail: Color32::from_rgb(17, 22, 31),
            surface: Color32::from_rgb(22, 28, 39),
            surface_alt: Color32::from_rgb(29, 37, 51),
            border: Color32::from_rgb(42, 53, 72),
            text: Color32::from_rgb(236, 242, 250),
            muted: Color32::from_rgb(139, 154, 178),
            accent: Color32::from_rgb(56, 189, 248),
            accent_soft: Color32::from_rgba_unmultiplied(56, 189, 248, 30),
            success: Color32::from_rgb(45, 212, 191),
            success_soft: Color32::from_rgba_unmultiplied(45, 212, 191, 28),
            warn: Color32::from_rgb(251, 191, 36),
            warn_soft: Color32::from_rgba_unmultiplied(251, 191, 36, 28),
            danger: Color32::from_rgb(248, 113, 113),
            danger_soft: Color32::from_rgba_unmultiplied(248, 113, 113, 28),
            kondoo: Color32::from_rgb(167, 139, 250),
            kondoo_soft: Color32::from_rgba_unmultiplied(167, 139, 250, 30),
        }
    }

    pub fn light() -> Self {
        Self {
            bg: Color32::from_rgb(244, 246, 250),
            rail: Color32::from_rgb(255, 255, 255),
            surface: Color32::from_rgb(255, 255, 255),
            surface_alt: Color32::from_rgb(236, 240, 247),
            border: Color32::from_rgb(214, 222, 234),
            text: Color32::from_rgb(17, 24, 39),
            muted: Color32::from_rgb(100, 116, 139),
            accent: Color32::from_rgb(2, 132, 199),
            accent_soft: Color32::from_rgba_unmultiplied(2, 132, 199, 24),
            success: Color32::from_rgb(13, 148, 136),
            success_soft: Color32::from_rgba_unmultiplied(13, 148, 136, 24),
            warn: Color32::from_rgb(217, 119, 6),
            warn_soft: Color32::from_rgba_unmultiplied(217, 119, 6, 24),
            danger: Color32::from_rgb(220, 38, 38),
            danger_soft: Color32::from_rgba_unmultiplied(220, 38, 38, 24),
            kondoo: Color32::from_rgb(124, 58, 237),
            kondoo_soft: Color32::from_rgba_unmultiplied(124, 58, 237, 24),
        }
    }
}

pub fn apply_theme(ctx: &egui::Context, dark: bool) -> Palette {
    let p = if dark {
        Palette::dark()
    } else {
        Palette::light()
    };
    let mut style: Style = (*ctx.style()).clone();
    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.panel_fill = p.bg;
    visuals.window_fill = p.surface;
    visuals.extreme_bg_color = p.rail;
    visuals.faint_bg_color = p.surface_alt;
    visuals.window_stroke = Stroke::new(1.0_f32, p.border);
    visuals.window_corner_radius = CornerRadius::same(12);

    visuals.widgets.noninteractive.bg_fill = p.surface;
    visuals.widgets.noninteractive.weak_bg_fill = p.surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = p.surface_alt;
    visuals.widgets.inactive.weak_bg_fill = p.surface_alt;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = p.surface_alt;
    visuals.widgets.hovered.weak_bg_fill = p.surface_alt;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = p.accent_soft;
    visuals.widgets.active.weak_bg_fill = p.accent_soft;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.text);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = p.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = Margin::same(14);
    // Text in cards and buttons is not selectable, so clicks reach the card around it.
    style.interaction.selectable_labels = false;
    ctx.set_style(style);
    p
}

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::NONE
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
}

pub fn pill(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, fg.linear_multiply(0.45)))
        .corner_radius(CornerRadius::same(99))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(11.5).strong());
        });
}

pub fn primary_button(p: &Palette, text: &str) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(text.to_string())
            .color(Color32::from_rgb(10, 14, 20))
            .strong(),
    )
    .fill(p.accent)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(8))
}
