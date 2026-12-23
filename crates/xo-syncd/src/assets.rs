use std::io::Cursor;

use image::{ImageFormat, ImageReader, Limits};

pub const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_STORED_BYTES: usize = 32 * 1024 * 1024;
const MAX_PIXELS: u64 = 16_000_000;

/// Only raster formats are accepted. Re-encoding removes supplied metadata and active content.
pub fn normalize(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    if bytes.is_empty() || bytes.len() > MAX_UPLOAD_BYTES {
        return Err("image must contain between 1 byte and 10 MiB");
    }
    let format = image::guess_format(bytes).map_err(|_| "unsupported image format")?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err("only PNG, JPEG, GIF, and WebP images are supported");
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|_| "invalid image or image dimensions exceed limits")?;
    let (width, height) = image::ImageDecoder::dimensions(&decoder);
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("image exceeds 16 million pixels");
    }
    let image = image::DynamicImage::from_decoder(decoder).map_err(|_| "invalid image data")?;
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|_| "could not encode image")?;
    let bytes = output.into_inner();
    if bytes.len() > MAX_STORED_BYTES {
        return Err("normalized image exceeds 32 MiB");
    }
    Ok(bytes)
}

pub fn parse_filename(filename: &str) -> Option<xo_core::AssetId> {
    let id = filename.strip_suffix(".png")?;
    (id.len() == 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| xo_core::AssetId::new(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_raster_and_discards_trailing_content() {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::new(4, 3)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let expected = normalize(bytes.get_ref()).unwrap();
        bytes
            .get_mut()
            .extend_from_slice(b"<script>alert(1)</script>");
        assert_eq!(normalize(bytes.get_ref()).unwrap(), expected);
    }

    #[test]
    fn rejects_active_content_invalid_files_and_unsafe_names() {
        for bytes in [
            b"<svg></svg>".as_slice(),
            b"<html></html>",
            b"not an image",
            b"",
        ] {
            assert!(normalize(bytes).is_err());
        }
        for name in ["../test.png", "%2e%2e.png", "a.svg", "test.png"] {
            assert!(parse_filename(name).is_none());
        }
        assert!(parse_filename(&format!("{}.png", "a".repeat(64))).is_some());
    }

    #[test]
    fn rejects_byte_and_decoded_dimension_limits() {
        assert!(normalize(&vec![0; MAX_UPLOAD_BYTES + 1]).is_err());
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::new(8193, 1)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        assert!(normalize(bytes.get_ref()).is_err());
        let mut bytes = Cursor::new(Vec::new());
        image::GrayImage::new(4001, 4000)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        assert_eq!(
            normalize(bytes.get_ref()),
            Err("image exceeds 16 million pixels")
        );
    }
}
