use hl_core::Attachment;
use image::{ColorType, ImageEncoder, codecs::png::PngEncoder};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Image(Attachment),
}

pub fn read() -> Result<Clip, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    match clipboard.get_text() {
        Ok(text) => Ok(Clip::Text(text)),
        Err(arboard::Error::ContentNotAvailable) => {
            let image = clipboard.get_image().map_err(|error| error.to_string())?;
            let width = u32::try_from(image.width).map_err(|error| error.to_string())?;
            let height = u32::try_from(image.height).map_err(|error| error.to_string())?;
            let mut data = Vec::new();
            PngEncoder::new(&mut data)
                .write_image(&image.bytes, width, height, ColorType::Rgba8.into())
                .map_err(|error| error.to_string())?;
            Ok(Clip::Image(Attachment::Image {
                mime: "image/png".into(),
                data,
            }))
        }
        Err(error) => Err(error.to_string()),
    }
}

pub fn copy_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_owned()))
        .map_err(|error| error.to_string())
}

pub fn read_text() -> Result<String, String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.get_text())
        .map_err(|error| error.to_string())
}
