//! Small process-wide language selector for client-core user-facing text.

use std::sync::atomic::{AtomicBool, Ordering};

static RUSSIAN: AtomicBool = AtomicBool::new(true);

/// Select Russian (`true`) or English (`false`) for user-facing client-core text.
///
/// The default remains Russian for compatibility with callers that do not yet
/// set the language during startup.
pub fn set_language(ru: bool) {
    RUSSIAN.store(ru, Ordering::Relaxed);
}

/// Return a localized static string without changing protocol or machine values.
#[inline]
pub fn text(ru: &'static str, en: &'static str) -> &'static str {
    if RUSSIAN.load(Ordering::Relaxed) {
        ru
    } else {
        en
    }
}

/// HTTP language preference corresponding to the selected UI language.
#[inline]
pub fn accept_language() -> &'static str {
    text("ru", "en")
}

/// Localize a static template and replace each `{}` with the matching value.
pub fn format_text(ru: &'static str, en: &'static str, values: &[&str]) -> String {
    let mut result = text(ru, en).to_owned();
    for value in values {
        result = result.replacen("{}", value, 1);
    }
    result
}
