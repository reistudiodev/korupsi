//! File references in Claude's replies become links that open the file in
//! the editor: paths in inline code (`src/main.rs:42`) and Markdown links to
//! a workspace file (`[main.rs](src/main.rs#L42)`). Only paths that exist in
//! the workspace are linked, and nothing inside code blocks.

use std::path::Path;

use korupsi_plugin_sdk::markdown::action_url;

/// The panel action a file link runs: "open:<line>:<path>", line 1-based
/// (0: no line).
pub fn open_action(path: &str, line: Option<u32>) -> String {
    format!("open:{}:{path}", line.unwrap_or(0))
}

/// `text` with every file reference the workspace has turned into a link.
/// `worktree`: the folder the session works in when it isn't the workspace;
/// relative paths are looked for there first.
pub fn link_files(text: &str, workspace: &str, worktree: Option<&str>) -> String {
    let roots = Roots { workspace, worktree };
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
        } else if in_fence {
            out.push_str(line);
        } else {
            out.push_str(&link_line(&link_targets(line, &roots), &roots));
        }
    }
    out
}

/// Where relative paths are looked for.
struct Roots<'a> {
    workspace: &'a str,
    worktree: Option<&'a str>,
}

/// `[label](src/a.rs#L3)` → the target opens the file.
fn link_targets(line: &str, roots: &Roots) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = rest.find("](") {
        let (head, tail) = rest.split_at(start + 2);
        out.push_str(head);
        let Some(end) = tail.find(')') else {
            rest = tail;
            continue;
        };
        let target = &tail[..end];
        match file_link(target, roots) {
            Some(url) => out.push_str(&url),
            None => out.push_str(target),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// `` `src/a.rs:3` `` → `` [`src/a.rs:3`](…) `` and a bare `src/a.rs` in
/// the text → `[src/a.rs](…)`; Markdown links stay as they are.
fn link_line(line: &str, roots: &Roots) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(['`', '[']) {
        out.push_str(&link_words(&rest[..at], roots));
        let tail = &rest[at..];
        let len = if let Some(after) = tail.strip_prefix('`') {
            match after.find('`') {
                Some(len) => {
                    let content = &after[..len];
                    match file_link(content, roots) {
                        Some(url) => out.push_str(&format!("[`{content}`]({url})")),
                        None => out.push_str(&tail[..len + 2]),
                    }
                    len + 2
                }
                None => {
                    out.push('`');
                    1
                }
            }
        } else {
            let len = markdown_link_len(tail).unwrap_or(1);
            out.push_str(&tail[..len]);
            len
        };
        rest = &tail[len..];
    }
    out.push_str(&link_words(rest, roots));
    out
}

/// The length of the `[label](target)` `s` starts with, if it does.
fn markdown_link_len(s: &str) -> Option<usize> {
    let close = s.find("](")?;
    if s[1..close].contains('[') {
        return None;
    }
    Some(close + s[close..].find(')')? + 1)
}

/// Each word of plain text that names a file, as a link; punctuation and
/// emphasis around it stay outside.
fn link_words(text: &str, roots: &Roots) -> String {
    const LEAD: &[char] = &['(', '"', '\'', '*', '_', '<'];
    const TRAIL: &[char] = &['.', ',', ';', ':', '!', '?', ')', '"', '\'', '*', '_', '>'];
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end_matches(char::is_whitespace);
        let start = word.len() - word.trim_start_matches(LEAD).len();
        let end = start + word[start..].trim_end_matches(TRAIL).len();
        let core = &word[start..end];
        match (!core.contains(['[', ']', '(', ')', '<', '>'])).then(|| file_link(core, roots)).flatten() {
            Some(url) => {
                out.push_str(&word[..start]);
                out.push_str(&format!("[{core}]({url})"));
                out.push_str(&piece[end..]);
            }
            None => out.push_str(piece),
        }
    }
    out
}

/// The action URL for a reference to an existing file in the workspace
/// (or the session's worktree).
fn file_link(reference: &str, roots: &Roots) -> Option<String> {
    let reference = reference.trim();
    if reference.is_empty() || reference.contains(char::is_whitespace) || reference.contains("://") || reference.starts_with('#') {
        return None;
    }
    let (path, line) = split_location(reference);
    if !(path.contains('/') || path.contains('.')) || path.split('/').any(|c| c == "..") {
        return None;
    }
    let ws = roots.workspace;
    let target = if path.starts_with('/') {
        let inside = [ws, ws.strip_prefix("/private").unwrap_or(ws)].iter().any(|ws| path.starts_with(&format!("{ws}/")));
        (inside && Path::new(path).is_file()).then(|| path.to_string())?
    } else if let Some(wt) = roots.worktree.filter(|wt| Path::new(wt).join(path).is_file()) {
        format!("{}/{path}", wt.trim_end_matches('/'))
    } else {
        Path::new(ws).join(path).is_file().then(|| path.to_string())?
    };
    Some(action_url(&open_action(&target, line)))
}

/// "src/a.rs:42:7" or "src/a.rs#L42-L50" → ("src/a.rs", Some(42)).
fn split_location(reference: &str) -> (&str, Option<u32>) {
    if let Some((path, fragment)) = reference.split_once("#L") {
        let digits: String = fragment.chars().take_while(char::is_ascii_digit).collect();
        return (path, digits.parse().ok());
    }
    let mut path = reference;
    let mut numbers = Vec::new();
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
                numbers.push(tail);
                path = head;
            }
            _ => break,
        }
    }
    (path, numbers.last().and_then(|n| n.parse().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> String {
        let dir = std::env::temp_dir().join(format!("korupsi-links-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[test]
    fn existing_paths_in_code_become_links() {
        let ws = workspace();
        let out = link_files("See `src/main.rs:12` and `src/missing.rs`, or `cargo test`.", &ws, None);
        assert!(out.contains("[`src/main.rs:12`](korupsi-action:open:12:src/main.rs)"), "{out}");
        assert!(out.contains("`src/missing.rs`") && !out.contains("open:0:src/missing.rs"), "missing files stay code");
        assert!(out.contains("`cargo test`"));
    }

    #[test]
    fn markdown_links_to_files_open_them() {
        let ws = workspace();
        let out = link_files("Fixed in [main.rs](src/main.rs#L3-L5). Docs: [site](https://example.com).", &ws, None);
        assert!(out.contains("[main.rs](korupsi-action:open:3:src/main.rs)"), "{out}");
        assert!(out.contains("(https://example.com)"));
    }

    #[test]
    fn code_blocks_and_link_labels_are_left_alone() {
        let ws = workspace();
        let text = "```\nsee `src/main.rs`\n```\n[`src/main.rs`](src/main.rs)\n";
        let out = link_files(text, &ws, None);
        assert!(out.starts_with("```\nsee `src/main.rs`\n```\n"), "{out}");
        assert!(out.contains("[`src/main.rs`](korupsi-action:open:0:src/main.rs)"), "{out}");
        assert_eq!(out.matches("korupsi-action").count(), 1, "{out}");
    }

    #[test]
    fn paths_leaving_the_workspace_are_not_linked() {
        let ws = workspace();
        assert!(!link_files("`../etc/hosts` `/etc/hosts`", &ws, None).contains("korupsi-action"));
    }

    #[test]
    fn paths_in_plain_text_become_links() {
        let ws = workspace();
        let out = link_files("Updated src/main.rs:4, see **src/main.rs**. Then (src/main.rs).", &ws, None);
        assert!(out.starts_with("Updated [src/main.rs:4](korupsi-action:open:4:src/main.rs), "), "{out}");
        assert!(out.contains("**[src/main.rs](korupsi-action:open:0:src/main.rs)**."), "{out}");
        assert!(out.contains("([src/main.rs](korupsi-action:open:0:src/main.rs))."), "{out}");
    }

    #[test]
    fn folders_and_words_inside_links_stay_text() {
        let ws = workspace();
        let out = link_files("The src folder, src/ and [about src/main.rs](https://example.com).", &ws, None);
        assert!(!out.contains("korupsi-action"), "{out}");
    }

    #[test]
    fn relative_paths_are_found_in_the_worktree_first() {
        let ws = workspace();
        let wt = format!("{ws}/.claude/worktrees/x");
        std::fs::create_dir_all(format!("{wt}/src")).unwrap();
        std::fs::write(format!("{wt}/src/new.rs"), "").unwrap();
        let out = link_files("Added src/new.rs and src/main.rs", &ws, Some(&wt));
        assert!(out.contains(&format!("[src/new.rs](korupsi-action:open:0:{wt}/src/new.rs)")), "{out}");
        assert!(out.contains("[src/main.rs](korupsi-action:open:0:src/main.rs)"), "{out}");
    }

    #[test]
    fn locations_parse() {
        assert_eq!(split_location("a.rs:42:7"), ("a.rs", Some(42)));
        assert_eq!(split_location("a.rs:42"), ("a.rs", Some(42)));
        assert_eq!(split_location("a.rs#L9-L12"), ("a.rs", Some(9)));
        assert_eq!(split_location("a.rs"), ("a.rs", None));
    }
}
