//! Continue on another computer: a chat and its work packed in
//! one `.korupsi-handoff` file (a gzipped tar), to carry over however you
//! like (AirDrop, a shared folder, a USB stick), and unpacked there into a
//! worktree on the same branch.
//!
//! In it: `manifest.json`; `commits.bundle`, the commits no remote has
//! (`git bundle … HEAD --not --remotes`); `uncommitted.patch` (`git diff
//! HEAD --binary`); `untracked/`, new files git doesn't track yet;
//! `chat.md`; and for Claude Code, `transcript.jsonl`, which resumes the
//! conversation itself on the other side.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

pub const EXTENSION: &str = "korupsi-handoff";
/// Untracked files bigger than this together stay behind (said so).
const UNTRACKED_LIMIT: u64 = 50 << 20;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    pub version: u32,
    pub title: String,
    pub engine: String,
    pub session_id: Option<String>,
    pub branch: String,
    pub head: String,
    pub origin: Option<String>,
    pub project: String,
    /// The chat's folder on the computer it came from (rewritten in the
    /// transcript to the new one).
    pub cwd: String,
    pub from_host: String,
    pub created_at: u64,
    pub left_behind: Vec<String>,
}

impl Manifest {
    pub fn to_json(&self) -> Value {
        json!({
            "version": self.version, "title": self.title, "engine": self.engine, "sessionId": self.session_id,
            "branch": self.branch, "head": self.head, "origin": self.origin, "project": self.project, "cwd": self.cwd,
            "fromHost": self.from_host, "createdAt": self.created_at, "leftBehind": self.left_behind,
        })
    }

    /// None unless it has what an import needs (a commit to start from).
    pub fn from_json(v: &Value) -> Option<Manifest> {
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        let m = Manifest {
            version: v["version"].as_u64().unwrap_or(1) as u32,
            title: s("title"),
            engine: s("engine"),
            session_id: v["sessionId"].as_str().map(str::to_owned),
            branch: s("branch"),
            head: s("head"),
            origin: v["origin"].as_str().map(str::to_owned),
            project: s("project"),
            cwd: s("cwd"),
            from_host: s("fromHost"),
            created_at: v["createdAt"].as_u64().unwrap_or(0),
            left_behind: v["leftBehind"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect(),
        };
        (!m.head.is_empty() && m.head.chars().all(|c| c.is_ascii_hexdigit())).then_some(m)
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| format!("Couldn't run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let out = Command::new(program).args(args).output().map_err(|e| format!("Couldn't run {program}: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

/// Two remote URLs name the same repository (`git@github.com:a/b.git` and
/// `https://github.com/a/b` do).
pub fn same_repo(a: &str, b: &str) -> bool {
    fn norm(u: &str) -> String {
        let u = u.trim().trim_end_matches('/').trim_end_matches(".git").to_lowercase();
        let u = u.split_once("://").map_or(u.clone(), |(_, rest)| rest.to_owned());
        let u = u.split_once('@').map_or(u.clone(), |(_, rest)| rest.to_owned());
        u.replacen(':', "/", 1)
    }
    norm(a) == norm(b)
}

/// A file name part made safe.
pub fn file_part(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') { c } else { '-' }).take(60).collect();
    let s = s.trim().trim_matches('.').to_owned();
    if s.is_empty() { "Chat".into() } else { s }
}

/// Where a handoff file is written: the Desktop, else home.
pub fn out_dir() -> PathBuf {
    let home = korupsi_plugin_sdk::home_dir().unwrap_or_else(std::env::temp_dir);
    let desktop = home.join("Desktop");
    if desktop.is_dir() { desktop } else { home }
}

pub struct ExportInput<'a> {
    /// The chat's folder (its worktree, or the workspace).
    pub dir: &'a Path,
    pub title: &'a str,
    pub engine: &'a str,
    pub session_id: Option<&'a str>,
    /// Claude Code's transcript, when the chat has one.
    pub transcript: Option<&'a Path>,
    pub chat_md: &'a str,
    pub out_dir: &'a Path,
}

/// Packs the chat and its work; the file's path.
pub fn export(input: &ExportInput) -> Result<PathBuf, String> {
    let dir = input.dir;
    let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).map_err(|_| "Continuing elsewhere needs the chat's folder to be a git repository.".to_string())?);
    let head = git(dir, &["rev-parse", "HEAD"]).map_err(|_| "The repository has no commit yet: commit once first.".to_string())?;
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|_| "HEAD".into());
    let origin = git(dir, &["remote", "get-url", "origin"]).ok().filter(|o| !o.is_empty());
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let staging = std::env::temp_dir().join(format!("korupsi-handoff-{}-{stamp}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(staging.join("untracked")).map_err(|e| e.to_string())?;
    let result = (|| {
        // Commits no remote has; none (all pushed) is fine.
        let bundle = staging.join("commits.bundle");
        if let Err(e) = git(dir, &["bundle", "create", &bundle.to_string_lossy(), "HEAD", "--not", "--remotes"]) {
            if !e.contains("empty bundle") {
                return Err(format!("Couldn't pack the commits: {e}"));
            }
        }
        let patch = git(dir, &["diff", "HEAD", "--binary"])?;
        if !patch.trim().is_empty() {
            std::fs::write(staging.join("uncommitted.patch"), format!("{patch}\n")).map_err(|e| e.to_string())?;
        }
        let mut left_behind = Vec::new();
        let mut size = 0u64;
        for rel in git(dir, &["ls-files", "--others", "--exclude-standard"])?.lines().filter(|l| !l.is_empty()) {
            let from = dir.join(rel);
            let len = std::fs::metadata(&from).map_or(0, |m| m.len());
            if size + len > UNTRACKED_LIMIT {
                left_behind.push(rel.to_owned());
                continue;
            }
            size += len;
            let to = staging.join("untracked").join(rel);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::copy(&from, &to).map_err(|e| format!("Couldn't copy {rel}: {e}"))?;
        }
        if let Some(t) = input.transcript {
            std::fs::copy(t, staging.join("transcript.jsonl")).map_err(|e| format!("Couldn't copy the transcript: {e}"))?;
        }
        std::fs::write(staging.join("chat.md"), input.chat_md).map_err(|e| e.to_string())?;
        let manifest = Manifest {
            version: 1,
            title: input.title.to_owned(),
            engine: input.engine.to_owned(),
            session_id: input.session_id.map(str::to_owned).filter(|_| input.transcript.is_some()),
            branch,
            head,
            origin,
            project: root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            cwd: dir.to_string_lossy().into_owned(),
            from_host: host_name(),
            created_at: stamp,
            left_behind,
        };
        std::fs::write(staging.join("manifest.json"), serde_json::to_vec_pretty(&manifest.to_json()).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let out = input.out_dir.join(format!("{} — {}.{EXTENSION}", file_part(&manifest.project), file_part(input.title)));
        run("tar", &["-czf".as_ref(), out.as_os_str(), "-C".as_ref(), staging.as_os_str(), ".".as_ref()]).map_err(|e| format!("Couldn't write the handoff file: {e}"))?;
        Ok(out)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| Command::new("hostname").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "another computer".into())
}

#[derive(Debug)]
pub struct Imported {
    pub manifest: Manifest,
    /// The new worktree the work continues in.
    pub dir: PathBuf,
    /// Where the Claude Code transcript went (resumable by its id).
    pub transcript: Option<PathBuf>,
    /// `chat.md`, kept beside the worktree for other engines to read.
    pub chat_md: PathBuf,
    pub notes: Vec<String>,
}

/// The manifest of a handoff file, without unpacking the rest.
#[cfg(test)]
pub fn peek(file: &Path) -> Result<Manifest, String> {
    let out = Command::new("tar").arg("-xzOf").arg(file).arg("./manifest.json").output().map_err(|e| e.to_string())?;
    serde_json::from_slice::<Value>(&out.stdout).ok().and_then(|v| Manifest::from_json(&v)).ok_or_else(|| "This isn't a Korupsi handoff file.".to_string())
}

/// Unpacks `file` into a new worktree of `workspace`'s repository.
/// `worktrees` is where worktrees go; `transcripts` turns a folder into
/// Claude Code's project folder for it.
pub fn import(file: &Path, workspace: &Path, worktrees: &crate::worktree::Config, transcripts: &dyn Fn(&Path) -> Option<PathBuf>) -> Result<Imported, String> {
    let root = PathBuf::from(git(workspace, &["rev-parse", "--show-toplevel"]).map_err(|_| "Open the project's folder (a git repository) to continue the handoff in.".to_string())?);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let staging = std::env::temp_dir().join(format!("korupsi-handoff-in-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let result = (|| {
        run("tar", &["-xzf".as_ref(), file.as_os_str(), "-C".as_ref(), staging.as_os_str()]).map_err(|e| format!("Couldn't open the handoff file: {e}"))?;
        let manifest = std::fs::read(staging.join("manifest.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .and_then(|v| Manifest::from_json(&v))
            .ok_or("This isn't a Korupsi handoff file.")?;
        let here = git(&root, &["remote", "get-url", "origin"]).ok();
        if let (Some(theirs), Some(ours)) = (&manifest.origin, &here) {
            if !same_repo(theirs, ours) {
                return Err(format!("This handoff is for {theirs}, but this folder's repository is {ours}."));
            }
        }
        // Their commits, else the remote that has them.
        let bundle = staging.join("commits.bundle");
        if bundle.is_file() {
            git(&root, &["fetch", "-q", &bundle.to_string_lossy(), "HEAD"]).map_err(|e| format!("Couldn't take the commits: {e}"))?;
        }
        if git(&root, &["cat-file", "-e", &format!("{}^{{commit}}", manifest.head)]).is_err() {
            let _ = git(&root, &["fetch", "-q", "origin"]);
            git(&root, &["cat-file", "-e", &format!("{}^{{commit}}", manifest.head)]).map_err(|_| format!("Commit {} isn't here or on origin: push it on {} first.", &manifest.head[..manifest.head.len().min(10)], manifest.from_host))?;
        }
        // A new worktree on their branch (renamed if this repo has one).
        let base_name = crate::customize::slug(&format!("handoff {}", manifest.branch.rsplit('/').next().unwrap_or("work"))).unwrap_or_else(|_| "handoff".into());
        let mut n = 1;
        let (name, branch) = loop {
            let name = if n == 1 { base_name.clone() } else { format!("{base_name}-{n}") };
            let branch = if n == 1 && manifest.branch != "HEAD" { manifest.branch.clone() } else { worktrees.branch(&name) };
            let taken = git(&root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok() || worktrees.base(&root).join(&name).exists();
            if !taken {
                break (name, branch);
            }
            n += 1;
        };
        let dir = worktrees.base(&root).join(&name);
        git(&root, &["worktree", "add", "-q", "-b", &branch, &dir.to_string_lossy(), &manifest.head]).map_err(|e| format!("Couldn't make the worktree: {e}"))?;
        let mut notes = Vec::new();
        let patch = staging.join("uncommitted.patch");
        if patch.is_file() {
            if let Err(e) = git(&dir, &["apply", "--binary", "--whitespace=nowarn", &patch.to_string_lossy()]) {
                notes.push(format!("The uncommitted changes didn't apply cleanly ({e}); the patch is at {}", keep(&staging, &dir, "uncommitted.patch")));
            }
        }
        let untracked = staging.join("untracked");
        let mut copied = 0;
        copy_tree(&untracked, &dir, &mut copied).map_err(|e| format!("Couldn't copy the new files: {e}"))?;
        if copied > 0 {
            notes.push(format!("Brought {copied} new (untracked) file{}.", if copied == 1 { "" } else { "s" }));
        }
        if !manifest.left_behind.is_empty() {
            notes.push(format!("Too big to bring: {}", manifest.left_behind.join(", ")));
        }
        let chat_md = PathBuf::from(keep(&staging, &dir, "chat.md"));
        let transcript = match (staging.join("transcript.jsonl"), &manifest.session_id) {
            (t, Some(id)) if t.is_file() => {
                let project = transcripts(&dir).ok_or("Couldn't find Claude Code's projects folder.")?;
                std::fs::create_dir_all(&project).map_err(|e| e.to_string())?;
                let text = std::fs::read_to_string(&t).map_err(|e| e.to_string())?;
                let dest = project.join(format!("{id}.jsonl"));
                std::fs::write(&dest, rewrite_cwd(&text, &manifest.cwd, &dir.to_string_lossy())).map_err(|e| e.to_string())?;
                Some(dest)
            }
            _ => None,
        };
        Ok(Imported { manifest, dir, transcript, chat_md, notes })
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// A file from the handoff kept in the worktree's git folder (out of the
/// way of the work, gone with the worktree).
fn keep(staging: &Path, dir: &Path, name: &str) -> String {
    let gitdir = git(dir, &["rev-parse", "--git-dir"]).map(PathBuf::from).map(|g| if g.is_absolute() { g } else { dir.join(g) }).unwrap_or_else(|_| dir.to_path_buf());
    let to = gitdir.join(format!("korupsi-{name}"));
    let _ = std::fs::copy(staging.join(name), &to);
    to.to_string_lossy().into_owned()
}

fn copy_tree(from: &Path, to: &Path, count: &mut usize) -> std::io::Result<()> {
    let Ok(entries) = std::fs::read_dir(from) else { return Ok(()) };
    for e in entries.flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type()?.is_dir() {
            std::fs::create_dir_all(&dst)?;
            copy_tree(&src, &dst, count)?;
        } else if !dst.exists() {
            std::fs::copy(&src, &dst)?;
            *count += 1;
        }
    }
    Ok(())
}

/// The transcript with the old folder's path swapped for the new one,
/// as written raw and inside JSON strings (Windows' backslashes doubled).
pub fn rewrite_cwd(text: &str, old: &str, new: &str) -> String {
    if old.is_empty() || old == new {
        return text.to_owned();
    }
    let escaped = |s: &str| s.replace('\\', "\\\\");
    text.replace(&escaped(old), &escaped(new)).replace(old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn repo_names_and_paths() {
        assert!(same_repo("git@github.com:me/app.git", "https://github.com/me/app"));
        assert!(same_repo("https://github.com/Me/App.git/", "ssh://git@github.com/me/app"));
        assert!(!same_repo("git@github.com:me/app.git", "git@github.com:me/other.git"));
        assert_eq!(file_part("Fix: login/bug"), "Fix- login-bug");
        let t = r#"{"cwd":"/Users/a/app/.claude/worktrees/x","x":"/Users/a/app/.claude/worktrees/x/src"}"#;
        assert_eq!(rewrite_cwd(t, "/Users/a/app/.claude/worktrees/x", "/home/b/app/w"), r#"{"cwd":"/home/b/app/w","x":"/home/b/app/w/src"}"#);
        assert_eq!(rewrite_cwd(r#"{"cwd":"C:\\a\\b"}"#, r"C:\a\b", r"D:\c"), r#"{"cwd":"D:\\c"}"#);
    }

    /// A chat with an unpushed commit, a change and a new file goes from
    /// one clone to another and comes out whole.
    #[test]
    fn carries_the_work_to_another_clone() {
        let base = std::env::temp_dir().join(format!("korupsi-handoff-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (origin, a, b) = (base.join("origin.git"), base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        sh(&base, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        sh(&a, &["init", "-q", "-b", "main"]);
        sh(&a, &["config", "user.email", "t@t"]);
        sh(&a, &["config", "user.name", "t"]);
        std::fs::write(a.join("app.txt"), "one\n").unwrap();
        sh(&a, &["add", "."]);
        sh(&a, &["commit", "-qm", "first"]);
        sh(&a, &["remote", "add", "origin", &origin.to_string_lossy()]);
        sh(&a, &["push", "-q", "origin", "main"]);
        sh(&base, &["clone", "-q", &origin.to_string_lossy(), &b.to_string_lossy()]);
        // Not pushed: a commit, a change, a new file.
        std::fs::write(a.join("app.txt"), "one\ntwo\n").unwrap();
        sh(&a, &["commit", "-qam", "second"]);
        std::fs::write(a.join("app.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(a.join("notes.md"), "todo\n").unwrap();
        let transcript = base.join("t.jsonl");
        std::fs::write(&transcript, format!("{{\"cwd\":\"{}\"}}\n", a.display())).unwrap();

        let file = export(&ExportInput { dir: &a, title: "Fix it", engine: "claude", session_id: Some("s1"), transcript: Some(&transcript), chat_md: "# Fix it", out_dir: &base }).unwrap();
        assert!(file.to_string_lossy().ends_with(".korupsi-handoff"));
        assert_eq!(peek(&file).unwrap().title, "Fix it");

        let projects = base.join("projects");
        let got = import(&file, &b, &crate::worktree::Config::default(), &|_| Some(projects.clone())).unwrap();
        assert_eq!(std::fs::read_to_string(got.dir.join("app.txt")).unwrap(), "one\ntwo\nthree\n");
        assert_eq!(std::fs::read_to_string(got.dir.join("notes.md")).unwrap(), "todo\n");
        // `main` is taken here, so the worktree gets a branch of its own.
        let branch = git(&got.dir, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap();
        assert!(branch != "main" && branch.contains("handoff"), "{branch}");
        assert_eq!(git(&got.dir, &["log", "-1", "--format=%s"]).unwrap(), "second");
        let moved = std::fs::read_to_string(got.transcript.unwrap()).unwrap();
        assert!(moved.contains(&*got.dir.to_string_lossy()) && !moved.contains(&*a.to_string_lossy()));
        assert!(std::fs::read_to_string(&got.chat_md).unwrap().starts_with("# Fix it"));

        // Another repository's handoff is refused.
        let other = base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        sh(&other, &["init", "-q"]);
        sh(&other, &["remote", "add", "origin", "git@example.com:x/y.git"]);
        assert!(import(&file, &other, &crate::worktree::Config::default(), &|_| None).unwrap_err().contains("is for"));
        std::fs::remove_dir_all(&base).ok();
    }
}
