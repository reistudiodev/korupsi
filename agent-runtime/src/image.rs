//! Image attachment processing for Claude Code:
//! Detects image format, shrinks images so the longest side is <= 2000 px
//! (matching Pi / Anthropic vision limits), and encodes to base64.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use base64::Engine;

/// Large images are made smaller before they're sent (on by default;
/// `makelarCode.resizeImages`).
static RESIZE: AtomicBool = AtomicBool::new(true);

pub fn set_resize(on: bool) {
    RESIZE.store(on, Ordering::Relaxed);
}

pub fn resizes() -> bool {
    RESIZE.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedImage {
    pub path: String,
    pub media_type: String,
    pub data: String, // base64
}

/// Detects standard image MIME type from file extension.
pub fn detect_media_type(path: &str) -> Option<&'static str> {
    let ext = Path::new(path).extension()?.to_str()?.to_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Prepares an image for Claude Code stream-json input:
/// Ensures max dimension <= 2000 px, reads binary data, and encodes to base64.
pub fn prepare_image(path: &str) -> Result<PreparedImage, String> {
    let p = Path::new(path);
    if !p.exists() {
        return Err(format!("Image file does not exist: {path}"));
    }

    let mut media_type = detect_media_type(path).unwrap_or("image/png").to_string();
    let small = if resizes() { shrunk(p, &mut media_type) } else { None };
    let bytes = match small {
        Some(data) => data,
        None => std::fs::read(p).map_err(|e| format!("Failed to read image {path}: {e}"))?,
    };

    let data = base64::engine::general_purpose::STANDARD.encode(&bytes);

    Ok(PreparedImage {
        path: path.to_string(),
        media_type,
        data,
    })
}

/// The image with its longest side at most [`MAX_SIDE`] px, or None to send
/// the file as it is. macOS: its own `sips -Z`, as the image comes back in
/// the same format.
#[cfg(target_os = "macos")]
fn shrunk(p: &Path, _media_type: &mut String) -> Option<Vec<u8>> {
    let temp_name = format!("korupsi_resized_{}_{}", std::process::id(), p.file_name().and_then(|n| n.to_str()).unwrap_or("img.png"));
    let temp_out = std::env::temp_dir().join(temp_name);
    let out = std::process::Command::new("/usr/bin/sips").arg("-Z").arg(MAX_SIDE.to_string()).arg(p).arg("--out").arg(&temp_out).output().ok()?;
    if !out.status.success() || !temp_out.exists() {
        return None;
    }
    let data = std::fs::read(&temp_out).ok();
    let _ = std::fs::remove_file(&temp_out);
    data
}

/// Windows and Linux have no `sips`: decoded and scaled here, only when
/// larger than [`MAX_SIDE`], then saved as PNG (JPEG stays JPEG).
#[cfg(not(target_os = "macos"))]
fn shrunk(p: &Path, media_type: &mut String) -> Option<Vec<u8>> {
    let (width, height) = image::image_dimensions(p).ok()?;
    if width.max(height) <= MAX_SIDE {
        return None;
    }
    let small = image::open(p).ok()?.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle);
    let jpeg = media_type == "image/jpeg";
    let mut out = std::io::Cursor::new(Vec::new());
    if jpeg {
        small.to_rgb8().write_to(&mut out, image::ImageFormat::Jpeg).ok()?;
    } else {
        small.write_to(&mut out, image::ImageFormat::Png).ok()?;
        *media_type = "image/png".into();
    }
    Some(out.into_inner())
}

/// Longest side sent (Pi's and Anthropic's vision limit).
const MAX_SIDE: u32 = 2000;

pub fn prepare_images(paths: &[String]) -> Vec<PreparedImage> {
    paths.iter().filter_map(|p| prepare_image(p).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_standard_media_types() {
        assert_eq!(detect_media_type("photo.png"), Some("image/png"));
        assert_eq!(detect_media_type("/path/to/img.JPG"), Some("image/jpeg"));
        assert_eq!(detect_media_type("anim.gif"), Some("image/gif"));
        assert_eq!(detect_media_type("web.webp"), Some("image/webp"));
        assert_eq!(detect_media_type("doc.pdf"), None);
    }

    #[test]
    fn encodes_existing_image_to_base64() {
        let temp_dir = std::env::temp_dir();
        let test_file = temp_dir.join("test_prepare_image.png");
        // Simple valid PNG 1x1
        let dummy_png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, // PNG header
            0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, // IHDR chunk
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89,
            0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, // IDAT chunk
            0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4,
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, // IEND chunk
            0xae, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&test_file, dummy_png).unwrap();

        let prepared = prepare_image(test_file.to_str().unwrap()).unwrap();
        assert_eq!(prepared.media_type, "image/png");
        assert!(!prepared.data.is_empty());

        let _ = std::fs::remove_file(test_file);
    }
}
