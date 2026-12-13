//! Behavioural tests for the photo sanitizer: metadata removal, orientation,
//! downscaling, avatars and hostile inputs.

use image::codecs::jpeg::JpegEncoder;
use image::{ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};
use messeger_media_sanitize::{
    detect_image_mime, sanitize_avatar, sanitize_image, sanitize_photo, SanitizeError,
    SanitizeOptions, AVATAR_MAX_BYTES, AVATAR_MAX_DIMENSION,
};

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn jpeg_from(image: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .encode_image(image)
        .expect("encode jpeg");
    out
}

/// Minimal little-endian TIFF IFD with an orientation tag and an ASCII Make tag.
fn tiff_with_make(orientation: u16, make: &str) -> Vec<u8> {
    let mut make_bytes = make.as_bytes().to_vec();
    make_bytes.push(0);
    let count: u16 = 2;
    let ifd_offset: u32 = 8;
    let data_offset = ifd_offset + 2 + u32::from(count) * 12 + 4;
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&ifd_offset.to_le_bytes());
    tiff.extend_from_slice(&count.to_le_bytes());
    // Orientation (SHORT, 1 item).
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    // Make (ASCII).
    tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&(make_bytes.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&data_offset.to_le_bytes());
    // No next IFD.
    tiff.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(tiff.len(), data_offset as usize);
    tiff.extend_from_slice(&make_bytes);
    tiff
}

/// Insert an APP1/Exif segment right after the JPEG SOI marker.
fn inject_exif(jpeg: &[u8], orientation: u16, make: &str) -> Vec<u8> {
    let tiff = tiff_with_make(orientation, make);
    let mut payload = Vec::new();
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(&tiff);
    let len = u16::try_from(payload.len() + 2).expect("app1 length");
    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.push(0xFF);
    out.push(0xE1);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn strips_exif_gps_and_camera_model() {
    let mut source = RgbImage::from_pixel(96, 64, Rgb([120, 130, 140]));
    for (x, y, pixel) in source.enumerate_pixels_mut() {
        if x < 32 {
            *pixel = Rgb([200, 30, 40]);
        } else if y < 16 {
            *pixel = Rgb([20, 160, 90]);
        }
    }
    let with_metadata = inject_exif(&jpeg_from(&source), 1, "Canon GPS");
    assert!(contains(&with_metadata, b"Exif"));
    assert!(contains(&with_metadata, b"Canon GPS"));

    let out = sanitize_photo(&with_metadata).expect("sanitize");
    assert_eq!(out.mime, "image/jpeg");
    assert!(out.stripped_metadata);
    assert!(out.had_metadata);
    assert_eq!(out.original_size, with_metadata.len());
    assert_eq!(out.sanitized_size, out.bytes.len());
    assert!(!contains(&out.bytes, b"Exif"));
    assert!(!contains(&out.bytes, b"Canon"));
    assert!(!contains(&out.bytes, b"GPS"));

    let decoded = image::load_from_memory(&out.bytes).expect("decodes");
    assert_eq!((decoded.width(), decoded.height()), (96, 64));
}

#[test]
fn applies_exif_orientation_physically() {
    let source = RgbImage::from_pixel(80, 40, Rgb([10, 20, 30]));
    let with_orientation = inject_exif(&jpeg_from(&source), 6, "Phone");

    let out = sanitize_photo(&with_orientation).expect("sanitize");
    assert!(!contains(&out.bytes, b"Exif"));
    assert_eq!((out.width, out.height), (40, 80));
    let decoded = image::load_from_memory(&out.bytes).expect("decodes");
    assert_eq!((decoded.width(), decoded.height()), (40, 80));
}

#[test]
fn downscales_4000x3000_to_2048_preserving_ratio() {
    let source = RgbImage::from_pixel(4000, 3000, Rgb([90, 110, 130]));
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            source.as_raw(),
            source.width(),
            source.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("encode png");

    let out = sanitize_photo(&png).expect("sanitize");
    assert_eq!((out.width, out.height), (2048, 1536));
    let decoded = image::load_from_memory(&out.bytes).expect("decodes");
    assert_eq!((decoded.width(), decoded.height()), (2048, 1536));
}

#[test]
fn keeps_transparency_as_png() {
    let mut source = RgbaImage::from_pixel(120, 80, Rgba([255, 0, 0, 0]));
    source.put_pixel(0, 0, Rgba([0, 255, 0, 255]));
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            source.as_raw(),
            source.width(),
            source.height(),
            image::ExtendedColorType::Rgba8,
        )
        .expect("encode png");

    let out = sanitize_photo(&png).expect("sanitize");
    assert_eq!(out.mime, "image/png");
    let decoded = image::load_from_memory(&out.bytes).expect("decodes");
    assert_eq!((decoded.width(), decoded.height()), (120, 80));
    assert!(decoded.color().has_alpha());
}

#[test]
fn avatar_is_bounded_and_compressed() {
    let source = RgbaImage::from_pixel(900, 900, Rgba([40, 90, 200, 180]));
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            source.as_raw(),
            source.width(),
            source.height(),
            image::ExtendedColorType::Rgba8,
        )
        .expect("encode png");

    let out = sanitize_avatar(&png).expect("sanitize avatar");
    assert_eq!(out.mime, "image/jpeg");
    assert!(out.width <= AVATAR_MAX_DIMENSION && out.height <= AVATAR_MAX_DIMENSION);
    assert!(out.bytes.len() <= AVATAR_MAX_BYTES);
    image::load_from_memory(&out.bytes).expect("decodes");
}

#[test]
fn rejects_broken_input() {
    assert!(sanitize_photo(b"").is_err());
    assert!(sanitize_photo(b"this is definitely not an image").is_err());
    let mut truncated = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    truncated.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
    assert!(sanitize_photo(&truncated).is_err());
}

#[test]
fn rejects_decompression_bomb_from_header() {
    // A JPEG SOF0 header claiming 20 000 × 20 000 pixels, with no image data
    // at all. The limit must be enforced from the header alone.
    let mut jpeg = vec![0xFF, 0xD8];
    jpeg.extend_from_slice(&[0xFF, 0xC0]);
    jpeg.extend_from_slice(&17u16.to_be_bytes());
    jpeg.push(8); // sample precision
    jpeg.extend_from_slice(&20_000u16.to_be_bytes());
    jpeg.extend_from_slice(&20_000u16.to_be_bytes());
    jpeg.push(3); // components
    for id in 1u8..=3 {
        jpeg.push(id);
        jpeg.push(0x11);
        jpeg.push(0);
    }
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    match sanitize_photo(&jpeg) {
        Err(SanitizeError::TooManyPixels) => {}
        other => panic!("expected TooManyPixels, got {other:?}"),
    }

    // Same guard applies when the caller tightens the budget.
    let tiny_budget = SanitizeOptions {
        max_pixels: 100,
        ..SanitizeOptions::default()
    };
    let source = RgbImage::from_pixel(16, 16, Rgb([1, 2, 3]));
    let png = {
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(
                source.as_raw(),
                source.width(),
                source.height(),
                image::ExtendedColorType::Rgb8,
            )
            .expect("png");
        out
    };
    assert!(matches!(
        sanitize_image(&png, tiny_budget),
        Err(SanitizeError::TooManyPixels)
    ));
}

#[test]
fn detects_supported_formats_only() {
    assert_eq!(detect_image_mime(&[0xFF, 0xD8, 0xFF]), Some("image/jpeg"));
    assert_eq!(detect_image_mime(b"\x89PNG\r\n\x1a\n"), Some("image/png"));
    assert_eq!(detect_image_mime(b"GIF89a"), Some("image/gif"));
    assert_eq!(detect_image_mime(b"RIFF\0\0\0\0WEBP"), Some("image/webp"));
    assert_eq!(detect_image_mime(b"not an image"), None);
    assert_eq!(detect_image_mime(b"%PDF-1.7"), None);
}
