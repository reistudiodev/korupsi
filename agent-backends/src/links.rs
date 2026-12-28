//! File references in Makelar Code's replies become links that open the file in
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
pub fn link_files(text: &str, workspace: &str) -> String {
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
            out.push_str(&link_code_spans(&link_targets(line, workspace), workspace));
        }
    }
    out
}

/// `[label](src/a.rs#L3)` → the target opens the file.
fn link_targets(line: &str, workspace: &str) -> String {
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
        match file_link(target, workspace) {
            Some(url) => out.push_str(&url),
            None => out.push_str(target),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// `` `src/a.rs:3` `` → `` [`src/a.rs:3`](…) ``, unless it already is a link label.
fn link_code_spans(line: &str, workspace: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        let Some(len) = rest[open + 1..].find('`') else { break };
        let close = open + 1 + len;
        let content = &rest[open + 1..close];
        let labelled = rest[..open].ends_with('[') && rest[close + 1..].starts_with(']');
        out.push_str(&rest[..open]);
        match (!labelled).then(|| file_link(content, workspace)).flatten() {
            Some(url) => out.push_str(&format!("[`{content}`]({url})")),
            None => out.push_str(&rest[open..=close]),
        }
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The action URL for a reference to an existing workspace file.
fn file_link(reference: &str, workspace: &str) -> Option<String> {
    let reference = reference.trim();
    if reference.is_empty() || reference.contains(char::is_whitespace) || reference.contains("://") || reference.starts_with('#') {
        return None;
    }
    let (path, line) = split_location(reference);
    if !(path.contains('/') || path.contains('.')) {
        return None;
    }
    let full = if path.starts_with('/') { Path::new(path).to_path_buf() } else { Path::new(workspace).join(path) };
    let inside = !path.starts_with('/') || [workspace, workspace.strip_prefix("/private").unwrap_or(workspace)].iter().any(|ws| path.starts_with(&format!("{ws}/")));
    (inside && !path.split('/').any(|c| c == "..") && full.is_file()).then(|| action_url(&open_action(path, line)))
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
        let out = link_files("See `src/main.rs:12` and `src/missing.rs`, or `cargo test`.", &ws);
        assert!(out.contains("[`src/main.rs:12`](korupsi-action:open:12:src/main.rs)"), "{out}");
        assert!(out.contains("`src/missing.rs`") && !out.contains("open:0:src/missing.rs"), "missing files stay code");
        assert!(out.contains("`cargo test`"));
    }

    #[test]
    fn markdown_links_to_files_open_them() {
        let ws = workspace();
        let out = link_files("Fixed in [main.rs](src/main.rs#L3-L5). Docs: [site](https://example.com).", &ws);
        assert!(out.contains("[main.rs](korupsi-action:open:3:src/main.rs)"), "{out}");
        assert!(out.contains("(https://example.com)"));
    }

    #[test]
    fn code_blocks_and_link_labels_are_left_alone() {
        let ws = workspace();
        let text = "```\nsee `src/main.rs`\n```\n[`src/main.rs`](src/main.rs)\n";
        let out = link_files(text, &ws);
        assert!(out.starts_with("```\nsee `src/main.rs`\n```\n"), "{out}");
        assert!(out.contains("[`src/main.rs`](korupsi-action:open:0:src/main.rs)"), "{out}");
        assert_eq!(out.matches("korupsi-action").count(), 1, "{out}");
    }

    #[test]
    fn paths_leaving_the_workspace_are_not_linked() {
        let ws = workspace();
        assert!(!link_files("`../etc/hosts` `/etc/hosts`", &ws).contains("korupsi-action"));
    }

    #[test]
    fn locations_parse() {
        assert_eq!(split_location("a.rs:42:7"), ("a.rs", Some(42)));
        assert_eq!(split_location("a.rs:42"), ("a.rs", Some(42)));
        assert_eq!(split_location("a.rs#L9-L12"), ("a.rs", Some(9)));
        assert_eq!(split_location("a.rs"), ("a.rs", None));
    }
}
