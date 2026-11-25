//! Inspector tools keep a 20pt target inside the editor's 24pt rows.

use egui::{
    Color32, CornerRadius, Response, Sense, Shape, Ui, Vec2, Widget, WidgetInfo, WidgetType, vec2,
};
use j_ui::theme;
use j_ui::widgets::{Keyed, paint_icon};

use super::tokens::{color, radius, size};

enum Glyph {
    Icon(&'static str),
    Keyframe(Keyed),
}

pub(crate) struct ToolButton<'a> {
    glyph: Glyph,
    label: &'a str,
    on: bool,
}

impl<'a> ToolButton<'a> {
    pub(crate) fn icon(glyph: &'static str, label: &'a str) -> Self {
        Self {
            glyph: Glyph::Icon(glyph),
            label,
            on: false,
        }
    }

    pub(crate) fn keyframe(keyed: Keyed, label: &'a str) -> Self {
        Self {
            glyph: Glyph::Keyframe(keyed),
            label,
            on: matches!(keyed, Keyed::Here),
        }
    }

    pub(crate) fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
}

impl Widget for ToolButton<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::splat(size::SMALL_CONTROL), Sense::click());
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::Button, response.enabled(), self.on, self.label)
        });
        let lit = response.hovered()
            || response.has_focus()
            || response.is_pointer_button_down_on()
            || self.on;
        let fade = j_ui::motion::toggle(ui.ctx(), response.id.with("fill"), lit);
        let fill = color::raised().gamma_multiply(fade);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius::SMALL), fill);
        let ink = match () {
            _ if !response.enabled() => color::ink_4(),
            _ if lit => color::ink(),
            _ => color::ink_2(),
        };
        match self.glyph {
            Glyph::Icon(glyph) => paint_icon(ui.painter(), rect.center(), glyph, ink),
            Glyph::Keyframe(keyed) => {
                let (fill, ink) = match keyed {
                    _ if !response.enabled() => (Color32::TRANSPARENT, color::ink_4()),
                    Keyed::Static => (Color32::TRANSPARENT, if lit { ink } else { color::ink_3() }),
                    Keyed::Animated => (Color32::TRANSPARENT, color::light_blue()),
                    Keyed::Here => (color::light_blue(), color::light_blue()),
                };
                let center = rect.center();
                let points = [
                    vec2(0.0, -4.0),
                    vec2(4.0, 0.0),
                    vec2(0.0, 4.0),
                    vec2(-4.0, 0.0),
                ]
                .map(|offset| center + offset)
                .to_vec();
                ui.painter().add(Shape::convex_polygon(
                    points,
                    fill,
                    theme::hairline(ui.ctx(), ink),
                ));
            }
        }
        response.on_hover_text(self.label)
    }
}
