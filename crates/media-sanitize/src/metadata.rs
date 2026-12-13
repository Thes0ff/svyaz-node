//! Byte-level metadata sniffing for the formats the sanitizer accepts.
//!
//! Nothing here decodes pixels: EXIF orientation, the presence of personal
//! metadata (EXIF/XMP/IPTC/comments) and animation flags are all read straight
//! from the container structure, so a decompression bomb never gets a chance to
//! allocate memory before the limits are checked.

use image::ImageFormat;

/// EXIF orientation (1–8) stored in the file, if any.
pub(crate) fn read_orientation(bytes: &[u8], format: ImageFormat) -> Option<u16> {
    let tiff = match format {
        ImageFormat::Jpeg => jpeg_segments(bytes)
            .into_iter()
            .find(|(marker, payload)| *marker == 0xE1 && payload.starts_with(b"Exif\0\0"))
            .map(|(_, payload)| &payload[6..]),
        ImageFormat::Png => png_chunks(bytes)
            .into_iter()
            .find(|(kind, _)| *kind == b"eXIf")
            .map(|(_, payload)| payload),
        ImageFormat::WebP => riff_chunks(bytes)
            .into_iter()
            .find(|(kind, _)| kind.eq_ignore_ascii_case(b"EXIF"))
            .map(|(_, payload)| strip_exif_prefix(payload)),
        _ => None,
    }?;
    tiff_orientation(tiff).filter(|value| (1..=8).contains(value))
}

/// Whether the file carries personal metadata that the sanitizer has to remove.
pub(crate) fn has_metadata(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Jpeg => jpeg_segments(bytes).iter().any(|(marker, payload)| {
            match marker {
                // APP0 is plain JFIF; APP2 is usually the ICC colour profile.
                0xE0 | 0xE2 => false,
                0xFE => true, // COM
                0xE1 => {
                    payload.starts_with(b"Exif\0\0")
                        || payload.starts_with(b"http://ns.adobe.com/xap/1.0/\0")
                        || payload.starts_with(b"http://ns.adobe.com/xmp/extension/\0")
                }
                // APP13 (Photoshop/IPTC) and APP12 (Ducky) are metadata too.
                0xED | 0xEC => true,
                _ => false,
            }
        }),
        ImageFormat::Png => png_chunks(bytes).iter().any(|(kind, _)| {
            matches!(
                *kind,
                b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf" | b"tIME" | b"iCCP"
            )
        }),
        ImageFormat::WebP => riff_chunks(bytes).iter().any(|(kind, _)| {
            kind.eq_ignore_ascii_case(b"EXIF") || kind.eq_ignore_ascii_case(b"XMP ")
        }),
        ImageFormat::Gif => gif_structure(bytes)
            .map(|info| info.has_metadata)
            .unwrap_or(false),
        _ => false,
    }
}

/// Whether the file is an animated GIF / APNG / animated WebP.
///
/// Animated pictures are relayed untouched: re-encoding them lossily would
/// destroy the animation, and the requirement is explicitly to preserve it.
pub(crate) fn is_animated(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Gif => gif_structure(bytes)
            .map(|info| info.frames > 1)
            .unwrap_or(false),
        ImageFormat::Png => png_chunks(bytes).iter().any(|(kind, _)| *kind == b"acTL"),
        ImageFormat::WebP => riff_chunks(bytes).iter().any(|(kind, payload)| {
            matches!(*kind, b"ANIM" | b"ANMF")
                || (*kind == b"VP8X" && payload.first().is_some_and(|flags| flags & 0x02 != 0))
        }),
        _ => false,
    }
}

/// Read the dimensions straight from the container header, without decoding
/// any pixel data. Returns `None` when the header is truncated or unknown.
pub(crate) fn header_dimensions(bytes: &[u8], format: ImageFormat) -> Option<(u32, u32)> {
    match format {
        ImageFormat::Jpeg => jpeg_dimensions(bytes),
        ImageFormat::Png => png_dimensions(bytes),
        ImageFormat::Gif => gif_dimensions(bytes),
        ImageFormat::WebP => webp_dimensions(bytes),
        _ => None,
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos + 1 < bytes.len() {
        if bytes[pos] != 0xFF {
            return None;
        }
        let mut marker_at = pos;
        while marker_at + 1 < bytes.len() && bytes[marker_at + 1] == 0xFF {
            marker_at += 1;
        }
        let marker = bytes[marker_at + 1];
        let after = marker_at + 2;
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos = after;
            continue;
        }
        if after + 2 > bytes.len() {
            return None;
        }
        let len = u16::from_be_bytes([bytes[after], bytes[after + 1]]) as usize;
        if len < 2 || after + len > bytes.len() {
            return None;
        }
        let payload = &bytes[after + 2..after + len];
        let is_sof = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            if payload.len() < 5 {
                return None;
            }
            let height = u16::from_be_bytes([payload[1], payload[2]]) as u32;
            let width = u16::from_be_bytes([payload[3], payload[4]]) as u32;
            return Some((width, height));
        }
        pos = after + len;
    }
    None
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || !bytes.starts_with(SIGNATURE) || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    Some((width, height))
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 12 || !bytes.starts_with(b"RIFF") || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let chunks = riff_chunks(bytes);
    if let Some((_, payload)) = chunks.iter().find(|(kind, _)| *kind == b"VP8X") {
        if payload.len() >= 10 {
            let width = u32::from_le_bytes([payload[4], payload[5], payload[6], 0]) + 1;
            let height = u32::from_le_bytes([payload[7], payload[8], payload[9], 0]) + 1;
            return Some((width, height));
        }
    }
    if let Some((_, payload)) = chunks.iter().find(|(kind, _)| *kind == b"VP8 ") {
        if payload.len() >= 10 && payload[3..6] == [0x9D, 0x01, 0x2A] {
            let width = (u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF) as u32;
            let height = (u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF) as u32;
            return Some((width, height));
        }
    }
    if let Some((_, payload)) = chunks.iter().find(|(kind, _)| *kind == b"VP8L") {
        if payload.len() >= 5 && payload[0] == 0x2F {
            let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            return Some((width, height));
        }
    }
    None
}

fn strip_exif_prefix(payload: &[u8]) -> &[u8] {
    if payload.starts_with(b"Exif\0\0") {
        &payload[6..]
    } else {
        payload
    }
}

/// Remove metadata while keeping the container structure and all pixel/frame
/// data intact. Used for animated pictures, where re-encoding would destroy the
/// animation. Returns `None` when the container cannot be parsed safely.
pub(crate) fn strip_metadata_container(bytes: &[u8], format: ImageFormat) -> Option<Vec<u8>> {
    match format {
        ImageFormat::Jpeg => strip_jpeg(bytes),
        ImageFormat::Png => strip_png(bytes),
        ImageFormat::WebP => strip_webp(bytes),
        ImageFormat::Gif => strip_gif(bytes),
        _ => None,
    }
}

// -- JPEG -------------------------------------------------------------------

/// Marker segments before the entropy-coded scan, in file order.
fn jpeg_segments(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return out;
    }
    let mut pos = 2usize;
    while pos + 1 < bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        // Fill bytes are allowed between segments.
        let mut marker_at = pos;
        while marker_at + 1 < bytes.len() && bytes[marker_at + 1] == 0xFF {
            marker_at += 1;
        }
        let marker = bytes[marker_at + 1];
        let after_marker = marker_at + 2;

        // Standalone markers carry no length.
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos = after_marker;
            continue;
        }
        // Start of scan / end of image: no more metadata segments follow.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if after_marker + 2 > bytes.len() {
            break;
        }
        let len = u16::from_be_bytes([bytes[after_marker], bytes[after_marker + 1]]) as usize;
        if len < 2 || after_marker + len > bytes.len() {
            break;
        }
        out.push((marker, &bytes[after_marker + 2..after_marker + len]));
        pos = after_marker + len;
    }
    out
}

// -- TIFF / EXIF ------------------------------------------------------------

fn tiff_orientation(tiff: &[u8]) -> Option<u16> {
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if read16(tiff, 2, little)? != 42 {
        return None;
    }
    let ifd = read32(tiff, 4, little)? as usize;
    let count = read16(tiff, ifd, little)? as usize;
    for index in 0..count {
        let entry = ifd.checked_add(2 + index * 12)?;
        if read16(tiff, entry, little)? != 0x0112 {
            continue;
        }
        let kind = read16(tiff, entry + 2, little)?;
        let items = read32(tiff, entry + 4, little)?;
        if items == 0 {
            return None;
        }
        return match kind {
            3 => read16(tiff, entry + 8, little),                   // SHORT
            4 => read32(tiff, entry + 8, little).map(|v| v as u16), // LONG
            _ => None,
        };
    }
    None
}

fn read16(data: &[u8], offset: usize, little: bool) -> Option<u16> {
    let raw = data.get(offset..offset + 2)?;
    Some(if little {
        u16::from_le_bytes([raw[0], raw[1]])
    } else {
        u16::from_be_bytes([raw[0], raw[1]])
    })
}

fn read32(data: &[u8], offset: usize, little: bool) -> Option<u32> {
    let raw = data.get(offset..offset + 4)?;
    let array = [raw[0], raw[1], raw[2], raw[3]];
    Some(if little {
        u32::from_le_bytes(array)
    } else {
        u32::from_be_bytes(array)
    })
}

// -- PNG --------------------------------------------------------------------

/// PNG chunks after the signature, as `(type, data)`.
fn png_chunks(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    let mut out = Vec::new();
    if !bytes.starts_with(SIGNATURE) {
        return out;
    }
    let mut pos = SIGNATURE.len();
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = match data_start.checked_add(len) {
            Some(end) if end + 4 <= bytes.len() => end,
            _ => break,
        };
        out.push((kind, &bytes[data_start..data_end]));
        if kind == b"IEND" {
            break;
        }
        pos = data_end + 4; // + CRC
    }
    out
}

// -- RIFF / WebP ------------------------------------------------------------

/// WebP chunks (RIFF container), as `(fourcc, data)`.
fn riff_chunks(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    if bytes.len() < 12 || !bytes.starts_with(b"RIFF") || &bytes[8..12] != b"WEBP" {
        return out;
    }
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let kind = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let data_end = match data_start.checked_add(len) {
            Some(end) if end <= bytes.len() => end,
            _ => break,
        };
        out.push((kind, &bytes[data_start..data_end]));
        pos = data_end + (len & 1); // chunks are even-padded
    }
    out
}

// -- GIF --------------------------------------------------------------------

struct GifInfo {
    frames: usize,
    has_metadata: bool,
}

/// Structural GIF walk: counts image descriptors and looks for comment /
/// XMP application extensions without decoding any pixel data.
fn gif_structure(bytes: &[u8]) -> Option<GifInfo> {
    if bytes.len() < 13 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let mut frames = 0usize;
    let mut has_metadata = false;
    // Logical screen descriptor, then the optional global colour table.
    let packed = bytes[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        pos += 3 * (1usize << ((packed & 0x07) + 1));
    }
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break, // trailer
            0x21 => {
                let label = *bytes.get(pos + 1)?;
                let block_start = pos + 2;
                if label == 0xFE {
                    has_metadata = true; // comment extension
                } else if label == 0xFF {
                    let ident = bytes.get(block_start + 1..)?;
                    if ident.starts_with(b"XMP Data") {
                        has_metadata = true;
                    }
                }
                pos = skip_gif_sub_blocks(bytes, block_start)?;
            }
            0x2C => {
                frames += 1;
                let descriptor = pos;
                let packed = *bytes.get(descriptor + 9)?;
                let mut next = descriptor + 10;
                if packed & 0x80 != 0 {
                    next += 3 * (1usize << ((packed & 0x07) + 1));
                }
                // LZW minimum code size, then the data sub-blocks.
                next += 1;
                pos = skip_gif_sub_blocks(bytes, next)?;
            }
            _ => break,
        }
    }
    Some(GifInfo {
        frames,
        has_metadata,
    })
}

/// Walk a chain of GIF sub-blocks (length byte + payload, terminated by 0).
fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *bytes.get(pos)? as usize;
        pos += 1;
        if len == 0 {
            return Some(pos);
        }
        pos = pos.checked_add(len)?;
        if pos > bytes.len() {
            return None;
        }
    }
}

// -- metadata stripping (animated passthrough) -------------------------------

fn is_metadata_segment(marker: u8, payload: &[u8]) -> bool {
    matches!(marker, 0xFE | 0xED | 0xEC)
        || (marker == 0xE1
            && (payload.starts_with(b"Exif\0\0")
                || payload.starts_with(b"http://ns.adobe.com/xap/1.0/\0")
                || payload.starts_with(b"http://ns.adobe.com/xmp/extension/\0")))
}

fn strip_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..2]);
    let mut pos = 2usize;
    loop {
        if pos + 1 >= bytes.len() || bytes[pos] != 0xFF {
            return None;
        }
        let mut marker_at = pos;
        while marker_at + 1 < bytes.len() && bytes[marker_at + 1] == 0xFF {
            marker_at += 1;
        }
        let marker = bytes[marker_at + 1];
        let after = marker_at + 2;
        // Everything from the scan (or the end marker) onwards is entropy data.
        if marker == 0xDA || marker == 0xD9 {
            out.extend_from_slice(&bytes[marker_at..]);
            return Some(out);
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            out.extend_from_slice(&bytes[pos..after]);
            pos = after;
            continue;
        }
        if after + 2 > bytes.len() {
            return None;
        }
        let len = u16::from_be_bytes([bytes[after], bytes[after + 1]]) as usize;
        if len < 2 || after + len > bytes.len() {
            return None;
        }
        let payload = &bytes[after + 2..after + len];
        if !is_metadata_segment(marker, payload) {
            out.extend_from_slice(&bytes[marker_at..after + len]);
        }
        pos = after + len;
    }
}

fn strip_png(bytes: &[u8]) -> Option<Vec<u8>> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIGNATURE) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIGNATURE);
    let mut pos = SIGNATURE.len();
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let end = pos.checked_add(12)?.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        let kind = &bytes[pos + 4..pos + 8];
        let drop = matches!(kind, b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf" | b"tIME");
        let is_end = kind == b"IEND";
        if !drop {
            out.extend_from_slice(&bytes[pos..end]);
        }
        if is_end {
            return Some(out);
        }
        pos = end;
    }
    None
}

fn strip_webp(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 12 || !bytes.starts_with(b"RIFF") || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut body = Vec::with_capacity(bytes.len() - 12);
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let kind = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let padded_end = pos.checked_add(8)?.checked_add(len)?.checked_add(len & 1)?;
        if padded_end > bytes.len() {
            return None;
        }
        if kind.eq_ignore_ascii_case(b"EXIF") || kind.eq_ignore_ascii_case(b"XMP ") {
            pos = padded_end;
            continue;
        }
        let chunk = &mut bytes[pos..padded_end].to_vec();
        if kind == b"VP8X" && chunk.len() > 8 {
            // Clear the EXIF (0x08) and XMP (0x04) feature flags as well.
            chunk[8] &= !0x0C;
        }
        body.extend_from_slice(chunk);
        pos = padded_end;
    }
    let riff_size = u32::try_from(body.len().checked_add(4)?).ok()?;
    let mut out = Vec::with_capacity(body.len() + 12);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Some(out)
}

fn strip_gif(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 13 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let packed = bytes[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        pos += 3 * (1usize << ((packed & 0x07) + 1));
    }
    if pos > bytes.len() {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..pos]);
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => {
                out.push(0x3B);
                return Some(out);
            }
            0x21 => {
                let label = *bytes.get(pos + 1)?;
                let block_start = pos + 2;
                let end = skip_gif_sub_blocks(bytes, block_start)?;
                let is_xmp = label == 0xFF
                    && bytes
                        .get(block_start + 1..)
                        .is_some_and(|ident| ident.starts_with(b"XMP Data"));
                if label != 0xFE && !is_xmp {
                    out.extend_from_slice(&bytes[pos..end]);
                }
                pos = end;
            }
            0x2C => {
                let packed = *bytes.get(pos + 9)?;
                let mut next = pos + 10;
                if packed & 0x80 != 0 {
                    next += 3 * (1usize << ((packed & 0x07) + 1));
                }
                next += 1; // LZW minimum code size
                let end = skip_gif_sub_blocks(bytes, next)?;
                out.extend_from_slice(&bytes[pos..end]);
                pos = end;
            }
            _ => return None,
        }
    }
    None
}
