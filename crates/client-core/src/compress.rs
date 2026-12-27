//! Client-side media compression.
//!
//! * photos  -> metadata-stripped, EXIF-oriented, downscaled to 2048 px, JPEG q82
//!   (`messeger-media-sanitize`);
//! * voice   -> Opus 32–48 kbps (recorded by the UI, optionally re-muxed by ffmpeg);
//! * video / video notes -> `MediaTranscoder`; on Windows `FfmpegTranscoder` shells
//!   out to the system ffmpeg, with a passthrough fallback so the app never dies.

use anyhow::{anyhow, Context, Result};
use messeger_shared::{MediaKind, VIDEO_NOTE_EDGE};
#[cfg(not(target_os = "android"))]
use messeger_shared::{VIDEO_MAX_DIM, VOICE_BITRATE};
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::Command;
#[cfg(not(target_os = "android"))]
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct PreparedMedia {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct TranscodeOutput {
    pub path: PathBuf,
    pub mime: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// Video / video-note transcoding abstraction. Android/iOS adapters can be added
/// later without touching the engine.
pub trait MediaTranscoder: Send + Sync {
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn transcode(&self, input: &Path, kind: MediaKind, out_path: &Path) -> Result<TranscodeOutput>;
}

/// Copies the input untouched — used when no native encoder is available.
pub struct PassthroughTranscoder;

impl MediaTranscoder for PassthroughTranscoder {
    fn name(&self) -> &'static str {
        "passthrough"
    }
    fn is_available(&self) -> bool {
        true
    }
    fn transcode(&self, input: &Path, kind: MediaKind, out_path: &Path) -> Result<TranscodeOutput> {
        std::fs::copy(input, out_path)
            .with_context(|| format!("passthrough copy {input:?} -> {out_path:?}"))?;
        Ok(TranscodeOutput {
            path: out_path.to_path_buf(),
            mime: match kind {
                MediaKind::VideoNote => "video/mp4".into(),
                _ => "video/mp4".into(),
            },
            width: None,
            height: None,
        })
    }
}

/// Windows/desktop adapter that shells out to the system `ffmpeg`.
///
/// Android deliberately has no ffmpeg: `MediaRecorder` already produces a small
/// compressed stream on the device, so the mobile build only validates it.
#[cfg(not(target_os = "android"))]
pub struct FfmpegTranscoder {
    binary: String,
}

#[cfg(not(target_os = "android"))]
impl Default for FfmpegTranscoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_os = "android"))]
impl FfmpegTranscoder {
    pub fn new() -> Self {
        let binary = std::env::var("MESSENGER_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_string());
        Self { binary }
    }

    /// Cheap cached probe.
    pub fn probe() -> Option<&'static str> {
        static PROBED: OnceLock<Option<String>> = OnceLock::new();
        PROBED
            .get_or_init(|| {
                let candidate =
                    std::env::var("MESSENGER_FFMPEG").unwrap_or_else(|_| "ffmpeg".to_string());
                match Command::new(&candidate).arg("-version").output() {
                    Ok(out) if out.status.success() => Some(candidate),
                    _ => None,
                }
            })
            .as_deref()
    }

    fn video_filter(kind: MediaKind) -> String {
        match kind {
            MediaKind::VideoNote => format!(
                "scale={edge}:{edge}:force_original_aspect_ratio=increase,crop={edge}:{edge}",
                edge = VIDEO_NOTE_EDGE
            ),
            _ => format!(
                "scale={max}:{max}:force_original_aspect_ratio=decrease,scale=trunc(iw/2)*2:trunc(ih/2)*2",
                max = VIDEO_MAX_DIM
            ),
        }
    }
}

#[cfg(not(target_os = "android"))]
impl MediaTranscoder for FfmpegTranscoder {
    fn name(&self) -> &'static str {
        "ffmpeg"
    }

    fn is_available(&self) -> bool {
        Self::probe().is_some()
    }

    fn transcode(&self, input: &Path, kind: MediaKind, out_path: &Path) -> Result<TranscodeOutput> {
        let binary = Self::probe()
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.binary.clone());
        let filter = Self::video_filter(kind);
        let mut cmd = Command::new(&binary);
        cmd.arg("-y")
            .arg("-loglevel")
            .arg("error")
            .arg("-i")
            .arg(input)
            .arg("-vf")
            .arg(&filter)
            .arg("-c:v")
            .arg("libx264")
            .arg("-preset")
            .arg("veryfast")
            .arg("-crf")
            .arg("30")
            .arg("-pix_fmt")
            .arg("yuv420p")
            .arg("-c:a")
            .arg("aac")
            .arg("-b:a")
            .arg("96k")
            .arg("-movflags")
            .arg("+faststart")
            .arg(out_path);

        let output = cmd
            .output()
            .with_context(|| format!("spawn {binary} for {kind:?}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!(
                "ffmpeg failed for {kind:?}: {}",
                stderr.trim().chars().take(400).collect::<String>()
            ));
        }
        if !out_path.exists() {
            return Err(anyhow!("ffmpeg produced no output at {out_path:?}"));
        }

        Ok(TranscodeOutput {
            path: out_path.to_path_buf(),
            mime: "video/mp4".into(),
            width: match kind {
                MediaKind::VideoNote => Some(VIDEO_NOTE_EDGE as i64),
                _ => None,
            },
            height: match kind {
                MediaKind::VideoNote => Some(VIDEO_NOTE_EDGE as i64),
                _ => None,
            },
        })
    }
}

/// Voice: re-encode to Opus 40 kbps when ffmpeg is present and the input is not
/// already Opus. Otherwise the recorded Opus payload is forwarded as-is.
#[cfg(not(target_os = "android"))]
pub fn transcode_voice(input: &Path, out_path: &Path) -> Result<TranscodeOutput> {
    let Some(binary) = FfmpegTranscoder::probe() else {
        return PassthroughTranscoder.transcode(input, MediaKind::Voice, out_path);
    };
    let output = Command::new(binary)
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(input)
        .arg("-c:a")
        .arg("libopus")
        .arg("-b:a")
        .arg(format!("{}k", VOICE_BITRATE / 1000))
        .arg("-vbr")
        .arg("on")
        .arg("-ac")
        .arg("1")
        .arg(out_path)
        .output()
        .context("spawn ffmpeg for voice")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "ffmpeg voice failed: {}",
            stderr.trim().chars().take(300).collect::<String>()
        ));
    }
    Ok(TranscodeOutput {
        path: out_path.to_path_buf(),
        mime: "audio/ogg".into(),
        width: None,
        height: None,
    })
}

/// Strip metadata, apply EXIF orientation, downscale to 2048 px and re-encode
/// as JPEG q82. Animated GIF/APNG/WebP keep their animation (metadata is
/// removed structurally instead of re-encoding pixels).
pub fn compress_photo(bytes: &[u8]) -> Result<PreparedMedia> {
    let out = messeger_media_sanitize::sanitize_photo(bytes)
        .map_err(|err| anyhow!("sanitize photo: {err}"))?;
    Ok(PreparedMedia {
        bytes: out.bytes,
        mime: out.mime,
        width: Some(i64::from(out.width)),
        height: Some(i64::from(out.height)),
    })
}

/// Stage 2D: build the encrypted-preview thumbnail from an already prepared
/// photo. Returns `None` for anything the sanitizer cannot turn into a still
/// (videos, animated pictures, undecodable files).
pub fn prepare_preview(bytes: &[u8]) -> Option<PreparedMedia> {
    let out = messeger_media_sanitize::sanitize_preview(bytes).ok()?;
    Some(PreparedMedia {
        bytes: out.bytes,
        mime: out.mime,
        width: Some(i64::from(out.width)),
        height: Some(i64::from(out.height)),
    })
}

/// Full preparation pipeline for one outgoing attachment.
pub fn prepare_media(
    kind: MediaKind,
    mime: &str,
    bytes: Vec<u8>,
    work_dir: &Path,
) -> Result<PreparedMedia> {
    match kind {
        MediaKind::Photo => match compress_photo(&bytes) {
            Ok(p) => Ok(p),
            Err(e) => {
                tracing::warn!("photo compression failed ({e}); sending original");
                Ok(PreparedMedia {
                    bytes,
                    mime: if mime.is_empty() {
                        "image/jpeg".into()
                    } else {
                        mime.to_string()
                    },
                    width: None,
                    height: None,
                })
            }
        },
        MediaKind::Video | MediaKind::VideoNote => prepare_video(kind, mime, bytes, work_dir),
        MediaKind::Voice => prepare_voice(mime, bytes, work_dir),
        // A regular audio file is relayed untouched: re-encoding music hurts
        // quality and the UI already gets a streaming player.
        MediaKind::Audio => Ok(PreparedMedia {
            bytes,
            mime: if mime.is_empty() {
                "audio/mpeg".into()
            } else {
                mime.to_string()
            },
            width: None,
            height: None,
        }),
        MediaKind::File => Ok(PreparedMedia {
            bytes,
            mime: if mime.is_empty() {
                "application/octet-stream".into()
            } else {
                mime.to_string()
            },
            width: None,
            height: None,
        }),
    }
}

/// Strip `;codecs=...` and fall back when the browser sends an empty type.
fn base_mime(mime: &str, fallback: &str) -> String {
    let base = mime.split(';').next().unwrap_or("").trim();
    if base.is_empty() {
        fallback.to_string()
    } else {
        base.to_string()
    }
}

#[cfg(not(target_os = "android"))]
fn prepare_video(
    kind: MediaKind,
    mime: &str,
    bytes: Vec<u8>,
    work_dir: &Path,
) -> Result<PreparedMedia> {
    std::fs::create_dir_all(work_dir).ok();
    let stem = uuid::Uuid::new_v4().to_string();
    let input_path = work_dir.join(format!("{stem}.input"));
    std::fs::write(&input_path, &bytes).context("stage video input")?;
    let out_path = work_dir.join(format!("{stem}.mp4"));

    let ffmpeg = FfmpegTranscoder::new();
    let result = if ffmpeg.is_available() {
        ffmpeg.transcode(&input_path, kind, &out_path)
    } else {
        tracing::warn!("ffmpeg missing; storing video without re-encoding");
        PassthroughTranscoder
            .transcode(&input_path, kind, &out_path)
            .map(|mut out| {
                out.mime = base_mime(mime, "video/webm");
                out.width = None;
                out.height = None;
                out
            })
    };
    let _ = std::fs::remove_file(&input_path);
    match result {
        Ok(out) => {
            let encoded = std::fs::read(&out.path).context("read transcoded video")?;
            let _ = std::fs::remove_file(&out.path);
            Ok(PreparedMedia {
                bytes: encoded,
                mime: out.mime,
                width: out.width,
                height: out.height,
            })
        }
        Err(e) => {
            tracing::warn!("video transcode failed ({e}); sending original");
            let _ = std::fs::remove_file(&out_path);
            Ok(PreparedMedia {
                bytes,
                mime: base_mime(mime, "video/mp4"),
                width: None,
                height: None,
            })
        }
    }
}

/// Android: `MediaRecorder` compressed the stream on device, so only validate and
/// keep the real container MIME (webm or mp4) instead of lying about it.
#[cfg(target_os = "android")]
fn prepare_video(
    kind: MediaKind,
    mime: &str,
    bytes: Vec<u8>,
    _work_dir: &Path,
) -> Result<PreparedMedia> {
    // A one-minute 480x480 @ 700 kbps note is ~5 MB; 64 MB is a hard safety cap.
    validate_mobile_payload(
        crate::i18n::text("видео", "video"),
        mime,
        "video/",
        &bytes,
        64 * 1024 * 1024,
    )?;
    let edge = matches!(kind, MediaKind::VideoNote).then_some(VIDEO_NOTE_EDGE as i64);
    Ok(PreparedMedia {
        bytes,
        mime: base_mime(mime, "video/webm"),
        width: edge,
        height: edge,
    })
}

#[cfg(not(target_os = "android"))]
fn prepare_voice(mime: &str, bytes: Vec<u8>, work_dir: &Path) -> Result<PreparedMedia> {
    let already_opus = mime.contains("opus") || mime.contains("ogg") || mime.contains("webm");
    if already_opus || FfmpegTranscoder::probe().is_none() {
        return Ok(PreparedMedia {
            bytes,
            mime: base_mime(mime, "audio/webm"),
            width: None,
            height: None,
        });
    }
    std::fs::create_dir_all(work_dir).ok();
    let stem = uuid::Uuid::new_v4().to_string();
    let input_path = work_dir.join(format!("{stem}.input"));
    let out_path = work_dir.join(format!("{stem}.ogg"));
    std::fs::write(&input_path, &bytes).context("stage voice input")?;
    let result = transcode_voice(&input_path, &out_path);
    let _ = std::fs::remove_file(&input_path);
    match result {
        Ok(out) => {
            let encoded = std::fs::read(&out.path).context("read voice output")?;
            let _ = std::fs::remove_file(&out.path);
            Ok(PreparedMedia {
                bytes: encoded,
                mime: out.mime,
                width: None,
                height: None,
            })
        }
        Err(e) => {
            tracing::warn!("voice transcode failed ({e}); sending original");
            let _ = std::fs::remove_file(&out_path);
            Ok(PreparedMedia {
                bytes,
                mime: base_mime(mime, "audio/webm"),
                width: None,
                height: None,
            })
        }
    }
}

/// Android: the recorder already produced Opus/AAC audio, so forward it as-is.
#[cfg(target_os = "android")]
fn prepare_voice(mime: &str, bytes: Vec<u8>, _work_dir: &Path) -> Result<PreparedMedia> {
    validate_mobile_payload(
        crate::i18n::text("аудио", "audio"),
        mime,
        "audio/",
        &bytes,
        12 * 1024 * 1024,
    )?;
    Ok(PreparedMedia {
        bytes,
        mime: base_mime(mime, "audio/webm"),
        width: None,
        height: None,
    })
}

#[cfg(target_os = "android")]
fn validate_mobile_payload(
    label: &str,
    mime: &str,
    mime_prefix: &str,
    bytes: &[u8],
    max_bytes: usize,
) -> Result<()> {
    if bytes.is_empty() {
        return Err(anyhow!(crate::i18n::format_text(
            "пустой {} поток",
            "Empty {} stream",
            &[label]
        )));
    }
    if bytes.len() > max_bytes {
        return Err(anyhow!(crate::i18n::format_text(
            "{} больше {} МБ — уменьшите битрейт/длительность",
            "{} exceeds {} MB; lower the bitrate or duration",
            &[label, &(max_bytes / (1024 * 1024)).to_string()],
        )));
    }
    if !base_mime(mime, "").starts_with(mime_prefix) {
        return Err(anyhow!(crate::i18n::format_text(
            "неподдерживаемый MIME {}: '{}'",
            "Unsupported MIME for {}: '{}'",
            &[label, mime]
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn png_of(w: u32, h: u32) -> Vec<u8> {
        // Pseudo-random noise: unlike a smooth gradient it does NOT compress well as
        // PNG, so the test proves the freshly encoded JPEG really is smaller than
        // the source image.
        let img = RgbImage::from_fn(w, h, |x, y| {
            let mut v = x
                .wrapping_mul(73856093)
                .wrapping_add(y.wrapping_mul(19349663))
                .wrapping_add(0x9e37_79b9);
            v ^= v >> 13;
            v = v.wrapping_mul(0x85eb_ca6b);
            v ^= v >> 16;
            Rgb([
                (v & 0xff) as u8,
                ((v >> 8) & 0xff) as u8,
                ((v >> 16) & 0xff) as u8,
            ])
        });
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
            .unwrap();
        buf
    }

    #[test]
    fn large_photo_is_downscaled_to_2048() {
        let input = png_of(2400, 1600);
        let out = compress_photo(&input).unwrap();
        assert_eq!(out.mime, "image/jpeg");
        assert_eq!(out.width, Some(2048));
        assert_eq!(out.height, Some(1365));
        assert_eq!(&out.bytes[..2], &[0xFF, 0xD8], "must be a JPEG");
        assert!(
            out.bytes.len() < input.len(),
            "compression must shrink the file"
        );
    }

    #[test]
    fn small_photo_is_not_upscaled() {
        let input = png_of(320, 200);
        let out = compress_photo(&input).unwrap();
        assert_eq!(out.width, Some(320));
        assert_eq!(out.height, Some(200));
    }

    #[test]
    fn broken_photo_falls_back_to_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let out = prepare_media(
            MediaKind::Photo,
            "image/png",
            b"not-an-image".to_vec(),
            dir.path(),
        )
        .unwrap();
        assert_eq!(out.bytes, b"not-an-image");
        assert_eq!(out.mime, "image/png");
    }

    #[test]
    fn file_kind_passes_through() {
        let dir = tempfile::tempdir().unwrap();
        let out = prepare_media(
            MediaKind::File,
            "application/pdf",
            b"%PDF".to_vec(),
            dir.path(),
        )
        .unwrap();
        assert_eq!(out.bytes, b"%PDF");
        assert_eq!(out.mime, "application/pdf");
    }

    #[test]
    fn passthrough_transcoder_copies() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.mp4");
        let out = dir.path().join("out.mp4");
        std::fs::write(&input, b"video-bytes").unwrap();
        let res = PassthroughTranscoder
            .transcode(&input, MediaKind::VideoNote, &out)
            .unwrap();
        assert_eq!(std::fs::read(res.path).unwrap(), b"video-bytes");
        assert_eq!(res.mime, "video/mp4");
    }

    #[test]
    fn ffmpeg_probe_does_not_panic() {
        // Either Some(path) or None is acceptable; this must never panic.
        let _ = FfmpegTranscoder::probe();
    }
}
