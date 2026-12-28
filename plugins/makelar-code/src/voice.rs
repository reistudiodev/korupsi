//! Voice: what the host recorded from the microphone, as
//! text in the message box.
//!
//! - **System** (the default): the OS's own dictation; the host starts it
//!   and nothing here runs.
//! - **On this computer**: whisper.cpp (`whisper-cli`, e.g. `brew install
//!   whisper-cpp`) with a model downloaded once to `~/.korupsi/models`.
//!   whisper.cpp uses the GPU (Metal) where it can.
//! - **Cloud**: an OpenAI-compatible `/audio/transcriptions` (OpenAI,
//!   Groq…); its key is kept in the system keychain.
//!
//! Both can translate into English, take a dictionary of words to spell
//! right (settings, and the project's `.korupsi/dictionary.txt`), drop
//! what whisper hears in silence, and let the text generator tidy the
//! result (filler words, punctuation).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// The keychain account the cloud key is kept under.
pub const KEY_ACCOUNT: &str = "korupsi-voice-cloud";

/// 0 unknown, 1 not saved, 2 saved (see `key_saved`).
static KEY_KNOWN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether the cloud key is saved: asked of the keychain once (each ask
/// runs a process), then known until `set_key` / `forget_key`.
pub fn key_saved() -> bool {
    use std::sync::atomic::Ordering;
    match KEY_KNOWN.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let saved = agent_backends::keychain::get(KEY_ACCOUNT).is_some();
            KEY_KNOWN.store(if saved { 2 } else { 1 }, Ordering::Relaxed);
            saved
        }
    }
}

pub fn set_key(key: &str) -> Result<(), String> {
    agent_backends::keychain::set(KEY_ACCOUNT, key)?;
    KEY_KNOWN.store(2, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

pub fn forget_key() {
    agent_backends::keychain::delete(KEY_ACCOUNT);
    KEY_KNOWN.store(1, std::sync::atomic::Ordering::Relaxed);
}


#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    #[default]
    System,
    Local,
    Cloud,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::System, Engine::Local, Engine::Cloud];

    pub fn id(self) -> &'static str {
        match self {
            Engine::System => "system",
            Engine::Local => "local",
            Engine::Cloud => "cloud",
        }
    }

    pub fn from_id(id: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| e.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Engine::System => if cfg!(windows) { "Windows voice typing" } else { "System dictation" },
            Engine::Local => "On this computer (whisper.cpp)",
            Engine::Cloud => "Cloud (OpenAI-compatible)",
        }
    }
}

/// whisper.cpp models offered, smallest first: (id, label).
pub const MODELS: &[(&str, &str)] = &[
    ("tiny", "Tiny · 75 MB, fastest"),
    ("base", "Base · 142 MB"),
    ("small", "Small · 466 MB"),
    ("large-v3-turbo", "Large v3 Turbo · 1.6 GB, best"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub engine: Engine,
    pub model: String,
    /// "auto", or a language code ("en", "id"…).
    pub language: String,
    pub translate: bool,
    /// Words to spell right, comma- or line-separated.
    pub dictionary: String,
    pub cleanup: bool,
    pub cloud_url: String,
    pub cloud_model: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            engine: Engine::System,
            model: "base".into(),
            language: "auto".into(),
            translate: false,
            dictionary: String::new(),
            cleanup: false,
            cloud_url: "https://api.openai.com/v1".into(),
            cloud_model: "whisper-1".into(),
        }
    }
}

/// `makelarCode.voice.<key>`: flat, or nested.
fn key<'a>(value: &'a Value, k: &str) -> Option<&'a Value> {
    value
        .get(&format!("makelarCode.voice.{k}"))
        .or_else(|| value.get("makelarCode.voice").and_then(|n| n.get(k)))
        .or_else(|| value.get("makelarCode").and_then(|n| n.get("voice")).and_then(|n| n.get(k)))
}

/// The engine one settings file picks, if it picks one.
pub fn engine_in(value: &Value) -> Option<Engine> {
    key(value, "engine").and_then(Value::as_str).and_then(Engine::from_id)
}

pub fn apply(value: &Value, c: &mut Config) {
    if let Some(e) = key(value, "engine").and_then(Value::as_str).and_then(Engine::from_id) {
        c.engine = e;
    }
    let text = |k: &str, slot: &mut String| {
        if let Some(t) = key(value, k).and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) {
            *slot = t.to_string();
        }
    };
    text("model", &mut c.model);
    text("language", &mut c.language);
    text("cloudBaseUrl", &mut c.cloud_url);
    text("cloudModel", &mut c.cloud_model);
    if let Some(t) = key(value, "dictionary").and_then(Value::as_str) {
        c.dictionary = t.trim().to_string();
    }
    if let Some(b) = key(value, "translate").and_then(Value::as_bool) {
        c.translate = b;
    }
    if let Some(b) = key(value, "cleanup").and_then(Value::as_bool) {
        c.cleanup = b;
    }
}

/// The words to spell right: the settings' and the project's
/// `.korupsi/dictionary.txt` (one per line, `#` comments), deduplicated.
pub fn dictionary(config: &Config, project: Option<&Path>) -> Vec<String> {
    let file = project.and_then(|p| std::fs::read_to_string(p.join(".korupsi/dictionary.txt")).ok()).unwrap_or_default();
    let mut words: Vec<String> = Vec::new();
    for w in config.dictionary.split([',', '\n']).chain(file.lines().filter(|l| !l.trim_start().starts_with('#'))) {
        let w = w.trim();
        if !w.is_empty() && !words.iter().any(|x| x.eq_ignore_ascii_case(w)) {
            words.push(w.to_string());
        }
    }
    words.truncate(200);
    words
}

/// What whisper prints for silence or noise, and its usual hallucinations
/// on near-silent audio, removed; what's left trimmed.
pub fn drop_silence(text: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    let mut closer = ' ';
    for ch in text.chars() {
        match ch {
            '[' | '(' if depth == 0 => {
                depth = 1;
                closer = if ch == '[' { ']' } else { ')' };
            }
            c if depth > 0 && c == closer => depth = 0,
            _ if depth > 0 => {}
            c => out.push(c),
        }
    }
    let joined = out.split_whitespace().collect::<Vec<_>>().join(" ");
    const HALLUCINATIONS: &[&str] = &["thank you.", "thanks for watching!", "thank you for watching.", "you", "."];
    if HALLUCINATIONS.contains(&joined.to_lowercase().as_str()) {
        return String::new();
    }
    joined
}

pub fn models_dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    home.join(".korupsi").join("models")
}

pub fn model_path(model: &str) -> PathBuf {
    models_dir().join(format!("ggml-{model}.bin"))
}

/// whisper.cpp's command line, wherever it was installed.
pub fn whisper_cli() -> Option<PathBuf> {
    let names = ["whisper-cli", "whisper-cpp"];
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
        .collect();
    let exe = if cfg!(windows) { ".exe" } else { "" };
    names.iter().find_map(|n| dirs.iter().map(|d| d.join(format!("{n}{exe}"))).find(|p| p.is_file()))
}

/// Downloads a model once (`curl`, from the whisper.cpp project's page on
/// Hugging Face) to a part file, moved in place when complete.
pub fn download_model(model: &str) -> Result<PathBuf, String> {
    if !MODELS.iter().any(|(id, _)| *id == model) {
        return Err(format!("Unknown model {model}"));
    }
    let path = model_path(model);
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(models_dir()).map_err(|e| e.to_string())?;
    let part = path.with_extension("bin.part");
    let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{model}.bin");
    let out = Command::new("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&part)
        .arg(&url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Couldn't download the {model} model: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The arguments for whisper.cpp on `wav`.
pub fn whisper_args(model: &Path, wav: &Path, config: &Config, words: &[String]) -> Vec<String> {
    let mut args = vec!["-m".into(), model.to_string_lossy().into_owned(), "-f".into(), wav.to_string_lossy().into_owned(), "-nt".into(), "-np".into()];
    args.extend(["-l".into(), if config.language.is_empty() { "auto".into() } else { config.language.clone() }]);
    if config.translate {
        args.push("-tr".into());
    }
    if !words.is_empty() {
        // The initial prompt nudges whisper toward these spellings.
        args.extend(["--prompt".into(), words.join(", ")]);
    }
    args
}

fn local(wav: &Path, config: &Config, words: &[String]) -> Result<String, String> {
    let cli = whisper_cli().ok_or("whisper.cpp isn't installed. Install it (macOS: brew install whisper-cpp), or pick another voice engine in Settings ▸ General ▸ Voice.")?;
    let model = download_model(&config.model)?;
    let out = Command::new(cli)
        .args(whisper_args(&model, wav, config, words))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run whisper.cpp: {e}"))?;
    if !out.status.success() {
        return Err(format!("whisper.cpp failed: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("").trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The `curl -K -` config for the cloud request: the key stays off the
/// command line.
pub fn cloud_curl_config(config: &Config, key: &str, wav: &Path, words: &[String]) -> String {
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], " "));
    let endpoint = if config.translate { "translations" } else { "transcriptions" };
    let url = format!("{}/audio/{endpoint}", config.cloud_url.trim_end_matches('/'));
    let mut cfg = format!("url = {}\nsilent\nshow-error\nmax-time = 120\n", q(&url));
    cfg.push_str(&format!("header = {}\n", q(&format!("Authorization: Bearer {key}"))));
    cfg.push_str(&format!("form = {}\n", q(&format!("file=@{}", wav.display()))));
    cfg.push_str(&format!("form = {}\n", q(&format!("model={}", config.cloud_model))));
    cfg.push_str(&format!("form = {}\n", q("response_format=json")));
    if !config.translate && !config.language.is_empty() && config.language != "auto" {
        cfg.push_str(&format!("form = {}\n", q(&format!("language={}", config.language))));
    }
    if !words.is_empty() {
        cfg.push_str(&format!("form = {}\n", q(&format!("prompt={}", words.join(", ")))));
    }
    cfg
}

fn cloud(wav: &Path, config: &Config, words: &[String]) -> Result<String, String> {
    let key = agent_backends::keychain::get(KEY_ACCOUNT).filter(|k| !k.trim().is_empty()).ok_or("Add the cloud service's API key in Settings ▸ General ▸ Voice.")?;
    let mut child = Command::new("curl")
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cloud_curl_config(config, &key, wav, words).as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("The voice service didn't answer: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| "The voice service answered with something that isn't JSON.".to_string())?;
    if let Some(e) = v["error"]["message"].as_str() {
        return Err(format!("The voice service said: {e}"));
    }
    v["text"].as_str().map(str::to_owned).ok_or_else(|| "The voice service sent no text.".to_string())
}

/// `wav` as text, with what silence produced dropped.
pub fn transcribe(wav: &Path, config: &Config, project: Option<&Path>) -> Result<String, String> {
    let words = dictionary(config, project);
    let raw = match config.engine {
        Engine::Local => local(wav, config, &words)?,
        Engine::Cloud => cloud(wav, config, &words)?,
        Engine::System => return Err("System dictation types into the field itself.".into()),
    };
    Ok(drop_silence(&raw))
}

/// Fast local preview transcription for live streaming dictation.
/// Only runs when whisper.cpp and the chosen model are already present on disk
/// so it never blocks on a download mid-recording.
pub fn transcribe_streaming_preview(wav: &Path, config: &Config, project: Option<&Path>) -> Result<String, String> {
    if config.engine != Engine::Local {
        return Ok(String::new());
    }
    let Some(cli) = whisper_cli() else { return Ok(String::new()) };
    let model = model_path(&config.model);
    if !model.is_file() {
        return Ok(String::new());
    }
    let words = dictionary(config, project);
    let out = Command::new(cli)
        .args(whisper_args(&model, wav, config, &words))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run whisper.cpp: {e}"))?;
    if !out.status.success() {
        return Ok(String::new());
    }
    Ok(drop_silence(&String::from_utf8_lossy(&out.stdout)))
}

/// Fallback English translation prompt for cloud models (e.g. `gpt-4o-transcribe`)
/// that don't expose `/audio/translations`, or when translating + tidying.
pub fn translate_request(text: &str, words: &[String]) -> String {
    let spell = if words.is_empty() { String::new() } else { format!("\nKeep these technical terms as written: {}.", words.join(", ")) };
    format!(
        "Translate this dictated text into natural English. Keep the speaker's exact meaning; do not answer it or add commentary.{spell}\nReply with only the English text.\n\n<dictation>\n{text}\n</dictation>"
    )
}

/// Whether `cloud_model` does not support OpenAI's `/audio/translations` endpoint
/// and should transcribe first then translate via the text generator.
pub fn cloud_needs_text_translation(cloud_model: &str) -> bool {
    let m = cloud_model.to_ascii_lowercase();
    m.contains("gpt-4o") || m.contains("transcribe")
}

/// What the text generator is asked to tidy a dictation.
pub fn cleanup_request(text: &str, words: &[String]) -> String {
    let spell = if words.is_empty() { String::new() } else { format!("\nSpell these as written: {}.", words.join(", ")) };
    format!(
        "This text was dictated. Clean it up: fix punctuation and capitalization, remove filler words (um, uh, like, you know) and false starts, keep the speaker's words, meaning and language. Don't answer it, don't add anything.{spell}\nReply with only the cleaned text.\n\n<dictation>\n{text}\n</dictation>"
    )
}

/// The generator's answer, or `None` when it went off script.
pub fn cleanup_answer(answer: &str, original: &str) -> Option<String> {
    let a = answer.trim().trim_start_matches("<dictation>").trim_end_matches("</dictation>").trim();
    // A tidy-up stays close to the original's length.
    (!a.is_empty() && a.len() <= original.len() * 2 + 40).then(|| a.to_string())
}

/// The draft with the dictation added at its end.
pub fn append_to_draft(draft: &str, text: &str) -> String {
    if draft.trim().is_empty() {
        return text.to_string();
    }
    let sep = if draft.ends_with(char::is_whitespace) { "" } else { " " };
    format!("{draft}{sep}{text}")
}

/// Speaks `text` aloud using the platform TTS engine (non-blocking).
pub fn speak_text(text: &str) -> Result<std::process::Child, String> {
    let clean: String = text.chars().take(4000).collect();
    #[cfg(target_os = "macos")]
    {
        return std::process::Command::new("say").arg(&clean).spawn().map_err(|e| e.to_string());
    }
    #[cfg(target_os = "linux")]
    {
        return std::process::Command::new("spd-say")
            .arg(&clean)
            .spawn()
            .or_else(|_| std::process::Command::new("espeak").arg(&clean).spawn())
            .map_err(|e| e.to_string());
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = clean;
        Err("System TTS is not available on this platform.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_from_settings() {
        let mut c = Config::default();
        apply(&serde_json::json!({ "makelarCode.voice.engine": "local", "makelarCode": { "voice": { "model": "small", "translate": true, "dictionary": "Korupsi, Makelar" } } }), &mut c);
        assert_eq!((c.engine, c.model.as_str(), c.translate), (Engine::Local, "small", true));
        apply(&serde_json::json!({ "makelarCode.voice.engine": "nope" }), &mut c);
        assert_eq!(c.engine, Engine::Local);
    }

    #[test]
    fn dictionary_merges_settings_and_project() {
        let dir = std::env::temp_dir().join(format!("voice-dict-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".korupsi")).unwrap();
        std::fs::write(dir.join(".korupsi/dictionary.txt"), "# words\nSlint\nkorupsi\n\n").unwrap();
        let c = Config { dictionary: "Korupsi, Makelar\nRust".into(), ..Config::default() };
        assert_eq!(dictionary(&c, Some(&dir)), ["Korupsi", "Makelar", "Rust", "Slint"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn silence_is_dropped() {
        assert_eq!(drop_silence(" [BLANK_AUDIO] "), "");
        assert_eq!(drop_silence("(silence) Fix the [Music] login bug "), "Fix the login bug");
        assert_eq!(drop_silence("Thank you."), "");
        assert_eq!(drop_silence("Thank you. Merge it."), "Thank you. Merge it.");
    }

    #[test]
    fn whisper_and_cloud_requests() {
        let c = Config { engine: Engine::Local, translate: true, language: "id".into(), ..Config::default() };
        let args = whisper_args(Path::new("/m.bin"), Path::new("/a.wav"), &c, &["Slint".into()]);
        assert!(args.windows(2).any(|w| w == ["-l", "id"]));
        assert!(args.contains(&"-tr".to_string()));
        assert!(args.windows(2).any(|w| w == ["--prompt", "Slint"]));
        let cfg = cloud_curl_config(&Config { language: "id".into(), ..Config::default() }, "sk-secret", Path::new("/tmp/a b.wav"), &[]);
        assert!(cfg.contains("url = \"https://api.openai.com/v1/audio/transcriptions\""));
        assert!(cfg.contains("Bearer sk-secret") && cfg.contains("file=@/tmp/a b.wav") && cfg.contains("language=id"));
        let tr = cloud_curl_config(&Config { translate: true, ..Config::default() }, "k", Path::new("/a.wav"), &[]);
        assert!(tr.contains("/audio/translations") && !tr.contains("language="));
    }

    #[test]
    fn cleanup_and_drafts() {
        assert!(cleanup_request("um fix it", &["Slint".into()]).contains("Spell these as written: Slint."));
        assert_eq!(cleanup_answer(" Fix it. ", "um fix it").as_deref(), Some("Fix it."));
        assert_eq!(cleanup_answer(&"x".repeat(200), "short"), None);
        assert_eq!(append_to_draft("", "hi"), "hi");
        assert_eq!(append_to_draft("Look:", "hi"), "Look: hi");
        assert_eq!(append_to_draft("Look:\n", "hi"), "Look:\nhi");
    }
}
