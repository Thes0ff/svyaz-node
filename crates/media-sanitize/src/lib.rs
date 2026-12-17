//! Local, pure-Rust photo sanitizer shared by the desktop/Android client and
//! the browser (WASM) build.
//!
//! The relay and the server never see the original file: a photo is decoded,
//! physically rotated according to its EXIF orientation, downscaled if needed
//! and re-encoded from raw pixels. The fresh container therefore contains only
//! image data — EXIF, GPS coordinates, camera model, XMP, IPTC and comments are
//! all gone.
//!
//! Hardening rules, all enforced **before** a full decode:
//!
//! * the input buffer is limited to [`MAX_INPUT_BYTES`] (30 MB);
//! * every side is limited to [`MAX_SIDE`] (10 000 px) and the total pixel count
//!   to [`MAX_PIXELS`] (40 MP) — a "decompression bomb" header is rejected
//!   instead of being decoded into memory;
//! * decoding and encoding run inside [`std::panic::catch_unwind`], so a broken
//!   or hostile file yields [`SanitizeError`] rather than a crash.
//!
//! Supported input formats: JPEG, PNG (including APNG), WebP, GIF (including
//! animated GIF). Output is always a freshly encoded JPEG (no transparency) or
//! PNG (transparency preserved). Animated pictures are relayed byte-for-byte so
//! their animation survives; static ones are always re-encoded.

use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageEncoder, ImageFormat, ImageReader, RgbImage};

mod metadata;

/// Refuse to even look at inputs above this size (30 MB).
pub const MAX_INPUT_BYTES: usize = 30 * 1024 * 1024;
/// Maximum width/height of the decoded picture.
pub const MAX_SIDE: u32 = 10_000;
/// Maximum total pixel count (40 megapixels).
pub const MAX_PIXELS: u64 = 40_000_000;
/// Longest edge of an outgoing photo after sanitizing.
pub const DEFAULT_MAX_DIMENSION: u32 = 2048;
/// JPEG quality used for outgoing photos.
pub const DEFAULT_JPEG_QUALITY: u8 = 82;
/// Longest edge of an avatar.
pub const AVATAR_MAX_DIMENSION: u32 = 512;
/// Server-side avatar limit is 128 KiB; keep a safety margin.
pub const AVATAR_MAX_BYTES: usize = 120 * 1024;
/// Stage 2D: longest edge of the encrypted preview thumbnail.
pub const PREVIEW_MAX_DIMENSION: u32 = 320;
/// JPEG quality for previews; a 320 px thumbnail lands at tens of kilobytes.
pub const PREVIEW_JPEG_QUALITY: u8 = 70;

/// Limits and encoding knobs for one sanitize run.
#[derive(Debug, Clone, Copy)]
pub struct SanitizeOptions {
    /// Longest edge of the result; smaller pictures are never upscaled.
    pub max_dimension: u32,
    /// JPEG quality for opaque pictures (clamped to 40..=95).
    pub jpeg_quality: u8,
    /// Input buffers above this size are rejected.
    pub max_input_bytes: usize,
    /// Total pixel budget of the decoded picture.
    pub max_pixels: u64,
    /// Per-side pixel budget of the decoded picture.
    pub max_side: u32,
    /// Encode opaque pictures as JPEG even when the source had alpha (avatars).
    pub force_jpeg: bool,
}

impl Default for SanitizeOptions {
    fn default() -> Self {
        Self {
            max_dimension: DEFAULT_MAX_DIMENSION,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            max_input_bytes: MAX_INPUT_BYTES,
            max_pixels: MAX_PIXELS,
            max_side: MAX_SIDE,
            force_jpeg: false,
        }
    }
}

/// Result of a sanitize run.
#[derive(Debug, Clone)]
pub struct SanitizedImage {
    /// Clean, re-encoded bytes (or the untouched original for animated files).
    pub bytes: Vec<u8>,
    /// `image/jpeg`, `image/png`, `image/gif` or `image/webp`.
    pub mime: String,
    /// Width of `bytes` after rotation/scale.
    pub width: u32,
    /// Height of `bytes` after rotation/scale.
    pub height: u32,
    /// Size of the input buffer.
    pub original_size: usize,
    /// Size of `bytes`.
    pub sanitized_size: usize,
    /// `true` when the pixels were re-encoded, i.e. metadata was removed.
    pub stripped_metadata: bool,
    /// `true` when the input actually carried EXIF/XMP/IPTC/comments.
    pub had_metadata: bool,
    /// Container of the output: `jpeg`, `png`, `gif` or `webp`.
    pub format: String,
    /// `true` when an animated picture was passed through unchanged.
    pub animated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SanitizeError {
    #[error("файл больше 30 МБ — отправьте его как документ")]
    TooLarge,
    #[error("слишком большое разрешение изображения")]
    TooManyPixels,
    #[error("формат изображения не поддерживается")]
    Unsupported,
    #[error("не удалось прочитать изображение")]
    Decode,
    #[error("не удалось закодировать изображение")]
    Encode,
    #[error("не удалось обработать изображение")]
    Failed,
}

/// MIME type the sanitizer would emit for this buffer, if it is an image it
/// supports. Used by the clients to decide between sanitizing and fallback.
pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    match image::guess_format(bytes).ok()? {
        ImageFormat::Jpeg => Some("image/jpeg"),
        ImageFormat::Png => Some("image/png"),
        ImageFormat::Gif => Some("image/gif"),
        ImageFormat::WebP => Some("image/webp"),
        _ => None,
    }
}

/// Strip metadata and re-encode one picture.
pub fn sanitize_image(
    bytes: &[u8],
    opts: SanitizeOptions,
) -> Result<SanitizedImage, SanitizeError> {
    let opts = normalize(opts);
    // Third-party decoders are memory-safe but not panic-free; a malformed file
    // must never take the app (or the browser tab) down.
    catch_unwind(AssertUnwindSafe(|| sanitize_inner(bytes, opts)))
        .unwrap_or(Err(SanitizeError::Failed))
}

/// Sanitize with the default photo profile (2048 px, JPEG q82).
pub fn sanitize_photo(bytes: &[u8]) -> Result<SanitizedImage, SanitizeError> {
    sanitize_image(bytes, SanitizeOptions::default())
}

/// Sanitize an avatar: square-ish JPEG no larger than 512 px / 120 KiB.
pub fn sanitize_avatar(bytes: &[u8]) -> Result<SanitizedImage, SanitizeError> {
    let mut dimension = AVATAR_MAX_DIMENSION;
    while dimension >= 128 {
        for quality in [86u8, 78, 70, 62] {
            let out = sanitize_image(
                bytes,
                SanitizeOptions {
                    max_dimension: dimension,
                    jpeg_quality: quality,
                    force_jpeg: true,
                    ..SanitizeOptions::default()
                },
            )?;
            if out.animated {
                // An animated avatar cannot be re-encoded as a single JPEG.
                return Err(SanitizeError::Unsupported);
            }
            if out.bytes.len() <= AVATAR_MAX_BYTES {
                return Ok(out);
            }
        }
        dimension = dimension * 3 / 4;
    }
    Err(SanitizeError::Failed)
}

/// Stage 2D: build a small encrypted-preview thumbnail (≈320 px JPEG).
///
/// Animated pictures are rejected: the preview is a single still, and the
/// caller simply falls back to the original card when there is no preview.
pub fn sanitize_preview(bytes: &[u8]) -> Result<SanitizedImage, SanitizeError> {
    let out = sanitize_image(
        bytes,
        SanitizeOptions {
            max_dimension: PREVIEW_MAX_DIMENSION,
            jpeg_quality: PREVIEW_JPEG_QUALITY,
            force_jpeg: true,
            ..SanitizeOptions::default()
        },
    )?;
    if out.animated {
        return Err(SanitizeError::Unsupported);
    }
    Ok(out)
}

fn normalize(mut opts: SanitizeOptions) -> SanitizeOptions {
    opts.max_dimension = opts.max_dimension.clamp(1, MAX_SIDE);
    opts.jpeg_quality = opts.jpeg_quality.clamp(40, 95);
    opts.max_input_bytes = opts.max_input_bytes.min(MAX_INPUT_BYTES);
    opts.max_pixels = opts.max_pixels.min(MAX_PIXELS);
    opts.max_side = opts.max_side.min(MAX_SIDE);
    opts
}

fn sanitize_inner(bytes: &[u8], opts: SanitizeOptions) -> Result<SanitizedImage, SanitizeError> {
    if bytes.is_empty() {
        return Err(SanitizeError::Unsupported);
    }
    if bytes.len() > opts.max_input_bytes {
        return Err(SanitizeError::TooLarge);
    }
    let format = image::guess_format(bytes).map_err(|_| SanitizeError::Unsupported)?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return Err(SanitizeError::Unsupported);
    }

    if metadata::is_animated(bytes, format) {
        // Keep the animation: a still-image encoder would destroy the frames.
        // The container is cleaned structurally instead, so comments/XMP/EXIF
        // are removed without touching the frame data.
        let (width, height) = header_dimensions(bytes, format)?;
        check_limits(width, height, &opts)?;
        let had_metadata = metadata::has_metadata(bytes, format);
        let cleaned = metadata::strip_metadata_container(bytes, format)
            .filter(|clean| clean.len() <= bytes.len())
            .ok_or(SanitizeError::Failed)?;
        let stripped = had_metadata && cleaned.len() != bytes.len();
        return Ok(SanitizedImage {
            mime: format_mime(format).to_string(),
            sanitized_size: cleaned.len(),
            bytes: cleaned,
            width,
            height,
            original_size: bytes.len(),
            stripped_metadata: stripped,
            had_metadata,
            format: format_name(format).to_string(),
            animated: true,
        });
    }

    // Header-only check, so a decompression bomb is rejected before the
    // decoder is allowed to allocate a pixel buffer.
    let (width, height) = header_dimensions(bytes, format)?;
    check_limits(width, height, &opts)?;

    let had_metadata = metadata::has_metadata(bytes, format);
    let orientation = metadata::read_orientation(bytes, format).unwrap_or(1);

    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::no_limits();
    limits.max_image_width = Some(opts.max_side);
    limits.max_image_height = Some(opts.max_side);
    // Decoding is bounded by the pixel budget already; this caps the allocator
    // as well so a crafted header cannot ask for gigabytes.
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| SanitizeError::Decode)?;
    check_limits(decoded.width(), decoded.height(), &opts)?;

    // Uniform scaling commutes with rotations/flips, so shrinking first keeps
    // peak memory low and gives the same geometry.
    let mut image = decoded;
    let longest = image.width().max(image.height());
    if longest > opts.max_dimension {
        image = resize_to_fit(&image, opts.max_dimension);
    }
    if orientation != 1 {
        image = apply_orientation(image, orientation);
    }
    if image.width() == 0 || image.height() == 0 {
        return Err(SanitizeError::Decode);
    }

    let (encoded, mime, format_name) = if opts.force_jpeg || !image.color().has_alpha() {
        let rgb = flatten_to_rgb(&image);
        (encode_jpeg(&rgb, opts.jpeg_quality)?, "image/jpeg", "jpeg")
    } else {
        (encode_png(&image.to_rgba8())?, "image/png", "png")
    };

    Ok(SanitizedImage {
        sanitized_size: encoded.len(),
        bytes: encoded,
        mime: mime.to_string(),
        width: image.width(),
        height: image.height(),
        original_size: bytes.len(),
        stripped_metadata: true,
        had_metadata,
        format: format_name.to_string(),
        animated: false,
    })
}

fn check_limits(width: u32, height: u32, opts: &SanitizeOptions) -> Result<(), SanitizeError> {
    if width == 0 || height == 0 {
        return Err(SanitizeError::Decode);
    }
    if width > opts.max_side || height > opts.max_side {
        return Err(SanitizeError::TooManyPixels);
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > opts.max_pixels {
        return Err(SanitizeError::TooManyPixels);
    }
    Ok(())
}

/// Read the dimensions from the header only, without decoding any pixels.
fn header_dimensions(bytes: &[u8], format: ImageFormat) -> Result<(u32, u32), SanitizeError> {
    if let Some(dimensions) = metadata::header_dimensions(bytes, format) {
        return Ok(dimensions);
    }
    // Fall back to the decoder's own header parser for unusual containers.
    ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| SanitizeError::Decode)
}

fn resize_to_fit(image: &DynamicImage, max_dimension: u32) -> DynamicImage {
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height);
    if longest <= max_dimension {
        return image.clone();
    }
    let scale = f64::from(max_dimension) / f64::from(longest);
    let new_width = ((f64::from(width) * scale).round() as u32).max(1);
    let new_height = ((f64::from(height) * scale).round() as u32).max(1);
    image.resize_exact(new_width, new_height, FilterType::Lanczos3)
}

/// Physically apply the EXIF orientation so the picture keeps looking upright
/// after the metadata tag is gone.
fn apply_orientation(image: DynamicImage, orientation: u16) -> DynamicImage {
    if !(2..=8).contains(&orientation) {
        return image;
    }
    if image.color().has_alpha() {
        let buffer = image.to_rgba8();
        DynamicImage::ImageRgba8(match orientation {
            2 => imageops::flip_horizontal(&buffer),
            3 => imageops::rotate180(&buffer),
            4 => imageops::flip_vertical(&buffer),
            5 => imageops::flip_horizontal(&imageops::rotate90(&buffer)),
            6 => imageops::rotate90(&buffer),
            7 => imageops::flip_horizontal(&imageops::rotate270(&buffer)),
            _ => imageops::rotate270(&buffer),
        })
    } else {
        let buffer = image.to_rgb8();
        DynamicImage::ImageRgb8(match orientation {
            2 => imageops::flip_horizontal(&buffer),
            3 => imageops::rotate180(&buffer),
            4 => imageops::flip_vertical(&buffer),
            5 => imageops::flip_horizontal(&imageops::rotate90(&buffer)),
            6 => imageops::rotate90(&buffer),
            7 => imageops::flip_horizontal(&imageops::rotate270(&buffer)),
            _ => imageops::rotate270(&buffer),
        })
    }
}

/// JPEG has no alpha channel: composite transparent pixels over white.
fn flatten_to_rgb(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let pixel = rgba.get_pixel(x, y);
        let alpha = u32::from(pixel[3]);
        let over_white = |channel: u8| -> u8 {
            ((u32::from(channel) * alpha + 255 * (255 - alpha)) / 255) as u8
        };
        image::Rgb([
            over_white(pixel[0]),
            over_white(pixel[1]),
            over_white(pixel[2]),
        ])
    })
}

fn encode_jpeg(image: &RgbImage, quality: u8) -> Result<Vec<u8>, SanitizeError> {
    let mut buffer = Vec::with_capacity(256 * 1024);
    JpegEncoder::new_with_quality(&mut buffer, quality)
        .encode_image(image)
        .map_err(|_| SanitizeError::Encode)?;
    Ok(buffer)
}

fn encode_png(image: &image::RgbaImage) -> Result<Vec<u8>, SanitizeError> {
    let mut buffer = Vec::with_capacity(512 * 1024);
    PngEncoder::new_with_quality(&mut buffer, CompressionType::Fast, PngFilterType::Adaptive)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| SanitizeError::Encode)?;
    Ok(buffer)
}

fn format_mime(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Png => "image/png",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        _ => "application/octet-stream",
    }
}

#[test]
fn wave2c_truncated_apng() {
    let mut png = encode_png(&image::RgbaImage::new(1, 1)).unwrap();
    png.truncate(png.len() - 12); // missing IEND
    png.extend_from_slice(b"\0\0\0\x08acTL\0\0\0\x02\0\0\0\0\0\0\0\0");
    png.extend_from_slice(b"\0\0\0\x08tEXtk\0secret\0\0\0\0");
    assert!(metadata::is_animated(&png, ImageFormat::Png));
    assert!(sanitize_photo(&png).is_err());
}

fn format_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Jpeg => "jpeg",
        ImageFormat::Png => "png",
        ImageFormat::Gif => "gif",
        ImageFormat::WebP => "webp",
        _ => "unknown",
    }
}
