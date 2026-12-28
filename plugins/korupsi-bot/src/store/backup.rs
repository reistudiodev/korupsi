//! Workspace backup and restore: a copy of the whole Korupsi Bot store (bots,
//! conversations, threads, memory, skills, groups, routines, settings, the
//! bots' own files) as a folder with a `backup.json` manifest, and a restore
//! that replaces this store with one, keeping a safety copy first.
//!
//! What never travels: secrets sealed with this computer's key (the vault and
//! its master key), saved browser logins, live files (locks, logs, previews),
//! and earlier backups and exports. Restored routines arrive paused, like an
//! imported team, so nothing runs before the person looks.
//!
//! Conversations and files are not redacted: they
//! may hold pasted secrets, so the folder should be kept private.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use serde::{Deserialize, Serialize};

use super::{routines, Store};

pub const MANIFEST: &str = "backup.json";
pub const FORMAT: u32 = 1;

/// Store entries (top level) that stay on this computer.
const LOCAL_ONLY_TOP: &[&str] = &[
    ".vault-master.key",
    ".lock",
    "scheduler.lease",
    "backups",
    "exports",
    "browser-profiles",
    MANIFEST,
];
/// Entries inside a bot's folder that stay on this computer.
const LOCAL_ONLY_IN_BOT: &[&str] = &["vault.enc", ".vault-handles", "engine.log", "browser-preview", "chrome-profile", "evidence"];
/// Folders made again from their manifests anywhere (and often huge).
const REBUILDABLE: &[&str] = &["node_modules", "target", ".venv", "__pycache__", ".next", ".turbo"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifest {
    pub format: u32,
    pub created: String,
    pub app_version: String,
    pub bots: usize,
    pub groups: usize,
    pub threads: usize,
    pub messages: usize,
    pub files: usize,
    pub bytes: u64,
    /// What was left out, in words.
    #[serde(default)]
    pub not_included: Vec<String>,
}

#[derive(Default)]
struct Tally {
    files: usize,
    bytes: u64,
    links: Vec<String>,
}

fn skip(rel: &Path) -> bool {
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let Some(first) = parts.first() else { return false };
    if parts.len() == 1 && LOCAL_ONLY_TOP.contains(&first.as_str()) {
        return true;
    }
    // bots/<id>/<name>
    if first == "bots" && parts.len() == 3 && LOCAL_ONLY_IN_BOT.contains(&parts[2].as_str()) {
        return true;
    }
    parts.iter().any(|p| REBUILDABLE.contains(&p.as_str())) || parts.last().is_some_and(|p| p.ends_with(".tmp"))
}

/// Copies `src` into `dst` without following links (a link is left out and named).
fn copy_tree(root: &Path, src: &Path, dst: &Path, tally: &mut Tally) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("create {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if skip(rel) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let target = dst.join(entry.file_name());
        if meta.file_type().is_symlink() {
            tally.links.push(rel.display().to_string());
        } else if meta.is_dir() {
            copy_tree(root, &path, &target, tally)?;
        } else if meta.is_file() {
            fs::copy(&path, &target).map_err(|e| format!("copy {}: {e}", rel.display()))?;
            tally.files += 1;
            tally.bytes += meta.len();
        }
    }
    Ok(())
}

fn count_lines(path: &Path) -> usize {
    fs::read_to_string(path).map(|t| t.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(0)
}

/// Bots, groups, threads and messages in a store-shaped folder.
fn census(dir: &Path) -> (usize, usize, usize, usize) {
    let mut bots = 0;
    let mut threads = 0;
    let mut messages = 0;
    if let Ok(entries) = fs::read_dir(dir.join("bots")) {
        for e in entries.flatten() {
            let bot_dir = e.path();
            let Ok(raw) = fs::read_to_string(bot_dir.join("bot.json")) else { continue };
            bots += 1;
            let n = serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v["threads"].as_array().map(Vec::len))
                .unwrap_or(0);
            threads += n.max(1);
            messages += count_lines(&bot_dir.join("transcript.jsonl"));
            if let Ok(parked) = fs::read_dir(bot_dir.join("threads")) {
                messages += parked
                    .flatten()
                    .filter(|p| p.path().extension().is_some_and(|x| x == "jsonl"))
                    .map(|p| count_lines(&p.path()))
                    .sum::<usize>();
            }
        }
    }
    let groups = fs::read_dir(dir.join("rooms"))
        .map(|r| r.flatten().filter(|e| e.path().is_dir() || e.path().extension().is_some_and(|x| x == "json")).count())
        .unwrap_or(0);
    (bots, groups, threads, messages)
}

fn not_included() -> Vec<String> {
    vec![
        "Secrets in the bots' vaults (sealed with this computer's key): ask for them again on the new computer.".into(),
        "API keys and sign-ins kept in this computer's keychain, and saved browser logins.".into(),
        "Dependency folders (node_modules, target, .venv…), which are rebuilt from their project files.".into(),
        "Earlier backups and exports.".into(),
    ]
}

/// Copies this store into a new `kbot-backup-<time>` folder under `dest_parent`
/// (default: the store's `backups/`).
pub fn create_backup(store: &Store, dest_parent: Option<&Path>) -> Result<(PathBuf, BackupManifest), String> {
    create_backup_named(store, dest_parent, "kbot-backup")
}

fn create_backup_named(store: &Store, dest_parent: Option<&Path>, prefix: &str) -> Result<(PathBuf, BackupManifest), String> {
    let base = dest_parent.map(Path::to_path_buf).unwrap_or_else(|| store.root().join("backups"));
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut target = base.join(format!("{prefix}-{stamp}"));
    let mut n = 2;
    while target.exists() {
        target = base.join(format!("{prefix}-{stamp}-{n}"));
        n += 1;
    }
    if target.starts_with(store.root()) && !target.starts_with(store.root().join("backups")) {
        return Err("Choose a folder outside Korupsi Bot's own data.".into());
    }
    let mut tally = Tally::default();
    let done = store.with_lock(|| copy_tree(store.root(), store.root(), &target, &mut tally));
    if let Err(e) = done {
        let _ = fs::remove_dir_all(&target);
        return Err(e);
    }
    let (bots, groups, threads, messages) = census(&target);
    let mut left_out = not_included();
    if !tally.links.is_empty() {
        left_out.push(format!("{} link(s) to other places: {}", tally.links.len(), tally.links.join(", ")));
    }
    let manifest = BackupManifest {
        format: FORMAT,
        created: Local::now().to_rfc3339(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        bots,
        groups,
        threads,
        messages,
        files: tally.files,
        bytes: tally.bytes,
        not_included: left_out,
    };
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(target.join(MANIFEST), json).map_err(|e| e.to_string())?;
    Ok((target, manifest))
}

/// Reads and checks a backup folder before anything changes.
pub fn inspect_backup(dir: &Path) -> Result<BackupManifest, String> {
    let raw = fs::read_to_string(dir.join(MANIFEST)).map_err(|_| format!("{} is not a Korupsi Bot backup (no {MANIFEST}).", dir.display()))?;
    let manifest: BackupManifest = serde_json::from_str(&raw).map_err(|e| format!("The backup's {MANIFEST} can't be read: {e}"))?;
    if manifest.format > FORMAT {
        return Err(format!("This backup was made by a newer Korupsi Bot (format {}); update first.", manifest.format));
    }
    if !dir.join("bots").is_dir() {
        return Err("The backup has no bots folder.".into());
    }
    for name in ["roster.json", "config.json"] {
        let p = dir.join(name);
        if p.is_file() {
            let text = fs::read_to_string(&p).map_err(|e| format!("{name}: {e}"))?;
            serde_json::from_str::<serde_json::Value>(&text).map_err(|e| format!("The backup's {name} is damaged: {e}"))?;
        }
    }
    Ok(manifest)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RestoreReport {
    pub manifest: BackupManifest,
    /// The copy of what was here before.
    pub safety_copy: PathBuf,
    pub routines_paused: usize,
}

/// Replaces this store with the backup in `dir` (no merge). Takes a safety
/// copy first, keeps this computer's local-only entries (vault key, browser
/// logins, earlier backups), and pauses every restored routine. The caller
/// must have stopped every bot.
pub fn restore_backup(store: &Store, dir: &Path) -> Result<RestoreReport, String> {
    let manifest = inspect_backup(dir)?;
    if dir.starts_with(store.root()) && !dir.starts_with(store.root().join("backups")) {
        return Err("That folder is inside Korupsi Bot's data; choose a backup folder.".into());
    }
    let (safety_copy, _) = create_backup_named(store, None, "safety-before-restore")?;
    let root = store.root().to_path_buf();
    store.with_lock(|| {
        // Out with what the backup replaces…
        for entry in fs::read_dir(&root).map_err(|e| e.to_string())?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if LOCAL_ONLY_TOP.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            if name == "bots" {
                // A bot's local-only files (its vault) stay for a bot that comes back.
                remove_bots_but_local(&path)?;
            } else if path.is_dir() {
                fs::remove_dir_all(&path).map_err(|e| format!("remove {name}: {e}"))?;
            } else {
                fs::remove_file(&path).map_err(|e| format!("remove {name}: {e}"))?;
            }
        }
        // …in with the backup.
        let mut tally = Tally::default();
        copy_tree(dir, dir, &root, &mut tally)
    })?;
    let mut paused = 0;
    if let Ok(entries) = fs::read_dir(store.bots_dir()) {
        for e in entries.flatten() {
            let bot_id = e.file_name().to_string_lossy().into_owned();
            let mut list = routines::load_routines(store, &bot_id);
            let mut changed = false;
            for r in list.iter_mut().filter(|r| r.enabled) {
                r.enabled = false;
                r.next_run_secs = None;
                paused += 1;
                changed = true;
            }
            if changed {
                routines::save_routines(store, &bot_id, &list)?;
            }
        }
    }
    Ok(RestoreReport { manifest, safety_copy, routines_paused: paused })
}

fn remove_bots_but_local(bots: &Path) -> Result<(), String> {
    for bot in fs::read_dir(bots).map_err(|e| e.to_string())?.flatten() {
        let bot_dir = bot.path();
        if !bot_dir.is_dir() {
            let _ = fs::remove_file(&bot_dir);
            continue;
        }
        for entry in fs::read_dir(&bot_dir).map_err(|e| e.to_string())?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if LOCAL_ONLY_IN_BOT.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            let gone = if path.is_dir() && !path.is_symlink() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            gone.map_err(|e| format!("remove {}: {e}", path.display()))?;
        }
        // Nothing of this computer's left: the folder goes too.
        let _ = fs::remove_dir(&bot_dir);
    }
    Ok(())
}

/// "1.2 MB".
pub fn format_bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kbot-backup-test-{name}-{}-{}", std::process::id(), super::super::now_secs()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_backup_holds_the_conversations_but_not_this_computers_secrets() {
        let root = temp("make");
        let store = Store::new(root.join("store"));
        write(&store.bot_dir("ada").join("bot.json"), r#"{"threads":[{"id":"a"},{"id":"b"}]}"#);
        write(&store.bot_dir("ada").join("transcript.jsonl"), "{}\n{}\n");
        write(&store.bot_dir("ada").join("threads/b.jsonl"), "{}\n");
        write(&store.bot_dir("ada").join("MEMORY.md"), "likes tea");
        write(&store.bot_dir("ada").join("vault.enc"), "sealed");
        write(&store.bot_dir("ada").join("files/app/node_modules/x.js"), "dep");
        write(&store.bot_dir("ada").join("files/app/main.rs"), "fn main() {}");
        write(&store.root().join(".vault-master.key"), "key");
        write(&store.root().join("rooms/r1.json"), "{}");

        let (dir, m) = create_backup(&store, Some(&root.join("out"))).unwrap();
        assert!(dir.join("bots/ada/MEMORY.md").is_file());
        assert!(dir.join("bots/ada/files/app/main.rs").is_file());
        assert!(!dir.join("bots/ada/vault.enc").exists());
        assert!(!dir.join("bots/ada/files/app/node_modules").exists());
        assert!(!dir.join(".vault-master.key").exists());
        assert_eq!((m.bots, m.groups, m.threads, m.messages), (1, 1, 2, 3));
        assert_eq!(inspect_backup(&dir).unwrap(), m);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_restore_replaces_keeps_a_safety_copy_and_pauses_routines() {
        let root = temp("restore");
        let store = Store::new(root.join("store"));
        write(&store.bot_dir("ada").join("bot.json"), "{}");
        write(&store.bot_dir("ada").join("MEMORY.md"), "old");
        let routine = r#"[{"id":"r1","name":"Daily","prompt":"go","enabled":true,"nextRunSecs":5}]"#;
        write(&store.bot_dir("ada").join("routines.json"), routine);
        let (backup, _) = create_backup(&store, Some(&root.join("out"))).unwrap();

        // Life goes on: a new bot, a changed memory, a vault.
        write(&store.bot_dir("ada").join("MEMORY.md"), "new");
        write(&store.bot_dir("ada").join("vault.enc"), "sealed here");
        write(&store.bot_dir("bo").join("bot.json"), "{}");

        let report = restore_backup(&store, &backup).unwrap();
        assert_eq!(fs::read_to_string(store.bot_dir("ada").join("MEMORY.md")).unwrap(), "old");
        assert!(!store.bot_dir("bo").exists(), "a restore replaces, it doesn't merge");
        assert_eq!(fs::read_to_string(store.bot_dir("ada").join("vault.enc")).unwrap(), "sealed here");
        assert!(report.safety_copy.join("bots/bo/bot.json").is_file());
        assert_eq!(report.routines_paused, 1);
        assert!(routines::load_routines(&store, "ada").iter().all(|r| !r.enabled && r.next_run_secs.is_none()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_that_is_not_a_backup_is_refused() {
        let root = temp("refuse");
        assert!(inspect_backup(&root).unwrap_err().contains("not a Korupsi Bot backup"));
        let _ = fs::remove_dir_all(&root);
    }
}
