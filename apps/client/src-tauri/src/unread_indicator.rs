//! Tray / taskbar unread badge and tooltip wording.
//!
//! Pure drawing code: the shell hands in the base RGBA application icon and the
//! total unread count, and gets back an owned buffer it wraps in
//! `tauri::image::Image`. No Tauri types and no fonts are involved, so the
//! badge geometry, the `9+` collapse and the Russian plural rules are
//! unit-testable on the host without a window server.
//!
//! Rendering rules:
//! * `0` returns the untouched application icon;
//! * `1..=9` paints a red disk in the bottom-right corner with a white digit;
//! * `10+` paints the same disk with `9+`, so the badge stays readable even on
//!   the 16×16 bitmap Windows uses for the notification area.
//!
//! Generated buffers are cached by badge key (`0..=10`); a message storm only
//! re-labels the tooltip, it never redraws the same bitmap twice.

use std::collections::HashMap;

/// Red badge fill (kept opaque so it reads on any icon colour).
const BADGE_FILL: [u8; 4] = [0xE5, 0x48, 0x4D, 0xFF];
/// Slightly darker rim that separates the disk from a light icon.
const BADGE_RIM: [u8; 4] = [0xA8, 0x24, 0x2A, 0xFF];
const BADGE_TEXT: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];

/// 3×5 bitmap glyphs. Wide enough to read at 16 px after integer scaling.
fn glyph(ch: char) -> Option<[u8; 5]> {
    Some(match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b001, 0b001],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        '+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        _ => return None,
    })
}

/// Owned RGBA bitmap, 4 bytes per pixel in row-major order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RgbaIcon {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
        }
    }

    /// Uniformly coloured square — used as the fallback when the platform does
    /// not expose a bundled window icon and by the unit tests.
    pub fn solid(width: u32, height: u32, color: [u8; 4]) -> Self {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            rgba.extend_from_slice(&color);
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    fn put(&mut self, x: i32, y: i32, color: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let index = ((y as u32 * self.width + x as u32) * 4) as usize;
        self.rgba[index..index + 4].copy_from_slice(&color);
    }
}

/// Cache key for the badge: `0` plain icon, `1..=9` digits, `10` = `9+`.
pub fn badge_key(unread: i64) -> u32 {
    match unread {
        i64::MIN..=0 => 0,
        1..=9 => unread as u32,
        _ => 10,
    }
}

/// Russian noun form that follows a numeral (`1 сообщение`, `3 сообщения`,
/// `5 сообщений`). The adjective is always `непрочитанн-` in the genitive form
/// required by the noun.
pub fn unread_message_phrase(count: i64) -> &'static str {
    let count = count.max(0);
    let last = count % 10;
    let last_two = count % 100;
    if last == 1 && last_two != 11 {
        "непрочитанное сообщение"
    } else if (2..=4).contains(&last) && !(12..=14).contains(&last_two) {
        "непрочитанных сообщения"
    } else {
        "непрочитанных сообщений"
    }
}

/// Notification-area tooltip for the current total.
pub fn tray_tooltip(unread: i64) -> String {
    let unread = unread.max(0);
    if unread == 0 {
        "Связь".to_string()
    } else {
        format!("Связь — {unread} {}", unread_message_phrase(unread))
    }
}

/// Icon cache. The base bitmap never changes at runtime, so the only thing
/// worth memoising is the composed overlay per badge key.
pub struct BadgeRenderer {
    base: RgbaIcon,
    cache: HashMap<u32, RgbaIcon>,
}

impl BadgeRenderer {
    pub fn new(base: RgbaIcon) -> Self {
        Self {
            base,
            cache: HashMap::new(),
        }
    }

    /// Draw (or reuse) the badge for this unread total.
    pub fn render(&mut self, unread: i64) -> &RgbaIcon {
        let key = badge_key(unread);
        let base = &self.base;
        let cache = &mut self.cache;
        cache.entry(key).or_insert_with(|| compose_badge(base, key))
    }

    /// Number of buffers currently memoised (tests assert the cache is hit).
    #[cfg(test)]
    pub fn cached_len(&self) -> usize {
        self.cache.len()
    }
}

fn compose_badge(base: &RgbaIcon, key: u32) -> RgbaIcon {
    if key == 0 {
        return base.clone();
    }
    let mut icon = base.clone();
    let width = icon.width as i32;
    let height = icon.height as i32;
    if width < 4 || height < 4 {
        // Degenerate icons cannot carry a legible badge; keep the original.
        return icon;
    }

    let size = width.min(height);
    // One pixel per source pixel at 16 px, two at 32 px, and so on, so the
    // glyph stays crisp instead of being resampled.
    let scale = (size / 16).max(1);
    let radius = ((size as f32) * 0.36).round().max(3.0) as i32;
    let cx = width - radius - 1;
    let cy = height - radius - 1;

    let inner = (radius as f32 - 0.9) * (radius as f32 - 0.9);
    let outer = (radius as f32 + 0.6) * (radius as f32 + 0.6);
    for y in (cy - radius - 1).max(0)..=(cy + radius + 1).min(height - 1) {
        for x in (cx - radius - 1).max(0)..=(cx + radius + 1).min(width - 1) {
            let dx = (x - cx) as f32;
            let dy = (y - cy) as f32;
            let distance = dx * dx + dy * dy;
            let colour = if distance <= inner {
                BADGE_FILL
            } else if distance <= outer {
                BADGE_RIM
            } else {
                continue;
            };
            icon.put(x, y, colour);
        }
    }

    let label = if key >= 10 {
        "9+".to_string()
    } else {
        key.to_string()
    };
    draw_label(&mut icon, &label, cx, cy, scale);
    icon
}

fn draw_label(icon: &mut RgbaIcon, label: &str, cx: i32, cy: i32, scale: i32) {
    let chars: Vec<char> = label.chars().collect();
    let gap = scale;
    let glyph_width = 3 * scale;
    let total_width = glyph_width * chars.len() as i32 + gap * (chars.len() as i32 - 1);
    let total_height = 5 * scale;
    let mut x = cx - total_width / 2;
    let y = cy - total_height / 2;
    for ch in chars {
        let Some(rows) = glyph(ch) else { continue };
        for (row, bits) in rows.iter().enumerate() {
            for column in 0..3 {
                if bits & (0b100 >> column) == 0 {
                    continue;
                }
                let px = x + column * scale;
                let py = y + row as i32 * scale;
                for oy in 0..scale {
                    for ox in 0..scale {
                        icon.put(px + ox, py + oy, BADGE_TEXT);
                    }
                }
            }
        }
        x += glyph_width + gap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_icon() -> RgbaIcon {
        RgbaIcon::solid(32, 32, [10, 20, 30, 0xFF])
    }

    fn changed_pixels(a: &RgbaIcon, b: &RgbaIcon) -> usize {
        a.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.rgba.as_chunks::<4>().0)
            .filter(|(left, right)| left != right)
            .count()
    }

    #[test]
    fn russian_plural_follows_the_numeral() {
        assert_eq!(unread_message_phrase(0), "непрочитанных сообщений");
        assert_eq!(unread_message_phrase(1), "непрочитанное сообщение");
        assert_eq!(unread_message_phrase(2), "непрочитанных сообщения");
        assert_eq!(unread_message_phrase(4), "непрочитанных сообщения");
        assert_eq!(unread_message_phrase(5), "непрочитанных сообщений");
        assert_eq!(unread_message_phrase(11), "непрочитанных сообщений");
        assert_eq!(unread_message_phrase(12), "непрочитанных сообщений");
        assert_eq!(unread_message_phrase(21), "непрочитанное сообщение");
        assert_eq!(unread_message_phrase(22), "непрочитанных сообщения");
        assert_eq!(unread_message_phrase(25), "непрочитанных сообщений");
        assert_eq!(unread_message_phrase(100), "непрочитанных сообщений");
    }

    #[test]
    fn tooltip_is_plain_brand_at_zero_and_counts_otherwise() {
        assert_eq!(tray_tooltip(0), "Связь");
        assert_eq!(tray_tooltip(1), "Связь — 1 непрочитанное сообщение");
        assert_eq!(tray_tooltip(3), "Связь — 3 непрочитанных сообщения");
        assert_eq!(tray_tooltip(5), "Связь — 5 непрочитанных сообщений");
        assert_eq!(tray_tooltip(21), "Связь — 21 непрочитанное сообщение");
    }

    #[test]
    fn badge_key_collapses_everything_above_nine() {
        assert_eq!(badge_key(0), 0);
        assert_eq!(badge_key(-7), 0);
        assert_eq!(badge_key(1), 1);
        assert_eq!(badge_key(9), 9);
        assert_eq!(badge_key(10), 10);
        assert_eq!(badge_key(999), 10);
    }

    #[test]
    fn zero_returns_the_untouched_icon() {
        let mut renderer = BadgeRenderer::new(base_icon());
        assert_eq!(renderer.render(0), &base_icon());
    }

    #[test]
    fn digit_badges_paint_the_corner_and_keep_the_size() {
        let base = base_icon();
        let mut renderer = BadgeRenderer::new(base.clone());
        for unread in [1i64, 5, 9, 10, 25] {
            let badge = renderer.render(unread).clone();
            assert_eq!(badge.width, base.width);
            assert_eq!(badge.height, base.height);
            assert_eq!(badge.rgba.len(), base.rgba.len());
            assert!(
                changed_pixels(&base, &badge) > 20,
                "badge {unread} did not paint enough pixels"
            );
        }
    }

    #[test]
    fn everything_from_ten_renders_the_same_nine_plus_badge() {
        let mut renderer = BadgeRenderer::new(base_icon());
        let nine = renderer.render(9).clone();
        let ten = renderer.render(10).clone();
        let huge = renderer.render(4_242).clone();
        assert_ne!(nine, ten, "ten must collapse to `9+`, not reuse the digit");
        assert_eq!(ten, huge);
    }

    #[test]
    fn repeated_requests_hit_the_cache() {
        let mut renderer = BadgeRenderer::new(base_icon());
        let first = renderer.render(4) as *const RgbaIcon;
        let second = renderer.render(4) as *const RgbaIcon;
        assert_eq!(first, second);
        assert_eq!(renderer.cached_len(), 1);
        renderer.render(5);
        assert_eq!(renderer.cached_len(), 2);
    }

    #[test]
    fn a_sixteen_pixel_icon_still_gets_a_badge() {
        let base = RgbaIcon::solid(16, 16, [10, 20, 30, 0xFF]);
        let mut renderer = BadgeRenderer::new(base.clone());
        let badge = renderer.render(10).clone();
        assert_eq!(badge.rgba.len(), 16 * 16 * 4);
        assert!(changed_pixels(&base, &badge) > 10);
    }
}
