//! Cross-project full-text conversation search index & universal conversation
//! export (Markdown, JSON, HTML) across all Makelar Code engines.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};

use crate::state::{Item, ItemKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub id: String,
    pub project: String,
    pub title: String,
    pub engine: String,
    pub timestamp: u64,
    pub path: String,
    pub snippet: String,
}

/// Searches saved conversation transcripts across all projects (Claude Code
/// `~/.claude/projects/*/*.jsonl` and Makelar Code `engine-sessions/*.jsonl`)
/// matching every whitespace-separated term in `query`.
pub fn search_all_projects(data_dir: Option<&Path>, query: &str, limit: usize) -> Vec<SearchHit> {
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    // 1. Claude Code projects
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        let projects = home.join(".claude").join("projects");
        if let Ok(entries) = fs::read_dir(&projects) {
            for ent in entries.flatten() {
                let p = ent.path();
                if !p.is_dir() {
                    continue;
                }
                let proj_name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("project")
                    .to_string();
                if let Ok(inner) = fs::read_dir(&p) {
                    for f in inner.flatten() {
                        let fp = f.path();
                        if fp.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                            files.push((proj_name.clone(), fp));
                        }
                    }
                }
            }
        }
    }
    // 2. Makelar Code engine-sessions (all sibling workspace data dirs)
    if let Some(dir) = data_dir {
        if let Some(parent) = dir.parent() {
            if let Ok(entries) = fs::read_dir(parent) {
                for ent in entries.flatten() {
                    let name = ent.file_name().to_string_lossy().to_string();
                    if !name.starts_with("makelar-code") {
                        continue;
                    }
                    let es = ent.path().join("engine-sessions");
                    if let Ok(inner) = fs::read_dir(&es) {
                        for f in inner.flatten() {
                            let fp = f.path();
                            if fp.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                                files.push((name.clone(), fp));
                            }
                        }
                    }
                }
            }
        }
    }

    let mut hits = Vec::new();
    for (project, path) in files {
        if let Some(hit) = scan_jsonl_file(&project, &path, &terms) {
            hits.push(hit);
        }
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.timestamp));
    hits.truncate(limit);
    hits
}

/// Scans one JSONL transcript file against `terms`, returning a `SearchHit`
/// with a context snippet when all terms match.
pub fn scan_jsonl_file(project: &str, path: &Path, terms: &[String]) -> Option<SearchHit> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > 20 * 1024 * 1024 {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);

    let mut id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session")
        .to_string();
    let mut engine = "claude".to_string();
    let mut title = String::new();
    let mut corpus = String::new();

    for line in reader.lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(e) = v["engine"].as_str() {
            engine = e.to_string();
        }
        if let Some(sid) = v["sessionId"].as_str().or_else(|| v["id"].as_str()) {
            if !sid.is_empty() {
                id = sid.to_string();
            }
        }
        if let Some(ct) = v["customTitle"].as_str().or_else(|| v["title"].as_str()) {
            if !ct.trim().is_empty() {
                title = ct.trim().to_string();
            }
        }
        if let Some(txt) = extract_line_text(&v) {
            if title.is_empty() && v["type"].as_str() == Some("user") {
                title = txt.lines().next().unwrap_or_default().chars().take(80).collect();
            }
            if corpus.len() < 120_000 {
                if !corpus.is_empty() {
                    corpus.push('\n');
                }
                corpus.push_str(&txt);
            }
        }
    }

    let hay = format!("{project}\n{engine}\n{title}\n{corpus}").to_ascii_lowercase();
    if !terms.iter().all(|t| hay.contains(t.as_str())) {
        return None;
    }
    let snippet = build_snippet(&corpus, &terms[0]);
    if title.is_empty() {
        title = id.clone();
    }
    Some(SearchHit {
        id,
        project: project.to_string(),
        title,
        engine,
        timestamp: mtime,
        path: path.to_string_lossy().to_string(),
        snippet,
    })
}

fn extract_line_text(v: &Value) -> Option<String> {
    if let Some(s) = v["text"].as_str() {
        if !s.trim().is_empty() {
            return Some(s.to_string());
        }
    }
    let content = v.get("message").and_then(|m| m.get("content")).or_else(|| v.get("content"))?;
    if let Some(s) = content.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_string());
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        for block in arr {
            if let Some(t) = block["text"].as_str() {
                parts.push(t);
            }
        }
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

fn build_snippet(corpus: &str, needle: &str) -> String {
    let lower = corpus.to_ascii_lowercase();
    let Some(pos) = lower.find(needle) else {
        return corpus.chars().take(120).collect::<String>().replace('\n', " ");
    };
    let mut start = pos.saturating_sub(45);
    while start > 0 && !corpus.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (pos + needle.len() + 75).min(corpus.len());
    while end < corpus.len() && !corpus.is_char_boundary(end) {
        end += 1;
    }
    let mid = corpus[start..end].replace(['\n', '\r'], " ");
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        mid.trim(),
        if end < corpus.len() { "…" } else { "" }
    )
}

// ── Universal Export (Markdown / JSON / HTML) ────────────────────────────

pub fn export_markdown(items: &[Item], title: &str, engine: &str, model: &str) -> String {
    let mut out = format!("# {title}\n\n- **Engine:** {engine}\n- **Model:** {model}\n\n---\n\n");
    for item in items {
        match &item.kind {
            ItemKind::User { text, .. } => {
                out.push_str(&format!("## User\n\n{text}\n\n"));
            }
            ItemKind::Assistant { text, .. } => {
                out.push_str(&format!("## Assistant\n\n{text}\n\n"));
            }
            ItemKind::Tool { name, input, outcome, .. } => {
                let (output, is_error) = match outcome {
                    Some((o, err)) => (Some(o.as_str()), *err),
                    None => (None, false),
                };
                let status = if is_error { "error" } else { "ok" };
                out.push_str(&format!("### Tool: `{name}` ({status})\n\n```json\n{input}\n```\n\n"));
                if let Some(o) = output.filter(|s| !s.trim().is_empty()) {
                    let preview: String = o.chars().take(1500).collect();
                    out.push_str(&format!("```\n{preview}\n```\n\n"));
                }
            }
            ItemKind::Notice { text, .. } => {
                out.push_str(&format!("> {text}\n\n"));
            }
            _ => {}
        }
    }
    out
}

pub fn export_json(items: &[Item], title: &str, engine: &str, model: &str) -> String {
    let messages: Vec<Value> = items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::User { text, at, .. } => Some(json!({ "role": "user", "text": text, "at": at })),
            ItemKind::Assistant { text, .. } => Some(json!({ "role": "assistant", "text": text })),
            ItemKind::Tool { name, input, outcome, .. } => Some(json!({
                "role": "tool",
                "name": name,
                "input": input,
                "output": outcome.as_ref().map(|(o, _)| o.as_str()),
                "isError": outcome.as_ref().is_some_and(|(_, err)| *err),
            })),
            ItemKind::Notice { text, is_error } => Some(json!({ "role": "notice", "text": text, "isError": is_error })),
            _ => None,
        })
        .collect();
    serde_json::to_string_pretty(&json!({
        "title": title,
        "engine": engine,
        "model": model,
        "messages": messages,
    }))
    .unwrap_or_else(|_| "{}".into())
}

pub fn export_html(items: &[Item], title: &str, engine: &str, model: &str) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let mut body = String::new();
    for item in items {
        match &item.kind {
            ItemKind::User { text, .. } => {
                body.push_str(&format!("<section class=\"msg user\"><h3>User</h3><pre>{}</pre></section>", esc(text)));
            }
            ItemKind::Assistant { text, .. } => {
                body.push_str(&format!("<section class=\"msg assistant\"><h3>Assistant</h3><pre>{}</pre></section>", esc(text)));
            }
            ItemKind::Tool { name, outcome, .. } => {
                let is_error = outcome.as_ref().is_some_and(|(_, err)| *err);
                let cls = if is_error { "tool err" } else { "tool" };
                body.push_str(&format!("<div class=\"{cls}\">Tool: <code>{}</code></div>", esc(name)));
            }
            _ => {}
        }
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
         <style>body{{font-family:-apple-system,BlinkMacSystemFont,sans-serif;max-width:860px;margin:28px auto;padding:0 16px;background:#111318;color:#e6e8ee;}}\
         .meta{{color:#8e96a6;font-size:13px;margin-bottom:20px;}}.msg{{padding:14px 16px;border-radius:10px;margin-bottom:12px;}}\
         .user{{background:#1c2433;}}.assistant{{background:#171a22;border:1px solid #262b36;}}\
         pre{{white-space:pre-wrap;font-family:inherit;margin:6px 0 0;}}.tool{{font-size:12px;color:#9aa4b5;margin:6px 0;}}.tool.err{{color:#f08080;}}</style></head>\
         <body><h1>{}</h1><div class=\"meta\">Engine: {} · Model: {}</div>{}</body></html>",
        esc(title),
        esc(title),
        esc(engine),
        esc(model),
        body
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_jsonl_and_exports_md_json_html() {
        let dir = std::env::temp_dir().join(format!("makelar-search-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sess-1.jsonl");
        fs::write(
            &file,
            "{\"type\":\"user\",\"sessionId\":\"sess-1\",\"engine\":\"codex\",\"text\":\"Fix the database pool timeout\"}\n\
             {\"type\":\"assistant\",\"text\":\"Increased max connections to 32.\"}\n",
        )
        .unwrap();
        let hit = scan_jsonl_file("demo-repo", &file, &["database".into(), "32".into()]).unwrap();
        assert_eq!(hit.id, "sess-1");
        assert_eq!(hit.engine, "codex");
        assert!(hit.snippet.contains("database") || hit.snippet.contains("32"));
        assert!(scan_jsonl_file("demo-repo", &file, &["nonexistent".into()]).is_none());

        let items = vec![
            Item { id: "i1".into(), kind: ItemKind::User { text: "Hello".into(), images: vec![], at: 0.0, checkpoint: None } },
            Item { id: "i2".into(), kind: ItemKind::Assistant { text: "Hi there!".into(), streaming: false } },
        ];
        assert!(export_markdown(&items, "Test", "api", "deepseek").contains("## Assistant"));
        assert!(export_json(&items, "Test", "api", "deepseek").contains("\"engine\": \"api\""));
        assert!(export_html(&items, "Test", "api", "deepseek").contains("<h1>Test</h1>"));
        let _ = fs::remove_dir_all(&dir);
    }
}
