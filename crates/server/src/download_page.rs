//! Public download page (`GET /download`).
//!
//! Rendered on the fly from the self-hosted release manifest as one
//! self-contained HTML document: inline CSS/SVG/script, no SPA, no WASM. The
//! `User-Agent` header determines which platform card appears first.

use messeger_shared::ReleaseInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Android,
    Windows,
    Ios,
    Other,
}

impl Platform {
    pub fn from_user_agent(ua: &str) -> Self {
        let lower = ua.to_ascii_lowercase();
        if lower.contains("android") {
            Platform::Android
        } else if lower.contains("iphone") || lower.contains("ipad") || lower.contains("ipod") {
            Platform::Ios
        } else if lower.contains("windows") && !lower.contains("windows phone") {
            Platform::Windows
        } else {
            Platform::Other
        }
    }

    /// `?p=android|windows|ios` lets a link or a test force the highlighted card.
    pub fn from_hint(hint: &str) -> Option<Self> {
        match hint.trim().to_ascii_lowercase().as_str() {
            "android" => Some(Platform::Android),
            "windows" => Some(Platform::Windows),
            "ios" | "iphone" | "ipad" => Some(Platform::Ios),
            _ => None,
        }
    }
}

fn esc(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn latest<'a>(releases: &'a [ReleaseInfo], platform: &str) -> Option<&'a ReleaseInfo> {
    releases
        .iter()
        .filter(|release| release.platform.eq_ignore_ascii_case(platform))
        .max_by_key(|release| release.uploaded_at)
}

use crate::api::language::{label, russian};

fn format_size(bytes: u64) -> String {
    if !russian() {
        return format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0));
    }
    format!("{:.1} МБ", bytes as f64 / (1024.0 * 1024.0)).replace('.', ",")
}

/// Days since 1970-01-01 → (year, month, day), proleptic Gregorian.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

pub fn format_date(uploaded_at_ms: i64) -> String {
    const MONTHS: [&str; 12] = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ];
    let (year, month, day) = civil_from_days(uploaded_at_ms.div_euclid(86_400_000));
    if !russian() {
        return format!("{year:04}-{month:02}-{day:02}");
    }
    format!("{day} {} {year}", MONTHS[(month - 1) as usize])
}

const LOGO: &str = r##"<svg class="logo" viewBox="0 0 512 512" width="64" height="64" aria-hidden="true"><rect width="512" height="512" rx="116" fill="#2F66E6"/><path d="M366.3 169.8A140 140 0 1 0 366.3 342.2" fill="none" stroke="#FFFFFF" stroke-width="58" stroke-linecap="round"/><circle cx="384" cy="256" r="31" fill="#3AD29F"/></svg>"##;

const RELEASES_URL: &str = "https://github.com/Thes0ff/svyaz-node/releases";
const BOOSTY_URL: &str = "https://boosty.to/svyaznode";
const SUPPORT_TITLE: &str = "Поддержка проекта";
const SUPPORT_TEXT: &str = "Добровольные взносы помогают финансировать разработку и тестовые стенды. Для самостоятельной установки узла взносы не требуются.";
const SUPPORT_CTA: &str = "Наш Boosty";
const ICON_HEART: &str = r##"<svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20.8 5.6a5.5 5.5 0 0 0-7.8 0L12 6.6l-1-1a5.5 5.5 0 0 0-7.8 7.8l8.8 8.8 8.8-8.8a5.5 5.5 0 0 0 0-7.8Z"/></svg>"##;

const FAVICON: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 512 512'%3E%3Crect width='512' height='512' rx='116' fill='%232F66E6'/%3E%3Cpath d='M366.3 169.8A140 140 0 1 0 366.3 342.2' fill='none' stroke='%23FFF' stroke-width='58' stroke-linecap='round'/%3E%3Ccircle cx='384' cy='256' r='31' fill='%233AD29F'/%3E%3C/svg%3E";

const CSS: &str = r#"
:root{color-scheme:light dark;--bg:#f4f6fb;--card:#fff;--line:#dfe4ee;--text:#171b24;--muted:#5b6578;--accent:#2F66E6;--accent2:#3AD29F;--accent-ink:#fff;--soft:#eaf0fd;--shadow:0 12px 40px rgba(23,27,36,.08)}
@media (prefers-color-scheme:dark){:root{--bg:#101216;--card:#181b21;--line:#2a2f3a;--text:#e9edf5;--muted:#9099ab;--accent:#5b8cff;--soft:#1f2635;--shadow:0 12px 40px rgba(0,0,0,.45)}}
*{box-sizing:border-box}
html{-webkit-text-size-adjust:100%}
body{margin:0;background:var(--bg);color:var(--text);font:16px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",Inter,Roboto,sans-serif;padding:max(20px,env(safe-area-inset-top)) 16px max(28px,env(safe-area-inset-bottom))}
main{max-width:720px;margin:0 auto}
header{text-align:center;padding:28px 0 20px}
.logo{display:block;margin:0 auto 14px;border-radius:22%;box-shadow:0 10px 30px rgba(47,102,230,.35)}
h1{font-size:28px;line-height:1.2;margin:0 0 8px}
.lead{margin:0 auto;max-width:520px;color:var(--muted)}
.cards{display:flex;flex-direction:column;gap:16px;margin-top:8px}
.card{background:var(--card);border:1px solid var(--line);border-radius:20px;padding:22px;box-shadow:var(--shadow)}
.card.primary{border-color:var(--accent);box-shadow:0 0 0 1px var(--accent),var(--shadow)}
.card-head{display:flex;align-items:center;gap:12px;margin-bottom:6px;flex-wrap:wrap}
.card-head h2{font-size:20px;margin:0}
.card-head svg{flex:0 0 auto;color:var(--accent)}
.badge{display:none;margin-left:auto;background:var(--accent2);color:#06281c;font-size:12px;font-weight:700;border-radius:999px;padding:3px 10px}
.card.primary .badge{display:inline-block}
.meta{color:var(--muted);font-size:14px;margin:0 0 14px}
.notes{white-space:pre-line;color:var(--muted);font-size:14px;margin:0 0 14px}
.btn{display:flex;align-items:center;justify-content:center;gap:8px;width:100%;min-height:48px;padding:12px 18px;border-radius:14px;border:0;background:var(--accent);color:var(--accent-ink);font:600 16px/1.2 inherit;text-decoration:none;cursor:pointer}
.btn:active{transform:scale(.99)}
.btn.disabled{background:var(--soft);color:var(--muted);cursor:default}
.btn.ghost{background:transparent;color:var(--text);border:1px solid var(--line)}
.hint{margin:14px 0 0;color:var(--muted);font-size:14px}
.steps{list-style:none;margin:16px 0 0;padding:0;display:flex;flex-direction:column;gap:12px;counter-reset:s}
.steps li{display:flex;gap:12px;align-items:flex-start}
.steps .n{flex:0 0 auto;width:28px;height:28px;border-radius:50%;background:var(--soft);color:var(--accent);display:flex;align-items:center;justify-content:center;font-weight:700;font-size:14px}
.steps .i{flex:0 0 auto;width:28px;height:28px;color:var(--accent)}
.steps p{margin:0}
footer{margin-top:22px;display:flex;flex-direction:column;gap:14px}
.support{background:linear-gradient(135deg,var(--soft),var(--card));border:1px solid color-mix(in srgb,var(--accent) 35%,var(--line));border-radius:18px;padding:18px 20px;display:flex;flex-direction:column;gap:10px}
.support-head{display:flex;align-items:center;gap:10px}
.support-head svg{flex:0 0 auto;color:var(--accent)}
.support-head h2{font-size:18px;margin:0}
.support p{margin:0;color:var(--muted);font-size:14px}
details{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:12px 16px}
summary{cursor:pointer;color:var(--muted);font-size:14px}
.sha{margin:12px 0 0;font-size:13px}
.sha b{display:block}
.sha code{display:block;word-break:break-all;color:var(--muted);font:12px/1.4 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;margin-top:2px;user-select:all}
@media (min-width:720px){.cards{gap:18px}.card{padding:26px}}
"#;

const ICON_ANDROID: &str = r##"<svg width="32" height="32" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 10a7 7 0 0 1 14 0v7a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 5 17z"/><path d="M8 4 6.5 2M16 4l1.5-2"/><circle cx="9.5" cy="10" r=".6" fill="currentColor"/><circle cx="14.5" cy="10" r=".6" fill="currentColor"/></svg>"##;
const ICON_WINDOWS: &str = r##"<svg width="32" height="32" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" aria-hidden="true"><path d="M3 5.5 10.5 4.5v6.5H3zM12 4.3 21 3v8H12zM3 13h7.5v6.5L3 18.5zM12 13h9v8l-9-1.3z"/></svg>"##;
const ICON_IPHONE: &str = r##"<svg width="32" height="32" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="6.5" y="2.5" width="11" height="19" rx="2.5"/><path d="M10.5 18.5h3"/></svg>"##;
const STEP_SAFARI: &str = r##"<svg class="i" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="m15.5 8.5-2 5-5 2 2-5z"/></svg>"##;
const STEP_SHARE: &str = r##"<svg class="i" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 15V3M8.5 6.5 12 3l3.5 3.5"/><path d="M7 10H6a1.5 1.5 0 0 0-1.5 1.5v8A1.5 1.5 0 0 0 6 21h12a1.5 1.5 0 0 0 1.5-1.5v-8A1.5 1.5 0 0 0 18 10h-1"/></svg>"##;
const STEP_ADD: &str = r##"<svg class="i" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3.5" y="3.5" width="17" height="17" rx="4"/><path d="M12 8v8M8 12h8"/></svg>"##;
const STEP_BELL: &str = r##"<svg class="i" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z"/><path d="M10 21h4"/></svg>"##;

fn release_block(release: Option<&ReleaseInfo>, label: &str, memo: &str) -> String {
    use crate::api::language::label as local;
    let Some(release) = release else {
        let missing = local(
            "Сборка пока не опубликована на этом узле",
            "No build has been published on this node yet",
        );
        return format!(
            "<span class=\"btn disabled\" role=\"status\">{missing}</span>\
             <p class=\"hint\">{}</p>",
            esc(memo)
        );
    };
    let mut meta = format!("{} {}", local("Версия", "Version"), esc(&release.version));
    if release.size > 0 {
        meta.push_str(&format!(" · {}", format_size(release.size)));
    }
    if release.uploaded_at > 0 {
        meta.push_str(&format!(" · {}", format_date(release.uploaded_at)));
    }
    let notes = release.notes.trim();
    let notes = if notes.is_empty() {
        String::new()
    } else {
        let short: String = notes.chars().take(400).collect();
        format!("<p class=\"notes\">{}</p>", esc(&short))
    };
    format!(
        "<p class=\"meta\">{meta}</p>{notes}\
         <a class=\"btn\" href=\"/api/releases/download/{file}\" download=\"{file}\" rel=\"nofollow\">{label}</a>\
         <p class=\"hint\">{memo}</p>",
        file = esc(&release.filename),
        label = esc(label),
        memo = esc(memo),
    )
}

fn card(id: &str, icon: &str, title: &str, primary: bool, order: usize, body: &str) -> String {
    let badge = label("Для вашего устройства", "For your device");
    format!(
        "<section class=\"card{primary}\" id=\"{id}\" style=\"order:{order}\">\
         <div class=\"card-head\">{icon}<h2>{title}</h2><span class=\"badge\">{badge}</span></div>\
         {body}</section>",
        primary = if primary { " primary" } else { "" },
    )
}

fn ios_body(base: &str, testflight: Option<&str>) -> String {
    if !russian() {
        let mut html = String::from("<p class=\"meta\">Add the web app (PWA) to your Home Screen from Safari.</p><a class=\"btn\" href=\"/\">Open Svyaz in Safari</a><ol class=\"steps\">");
        for (index, (icon, step)) in [
            (
                STEP_SAFARI,
                format!("Open <b>{base}</b> in Safari, outside any other app’s built-in browser."),
            ),
            (
                STEP_SHARE,
                "Tap Share (the square with an arrow pointing up).".to_owned(),
            ),
            (
                STEP_ADD,
                "Choose Add to Home Screen and tap Add.".to_owned(),
            ),
            (
                STEP_BELL,
                "Open Svyaz from your Home Screen and allow notifications if prompted. Availability depends on your iOS version, browser and node settings."
                    .to_owned(),
            ),
        ]
        .iter()
        .enumerate()
        {
            html.push_str(&format!(
                "<li><span class=\"n\">{}</span>{icon}<p>{step}</p></li>",
                index + 1
            ));
        }
        html.push_str("</ol>");
        if let Some(url) = testflight {
            html.push_str(&format!(
                "<p class=\"hint\"><a href=\"{}\" rel=\"noopener\">Open in TestFlight</a></p>",
                esc(url)
            ));
        }
        return html;
    }
    let mut out = String::from(
        "<p class=\"meta\">Добавьте веб-версию (PWA) на экран «Домой» из Safari.</p>\
         <a class=\"btn\" href=\"/\">Открыть «Связь» в Safari</a>\
         <ol class=\"steps\">",
    );
    let safari = format!(
        "Откройте <b>{base}</b> именно в <b>Safari</b> (не во встроенном браузере Telegram или другого приложения)."
    );
    let steps = [
        (STEP_SAFARI, safari.as_str()),
        (
            STEP_SHARE,
            "Нажмите кнопку <b>«Поделиться»</b> — квадрат со стрелкой вверх внизу экрана.",
        ),
        (
            STEP_ADD,
            "Прокрутите вниз и выберите <b>«На экран «Домой»»</b>, затем нажмите <b>«Добавить»</b>.",
        ),
        (
            STEP_BELL,
            "Откройте «Связь» с экрана «Домой» и разрешите уведомления, если появится запрос. Доступность уведомлений зависит от версии iOS, браузера и настроек узла.",
        ),
    ];
    for (index, (icon, text)) in steps.iter().enumerate() {
        out.push_str(&format!(
            "<li><span class=\"n\">{}</span>{icon}<p>{text}</p></li>",
            index + 1
        ));
    }
    out.push_str("</ol>");
    if let Some(url) = testflight {
        out.push_str(&format!(
            "<p class=\"hint\">Есть и сборка для TestFlight: <a href=\"{}\" rel=\"noopener\">открыть в TestFlight</a>.</p>",
            esc(url)
        ));
    }
    out
}

/// Render the whole page. `base_url` is the public origin (no trailing slash).
pub fn render_download_page(
    releases: &[ReleaseInfo],
    detected: Platform,
    base_url: &str,
    version: &str,
) -> String {
    let base = esc(base_url.trim_end_matches('/'));
    let windows = latest(releases, "windows");
    let android = latest(releases, "android");
    let ios = latest(releases, "ios");

    let default_order = [Platform::Windows, Platform::Android, Platform::Ios];
    let mut order: Vec<Platform> = Vec::with_capacity(3);
    if default_order.contains(&detected) {
        order.push(detected);
    }
    for p in default_order {
        if !order.contains(&p) {
            order.push(p);
        }
    }
    let position = |p: Platform| order.iter().position(|x| *x == p).unwrap_or(0);

    let cards = [
        card(
            "android",
            ICON_ANDROID,
            "Android",
            detected == Platform::Android,
            position(Platform::Android),
            &release_block(
                android,
                label("Скачать для Android (APK)", "Download for Android (APK)"),
                label("Перед установкой проверьте источник APK и сверьте SHA-256 файла с подписанным списком SHA256SUMS.txt для этой версии. Только после проверки разрешите установку из браузера, если Android запросит разрешение. На Android 14+ для звонков поверх экрана блокировки включите «Звонки на весь экран» в разделе «Настройки → Уведомления».", "Before installing, verify the APK source and compare its SHA-256 checksum with the signed SHA256SUMS.txt for this version. Only then allow installation from your browser if Android prompts you. On Android 14+, enable full-screen calls under Settings → Notifications to show calls on the lock screen."),
            ),
        ),
        card(
            "windows",
            ICON_WINDOWS,
            "Windows",
            detected == Platform::Windows,
            position(Platform::Windows),
            &release_block(
                windows,
                label("Скачать для Windows (EXE)", "Download for Windows (EXE)"),
                label("Перед запуском проверьте источник установщика и сверьте SHA-256 файла с подписанным списком SHA256SUMS.txt для этой версии. Если SmartScreen выдаст предупреждение и вы не уверены в подлинности файла, отмените запуск.", "Before running the installer, verify its source and compare its SHA-256 checksum with the signed SHA256SUMS.txt for this version. If SmartScreen warns you and you are unsure the file is genuine, cancel the launch."),
            ),
        ),
        card(
            "ios",
            ICON_IPHONE,
            label("iPhone и iPad", "iPhone and iPad"),
            detected == Platform::Ios,
            position(Platform::Ios),
            &ios_body(&base, ios.and_then(|r| r.testflight_url.as_deref())),
        ),
    ]
    .concat();

    let mut sums = String::new();
    for (name, release) in [("Windows", windows), ("Android", android)] {
        if let Some(release) = release {
            sums.push_str(&format!(
                "<p class=\"sha\"><b>{name} · {file} · {ver}</b><code>{sha}</code></p>",
                file = esc(&release.filename),
                ver = esc(&release.version),
                sha = esc(&release.sha256),
            ));
        }
    }
    if sums.is_empty() {
        sums.push_str(label(
            "<p class=\"sha\">Контрольные суммы появятся вместе с первым релизом.</p>",
            "<p class=\"sha\">Checksums will appear with the first release.</p>",
        ));
    }

    let lang = label("ru", "en");
    let brand = label("Связь", "Svyaz");
    let lead = label(
        "«Связь» поддерживает сквозное шифрование переписки. Выберите приложение для своего устройства или откройте веб-версию.",
        "Svyaz supports end-to-end encryption for messages. Choose an app for your device or open the web app.",
    );
    let linux = label(
        "Linux x64 (AppImage / DEB) — скачать на GitHub Releases",
        "Linux x64 (AppImage / DEB) — download from GitHub Releases",
    );
    let web = label("Открыть веб-версию в браузере", "Open web app in browser");
    let checksums = label("Контрольные суммы SHA-256", "SHA-256 checksums");
    let signed_sums = label(
        "Для сборок проекта выберите нужную версию и проверьте подпись SHA256SUMS.txt с помощью SHA256SUMS.txt.sig в",
        "For project builds, select the matching release and verify the signature of SHA256SUMS.txt using SHA256SUMS.txt.sig on",
    );
    let support_title = label(SUPPORT_TITLE, "Support the project");
    let support_text = label(SUPPORT_TEXT, "Voluntary contributions help fund development and test environments. No contribution is required to host your own node.");
    let support_cta = label(SUPPORT_CTA, "Our Boosty");
    let title = label(
        "Скачать «Связь» для Android, Windows и Linux или открыть веб-версию",
        "Download Svyaz for Android, Windows and Linux or open the web app",
    );
    let description = label(
        "«Связь» — мессенджер для самостоятельного размещения с поддержкой сквозного шифрования переписки. На iPhone и iPad доступна веб-версия (PWA).",
        "Svyaz is a self-hosted messenger that supports end-to-end encryption for messages. Use the web app (PWA) on iPhone and iPad.",
    );
    let detected_attr = match detected {
        Platform::Other => "other",
        _ => "known",
    };

    format!(
        "<!doctype html>\n<html lang=\"{lang}\"><head><meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
<title>{title}</title>\n\
<meta name=\"description\" content=\"{description}\">\n\
<meta name=\"theme-color\" content=\"#2F66E6\">\n\
<meta property=\"og:type\" content=\"website\">\n\
<meta property=\"og:site_name\" content=\"{brand}\">\n\
<meta property=\"og:title\" content=\"{title}\">\n\
<meta property=\"og:description\" content=\"{description}\">\n\
<meta property=\"og:url\" content=\"{base}/download\">\n\
<meta property=\"og:image\" content=\"{base}/icons/icon-512.png?v={version}\">\n\
<meta property=\"og:image:width\" content=\"512\">\n\
<meta property=\"og:image:height\" content=\"512\">\n\
<meta name=\"twitter:card\" content=\"summary\">\n\
<link rel=\"icon\" type=\"image/svg+xml\" href=\"{FAVICON}\">\n\
<link rel=\"apple-touch-icon\" href=\"/icons/apple-touch-icon.png?v={version}\">\n\
<style>{CSS}</style></head>\n\
<body><main data-detected=\"{detected_attr}\">\n\
<header>{LOGO}<h1>{brand}</h1><p class=\"lead\">{lead}</p></header>\n\
<div class=\"cards\" id=\"cards\">{cards}</div>\n\
<footer><a class=\"btn ghost\" href=\"{RELEASES_URL}/latest\" rel=\"noopener noreferrer\">{linux}</a>\n\
<a class=\"btn ghost\" href=\"/\">{web}</a>\n\
<section class=\"support\" aria-label=\"{support_title}\">\n\
<div class=\"support-head\">{ICON_HEART}<h2>{support_title}</h2></div>\n\
<p>{support_text}</p>\n\
<a class=\"btn\" href=\"{BOOSTY_URL}\" target=\"_blank\" rel=\"noopener noreferrer\">{support_cta}</a>\n\
</section>\n\
<details><summary>{checksums}</summary>{sums}\
<p class=\"hint\">{signed_sums} <a href=\"{RELEASES_URL}\" rel=\"noopener noreferrer\">GitHub Releases</a>.</p></details></footer>\n\
</main>\n\
<script>\n\
(function(){{var m=document.querySelector('main');if(m.dataset.detected!=='other')return;\n\
if(navigator.platform==='MacIntel'&&navigator.maxTouchPoints>1){{var c=document.getElementById('ios');if(c){{c.classList.add('primary');c.style.order='-1'}}}}}})();\n\
</script>\n\
</body></html>",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(platform: &str, version: &str, at: i64) -> ReleaseInfo {
        ReleaseInfo {
            platform: platform.into(),
            version: version.into(),
            notes: "Первая <версия>".into(),
            filename: format!("svyaz-{version}.bin"),
            sha256: "ab".repeat(32),
            size: 5 * 1024 * 1024,
            uploaded_at: at,
            testflight_url: None,
        }
    }

    #[test]
    fn detects_platform_from_user_agent() {
        assert_eq!(
            Platform::from_user_agent("Mozilla/5.0 (Linux; Android 14; Pixel 8)"),
            Platform::Android
        );
        assert_eq!(
            Platform::from_user_agent("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X)"),
            Platform::Ios
        );
        assert_eq!(
            Platform::from_user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)"),
            Platform::Windows
        );
        assert_eq!(
            Platform::from_user_agent("Mozilla/5.0 (X11; Linux x86_64)"),
            Platform::Other
        );
    }

    #[test]
    fn formats_dates_and_sizes() {
        crate::api::language::RUSSIAN.sync_scope(true, || {
            assert_eq!(format_date(0), "1 января 1970");
            assert_eq!(format_date(1_796_688_000_000), "8 декабря 2026");
            assert_eq!(format_size(5 * 1024 * 1024 + 524_288), "5,5 МБ");
        });
        crate::api::language::RUSSIAN.sync_scope(false, || {
            assert_eq!(format_date(0), "1970-01-01");
            assert_eq!(format_size(1_048_576), "1.0 MB");
        });
    }

    #[test]
    fn newest_release_wins_and_html_is_escaped() {
        let releases = vec![
            release("android", "0.1.3", 10),
            release("android", "0.1.4", 20),
        ];
        let html = crate::api::language::RUSSIAN.sync_scope(true, || {
            render_download_page(&releases, Platform::Android, "https://x.test/", "0.1.4")
        });
        assert!(html.contains("svyaz-0.1.4.bin"));
        assert!(!html.contains("svyaz-0.1.3.bin"));
        assert!(html.contains("Первая &lt;версия&gt;"));
        assert!(html.contains("order:0"));
        assert!(html.contains("Сборка пока не опубликована на этом узле"));
    }
}
