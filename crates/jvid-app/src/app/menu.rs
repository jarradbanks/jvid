use egui::emath::GuiRounding as _;
use egui::{Popup, Rect, Response, Style, Ui, vec2};
use j_ui::theme::icon;
use j_ui::tokens::{color, space};

/// Keeps command rows compact while using the Soft palette and 14pt text.
pub(super) fn popup(trigger: &Response, bar_bottom: f32) -> Popup<'_> {
    let anchor = trigger.rect.with_max_y(bar_bottom);
    Popup::menu(trigger)
        .anchor(anchor)
        .gap(space::S4)
        .width(300.0)
        .style(menu_style)
}

pub(crate) fn submenu(ui: &mut Ui, label: &str, content: impl FnOnce(&mut Ui)) {
    let side = j_ui::tokens::size::icon();
    let arrow = egui::Atom::custom(ui.id(), egui::Vec2::splat(side));
    let button = egui::Button::new(label).right_text(arrow);
    let (response, _) = egui::containers::menu::SubMenuButton::from_button(button).ui(ui, content);
    let inset = ui.spacing().button_padding.x + side / 2.0;
    let center = response.rect.right_center() - vec2(inset, 0.0);
    j_ui::widgets::paint_icon(ui.painter(), center, icon::CHEVRON_RIGHT, color::ink_2());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, response.enabled(), label)
    });
}

fn menu_style(style: &mut Style) {
    egui::containers::menu::menu_style(style);
    style.spacing.button_padding = vec2(space::S8, 2.0);
    style.spacing.interact_size.y = 24.0;
    style.spacing.item_spacing.y = 1.0;
    style.spacing.menu_margin = egui::Margin::same(space::S4 as i8);
    style.visuals.widgets.hovered.weak_bg_fill = color::selection_fill();
    style.visuals.widgets.active.weak_bg_fill = color::selection_fill();
    style.visuals.widgets.open.weak_bg_fill = color::selection_fill();
}

pub(super) fn bar_rule(ui: &Ui, rect: Rect) {
    let scale = ui.pixels_per_point();
    let bottom = rect.bottom().round_to_pixels(scale);
    let rule = rect.with_min_y(bottom - scale.recip()).with_max_y(bottom);
    ui.painter().rect_filled(rule, 0.0, color::border());
}

pub(super) fn divider(ui: &Ui, bar: Rect, x: f32) {
    let scale = ui.pixels_per_point();
    let x = x.round_to_pixels(scale);
    let rect = Rect::from_x_y_ranges(x..=x + scale.recip(), bar.y_range().shrink(space::S16));
    ui.painter().rect_filled(rect, 0.0, color::border());
}
