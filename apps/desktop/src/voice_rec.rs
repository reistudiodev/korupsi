//! The composer's microphone when the plugin transcribes (`dictationRecord`): records the default microphone to a 16 kHz mono WAV
//! with ffmpeg, which every OS has a build of. Tap the microphone to start
//! and again to stop; hold it to talk and let go (L4).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Held longer than this, the press was push-to-talk: letting go stops.
pub const HOLD: Duration = Duration::from_millis(350);

/// The longest recording: ffmpeg stops there, and the app
/// finishes it as if the microphone was tapped.
pub const MAX: Duration = Duration::from_secs(300);

/// A WAV smaller than this (16 kHz × 16 bit × ~0.3 s) heard nothing.
const MIN_BYTES: u64 = 10_000;

pub struct Recording {
    child: Child,
    pub path: PathBuf,
    pub started: Instant,
}

/// ffmpeg, from PATH or where Homebrew puts it (an app started from the
/// Dock doesn't get the shell's PATH).
fn ffmpeg() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from))
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

/// The input arguments for the default microphone on this OS.
fn input_args(ffmpeg: &PathBuf) -> Result<Vec<String>, String> {
    if cfg!(target_os = "macos") {
        return Ok(["-f", "avfoundation", "-i", ":default"].map(String::from).to_vec());
    }
    if cfg!(windows) {
        // DirectShow wants the device's name: the first audio one listed.
        let out = Command::new(ffmpeg).args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"]).stderr(Stdio::piped()).output().map_err(|e| e.to_string())?;
        let listing = String::from_utf8_lossy(&out.stderr);
        let name = first_dshow_audio(&listing).ok_or("No microphone found")?;
        return Ok(vec!["-f".into(), "dshow".into(), "-i".into(), format!("audio={name}")]);
    }
    Ok(["-f", "pulse", "-i", "default"].map(String::from).to_vec())
}

/// `"Microphone (Realtek Audio)" (audio)` from ffmpeg's DirectShow list.
pub fn first_dshow_audio(listing: &str) -> Option<String> {
    listing.lines().find(|l| l.contains("(audio)")).and_then(|l| {
        let start = l.find('"')? + 1;
        let end = start + l[start..].find('"')?;
        Some(l[start..end].to_owned())
    })
}

pub fn start() -> Result<Recording, String> {
    let ffmpeg = ffmpeg().ok_or("Recording needs ffmpeg (macOS: brew install ffmpeg). Or pick System dictation in Settings ▸ General ▸ Voice.")?;
    let dir = std::env::temp_dir().join("korupsi-voice");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("Recording {stamp}.wav"));
    // stdin stays open: `q` on it is a clean stop.
    let mut args = vec!["-hide_banner".to_owned(), "-loglevel".into(), "error".into()];
    args.extend(input_args(&ffmpeg)?);
    // Mono 16 kHz is what whisper takes; leading silence trimmed.
    args.extend(["-ac", "1", "-ar", "16000", "-af", "silenceremove=start_periods=1:start_threshold=-50dB", "-y"].map(String::from));
    args.extend(["-t".to_owned(), MAX.as_secs().to_string()]);
    args.push(path.to_string_lossy().into_owned());
    let child = Command::new(ffmpeg)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't start ffmpeg: {e}"))?;
    Ok(Recording { child, path, started: Instant::now() })
}

impl Recording {
    /// Stops (ffmpeg's `q` writes the WAV's end); the file, or why not.
    pub fn stop(mut self) -> Result<PathBuf, String> {
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"q");
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let out = self.child.wait_with_output().map_err(|e| e.to_string())?;
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        if size < MIN_BYTES {
            let _ = std::fs::remove_file(&self.path);
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            if !err.is_empty() && size == 0 {
                let hint = if cfg!(target_os = "macos") { " Allow Korupsi in System Settings ▸ Privacy & Security ▸ Microphone." } else { "" };
                return Err(format!("The microphone didn't record: {}.{hint}", err.lines().last().unwrap_or(&err)));
            }
            return Err("Didn't hear anything".into());
        }
        Ok(self.path)
    }

    /// Copies the in-progress WAV to a temporary file with patched RIFF/data
    /// chunk sizes so whisper.cpp can transcribe a live streaming preview
    /// while ffmpeg is still recording.
    pub fn snapshot_wav(&self) -> Option<PathBuf> {
        let mut bytes = std::fs::read(&self.path).ok()?;
        if bytes.len() < MIN_BYTES as usize || !patch_wav_header(&mut bytes) {
            return None;
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let snap = self.path.with_file_name(format!("stream-{stamp}.wav"));
        std::fs::write(&snap, &bytes).ok()?;
        Some(snap)
    }

    /// Dropped without a transcript (the chat went away).
    pub fn cancel(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Patches the RIFF and `data` chunk size fields of a growing WAV buffer so
/// decoders accept it before ffmpeg writes the final header.
pub fn patch_wav_header(buf: &mut [u8]) -> bool {
    if buf.len() < 44 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return false;
    }
    let riff_size = (buf.len() - 8) as u32;
    buf[4..8].copy_from_slice(&riff_size.to_le_bytes());
    // Locate the `data` subchunk (usually at offset 36, or after LIST/INFO).
    let mut off = 12;
    while off + 8 <= buf.len() {
        if &buf[off..off + 4] == b"data" {
            let data_size = (buf.len() - off - 8) as u32;
            buf[off + 4..off + 8].copy_from_slice(&data_size.to_le_bytes());
            return true;
        }
        let chunk_len = u32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) as usize;
        off = off.saturating_add(8).saturating_add(chunk_len + (chunk_len & 1));
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_windows_microphone() {
        let listing = "[dshow @ 0] \"HD Webcam\" (video)\n[dshow @ 0] \"Microphone (Realtek Audio)\" (audio)\n";
        assert_eq!(super::first_dshow_audio(listing).as_deref(), Some("Microphone (Realtek Audio)"));
        assert!(super::first_dshow_audio("nothing").is_none());
    }

    #[test]
    fn patches_growing_wav_header() {
        let mut wav = vec![0u8; 64];
        wav[0..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        wav[12..16].copy_from_slice(b"fmt ");
        wav[16..20].copy_from_slice(&16u32.to_le_bytes());
        wav[36..40].copy_from_slice(b"data");
        assert!(super::patch_wav_header(&mut wav));
        assert_eq!(u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]), 56);
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 20);
    }
}
