//! Sentinel: reads the bots' conversations (main, parked threads, routine
//! runs) and routine history without changing them, and groups failures into
//! issues ("Bash · exit 127: command not found ×7 · Ada, Bolt").
//!
//! An issue holds a
//! normalized title and counts, never the raw error: paths, numbers, ids,
//! URLs, emails and quoted values are replaced before grouping, so "no layer
//! 12" and "no layer 104" are one issue. A failed shell command is grouped by
//! its error class rather than by what it printed. Plain code, no model calls.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use super::routines::{self, RunStatus};
use super::transcript::{EntryKind, TranscriptEntry};
use super::Store;

/// How far back a scan looks.
pub const WINDOW_SECS: u64 = 7 * 24 * 3600;
const TITLE_MAX: usize = 160;
/// Issues shown.
pub const MAX_ISSUES: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    /// `tool_error` (a tool returned an error), `turn_error` (the turn itself
    /// failed), or `routine_failed`.
    pub kind: &'static str,
    /// The tool, when the failure came from one.
    pub tool: Option<String>,
    pub title: String,
    pub count: usize,
    pub bots: BTreeSet<String>,
    pub first_secs: u64,
    pub last_secs: u64,
    pub severity: Severity,
}

/// One word of an error, as it groups.
fn normalize_word(w: &str) -> String {
    let core = w.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '.' | '(' | ')' | '[' | ']' | '{' | '}'));
    if core.is_empty() {
        return w.to_string();
    }
    let lower = core.to_ascii_lowercase();
    let replaced = if lower.starts_with("http://") || lower.starts_with("https://") {
        Some("<url>")
    } else if core.contains('@') && core.contains('.') {
        Some("<email>")
    } else if (core.starts_with('\'') && core.ends_with('\'') && core.len() > 1) || (core.starts_with('"') && core.ends_with('"') && core.len() > 1) || (core.starts_with('`') && core.ends_with('`') && core.len() > 1) {
        Some("<q>")
    } else if core.contains('/') || core.contains('\\') || core.starts_with('~') {
        Some("<path>")
    } else if core.chars().any(|c| c.is_ascii_digit()) && core.chars().all(|c| c.is_ascii_hexdigit() || matches!(c, '-' | '.' | '_' | 'x' | 'X')) {
        Some("<n>")
    } else {
        None
    };
    match replaced {
        Some(r) => w.replace(core, r),
        None => w.to_string(),
    }
}

/// An error's first meaningful line with the specifics replaced.
pub fn normalize(error: &str) -> String {
    let line = error
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("Exit code") && !l.starts_with("<"))
        .or_else(|| error.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("");
    let words: Vec<String> = line.split_whitespace().map(normalize_word).collect();
    let mut out = words.join(" ");
    if out.chars().count() > TITLE_MAX {
        out = out.chars().take(TITLE_MAX - 1).collect::<String>() + "…";
    }
    out
}

/// A failed shell command, by exit code and kind of error.
pub fn shell_class(output: &str) -> String {
    let lower = output.to_ascii_lowercase();
    let class = [
        ("timed out", "timed out"),
        ("timeout", "timed out"),
        ("command not found", "command not found"),
        ("not recognized as", "command not found"),
        ("syntax error", "syntax error"),
        ("no such file", "no such file"),
        ("cannot find", "no such file"),
        ("permission denied", "permission denied"),
        ("operation not permitted", "permission denied"),
        ("connection refused", "connection refused"),
        ("could not resolve", "network error"),
        ("network", "network error"),
        ("out of memory", "out of memory"),
        ("killed", "killed"),
        ("error[e", "compile error"),
        ("test result: failed", "tests failed"),
        ("failed", "failed"),
    ]
    .iter()
    .find(|(needle, _)| lower.contains(needle))
    .map(|(_, c)| *c);
    if class == Some("timed out") {
        return "timed out".into();
    }
    let code = lower
        .split("exit code")
        .nth(1)
        .and_then(|rest| rest.trim_start_matches([' ', ':']).split(|c: char| !c.is_ascii_digit()).next().filter(|d| !d.is_empty()).map(str::to_string));
    match (code, class) {
        (Some(c), Some(k)) => format!("exit {c}: {k}"),
        (Some(c), None) => format!("exit {c}"),
        (None, Some(k)) => k.to_string(),
        (None, None) => "error".into(),
    }
}

fn is_shell(tool: &str) -> bool {
    matches!(tool, "Bash" | "run_command" | "shell" | "exec_command" | "local_shell")
}

/// The last copy of each entry (entries are appended again as they change).
fn entries(path: &Path) -> Vec<TranscriptEntry> {
    let Ok(text) = fs::read_to_string(path) else { return Vec::new() };
    let mut by_id: HashMap<String, TranscriptEntry> = HashMap::new();
    let mut order = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if let Ok(e) = serde_json::from_str::<TranscriptEntry>(line) {
            if !by_id.contains_key(&e.id) {
                order.push(e.id.clone());
            }
            by_id.insert(e.id.clone(), e);
        }
    }
    order.into_iter().filter_map(|id| by_id.remove(&id)).collect()
}

fn conversation_files(store: &Store, bot_id: &str) -> Vec<std::path::PathBuf> {
    let dir = store.bot_dir(bot_id);
    let mut files = vec![dir.join("transcript.jsonl")];
    for sub in ["threads", "routine-runs"] {
        if let Ok(rd) = fs::read_dir(dir.join(sub)) {
            files.extend(rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")));
        }
    }
    files
}

#[derive(Default)]
struct Acc {
    kind: &'static str,
    tool: Option<String>,
    title: String,
    count: usize,
    bots: BTreeSet<String>,
    first: u64,
    last: u64,
}

/// Scans every bot in `bots` (`(id, name)`) for failures since `now - WINDOW_SECS`.
pub fn scan(store: &Store, bots: &[(String, String)], now: u64) -> Vec<Issue> {
    let since = now.saturating_sub(WINDOW_SECS);
    let mut groups: BTreeMap<String, Acc> = BTreeMap::new();
    let mut add = |kind: &'static str, tool: Option<&str>, title: String, bot: &str, at: u64| {
        let sig = format!("{kind}:{}:{title}", tool.unwrap_or(""));
        let acc = groups.entry(sig).or_insert_with(|| Acc { kind, tool: tool.map(str::to_string), title, first: at, ..Acc::default() });
        acc.count += 1;
        acc.bots.insert(bot.to_string());
        acc.first = acc.first.min(at);
        acc.last = acc.last.max(at);
    };
    for (bot_id, name) in bots {
        for file in conversation_files(store, bot_id) {
            for e in entries(&file).into_iter().filter(|e| e.is_error && e.timestamp_secs >= since) {
                match e.kind {
                    EntryKind::ToolCall => {
                        let tool = e.tool_name.clone().unwrap_or_else(|| "tool".into());
                        let out = e.tool_output.clone().unwrap_or_default();
                        let title = if is_shell(&tool) { shell_class(&out) } else { normalize(&out) };
                        add("tool_error", Some(&tool), title, name, e.timestamp_secs);
                    }
                    // A notice is the harness's own sentence: it may name a bot, so it is not a tool.
                    EntryKind::Notice => add("turn_error", None, normalize(&e.text), name, e.timestamp_secs),
                    _ => {}
                }
            }
        }
        for run in routines::load_runs(store, bot_id) {
            let at = run.finished_secs.unwrap_or(run.created_secs);
            if run.status == RunStatus::Failed && at >= since {
                let why = run.error.as_deref().map(normalize).unwrap_or_else(|| "failed".into());
                add("routine_failed", None, format!("{}: {why}", run.routine_name), name, at);
            }
        }
    }
    let mut issues: Vec<Issue> = groups
        .into_values()
        .map(|a| Issue {
            severity: if a.count >= 5 || a.bots.len() >= 2 || a.kind == "routine_failed" { Severity::High } else { Severity::Medium },
            kind: a.kind,
            tool: a.tool,
            title: if a.title.is_empty() { "error".into() } else { a.title },
            count: a.count,
            bots: a.bots,
            first_secs: a.first,
            last_secs: a.last,
        })
        .collect();
    issues.sort_by(|a, b| b.severity.cmp(&a.severity).then(b.count.cmp(&a.count)).then(b.last_secs.cmp(&a.last_secs)));
    issues
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::transcript::TranscriptEntry;

    #[test]
    fn specifics_are_replaced_so_alike_errors_group() {
        assert_eq!(normalize("no layer 12 in /tmp/a/b.json"), normalize("no layer 104 in /Users/x/c.json"));
        assert_eq!(normalize("fetch https://a.dev/x failed for bo@x.io"), "fetch <url> failed for <email>");
        assert_eq!(normalize("unknown key 'abc' at 0x1f"), "unknown key <q> at <n>");
    }

    #[test]
    fn a_shell_failure_groups_by_exit_code_and_class() {
        assert_eq!(shell_class("Exit code 127\nzsh: command not found: pnpm"), "exit 127: command not found");
        assert_eq!(shell_class("Exit code 143\nCommand timed out after 2m"), "timed out");
        assert_eq!(shell_class("cat: /nope: No such file or directory"), "no such file");
    }

    #[test]
    fn failures_across_bots_and_threads_become_issues() {
        let dir = std::env::temp_dir().join(format!("kbot-sentinel-{}-{}", std::process::id(), super::super::now_secs()));
        let store = Store::new(dir.clone());
        let now = super::super::now_secs();
        let fail = |id: &str, out: &str| {
            let mut e = TranscriptEntry::notice(id, "Run pnpm", true);
            e.kind = EntryKind::ToolCall;
            e.tool_name = Some("Bash".into());
            e.tool_output = Some(out.into());
            e.timestamp_secs = now;
            serde_json::to_string(&e).unwrap()
        };
        let write = |bot: &str, rel: &str, lines: &[String]| {
            let p = store.bot_dir(bot).join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, lines.join("\n")).unwrap();
        };
        // The same entry appended twice (as it changed) counts once.
        let first = fail("t1", "Exit code 127\ncommand not found: pnpm");
        write("ada", "transcript.jsonl", &[first.clone(), first]);
        write("ada", "threads/x.jsonl", &[fail("t2", "Exit code 127\ncommand not found: npx")]);
        write("bo", "transcript.jsonl", &[fail("t3", "Exit code 127\nzsh: command not found: pnpm")]);
        let bots = vec![("ada".to_string(), "Ada".to_string()), ("bo".to_string(), "Bo".to_string())];
        let issues = scan(&store, &bots, now);
        assert_eq!(issues.len(), 1, "{issues:?}");
        let i = &issues[0];
        assert_eq!((i.title.as_str(), i.count, i.bots.len(), &i.severity), ("exit 127: command not found", 3, 2, &Severity::High));
        let _ = fs::remove_dir_all(&dir);
    }
}
