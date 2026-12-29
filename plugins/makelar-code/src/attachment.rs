//! Multimodal document & PDF attachment helpers.
//!
//! Images continue through `crate::image` (`agent_runtime::image`), while PDFs
//! and other document attachments are extracted cleanly so every engine
//! (Claude, Antigravity, Codex, API, ACP, Makelar) can read them.

use std::path::Path;
use std::process::Command;

const MAX_DOC_CHARS: usize = 24_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Pdf,
    Text,
    Other,
}

pub fn classify(path: &str) -> AttachmentKind {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" | "bmp" | "tiff" => AttachmentKind::Image,
        "pdf" => AttachmentKind::Pdf,
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "yaml" | "yml" | "toml" | "xml" | "log" => AttachmentKind::Text,
        _ => AttachmentKind::Other,
    }
}

/// Extracts readable text from a PDF file using `pdftotext` when available,
/// falling back to a lightweight pure-Rust PDF literal-string scanner.
pub fn extract_pdf_text(path: &Path) -> Result<String, String> {
    if !path.is_file() {
        return Err(format!("PDF not found: {}", path.display()));
    }
    if let Ok(out) = Command::new("pdftotext").arg("-layout").arg(path).arg("-").output() {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return Ok(truncate_chars(&text, MAX_DOC_CHARS));
            }
        }
    }
    // Lightweight fallback for simple uncompressed PDF text operators `(text) Tj`.
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read PDF: {e}"))?;
    let extracted = extract_pdf_literals(&bytes);
    if extracted.trim().is_empty() {
        Ok(format!(
            "[Binary PDF attached at {} ({} bytes). Install `pdftotext` for full text extraction.]",
            path.display(),
            bytes.len()
        ))
    } else {
        Ok(truncate_chars(&extracted, MAX_DOC_CHARS))
    }
}

/// Formats an attached PDF as a structured `<attached-document>` context block.
pub fn format_pdf_block(path: &Path, shown: &str) -> String {
    match extract_pdf_text(path) {
        Ok(text) => format!("<attached-document path=\"{shown}\" type=\"application/pdf\">\n{text}\n</attached-document>"),
        Err(e) => format!("<attached-document path=\"{shown}\" type=\"application/pdf\" error=\"{e}\" />"),
    }
}

fn extract_pdf_literals(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() && out.len() < MAX_DOC_CHARS {
        if bytes[i] == b'(' {
            i += 1;
            let mut depth = 1usize;
            let mut chunk = String::new();
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'\\' if i + 1 < bytes.len() => {
                        i += 1;
                        match bytes[i] {
                            b'n' => chunk.push('\n'),
                            b'r' => chunk.push('\r'),
                            b't' => chunk.push('\t'),
                            c if (0x20..=0x7e).contains(&c) => chunk.push(c as char),
                            _ => {}
                        }
                    }
                    b'(' => {
                        depth += 1;
                        chunk.push('(');
                    }
                    b')' => {
                        depth -= 1;
                        if depth > 0 {
                            chunk.push(')');
                        }
                    }
                    c if (0x20..=0x7e).contains(&c) => chunk.push(c as char),
                    _ => {}
                }
                i += 1;
            }
            let trimmed = chunk.trim();
            if trimmed.len() >= 2 && trimmed.chars().any(|c| c.is_ascii_alphabetic()) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(trimmed);
            }
        } else {
            i += 1;
        }
    }
    out
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("\n… [truncated]");
        out
    }
}

/// Formats CSV or TSV text into a compact Markdown table preview.
pub fn format_delimited_preview(content: &str, sep: char, max_rows: usize) -> String {
    let rows: Vec<Vec<String>> = content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(max_rows.max(1) + 1)
        .map(|l| l.split(sep).map(|c| c.trim().replace('|', "\\|")).collect())
        .collect();
    let Some(header) = rows.first() else { return String::new() };
    let mut out = format!("| {} |\n| {} |", header.join(" | "), vec!["---"; header.len()].join(" | "));
    for r in rows.iter().skip(1) {
        out.push_str(&format!("\n| {} |", r.join(" | ")));
    }
    out
}

/// Whether a filename is a supported audio attachment.
pub fn is_audio_file(path: &str) -> bool {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    matches!(ext.as_str(), "mp3" | "wav" | "m4a" | "ogg" | "flac" | "aac" | "opus")
}

/// Lists entries inside a ZIP archive safely.
pub fn preview_zip_entries(path: &Path, limit: usize) -> Result<Vec<String>, String> {
    let out = std::process::Command::new("unzip")
        .args(["-Z1", &path.to_string_lossy()])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().take(limit).map(String::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_images_pdfs_and_text_documents() {
        assert_eq!(classify("design.PNG"), AttachmentKind::Image);
        assert_eq!(classify("spec.pdf"), AttachmentKind::Pdf);
        assert_eq!(classify("notes.md"), AttachmentKind::Text);
        assert_eq!(classify("src/main.rs"), AttachmentKind::Other);
    }

    #[test]
    fn extracts_simple_pdf_literal_text() {
        let dir = std::env::temp_dir().join(format!("makelar-pdf-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let pdf = dir.join("sample.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\nBT (Hello Korupsi PDF) Tj ET\n%%EOF").unwrap();
        let block = format_pdf_block(&pdf, "sample.pdf");
        assert!(block.contains("application/pdf"));
        assert!(block.contains("Hello Korupsi PDF"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn previews_csv_tsv_as_markdown_table_and_detects_audio() {
        let md = format_delimited_preview("name,score\nAlice,95\nBob,88\n", ',', 10);
        assert!(md.contains("| name | score |") && md.contains("| Alice | 95 |"));
        assert!(is_audio_file("meeting.m4a") && is_audio_file("clip.WAV") && !is_audio_file("notes.txt"));
    }
}
