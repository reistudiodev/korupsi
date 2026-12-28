//! `makelar-daemon desktop` (Claude Desktop's `/desktop`):
//! hands a terminal session to the Korupsi app. It opens a
//! `korupsi://makelar/…` link: the folder's Claude Code conversation (the
//! newest, or `--session <id>`) in Vibe with its whole transcript, or a new
//! conversation with `--prompt` in the composer (never sent by itself).

use std::path::{Path, PathBuf};

/// Claude Code's name for a folder's project under `~/.claude/projects/`:
/// every character but ASCII letters and digits becomes `-`
/// (as makelar-code's `history::project_slug`).
pub fn project_slug(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The newest conversation of `projects/<slug of cwd>`: the one this
/// terminal is in when it runs the command.
pub fn latest_session(projects: &Path, cwd: &Path) -> Option<String> {
    let dir = projects.join(project_slug(&cwd.to_string_lossy()));
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|(t, _)| *t)
        .and_then(|(_, p)| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
}

/// `text` for a link's query: unreserved characters as they are, the rest
/// `%xx` (UTF-8).
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The link opening `session` in `cwd`, or a new conversation there
/// (with `prompt` waiting in its composer).
pub fn link(cwd: &Path, session: Option<&str>, prompt: Option<&str>) -> String {
    let folder = encode(&cwd.to_string_lossy());
    match (session, prompt) {
        (Some(id), _) => format!("korupsi://makelar/session/{}?folder={folder}", encode(id).replace('/', "%2F")),
        (None, Some(q)) => format!("korupsi://makelar/new?folder={folder}&q={}", encode(q).replace('/', "%2F")),
        (None, None) => format!("korupsi://makelar/new?folder={folder}"),
    }
}

/// Asks the OS to open `url` (the Korupsi app takes `korupsi://`).
pub fn open_url(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    let status = cmd.arg(url).status().map_err(|e| format!("couldn't ask the OS to open the link: {e}"))?;
    status.success().then_some(()).ok_or_else(|| format!("the OS couldn't open {url} (is Korupsi installed?)"))
}

/// `path` as Claude Code names its folder: canonical, and on Windows
/// `C:\\…` rather than `\\\\?\\C:\\…`.
fn canonical(path: &Path) -> Option<PathBuf> {
    let full = std::fs::canonicalize(path).ok()?;
    let text = full.to_string_lossy();
    Some(text.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(full.clone()))
}

/// `makelar-daemon desktop [--cwd DIR] [--session ID | --new] [--prompt TEXT] [--print]`.
pub fn run(cwd: Option<String>, session: Option<String>, new: bool, prompt: Option<String>, print: bool) -> Result<(), String> {
    let cwd = cwd.map(PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let cwd = canonical(&cwd).unwrap_or(cwd);
    let session = match (session, new || prompt.is_some()) {
        (Some(id), _) => Some(id),
        (None, true) => None,
        (None, false) => std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .and_then(|h| latest_session(&PathBuf::from(h).join(".claude/projects"), &cwd)),
    };
    let url = link(&cwd, session.as_deref(), prompt.as_deref());
    if print {
        println!("{url}");
        return Ok(());
    }
    open_url(&url)?;
    match session {
        Some(id) => eprintln!("Opened conversation {id} in Korupsi (Vibe)."),
        None => eprintln!("Opened a new conversation in Korupsi (Vibe); nothing is sent until you send it."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_the_folder_and_the_conversation() {
        let cwd = Path::new("/Users/me/my app");
        assert_eq!(link(cwd, Some("5f0c-11"), None), "korupsi://makelar/session/5f0c-11?folder=/Users/me/my%20app");
        assert_eq!(link(cwd, None, Some("fix a/b & c")), "korupsi://makelar/new?folder=/Users/me/my%20app&q=fix%20a%2Fb%20%26%20c");
        assert_eq!(link(cwd, None, None), "korupsi://makelar/new?folder=/Users/me/my%20app");
    }

    #[test]
    fn the_newest_conversation_is_the_terminals() {
        let projects = std::env::temp_dir().join(format!("mk-desktop-{}", std::process::id()));
        let cwd = Path::new("/w/repo.x");
        let dir = projects.join(project_slug("/w/repo.x"));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(project_slug("/w/repo.x"), "-w-repo-x");
        std::fs::write(dir.join("old.jsonl"), "{}").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("new.jsonl"), "{}").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        assert_eq!(latest_session(&projects, cwd).as_deref(), Some("new"));
        assert_eq!(latest_session(&projects, Path::new("/elsewhere")), None);
        let _ = std::fs::remove_dir_all(&projects);
    }
}
