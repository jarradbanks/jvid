//! Compact geometry for dense editing surfaces alongside j-ui's Soft controls.

pub(crate) mod panel;
mod tool_button;
pub(crate) use tool_button::ToolButton;

use egui::{FontData, FontDefinitions, Ui};
use j_ui::theme::{self, ComponentStyle};

pub(crate) mod tokens {
    pub use j_ui::tokens::color;

    pub(crate) mod space {
        pub use j_ui::tokens::space::*;
        pub const INSET: f32 = S12;
        pub const GUTTER: f32 = S4;
    }

    pub(crate) mod size {
        pub use j_ui::tokens::size::*;
        pub const APP_BAR: f32 = j_ui::tokens::size::APP_BAR;
        pub const HEADER: f32 = 32.0;
        pub const CONTROL: f32 = 24.0;
        pub const SMALL_CONTROL: f32 = 20.0;
        pub const ICON: f32 = 16.0;
    }

    pub(crate) mod radius {
        pub const SMALL: u8 = 6;
        pub const CONTROL: u8 = 8;
        pub const PANEL: u8 = 12;
        pub const DIALOG: u8 = 12;
    }
}

pub(crate) fn install(ctx: &egui::Context) {
    // One font callback keeps Inter, locale fallbacks and window glyphs together.
    ctx.set_global_style(theme::style());
    ctx.set_fonts(fonts());
    let language = std::sync::Mutex::new(j_ui::i18n::language());
    ctx.on_begin_pass(
        "editor fonts",
        std::sync::Arc::new(move |ui| {
            sync_hairlines(ui.ctx());
            let mut shown = language.lock().unwrap_or_else(|error| error.into_inner());
            if *shown != j_ui::i18n::language() {
                *shown = j_ui::i18n::language();
                ui.ctx().set_fonts(fonts());
                ui.ctx().request_discard("editor language fonts");
            }
        }),
    );
}

fn sync_hairlines(ctx: &egui::Context) {
    let width = 1.0 / ctx.pixels_per_point();
    if ctx.global_style().visuals.window_stroke.width == width {
        return;
    }
    ctx.global_style_mut(|style| {
        style.visuals.window_stroke.width = width;
        let widgets = &mut style.visuals.widgets;
        for state in [
            &mut widgets.noninteractive,
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
            &mut widgets.open,
        ] {
            state.bg_stroke.width = width;
        }
    });
}

fn fonts() -> FontDefinitions {
    let mut fonts = theme::fonts(j_ui::i18n::language());
    for family in fonts.families.values_mut() {
        family.retain(|face| !face.starts_with("figtree"));
    }
    fonts.font_data.insert(
        "lucide-window".into(),
        std::sync::Arc::new(FontData::from_static(include_bytes!(
            "../assets/lucide-window.ttf"
        ))),
    );
    fonts
        .families
        .entry(theme::icon_font().family)
        .or_default()
        .push("lucide-window".into());
    fonts
}

pub(crate) fn dock<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    with_style(ui, ComponentStyle::Current, content)
}

pub(crate) fn soft<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    with_style(ui, ComponentStyle::Soft, content)
}

fn with_style<R>(
    ui: &mut Ui,
    presentation: ComponentStyle,
    content: impl FnOnce(&mut Ui) -> R,
) -> R {
    theme::with_component_style(presentation, || {
        // Preview pan, zoom and gestures are keyed by the caller's UI identity.
        let original = ui.style().clone();
        let metrics = theme::style();
        let style = ui.style_mut();
        style.text_styles = metrics.text_styles;
        style.spacing = metrics.spacing;
        let output = content(ui);
        ui.set_style(original);
        output
    })
}

/// Align single-line labels with j-ui, independent of accents and descenders.
pub(crate) fn label_pos(ui: &Ui, galley: &egui::Galley, x: f32, center_y: f32) -> egui::Pos2 {
    let offset = match galley.job.sections.first() {
        Some(section) if galley.rows.len() == 1 => {
            let job = egui::text::LayoutJob::simple_format('H'.into(), section.format.clone());
            ui.painter().layout_job(job).mesh_bounds.center().y
        }
        _ => galley.size().y / 2.0,
    };
    egui::pos2(x, center_y - offset)
}

/// Custom point sizes outside the compact and Soft icon styles.
pub(crate) fn paint_sized_icon(
    painter: &egui::Painter,
    center: egui::Pos2,
    glyph: &str,
    size: f32,
    ink: egui::Color32,
) {
    let font = egui::FontId::new(size, theme::icon_font().family);
    let galley = painter.layout_no_wrap(glyph.into(), font, ink);
    painter.galley(center - galley.mesh_bounds.center().to_vec2(), galley, ink);
}
