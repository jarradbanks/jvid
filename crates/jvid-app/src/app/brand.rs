use std::sync::{Arc, LazyLock};

use egui::{Color32, ColorImage, Id, Pos2, Rect, TextureHandle, TextureOptions, Ui, pos2};

const ARTWORK: &[u8] = include_bytes!("../../../../assets/jvid.png");

pub(super) fn artwork() -> image::DynamicImage {
    image::load_from_memory_with_format(ARTWORK, image::ImageFormat::Png)
        .expect("the bundled jvid icon must be a valid PNG")
}

static MARK: LazyLock<Arc<ColorImage>> = LazyLock::new(|| {
    let mut artwork = artwork().into_rgba8();
    // The purple mark and the baked-in slate tile are separated by blue intensity.
    for pixel in artwork.pixels_mut() {
        if pixel[2] < 86 {
            *pixel = image::Rgba([0; 4]);
        }
    }
    let mark = image::imageops::resize(&artwork, 128, 128, image::imageops::FilterType::Lanczos3);
    Arc::new(ColorImage::from_rgba_unmultiplied(
        [128, 128],
        mark.as_raw(),
    ))
});

/// Paints the purple mark from the app artwork on the current surface.
pub(crate) fn mark(ui: &Ui, rect: Rect) {
    let id = Id::new("jvid_mark");
    let cached = ui.data(|data| data.get_temp::<TextureHandle>(id));
    let texture = cached.unwrap_or_else(|| {
        let texture = ui
            .ctx()
            .load_texture("jvid_mark", Arc::clone(&MARK), TextureOptions::LINEAR);
        ui.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    ui.painter().image(
        texture.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}
