//! What a bot can take from an attachment it can't read as text:
//! a video becomes a few frames (with `ffmpeg`) it sees as images, an audio
//! file its length and format, an XMind map an outline in Markdown. Done when
//! the file is attached, off the person's turn.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// Frames taken from a video, at most.
pub const MAX_FRAMES: usize = 6;
const FRAME_WIDTH: u32 = 512;

#[derive(Debug, Default, PartialEq)]
pub struct Prepared {
    /// What the bot is told about the file.
    pub note: String,
    /// Images to send with the message (a video's frames).
    pub images: Vec<String>,
    /// A file to hand over instead of (or beside) the original.
    pub replaces_with: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Video,
    Audio,
    XMind,
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" => Some(Kind::Video),
        "mp3" | "wav" | "m4a" | "aac" | "flac" | "ogg" | "opus" => Some(Kind::Audio),
        "xmind" => Some(Kind::XMind),
        _ => None,
    }
}

/// A command on the login shell's PATH (a GUI app's own PATH often lacks
/// Homebrew's folder).
fn tool(cmd: &str) -> Option<PathBuf> {
    let path = korupsi_plugin_sdk::sys::login_shell_path(std::time::Duration::from_secs(3))
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    std::env::split_paths(&path).find_map(|d| korupsi_plugin_sdk::exe::executable_in(&d, cmd))
}

/// A media file's length in seconds and its format, from `ffprobe`.
fn probe(ffprobe: &Path, file: &Path) -> Option<(f64, String)> {
    let out = Command::new(ffprobe)
        .args(["-v", "error", "-show_entries", "format=duration,format_name", "-of", "json"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let secs = v["format"]["duration"].as_str()?.parse::<f64>().ok()?;
    let format = v["format"]["format_name"].as_str().unwrap_or_default().split(',').next().unwrap_or_default().to_string();
    Some((secs, format))
}

/// When to take `n` frames from a `secs`-long video: evenly, away from the ends.
pub fn frame_times(secs: f64, n: usize) -> Vec<f64> {
    if secs <= 0.0 || n == 0 {
        return vec![0.0];
    }
    let n = if secs < 2.0 { 1 } else { n };
    (0..n).map(|i| (secs * (i as f64 + 0.5) / n as f64 * 100.0).round() / 100.0).collect()
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn prepare_video(file: &Path, work: &Path) -> Prepared {
    let name = name_of(file);
    let (Some(ffmpeg), Some(ffprobe)) = (tool("ffmpeg"), tool("ffprobe")) else {
        return Prepared { note: format!("[Video {name}: ffmpeg isn't installed here, so no frames could be taken; only its path is given.]"), ..Prepared::default() };
    };
    let Some((secs, _)) = probe(&ffprobe, file) else {
        return Prepared { note: format!("[Video {name}: couldn't be read as a video.]"), ..Prepared::default() };
    };
    let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
    let _ = std::fs::create_dir_all(work);
    let mut images = Vec::new();
    let mut taken = Vec::new();
    for (i, t) in frame_times(secs, MAX_FRAMES).into_iter().enumerate() {
        let out = work.join(format!("{}-frame{}.jpg", crate::store::sanitize_slug(&stem), i + 1));
        let ok = Command::new(&ffmpeg)
            .args(["-v", "error", "-y", "-ss", &format!("{t:.2}"), "-i"])
            .arg(file)
            .args(["-frames:v", "1", "-vf", &format!("scale={FRAME_WIDTH}:-2"), "-q:v", "4"])
            .arg(&out)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            && out.is_file();
        if ok {
            images.push(out.to_string_lossy().into_owned());
            taken.push(format!("{t:.1}s"));
        }
    }
    let note = if images.is_empty() {
        format!("[Video {name} ({secs:.0} s): no frame could be taken.]")
    } else {
        format!("[Video {name} ({secs:.0} s): {} frames attached in order, at {}.]", images.len(), taken.join(", "))
    };
    Prepared { note, images, replaces_with: None }
}

fn prepare_audio(file: &Path) -> Prepared {
    let name = name_of(file);
    let note = match tool("ffprobe").and_then(|p| probe(&p, file)) {
        Some((secs, format)) => format!("[Audio {name}: {format}, {} min {:02} s. No transcript is attached.]", (secs / 60.0) as u64, secs as u64 % 60),
        None => format!("[Audio {name}: its length couldn't be read. No transcript is attached.]"),
    };
    Prepared { note, ..Prepared::default() }
}

/// An XMind file's `content.json` (it is a zip), read with the system's tools.
fn xmind_content(file: &Path) -> Option<String> {
    let try_cmd = |cmd: &str, args: &[&str]| {
        Command::new(cmd).args(args).arg(file).args(["content.json"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok().filter(|o| o.status.success() && !o.stdout.is_empty())
    };
    let out = try_cmd("unzip", &["-p"])
        .or_else(|| Command::new("tar").args(["-xOf"]).arg(file).arg("content.json").stdin(Stdio::null()).stderr(Stdio::null()).output().ok().filter(|o| o.status.success() && !o.stdout.is_empty()))?;
    String::from_utf8(out.stdout).ok()
}

fn outline(topic: &Value, depth: usize, out: &mut String) {
    let title = topic["title"].as_str().unwrap_or("").trim();
    if !title.is_empty() {
        out.push_str(&format!("{}- {}\n", "  ".repeat(depth), title.replace('\n', " ")));
    }
    if let Some(note) = topic["notes"]["plain"]["content"].as_str().map(str::trim).filter(|n| !n.is_empty()) {
        out.push_str(&format!("{}  > {}\n", "  ".repeat(depth), note.replace('\n', " ")));
    }
    for child in topic["children"]["attached"].as_array().into_iter().flatten() {
        outline(child, depth + 1, out);
    }
}

/// An XMind map (`content.json`) as a Markdown outline, sheet by sheet.
pub fn xmind_to_markdown(content_json: &str) -> Option<String> {
    let sheets: Vec<Value> = serde_json::from_str(content_json).ok()?;
    let mut md = String::new();
    for sheet in &sheets {
        md.push_str(&format!("## {}\n", sheet["title"].as_str().unwrap_or("Sheet")));
        outline(&sheet["rootTopic"], 0, &mut md);
        md.push('\n');
    }
    (!md.trim().is_empty()).then_some(md)
}

fn prepare_xmind(file: &Path, work: &Path) -> Prepared {
    let name = name_of(file);
    match xmind_content(file).as_deref().and_then(xmind_to_markdown) {
        Some(md) => {
            let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "map".into());
            let out = work.join(format!("{}.xmind.md", crate::store::sanitize_slug(&stem)));
            let saved = crate::store::atomic_write(&out, format!("# {name}\n\n{md}").as_bytes()).is_ok();
            if saved {
                let path = out.to_string_lossy().into_owned();
                Prepared { note: format!("[XMind {name}, read as an outline: {path}]"), replaces_with: Some(path), ..Prepared::default() }
            } else {
                Prepared { note: format!("[XMind {name}: its outline couldn't be saved.]"), ..Prepared::default() }
            }
        }
        None => Prepared { note: format!("[XMind {name}: not a map this can read (an older XMind format?).]"), ..Prepared::default() },
    }
}

/// What to send for `file`, using `work` for frames and outlines; `None`
/// for a file the bot reads as it is.
pub fn prepare(file: &Path, work: &Path) -> Option<Prepared> {
    Some(match kind_of(file)? {
        Kind::Video => prepare_video(file, work),
        Kind::Audio => prepare_audio(file),
        Kind::XMind => prepare_xmind(file, work),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind_of(Path::new("a/Clip.MOV")), Some(Kind::Video));
        assert_eq!(kind_of(Path::new("talk.m4a")), Some(Kind::Audio));
        assert_eq!(kind_of(Path::new("plan.xmind")), Some(Kind::XMind));
        assert_eq!(kind_of(Path::new("notes.pdf")), None);
    }

    #[test]
    fn frames_spread_over_the_clip() {
        assert_eq!(frame_times(60.0, 6), [5.0, 15.0, 25.0, 35.0, 45.0, 55.0]);
        assert_eq!(frame_times(1.0, 6), [0.5], "a very short clip: one frame");
    }

    #[test]
    fn an_xmind_map_reads_as_an_outline() {
        let json = r#"[{"title":"Launch","rootTopic":{"title":"Q3 launch","children":{"attached":[
            {"title":"Marketing","notes":{"plain":{"content":"Owner: Ada"}},"children":{"attached":[{"title":"Blog post"}]}},
            {"title":"Engineering"}]}}}]"#;
        let md = xmind_to_markdown(json).unwrap();
        assert_eq!(md, "## Launch\n- Q3 launch\n  - Marketing\n    > Owner: Ada\n    - Blog post\n  - Engineering\n\n");
    }

    /// `cargo test -p korupsi-bot video_frames_live -- --ignored`: needs ffmpeg.
    #[test]
    #[ignore]
    fn video_frames_live() {
        let dir = std::env::temp_dir().join(format!("kbot-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("clip.mp4");
        let ffmpeg = tool("ffmpeg").expect("ffmpeg");
        assert!(Command::new(ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=4:size=320x240:rate=10"]).arg(&clip).status().unwrap().success());
        let p = prepare(&clip, &dir.join("work")).unwrap();
        assert_eq!(p.images.len(), MAX_FRAMES, "{p:?}");
        assert!(p.note.starts_with("[Video clip.mp4 (4 s): 6 frames"), "{}", p.note);
        let _ = std::fs::remove_dir_all(dir);
    }
}
