//! Full Memory Architecture:
//! - Strict **200-line / 24 KiB** inline budget (`MAX_MEMORY_LINES`, `MAX_MEMORY_BYTES`) + gauge
//! - Atomic auto-archive of oldest dated/expired bullets into `bots/<id>/memory/archive.md`
//!   while keeping undated manual notes, headings, and safety facts intact
//! - Automatic secret & credential redaction (`«redacted N chars»`) before disk write (`0600`)
//! - `· until YYYY-MM-DD` expiry filtering, `memory/<topic>.md` index, `memory/log/YYYY-MM-DD.md`
//!   daily log, `memory/threads/<tid>.md` per-thread notes, pre-turn Recall, Dream upkeep,
//!   and shared `team-memory.md`.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone};

use crate::store::roster::{self, BotConfig};
use crate::store::threads;
use crate::store::{atomic_write, sanitize_slug, Store};

pub const MAX_MEMORY_LINES: usize = 200;
pub const MAX_MEMORY_BYTES: usize = 24 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryGaugeLevel {
    Normal,
    Warning,
    Truncated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryGauge {
    pub lines: usize,
    pub max_lines: usize,
    pub bytes: usize,
    pub max_bytes: usize,
    pub level: MemoryGaugeLevel,
}

impl MemoryGauge {
    pub fn label(&self) -> String {
        let kb = self.bytes as f64 / 1024.0;
        let suffix = match self.level {
            MemoryGaugeLevel::Normal => "",
            MemoryGaugeLevel::Warning => " · ≥80% full",
            MemoryGaugeLevel::Truncated => " · Truncated over budget",
        };
        format!(
            "{}/{} lines · {:.1}/24.0 KB{}",
            self.lines, self.max_lines, kb, suffix
        )
    }

    pub fn color(&self) -> &'static str {
        match self.level {
            MemoryGaugeLevel::Normal => "secondary",
            MemoryGaugeLevel::Warning => "orange",
            MemoryGaugeLevel::Truncated => "red",
        }
    }
}

pub fn gauge_for(raw: &str) -> MemoryGauge {
    let lines = raw.lines().count();
    let bytes = raw.len();
    let level = if lines > MAX_MEMORY_LINES || bytes > MAX_MEMORY_BYTES {
        MemoryGaugeLevel::Truncated
    } else if lines * 5 >= MAX_MEMORY_LINES * 4 || bytes * 5 >= MAX_MEMORY_BYTES * 4 {
        MemoryGaugeLevel::Warning
    } else {
        MemoryGaugeLevel::Normal
    };
    MemoryGauge {
        lines,
        max_lines: MAX_MEMORY_LINES,
        bytes,
        max_bytes: MAX_MEMORY_BYTES,
        level,
    }
}

pub fn today_ymd(ts: u64) -> String {
    Local
        .timestamp_opt(ts as i64, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".into())
}

/// Scans `raw` for API keys, bearer tokens, `password:`/`secret:` assignments,
/// and PEM private key blocks, replacing secrets with `«redacted N chars»`.
pub fn redact_memory_secrets(raw: &str) -> (String, usize) {
    let mut text = raw.to_string();
    let mut redactions = 0usize;

    // 1. PEM private key blocks across multiple lines.
    while let Some(start) = text.find("-----BEGIN ") {
        let header_end = text[start..].find("PRIVATE KEY-----");
        if header_end.is_none() {
            break;
        }
        if let Some(end_rel) = text[start..].find("-----END ") {
            let tail = &text[start + end_rel..];
            let block_len = tail
                .find("-----")
                .and_then(|i| tail[i + 5..].find("-----").map(|j| end_rel + i + 5 + j + 5))
                .unwrap_or(text.len() - start);
            let secret_chars = text[start..start + block_len].chars().count();
            text.replace_range(start..start + block_len, &format!("«redacted {secret_chars} chars»"));
            redactions += 1;
        } else {
            let secret_chars = text[start..].chars().count();
            text.replace_range(start.., &format!("«redacted {secret_chars} chars»"));
            redactions += 1;
            break;
        }
    }

    // 2. Line-by-line token & credential assignment redaction.
    let mut out_lines = Vec::new();
    for line in text.lines() {
        let (clean, count) = redact_line_tokens(line);
        redactions += count;
        out_lines.push(clean);
    }
    let mut out = out_lines.join("\n");
    if raw.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    (out, redactions)
}

fn redact_line_tokens(line: &str) -> (String, usize) {
    let mut count = 0usize;
    let mut work = line.to_string();
    loop {
        let lc = work.to_ascii_lowercase();
        let mut changed = false;
        for kw in ["password:", "passwd:", "secret:", "api_key:", "apikey:", "api_key=", "secret=", "password=", "bearer "] {
            if let Some(pos) = lc.find(kw) {
                let val_start = pos + kw.len();
                let rest = &work[val_start..];
                let trimmed_ws = rest.len() - rest.trim_start().len();
                let secret_part = rest.trim_start();
                let secret_token = secret_part
                    .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | ')'))
                    .next()
                    .unwrap_or("");
                if secret_token.len() >= 6 && !secret_token.starts_with('«') {
                    let tok_start = val_start + trimmed_ws;
                    let tok_end = tok_start + secret_token.len();
                    let mut replaced = String::with_capacity(work.len());
                    replaced.push_str(&work[..tok_start]);
                    replaced.push_str(&format!("«redacted {} chars»", secret_token.chars().count()));
                    replaced.push_str(&work[tok_end..]);
                    work = replaced;
                    count += 1;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let prefixes = [
        "sk-ant-",
        "sk-proj-",
        "sk-live-",
        "sk-",
        "xai-",
        "AIza",
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "ak_",
    ];
    let mut out = String::with_capacity(work.len());
    let mut idx = 0usize;
    while idx < work.len() {
        let rest = &work[idx..];
        let matched = prefixes.iter().find_map(|p| {
            if rest.starts_with(p) {
                let tok: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                    .collect();
                if tok.len() >= p.len() + 8 {
                    return Some(tok);
                }
            }
            None
        });
        if let Some(tok) = matched {
            out.push_str(&format!("«redacted {} chars»", tok.chars().count()));
            idx += tok.len();
            count += 1;
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }
    (out, count)
}

/// Checks whether a memory line ends with `· until YYYY-MM-DD` (or `until YYYY-MM-DD`)
/// whose date is strictly earlier than `today_ymd`.
pub fn is_line_expired(line: &str, today_ymd: &str) -> bool {
    let trimmed = line.trim();
    let lc = trimmed.to_ascii_lowercase();
    let Some(idx) = lc.rfind("until ") else {
        return false;
    };
    let date_part = trimmed[idx + "until ".len()..].trim().trim_end_matches('.');
    if date_part.len() == 10
        && date_part.as_bytes().get(4) == Some(&b'-')
        && date_part.as_bytes().get(7) == Some(&b'-')
        && date_part.chars().all(|c| c.is_ascii_digit() || c == '-')
    {
        date_part < today_ymd
    } else {
        false
    }
}

fn is_protected_manual_or_safety_line(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return true;
    }
    let lc = t.to_ascii_lowercase();
    if lc.contains("[safety]") || lc.starts_with("important:") || lc.starts_with("never ") {
        return true;
    }
    // Only dated bullets (`- [YYYY-...]` or `- [17...` epoch) are auto-archivable!
    !is_dated_bullet(t)
}

fn is_dated_bullet(trimmed: &str) -> bool {
    let Some(after) = trimmed.strip_prefix("- [").or_else(|| trimmed.strip_prefix("* [")) else {
        return false;
    };
    let Some(close) = after.find(']') else {
        return false;
    };
    let stamp = &after[..close];
    stamp.len() >= 8 && stamp.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | ':' | 'T' | 'Z' | ' '))
}

/// Filters out expired `· until YYYY-MM-DD` lines and returns at most the first
/// `MAX_MEMORY_LINES` (200) and `MAX_MEMORY_BYTES` (24 KiB) for prompt injection.
pub fn filter_active_memory(raw: &str, today_ymd: &str) -> (String, bool) {
    let mut out = String::new();
    let mut kept_lines = 0usize;
    let mut truncated = false;
    for line in raw.lines() {
        if is_line_expired(line, today_ymd) {
            continue;
        }
        let needed = line.len() + usize::from(!out.is_empty());
        if kept_lines >= MAX_MEMORY_LINES || out.len() + needed > MAX_MEMORY_BYTES {
            truncated = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        kept_lines += 1;
    }
    (out, truncated)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryWriteReport {
    pub redacted_secrets: usize,
    pub archived_lines: usize,
}

pub fn memory_dir(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("memory")
}

pub fn archive_path(store: &Store, bot_id: &str) -> PathBuf {
    memory_dir(store, bot_id).join("archive.md")
}

pub fn daily_log_path(store: &Store, bot_id: &str, ymd: &str) -> PathBuf {
    memory_dir(store, bot_id).join("log").join(format!("{ymd}.md"))
}

pub fn thread_memory_path(store: &Store, bot_id: &str, thread_id: &str) -> PathBuf {
    memory_dir(store, bot_id).join("threads").join(format!("{}.md", sanitize_slug(thread_id)))
}

pub fn team_memory_path(store: &Store) -> PathBuf {
    store.root().join("team-memory.md")
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn append_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
    writeln!(file, "{}", text.trim_end()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Writes `new_raw` to `MEMORY.md` (`0600`) after redacting secrets and atomically
/// moving expired or oldest dated bullets to `memory/archive.md` whenever the
/// 200-line / 24 KiB cap is exceeded. Undated manual lines and safety facts are never moved.
pub fn update_memory_bounded(store: &Store, bot_id: &str, new_raw: &str, ymd: &str) -> Result<MemoryWriteReport, String> {
    let (redacted, redacted_secrets) = redact_memory_secrets(new_raw);
    let mut lines: Vec<String> = redacted.lines().map(str::to_string).collect();
    let mut to_archive: Vec<String> = Vec::new();

    // First sweep any already-expired lines when over budget (or during bounded write).
    let over_budget = |ls: &[String]| -> bool {
        let total_bytes: usize = ls.iter().map(|l| l.len() + 1).sum();
        ls.len() > MAX_MEMORY_LINES || total_bytes > MAX_MEMORY_BYTES
    };

    if over_budget(&lines) {
        let mut i = 0;
        while i < lines.len() && over_budget(&lines) {
            if is_line_expired(&lines[i], ymd) && !is_protected_manual_or_safety_line(&lines[i]) {
                to_archive.push(lines.remove(i));
            } else {
                i += 1;
            }
        }
        // Next move oldest dated bullets in chronological order until within budget.
        let mut j = 0;
        while j < lines.len() && over_budget(&lines) {
            if !is_protected_manual_or_safety_line(&lines[j]) {
                to_archive.push(lines.remove(j));
            } else {
                j += 1;
            }
        }
    }

    let archived_lines = to_archive.len();
    if !to_archive.is_empty() {
        let arch = archive_path(store, bot_id);
        let block = to_archive.join("\n");
        append_private(&arch, &block)?;
    }

    let mut final_body = lines.join("\n");
    if !final_body.ends_with('\n') {
        final_body.push('\n');
    }
    write_private(&roster::memory_path(store, bot_id), final_body.as_bytes())?;

    if archived_lines > 0 {
        let _ = append_daily_log(store, bot_id, ymd, &format!("Auto-archived {archived_lines} older/expired memory bullet(s) to `archive.md`."));
    }
    Ok(MemoryWriteReport { redacted_secrets, archived_lines })
}

/// Appends a note with `scope` (`"everywhere"` → `MEMORY.md`, `"this_thread"` → `memory/threads/<tid>.md`).
pub fn append_memory_scoped(
    store: &Store,
    bot: &BotConfig,
    scope: &str,
    note: &str,
    until_ymd: Option<&str>,
    ymd: &str,
) -> Result<String, String> {
    let clean = note.trim();
    if clean.is_empty() {
        return Ok("Nothing to append.".into());
    }
    let (redacted_note, red_cnt) = redact_memory_secrets(clean);
    let note_clean = redacted_note.trim();
    let suffix = until_ymd
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(|d| format!(" · until {d}"))
        .unwrap_or_default();
    let bullet = format!("- [{ymd}] {note_clean}{suffix}");

    let is_non_main_thread = scope.eq_ignore_ascii_case("this_thread")
        && bot.thread_id != threads::main_thread_id(bot);
    if is_non_main_thread {
        let p = thread_memory_path(store, &bot.id, &bot.thread_id);
        append_private(&p, &bullet)?;
        let _ = append_daily_log(store, &bot.id, ymd, &format!("Saved thread note ({}): {note_clean}", bot.thread_id));
        return Ok(format!(
            "Saved to thread notes (`memory/threads/{}.md`){}.",
            bot.thread_id,
            if red_cnt > 0 { " (secrets redacted)" } else { "" }
        ));
    }

    let existing = roster::read_memory(store, &bot.id);
    let combined = if existing.trim().is_empty() {
        format!("# Memory\n\n{bullet}\n")
    } else if existing.ends_with('\n') {
        format!("{existing}{bullet}\n")
    } else {
        format!("{existing}\n{bullet}\n")
    };
    let report = update_memory_bounded(store, &bot.id, &combined, ymd)?;
    let _ = append_daily_log(store, &bot.id, ymd, &format!("Saved memory: {note_clean}"));
    let mut extras = Vec::new();
    if report.redacted_secrets + red_cnt > 0 {
        extras.push("secrets redacted".to_string());
    }
    if report.archived_lines > 0 {
        extras.push(format!("{} older bullet(s) archived", report.archived_lines));
    }
    let extra_str = if extras.is_empty() { String::new() } else { format!(" ({})", extras.join(", ")) };
    Ok(format!("Saved to MEMORY.md{extra_str}."))
}

pub fn append_daily_log(store: &Store, bot_id: &str, ymd: &str, line: &str) -> Result<(), String> {
    let (clean, _) = redact_memory_secrets(line);
    append_private(&daily_log_path(store, bot_id, ymd), &format!("- {}", clean.trim()))
}

pub fn read_thread_memory(store: &Store, bot_id: &str, thread_id: &str) -> String {
    fs::read_to_string(thread_memory_path(store, bot_id, thread_id)).unwrap_or_default()
}

pub fn list_topics(store: &Store, bot_id: &str) -> Vec<(String, PathBuf)> {
    let dir = memory_dir(store, bot_id);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md") {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if stem != "archive" && !stem.is_empty() {
                out.push((stem.to_string(), p));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn write_topic(store: &Store, bot_id: &str, topic: &str, content: &str) -> Result<PathBuf, String> {
    let slug = sanitize_slug(topic);
    if slug.is_empty() || slug == "archive" {
        return Err("Invalid topic name.".into());
    }
    let (clean, _) = redact_memory_secrets(content);
    let path = memory_dir(store, bot_id).join(format!("{slug}.md"));
    write_private(&path, clean.as_bytes())?;
    Ok(path)
}

pub fn read_team_memory(store: &Store) -> String {
    fs::read_to_string(team_memory_path(store)).unwrap_or_default()
}

pub fn write_team_memory(store: &Store, content: &str) -> Result<usize, String> {
    let (clean, red_cnt) = redact_memory_secrets(content);
    write_private(&team_memory_path(store), clean.as_bytes())?;
    Ok(red_cnt)
}

/// How many days of the daily journal (`memory/log/`) Recall looks through.
pub const RECALL_LOG_DAYS: u64 = 14;

/// `MEMORY.md` with the one place `find` appears replaced by `replace`
/// (`memory_update`); an empty `replace` removes it, and a bullet or line
/// left empty goes with it. Errors when `find` isn't there exactly once.
pub fn edit_memory_text(raw: &str, find: &str, replace: &str) -> Result<String, String> {
    let find = find.trim();
    if find.is_empty() {
        return Err("Give `find`: the exact text to change, copied from memory_read.".into());
    }
    match raw.matches(find).count() {
        0 => return Err("That text isn't in MEMORY.md; read it with memory_read and copy the exact words.".into()),
        1 => {}
        n => return Err(format!("That text is in MEMORY.md {n} times; give more of it so it names one place.")),
    }
    let (clean, _) = redact_memory_secrets(replace.trim());
    if !clean.is_empty() || find.contains('\n') {
        return Ok(raw.replacen(find, &clean, 1));
    }
    // Removing: the line it was on goes when nothing but its bullet (and
    // date) is left.
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines() {
        if !line.contains(find) {
            out.push(line.to_string());
            continue;
        }
        let mut rest = line.replacen(find, "", 1);
        // The gap it leaves: no double space, no space before punctuation.
        while rest.contains("  ") {
            rest = rest.replace("  ", " ");
        }
        for p in [".", ",", ";", ":", "!", "?"] {
            rest = rest.replace(&format!(" {p}"), p);
        }
        if !is_bare_bullet(&rest) {
            out.push(rest.trim_end().to_string());
        }
    }
    let mut text = out.join("\n");
    if raw.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

/// A line with nothing left but a bullet marker, a checkbox or a `[date]`.
fn is_bare_bullet(line: &str) -> bool {
    let t = line.trim().trim_start_matches(['-', '*']).trim();
    let t = t.strip_prefix("[ ]").or_else(|| t.strip_prefix("[x]")).unwrap_or(t).trim();
    let t = t.strip_prefix('[').and_then(|r| r.split_once(']')).filter(|(d, _)| d.chars().all(|c| c.is_ascii_digit() || c == '-')).map_or(t, |(_, r)| r).trim();
    t.is_empty()
}

/// Pre-turn keyword Recall across `memory/archive.md`, `memory/<topic>.md`
/// and the last [`RECALL_LOG_DAYS`] days of the journal.
pub fn recall_relevant_memories(store: &Store, bot_id: &str, query: &str, limit: usize) -> Vec<String> {
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.chars().count() >= 4)
        .take(10)
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut candidates: Vec<(usize, String)> = Vec::new();
    let mut files = vec![archive_path(store, bot_id)];
    files.extend(list_topics(store, bot_id).into_iter().map(|(_, p)| p));
    let now = crate::store::now_secs();
    files.extend((0..RECALL_LOG_DAYS).map(|d| daily_log_path(store, bot_id, &today_ymd(now.saturating_sub(d * 86_400)))));

    for path in files {
        let Ok(raw) = fs::read_to_string(&path) else { continue };
        let label = path.file_stem().and_then(|s| s.to_str()).unwrap_or("memory");
        for line in raw.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let lc = line.to_ascii_lowercase();
            let hits = terms.iter().filter(|t| lc.contains(t.as_str())).count();
            if hits > 0 {
                candidates.push((hits, format!("[{label}] {line}")));
            }
        }
    }
    candidates.sort_by_key(|b| std::cmp::Reverse(b.0));
    candidates.into_iter().take(limit).map(|(_, s)| s).collect()
}

/// Background **Dream** upkeep: deduplicates identical bullets in `MEMORY.md`,
/// moves expired `· until YYYY-MM-DD` bullets into `archive.md`, and logs a tidy note.
pub fn dream_upkeep(store: &Store, bot_id: &str, ymd: &str) -> Result<(usize, usize), String> {
    let raw = roster::read_memory(store, bot_id);
    if raw.trim().is_empty() {
        return Ok((0, 0));
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut kept = Vec::new();
    let mut expired_to_archive = Vec::new();
    let mut deduped = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && is_line_expired(trimmed, ymd) && !is_protected_manual_or_safety_line(trimmed) {
            expired_to_archive.push(line.to_string());
            continue;
        }
        if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
            let norm = trimmed.to_ascii_lowercase();
            if !seen.insert(norm) {
                deduped += 1;
                continue;
            }
        }
        kept.push(line.to_string());
    }
    let expired_cnt = expired_to_archive.len();
    if !expired_to_archive.is_empty() {
        append_private(&archive_path(store, bot_id), &expired_to_archive.join("\n"))?;
    }
    if deduped > 0 || expired_cnt > 0 {
        let mut updated = kept.join("\n");
        if !updated.ends_with('\n') {
            updated.push('\n');
        }
        let _ = update_memory_bounded(store, bot_id, &updated, ymd)?;
        let _ = append_daily_log(
            store,
            bot_id,
            ymd,
            &format!("Dream upkeep: deduplicated {deduped} bullet(s), archived {expired_cnt} expired bullet(s)."),
        );
    }
    Ok((deduped, expired_cnt))
}

/// Merges concurrent bot memory additions into a user edit so saving the
/// Profile memory editor never silently overwrites lines the bot appended
/// while the editor was open.
pub fn merge_concurrent_memory_edit(base: &str, current: &str, edited: &str) -> (String, usize) {
    if current == base {
        return (edited.to_string(), 0);
    }
    let base_lines: std::collections::HashSet<&str> = base.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let edited_lines: std::collections::HashSet<&str> = edited.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let mut added: Vec<&str> = Vec::new();
    for line in current.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !base_lines.contains(trimmed) && !edited_lines.contains(trimmed) {
            added.push(line);
        }
    }
    if added.is_empty() {
        return (edited.to_string(), 0);
    }
    let count = added.len();
    let mut merged = edited.trim_end().to_string();
    if !merged.is_empty() {
        merged.push('\n');
    }
    merged.push_str(&added.join("\n"));
    merged.push('\n');
    (merged, count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::now_secs;

    #[test]
    fn budget_200_lines_auto_archives_dated_entries_and_preserves_manual_notes() {
        let dir = std::env::temp_dir().join(format!("kbot-mem-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let bot_id = "chief-of-staff";

        let mut lines = vec![
            "# Chief Memory".to_string(),
            "Manual human rule: always run cargo clippy before merging.".to_string(),
            "[safety] NEVER push directly to production.".to_string(),
            "- [2025-01-01] Temporary freeze · until 2025-02-01".to_string(),
        ];
        for i in 1..=205 {
            lines.push(format!("- [2026-03-{:02}] Learned fact number {i} about deployment pipeline", (i % 28) + 1));
        }
        let oversized = lines.join("\n");
        let report = update_memory_bounded(&store, bot_id, &oversized, "2026-06-01").unwrap();
        assert!(report.archived_lines >= 9, "expected overflow lines archived, got {}", report.archived_lines);

        let saved_mem = roster::read_memory(&store, bot_id);
        let g = gauge_for(&saved_mem);
        assert!(g.lines <= MAX_MEMORY_LINES && g.bytes <= MAX_MEMORY_BYTES);
        assert!(saved_mem.contains("Manual human rule: always run cargo clippy"));
        assert!(saved_mem.contains("[safety] NEVER push directly to production."));
        assert!(!saved_mem.contains("Temporary freeze"), "expired entry moved to archive");

        let archived = fs::read_to_string(archive_path(&store, bot_id)).unwrap();
        assert!(archived.contains("Temporary freeze"));
        assert!(archived.contains("Learned fact number 1 "));

        // Pre-turn Recall finds archived facts!
        let recalled = recall_relevant_memories(&store, bot_id, "Temporary freeze pipeline", 5);
        assert!(!recalled.is_empty());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn secret_redaction_strips_api_keys_passwords_and_pem_blocks() {
        let dir = std::env::temp_dir().join(format!("kbot-mem-sec-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();

        let dirty = "API token sk-ant-api03-1234567890abcdef and password: superSecretPass99\n-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA...\n-----END RSA PRIVATE KEY-----\n";
        let report = update_memory_bounded(&store, "chief-of-staff", dirty, "2026-06-01").unwrap();
        assert!(report.redacted_secrets >= 2);
        let on_disk = roster::read_memory(&store, "chief-of-staff");
        assert!(!on_disk.contains("sk-ant-api03"));
        assert!(!on_disk.contains("superSecretPass99"));
        assert!(!on_disk.contains("MIIEpAIBAAKCAQEA"));
        assert!(on_disk.contains("«redacted "));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn memory_update_changes_or_removes_one_place_only() {
        let raw = "# Memory\n\n- [2026-12-01] Deploys go out on Fridays.\n- Prefers Indonesian replies.\n";
        assert_eq!(
            edit_memory_text(raw, "Fridays", "Thursdays").unwrap(),
            "# Memory\n\n- [2026-12-01] Deploys go out on Thursdays.\n- Prefers Indonesian replies.\n"
        );
        // Removing a whole fact takes its bullet and date too.
        assert_eq!(edit_memory_text(raw, "Deploys go out on Fridays.", "").unwrap(), "# Memory\n\n- Prefers Indonesian replies.\n");
        // Removing part of a line keeps the rest of it.
        assert_eq!(edit_memory_text(raw, " replies", "").unwrap(), "# Memory\n\n- [2026-12-01] Deploys go out on Fridays.\n- Prefers Indonesian.\n");
        assert!(edit_memory_text(raw, "Mondays", "x").unwrap_err().contains("isn't in"));
        assert!(edit_memory_text(raw, "- ", "x").unwrap_err().contains("times; give more"));
        assert!(edit_memory_text(raw, "  ", "x").is_err());
        // A secret in the new text is redacted, as memory_append does.
        assert!(!edit_memory_text(raw, "Fridays", "Fridays; token sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789").unwrap().contains("sk-ant-api03"));
    }

    #[test]
    fn dream_upkeep_deduplicates_and_archives_expired_lines() {
        let dir = std::env::temp_dir().join(format!("kbot-dream-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let raw = "# Memory\n- [2026-05-01] Duplicate fact\n- [2026-05-01] Duplicate fact\n- [2026-04-01] Old promo · until 2026-05-01\n- [2026-05-02] Active promo · until 2029-12-31\n";
        roster::write_memory(&store, "chief-of-staff", raw).unwrap();
        let (deduped, expired) = dream_upkeep(&store, "chief-of-staff", "2026-06-01").unwrap();
        assert_eq!(deduped, 1);
        assert_eq!(expired, 1);
        let after = roster::read_memory(&store, "chief-of-staff");
        assert!(!after.contains("Old promo"));
        assert!(after.contains("Active promo"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_concurrent_memory_edit_preserves_bot_additions() {
        let base = "# Memory\n- Rule A\n";
        let current = "# Memory\n- Rule A\n- [2026-12-03] Bot learned fact B\n";
        let edited = "# Memory\n- Rule A (refined)\n- User added C\n";

        let (merged, count) = merge_concurrent_memory_edit(base, current, edited);
        assert_eq!(count, 1);
        assert!(merged.contains("- Rule A (refined)"));
        assert!(merged.contains("- User added C"));
        assert!(merged.contains("- [2026-12-03] Bot learned fact B"));

        // When disk did not change since open, user edit passes through untouched.
        let (same, zero) = merge_concurrent_memory_edit(base, base, edited);
        assert_eq!(zero, 0);
        assert_eq!(same, edited);
    }
}
