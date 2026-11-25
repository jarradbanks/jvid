use egui::{CursorIcon, PointerButton, Rect, ResizeDirection, Sense, Ui, ViewportCommand, vec2};
use j_ui::{theme::icon, widgets::Button};

use crate::i18n::tr;

pub(crate) fn drag_area(ui: &Ui, id: &str, rect: Rect) {
    if !rect.is_positive() {
        return;
    }
    let response = ui.interact(rect, ui.id().with(id), Sense::click_and_drag());
    if response.double_clicked_by(PointerButton::Primary) {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!maximized(ui)));
    } else if response.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

fn maximized(ui: &Ui) -> bool {
    ui.input(|input| input.viewport().maximized.unwrap_or(false))
}
/// Adds window controls from the right edge inwards.
pub(crate) fn buttons(ui: &mut Ui) {
    install_icons(ui);
    let maximized = maximized(ui);
    let (glyph, label) = if maximized {
        ("\u{E0A2}", tr!("window.restore"))
    } else {
        ("\u{E16B}", tr!("window.maximize"))
    };
    ui.spacing_mut().item_spacing.x = 2.0;
    for (glyph, label, command) in [
        (icon::X, tr!("window.close"), ViewportCommand::Close),
        (glyph, label, ViewportCommand::Maximized(!maximized)),
        (
            "\u{E120}",
            tr!("window.minimize"),
            ViewportCommand::Minimized(true),
        ),
    ] {
        if ui
            .add(Button::icon(glyph, label).small())
            .on_hover_text(label)
            .clicked()
        {
            ui.ctx().send_viewport_cmd(command);
        }
    }
}

fn install_icons(ui: &Ui) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    let language = j_ui::i18n::language();
    let id = egui::Id::new("window_icons_language");
    if ui.ctx().data(|data| data.get_temp::<&'static str>(id)) == Some(language) {
        return;
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, language));
    ui.ctx().add_font(FontInsert::new(
        "lucide-window",
        egui::FontData::from_static(include_bytes!("../../assets/lucide-window.ttf")),
        vec![InsertFontFamily {
            family: j_ui::theme::icon_font().family,
            priority: FontPriority::Lowest,
        }],
    ));
    ui.ctx().request_discard("window_icons");
}

/// Hand edge gestures to the platform's native interactive resize operation.
pub(crate) fn resize(ui: &Ui) {
    if ui.input(|input| {
        input.viewport().maximized.unwrap_or(false) || input.viewport().fullscreen.unwrap_or(false)
    }) {
        return;
    }
    let rect = ui.ctx().content_rect();
    let edges = [
        (
            rect.with_max_x(rect.left() + 4.0),
            ResizeDirection::West,
            CursorIcon::ResizeHorizontal,
        ),
        (
            rect.with_min_x(rect.right() - 4.0),
            ResizeDirection::East,
            CursorIcon::ResizeHorizontal,
        ),
        (
            rect.with_max_y(rect.top() + 4.0),
            ResizeDirection::North,
            CursorIcon::ResizeVertical,
        ),
        (
            rect.with_min_y(rect.bottom() - 4.0),
            ResizeDirection::South,
            CursorIcon::ResizeVertical,
        ),
        (
            Rect::from_min_size(rect.min, vec2(8.0, 8.0)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNwSe,
        ),
        (
            Rect::from_min_size(rect.right_top() - vec2(8.0, 0.0), vec2(8.0, 8.0)),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNeSw,
        ),
        (
            Rect::from_min_size(rect.left_bottom() - vec2(0.0, 8.0), vec2(8.0, 8.0)),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeNeSw,
        ),
        (
            Rect::from_min_size(rect.max - vec2(8.0, 8.0), vec2(8.0, 8.0)),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeNwSe,
        ),
    ];
    for (index, (rect, direction, cursor)) in edges.into_iter().enumerate() {
        let response = ui.interact(rect, ui.id().with(("window_resize", index)), Sense::drag());
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(cursor);
        }
        if response.drag_started_by(PointerButton::Primary) {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}
