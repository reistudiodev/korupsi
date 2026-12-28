//! Rich `@` context mention expansion (`@git`, `@symbol:<name>`, `@web:<url>`,
//! `@problems`, `@terminal`) for all Makelar Code engines.

use std::path::Path;
use std::process::Command;

const MAX_CONTEXT_BYTES: usize = 12_000;

/// Expands supported rich `@` mentions in `text` into appended structured
/// context blocks. Returns `(original_text_with_context, list_of_labels_resolved)`.
pub fn expand_mentions(text: &str, workspace: Option<&str>) -> String {
    if !text.contains('@') {
        return text.to_string();
    }
    let mut blocks: Vec<String> = Vec::new();
    let mut saw_git = false;
    let mut seen_symbols: Vec<String> = Vec::new();
    let mut seen_urls: Vec<String> = Vec::new();

    for token in text.split_whitespace() {
        let clean = token.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ')' | ']' | '"' | '\''));
        if clean == "@git" && !saw_git {
            saw_git = true;
            if let Some(ws) = workspace {
                if let Some(git_ctx) = collect_git_context(Path::new(ws)) {
                    blocks.push(format!("<mention-git>\n{git_ctx}\n</mention-git>"));
                }
            }
        } else if let Some(sym) = clean.strip_prefix("@symbol:") {
            let sym = sym.trim();
            if !sym.is_empty() && !seen_symbols.iter().any(|s| s == sym) {
                seen_symbols.push(sym.to_string());
                if let Some(ws) = workspace {
                    if let Some(found) = collect_symbol_context(Path::new(ws), sym) {
                        blocks.push(format!("<mention-symbol query=\"{sym}\">\n{found}\n</mention-symbol>"));
                    }
                }
            }
        } else if let Some(url) = clean.strip_prefix("@web:") {
            let url = url.trim();
            if (url.starts_with("https://") || url.starts_with("http://")) && !seen_urls.iter().any(|u| u == url) {
                seen_urls.push(url.to_string());
                if let Some(page) = fetch_web_text(url) {
                    blocks.push(format!("<mention-web url=\"{url}\">\n{page}\n</mention-web>"));
                }
            }
        }
    }

    if blocks.is_empty() {
        text.to_string()
    } else {
        format!("{text}\n\n{}", blocks.join("\n\n"))
    }
}

fn collect_git_context(workspace: &Path) -> Option<String> {
    let status = Command::new("git")
        .args(["status", "--short", "--branch"])
        .current_dir(workspace)
        .output()
        .ok()?;
    if !status.status.success() {
        return None;
    }
    let mut out = String::new();
    let st = String::from_utf8_lossy(&status.stdout);
    if !st.trim().is_empty() {
        out.push_str("## git status\n");
        out.push_str(st.trim_end());
        out.push('\n');
    }
    if let Ok(diff) = Command::new("git")
        .args(["diff", "--no-color", "HEAD"])
        .current_dir(workspace)
        .output()
    {
        if diff.status.success() {
            let body = String::from_utf8_lossy(&diff.stdout);
            if !body.trim().is_empty() {
                out.push_str("\n## git diff HEAD\n");
                out.push_str(&truncate_bytes(body.trim_end(), MAX_CONTEXT_BYTES));
            }
        }
    }
    (!out.trim().is_empty()).then_some(out)
}

fn collect_symbol_context(workspace: &Path, query: &str) -> Option<String> {
    // Fast workspace symbol search via `git grep -n -F` (respects .gitignore).
    let out = Command::new("git")
        .args(["grep", "-n", "-F", "--max-count", "4", query])
        .current_dir(workspace)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut defs = Vec::new();
    let mut refs = Vec::new();
    for line in raw.lines() {
        let lower = line.to_ascii_lowercase();
        let is_def = lower.contains("fn ")
            || lower.contains("struct ")
            || lower.contains("enum ")
            || lower.contains("trait ")
            || lower.contains("class ")
            || lower.contains("interface ")
            || lower.contains("def ")
            || lower.contains("func ")
            || lower.contains("type ")
            || lower.contains("const ");
        if is_def {
            defs.push(line);
        } else {
            refs.push(line);
        }
    }
    let combined: Vec<&str> = defs.into_iter().chain(refs).take(25).collect();
    if combined.is_empty() {
        None
    } else {
        Some(truncate_bytes(&combined.join("\n"), MAX_CONTEXT_BYTES))
    }
}

fn fetch_web_text(url: &str) -> Option<String> {
    let out = Command::new("curl")
        .args(["-sSL", "--max-time", "8", "--max-filesize", "262144", url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let clean = strip_html(&raw);
    (!clean.trim().is_empty()).then(|| truncate_bytes(&clean, MAX_CONTEXT_BYTES))
}

/// Strips `<script>`, `<style>`, and HTML tags into readable plain text.
pub fn strip_html(html: &str) -> String {
    let mut without_blocks = html.to_string();
    for tag in ["script", "style", "noscript"] {
        let open_pat = format!("<{tag}");
        let close_pat = format!("</{tag}>");
        loop {
            let lower = without_blocks.to_ascii_lowercase();
            let Some(start) = lower.find(&open_pat) else { break };
            let end = lower[start..]
                .find(&close_pat)
                .map(|rel| start + rel + close_pat.len())
                .unwrap_or(without_blocks.len());
            without_blocks.replace_range(start..end, " ");
        }
    }
    let mut out = String::with_capacity(without_blocks.len() / 2);
    let mut in_tag = false;
    let mut prev_space = false;
    for c in without_blocks.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if c == '\n' {
                    if !out.ends_with("\n\n") {
                        out.push('\n');
                    }
                    prev_space = true;
                } else if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            c => {
                out.push(c);
                prev_space = false;
            }
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_string()
}

fn truncate_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… [truncated]", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_html_scripts_and_tags_cleanly() {
        let html = "<html><head><style>body{color:red}</style><script>alert(1)</script></head><body><h1>Hello &amp; Welcome</h1><p>World</p></body></html>";
        let text = strip_html(html);
        assert!(text.contains("Hello & Welcome"));
        assert!(text.contains("World"));
        assert!(!text.contains("alert(1)"));
        assert!(!text.contains("color:red"));
    }

    #[test]
    fn expands_git_mention_in_repo() {
        let dir = std::env::temp_dir().join(format!("makelar-mentions-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _ = Command::new("git").args(["init", "-q"]).current_dir(&dir).status();
        std::fs::write(dir.join("hello.rs"), "pub fn demo_symbol() {}\n").unwrap();
        let expanded = expand_mentions("Review @git please", Some(dir.to_str().unwrap()));
        assert!(expanded.contains("<mention-git>"));
        assert!(expanded.contains("hello.rs"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
