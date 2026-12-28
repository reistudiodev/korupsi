//! In-container Zero-Host-Files daemon (`korupsi-iso-agent`).
//!
//! Runs inside an isolated container (`docker/kiri exec -i <cid> /opt/korupsi/korupsi-iso-agent`),
//! reading JSON-Line [`IsoRequest`]s from stdin and writing [`IsoResponse`]s to stdout.
//! Every filesystem operation is strictly confined to `WORKSPACE_ROOT` (`/workspace`).

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use korupsi_isolation::protocol::{
    base64_decode, base64_encode, parse_proc_net_tcp, resolve_contained_path, FsEntry,
    GitStatusEntry, IsoRequest, IsoResponse, SearchMatch, MAX_READ_BYTES,
};

fn main() {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/workspace"));

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<IsoRequest>(&line) {
            Ok(req) => handle(&root, req),
            Err(e) => IsoResponse::Error {
                code: "InvalidRequest".into(),
                message: e.to_string(),
            },
        };
        if let Ok(json) = serde_json::to_string(&resp) {
            let _ = writeln!(out, "{json}");
            let _ = out.flush();
        }
    }
}

fn handle(root: &Path, req: IsoRequest) -> IsoResponse {
    match req {
        IsoRequest::Ping => IsoResponse::Pong {
            version: env!("CARGO_PKG_VERSION").to_owned(),
        },
        IsoRequest::FsList { rel_path } => handle_list(root, &rel_path),
        IsoRequest::FsRead { rel_path } => handle_read(root, &rel_path),
        IsoRequest::FsWrite {
            rel_path,
            content,
            is_base64,
        } => handle_write(root, &rel_path, &content, is_base64),
        IsoRequest::FsMkdir { rel_path } => match resolve_contained_path(root, &rel_path) {
            Ok(p) => match fs::create_dir_all(p) {
                Ok(()) => IsoResponse::Ok,
                Err(e) => err("IoError", e.to_string()),
            },
            Err(e) => err("OutsideWorkspace", e.to_string()),
        },
        IsoRequest::FsRename { from_rel, to_rel } => {
            let from = match resolve_contained_path(root, &from_rel) {
                Ok(p) => p,
                Err(e) => return err("OutsideWorkspace", e.to_string()),
            };
            let to = match resolve_contained_path(root, &to_rel) {
                Ok(p) => p,
                Err(e) => return err("OutsideWorkspace", e.to_string()),
            };
            if let Some(parent) = to.parent() {
                let _ = fs::create_dir_all(parent);
            }
            match fs::rename(from, to) {
                Ok(()) => IsoResponse::Ok,
                Err(e) => err("IoError", e.to_string()),
            }
        }
        IsoRequest::FsDelete { rel_path } => match resolve_contained_path(root, &rel_path) {
            Ok(p) if p == root => err("OutsideWorkspace", "cannot delete workspace root".into()),
            Ok(p) => {
                let res = if p.is_dir() {
                    fs::remove_dir_all(&p)
                } else {
                    fs::remove_file(&p)
                };
                match res {
                    Ok(()) => IsoResponse::Ok,
                    Err(e) => err("IoError", e.to_string()),
                }
            }
            Err(e) => err("OutsideWorkspace", e.to_string()),
        },
        IsoRequest::SearchGrep { query, max_matches } => handle_grep(root, &query, max_matches),
        IsoRequest::GitStatus => handle_git_status(root),
        IsoRequest::GitDiff { staged } => handle_git_diff(root, staged),
        IsoRequest::NetListeningPorts => handle_listening_ports(),
    }
}

fn err(code: &str, message: String) -> IsoResponse {
    IsoResponse::Error {
        code: code.to_owned(),
        message,
    }
}

fn handle_list(root: &Path, rel_path: &str) -> IsoResponse {
    let dir = match resolve_contained_path(root, rel_path) {
        Ok(p) => p,
        Err(e) => return err("OutsideWorkspace", e.to_string()),
    };
    let read = match fs::read_dir(&dir) {
        Ok(r) => r,
        Err(e) => return err("IoError", e.to_string()),
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), ".git" | ".DS_Store" | ".metadata_never_index") {
            continue;
        }
        let path = item.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        entries.push(FsEntry {
            name,
            rel_path: rel,
            is_dir: meta.is_dir(),
            size: if meta.is_file() { meta.len() } else { 0 },
            ignored: false,
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    IsoResponse::Entries { entries }
}

fn handle_read(root: &Path, rel_path: &str) -> IsoResponse {
    let path = match resolve_contained_path(root, rel_path) {
        Ok(p) => p,
        Err(e) => return err("OutsideWorkspace", e.to_string()),
    };
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) => return err("NotFound", e.to_string()),
    };
    if meta.len() as usize > MAX_READ_BYTES {
        return err("TooLarge", format!("file exceeds {} bytes limit", MAX_READ_BYTES));
    }
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) => return err("IoError", e.to_string()),
    };
    let size = bytes.len() as u64;
    match String::from_utf8(bytes) {
        Ok(text) => IsoResponse::FileContent {
            content: text,
            is_base64: false,
            size,
        },
        Err(e) => IsoResponse::FileContent {
            content: base64_encode(e.as_bytes()),
            is_base64: true,
            size,
        },
    }
}

fn handle_write(root: &Path, rel_path: &str, content: &str, is_base64: bool) -> IsoResponse {
    let path = match resolve_contained_path(root, rel_path) {
        Ok(p) => p,
        Err(e) => return err("OutsideWorkspace", e.to_string()),
    };
    let bytes = if is_base64 {
        match base64_decode(content) {
            Ok(b) => b,
            Err(e) => return err("InvalidBase64", e.to_string()),
        }
    } else {
        content.as_bytes().to_vec()
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return err("IoError", e.to_string());
        }
    }
    match fs::write(&path, bytes) {
        Ok(()) => IsoResponse::Ok,
        Err(e) => err("IoError", e.to_string()),
    }
}

fn handle_grep(root: &Path, query: &str, max_matches: usize) -> IsoResponse {
    if query.is_empty() {
        return IsoResponse::Matches { matches: Vec::new() };
    }
    let mut matches = Vec::new();
    let needle = query.to_lowercase();
    walk_grep(root, root, &needle, max_matches.clamp(1, 1000), &mut matches);
    IsoResponse::Matches { matches }
}

fn walk_grep(root: &Path, dir: &Path, needle: &str, max: usize, out: &mut Vec<SearchMatch>) {
    if out.len() >= max {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= max {
            break;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if matches!(name, ".git" | "node_modules" | "target" | ".next" | "dist") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_grep(root, &path, needle, max, out);
        } else if meta.is_file() && meta.len() <= 2 * 1024 * 1024 {
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            for (idx, line) in text.lines().enumerate() {
                if let Some(col) = line.to_lowercase().find(needle) {
                    out.push(SearchMatch {
                        rel_path: rel.clone(),
                        line: idx + 1,
                        column: col + 1,
                        text: line.chars().take(240).collect(),
                    });
                    if out.len() >= max {
                        break;
                    }
                }
            }
        }
    }
}

fn safe_git(root: &Path, args: &[&str]) -> io::Result<std::process::Output> {
    Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
        ])
        .args(args)
        .current_dir(root)
        .output()
}

fn handle_git_status(root: &Path) -> IsoResponse {
    let Ok(out) = safe_git(root, &["status", "--porcelain"]) else {
        return IsoResponse::GitStatus { entries: Vec::new() };
    };
    if !out.status.success() {
        return IsoResponse::GitStatus { entries: Vec::new() };
    }
    let mut entries = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.len() < 4 {
            continue;
        }
        let mut chars = line.chars();
        let index = chars.next().unwrap_or(' ');
        let worktree = chars.next().unwrap_or(' ');
        let rel_path = line[3..].trim().to_owned();
        entries.push(GitStatusEntry {
            rel_path,
            index,
            worktree,
        });
    }
    IsoResponse::GitStatus { entries }
}

fn handle_git_diff(root: &Path, staged: bool) -> IsoResponse {
    let args: &[&str] = if staged {
        &["diff", "--cached", "--no-ext-diff"]
    } else {
        &["diff", "--no-ext-diff"]
    };
    let Ok(out) = safe_git(root, args) else {
        return IsoResponse::GitDiff { diff: String::new() };
    };
    IsoResponse::GitDiff {
        diff: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

fn handle_listening_ports() -> IsoResponse {
    let mut ports = Vec::new();
    if let Ok(v4) = fs::read_to_string("/proc/net/tcp") {
        ports.extend(parse_proc_net_tcp(&v4, false));
    }
    if let Ok(v6) = fs::read_to_string("/proc/net/tcp6") {
        ports.extend(parse_proc_net_tcp(&v6, true));
    }
    ports.sort_by_key(|p| p.port);
    IsoResponse::ListeningPorts { ports }
}
