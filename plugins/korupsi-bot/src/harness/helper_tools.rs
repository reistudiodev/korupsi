//! Helper models: `decide` asks
//! a decision model typed questions and gets probabilities back (it can't
//! act), `extract` reads typed values out of text or an image (`null` where
//! the text doesn't say). Both use the fast model the group decider uses
//! (OpenRouter, when its key is saved) and otherwise the bot's own engine in
//! a hidden thread of its own; an image always goes to the bot's engine.

use std::sync::Arc;

use serde_json::{json, Value};

use super::{lock, Harness};
use agent_backends::keychain;

/// The fast model (also the group decider's): OpenRouter, when its key is saved.
pub(crate) fn fast_model() -> Option<(&'static str, String, &'static str)> {
    // Tests never reach the network, whatever key this computer has saved.
    if cfg!(test) {
        return None;
    }
    let key = keychain::get("openrouter").or_else(|| keychain::get("kbot-api:openrouter"))?;
    Some(("https://openrouter.ai/api/v1", key, "openai/gpt-4o-mini"))
}

pub const DECIDE_SYSTEM: &str = "You are a decision model. You answer questions about the state you are given; you cannot act and you never \
suggest actions. Reply with JSON only, no prose and no code fences: {\"answers\": [{\"question\": <the question>, \"answer\": <one of its \
options>, \"probabilities\": {<option>: <0..1>, ...}}]}. The probabilities of a question sum to 1.";

pub const EXTRACT_SYSTEM: &str = "You read typed values out of the material you are given. Reply with JSON only, no prose and no code \
fences: an object with exactly the requested fields. A value the material doesn't state is null; never guess, and don't compute long sums \
or table totals.";

/// The `decide` request: the state, and each question with its options
/// (yes/no when it has none).
pub fn decide_prompt(state: &str, questions: &[(String, Vec<String>)]) -> String {
    let qs: String = questions
        .iter()
        .map(|(q, opts)| {
            let opts = if opts.is_empty() { vec!["yes".to_string(), "no".to_string()] } else { opts.clone() };
            format!("- {q} Options: {}\n", opts.join(" | "))
        })
        .collect();
    format!("## State\n{}\n\n## Questions\n{qs}", state.trim())
}

/// The `extract` request: the fields wanted (name: what it is) and the material.
pub fn extract_prompt(fields: &serde_json::Map<String, Value>, material: &str) -> String {
    let wanted: String = fields.iter().map(|(k, v)| format!("- {k}: {}\n", v.as_str().unwrap_or("any value"))).collect();
    format!("## Fields\n{wanted}\n## Material\n{}", material.trim())
}

/// The JSON object in a model's reply (fences and prose around it dropped).
pub fn json_in(reply: &str) -> Option<Value> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    serde_json::from_str(reply.get(start..=end)?).ok()
}

pub const TITLE_SYSTEM: &str = "Write a concise thread title of at most 6 words summarizing the user's request and the assistant's reply. \
Reply with the title only: no quotes, no markdown, no trailing punctuation.";

const SUGGEST_SYSTEM: &str = "You predict the single next message a person will send to their AI assistant after its reply. \
Write it as the person would: first person, at most 15 words, one line, no quotes. If nothing natural follows, reply NONE.";

/// A suggested next message, kept when it is one short line (not NONE).
pub fn clean_suggestion(reply: &str) -> Option<String> {
    let line = reply.trim().trim_matches(['"', '\'', '`']).trim();
    let ok = !line.is_empty() && !line.eq_ignore_ascii_case("none") && !line.contains('\n') && line.chars().count() <= 120;
    ok.then(|| line.to_string())
}

/// Lines compared at most per side: past this the change is told in counts only.
const DIFF_MAX_LINES: usize = 4_000;
/// Unchanged lines shown around each change.
const DIFF_CONTEXT: usize = 1;
const DIFF_MAX_CHARS: usize = 12_000;

/// `what_changed`: what changed from
/// `before` to `after`, line by line: counts, then each change with a line
/// of context. Plain code, no model: the bot explains it in its own words.
pub fn what_changed(before: &str, after: &str) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    if a == b {
        return "No change: both versions are the same.".into();
    }
    if a.len() > DIFF_MAX_LINES || b.len() > DIFF_MAX_LINES {
        return format!(
            "Too long to compare line by line ({} → {} lines). They differ; compare a smaller part.",
            a.len(),
            b.len()
        );
    }
    // Longest common subsequence, then walk it into keep / remove / add.
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let mut ops: Vec<(char, &str)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            // The old line first, as diffs read.
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    let added = ops.iter().filter(|(k, _)| *k == '+').count();
    let removed = ops.iter().filter(|(k, _)| *k == '-').count();
    let kept = ops.len() - added - removed;
    let mut out = format!("{added} line(s) added, {removed} removed, {kept} unchanged.\n");
    let near = |idx: usize| ops[idx.saturating_sub(DIFF_CONTEXT)..(idx + DIFF_CONTEXT + 1).min(ops.len())].iter().any(|(k, _)| *k != ' ');
    let mut gap = false;
    for (idx, (kind, line)) in ops.iter().enumerate() {
        if *kind == ' ' && !near(idx) {
            gap = true;
            continue;
        }
        if gap {
            out.push_str("  …\n");
            gap = false;
        }
        out.push_str(&format!("{kind} {line}\n"));
        if out.len() > DIFF_MAX_CHARS {
            out.push_str("… (more changes cut; compare a smaller part)\n");
            break;
        }
    }
    out
}

impl Harness {
    /// After the first completed turn on a thread that wasn't manually renamed,
    /// asks the fast helper model (OpenRouter, when configured) for a concise
    /// ≤ 6-word title in the background. Falls back silently to `title_from`.
    pub(crate) fn maybe_generate_thread_title(self: &Arc<Self>, bot_id: &str) {
        let Some((base, key, model)) = fast_model() else {
            return;
        };
        let task = {
            let mut s = lock(&self.state);
            let Some(bot) = s.bot(bot_id).cloned() else {
                return;
            };
            let tid = bot.thread_id.clone();
            let Some(t) = bot.threads.iter().find(|t| t.id == tid) else {
                return;
            };
            if t.hidden || t.title_custom || t.title_ai_generated {
                return;
            }
            let Some(live) = s.live.get(bot_id) else {
                return;
            };
            let first_user = live
                .transcript
                .iter()
                .find(|e| e.kind == crate::store::transcript::EntryKind::User && !e.text.trim().is_empty())
                .map(|e| e.text.chars().take(400).collect::<String>());
            let first_asst = live
                .transcript
                .iter()
                .find(|e| e.kind == crate::store::transcript::EntryKind::Assistant && !e.text.trim().is_empty())
                .map(|e| e.text.chars().take(400).collect::<String>());
            let (Some(u), Some(a)) = (first_user, first_asst) else {
                return;
            };
            // Mark attempted so we don't fire on every subsequent turn.
            s.update_bot(bot_id, |b| {
                if let Some(th) = b.threads.iter_mut().find(|th| th.id == tid) {
                    th.title_ai_generated = true;
                }
            });
            (tid, u, a)
        };
        let (tid, user_msg, asst_msg) = task;
        let h = Arc::clone(self);
        let bid = bot_id.to_string();
        std::thread::spawn(move || {
            let prompt = format!("User: {user_msg}\n\nAssistant: {asst_msg}");
            if let Ok(raw) = agent_runtime::openai_compat::complete(base, Some(&key), model, TITLE_SYSTEM, &prompt, 32, 10_000) {
                let changed = {
                    let mut s = lock(&h.state);
                    let mut updated = false;
                    s.update_bot(&bid, |b| {
                        updated = crate::store::threads::apply_ai_title(b, &tid, &raw);
                    });
                    updated
                };
                if changed {
                    h.request_render();
                }
            }
        });
    }

    /// The fast model's answer, else the bot's own engine's (hidden thread).
    fn ask_helper(self: &Arc<Self>, caller: &str, system: &str, prompt: &str, max_tokens: u32, fast: bool) -> Result<Value, String> {
        if fast {
            if let Some((base, key, model)) = fast_model() {
                if let Some(v) = agent_runtime::openai_compat::complete(base, Some(&key), model, system, prompt, max_tokens, 20_000).ok().as_deref().and_then(json_in) {
                    return Ok(v);
                }
            }
        }
        let ask = format!("{system}\n\n{prompt}");
        let (_, reply) = self.run_parallel_thread_with(caller, "Helper", &ask, None, None, true)?;
        json_in(&reply).ok_or_else(|| format!("The helper didn't answer in JSON: {}", reply.chars().take(300).collect::<String>()))
    }

    /// Suggested reply (Settings → "Suggest my next message"): after a reply
    /// in `bot_id`'s chat, the person's likely next message.
    pub(crate) fn maybe_suggest_reply(self: &Arc<Self>, bot_id: &str, reply: &str) {
        let Some((base, key, model)) = fast_model() else { return };
        let (asked, seq) = {
            let s = lock(&self.state);
            if !s.config.suggest_replies {
                return;
            }
            let Some(live) = s.live.get(bot_id) else { return };
            let asked = live.transcript.iter().rev().find(|e| e.kind == crate::store::transcript::EntryKind::User).map(|e| e.text.chars().take(600).collect::<String>());
            (asked.unwrap_or_default(), live.turn_seq)
        };
        let prompt = format!("Person: {asked}\n\nAssistant: {}", reply.chars().take(1_500).collect::<String>());
        let (h, bot_id) = (Arc::clone(self), bot_id.to_string());
        std::thread::spawn(move || {
            let Some(text) = agent_runtime::openai_compat::complete(base, Some(&key), model, SUGGEST_SYSTEM, &prompt, 40, 6_000).ok().as_deref().and_then(clean_suggestion) else { return };
            let mut s = lock(&h.state);
            // Only while that reply is still the last thing said.
            if let Some(live) = s.live.get_mut(&bot_id).filter(|l| l.turn_seq == seq && !l.busy) {
                live.suggested_reply = Some(text);
                drop(s);
                h.render_now();
            }
        });
    }

    /// `what_changed`: two versions given as text (`before`/`after`) or files
    /// (`before_path`/`after_path`, relative to the bot's working folder).
    pub(crate) fn what_changed_tool(&self, caller: &str, args: &Value) -> Result<String, String> {
        let cwd = lock(&self.state).bot_cwd(caller);
        let side = |text_key: &str, path_key: &str| -> Result<String, String> {
            if let Some(t) = args[text_key].as_str() {
                return Ok(t.to_string());
            }
            let p = args[path_key].as_str().map(str::trim).filter(|p| !p.is_empty()).ok_or_else(|| format!("what_changed needs `{text_key}` or `{path_key}`."))?;
            let path = std::path::Path::new(p);
            let path = if path.is_absolute() { path.to_path_buf() } else { std::path::Path::new(&cwd).join(path) };
            std::fs::read_to_string(&path).map_err(|e| format!("Can't read {}: {e}", path.display()))
        };
        Ok(what_changed(&side("before", "before_path")?, &side("after", "after_path")?))
    }

    pub(crate) fn decide_tool(self: &Arc<Self>, caller: &str, args: &Value) -> Result<String, String> {
        let state = args["state"].as_str().unwrap_or_default();
        let questions: Vec<(String, Vec<String>)> = args["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|q| {
                let text = q["question"].as_str().or_else(|| q.as_str())?.trim().to_string();
                let opts = q["options"].as_array().into_iter().flatten().filter_map(|o| o.as_str().map(str::to_string)).collect();
                (!text.is_empty()).then_some((text, opts))
            })
            .collect();
        if state.trim().is_empty() || questions.is_empty() {
            return Err("decide requires `state` and at least one question in `questions`.".into());
        }
        let v = self.ask_helper(caller, DECIDE_SYSTEM, &decide_prompt(state, &questions), 400, true)?;
        serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
    }

    pub(crate) fn extract_tool(self: &Arc<Self>, caller: &str, args: &Value) -> Result<String, String> {
        let fields = args["fields"].as_object().filter(|f| !f.is_empty()).ok_or("extract requires `fields`: {name: what it is}.")?;
        let text = args["text"].as_str().unwrap_or_default();
        let image = args["image_path"].as_str().map(str::trim).filter(|p| !p.is_empty());
        let material = match image {
            // Only an engine can look at a file.
            Some(path) => {
                let cwd = lock(&self.state).bot_cwd(caller);
                let full = std::path::Path::new(&cwd).join(path);
                format!("Look at the image at `{}`. {text}", full.display())
            }
            None if text.trim().is_empty() => return Err("extract requires `text` or `image_path`.".into()),
            None => text.to_string(),
        };
        let v = self.ask_helper(caller, EXTRACT_SYSTEM, &extract_prompt(fields, &material), 800, image.is_none())?;
        // Exactly the fields asked for; a missing one is null.
        let out: serde_json::Map<String, Value> = fields.keys().map(|k| (k.clone(), v.get(k).cloned().unwrap_or(Value::Null))).collect();
        serde_json::to_string_pretty(&json!(out)).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_name_every_question_and_field_and_json_is_found_in_prose() {
        let p = decide_prompt("Build failed twice.", &[("Retry?".into(), vec![]), ("Who fixes it?".into(), vec!["Bolt".into(), "Ada".into()])]);
        assert!(p.contains("Retry? Options: yes | no") && p.contains("Who fixes it? Options: Bolt | Ada") && p.contains("Build failed twice."));
        let mut f = serde_json::Map::new();
        f.insert("invoice_total".into(), json!("number, in the invoice's currency"));
        assert!(extract_prompt(&f, "Total: 12.50 EUR").contains("- invoice_total: number"));
        assert_eq!(json_in("Sure:\n```json\n{\"a\": 1}\n```"), Some(json!({"a": 1})));
        assert_eq!(json_in("no json here"), None);
    }
}

#[cfg(test)]
mod what_changed_tests {
    use super::{clean_suggestion, what_changed};

    #[test]
    fn a_suggestion_is_one_short_line() {
        assert_eq!(clean_suggestion(" \"Can you make it shorter?\" ").as_deref(), Some("Can you make it shorter?"));
        assert_eq!(clean_suggestion("NONE"), None);
        assert_eq!(clean_suggestion("a\nb"), None);
    }

    #[test]
    fn changes_come_with_counts_and_a_line_of_context() {
        let before = "title\nintro\nprice: 10\nfooter\na\nb\nc\nend";
        let after = "title\nintro\nprice: 12\nfooter\na\nb\nc\nend\nnew line";
        let out = what_changed(before, after);
        assert!(out.starts_with("2 line(s) added, 1 removed, 7 unchanged."), "{out}");
        assert!(out.contains("- price: 10\n+ price: 12"), "{out}");
        assert!(out.contains("  intro\n") && out.contains("  footer\n"), "context around the change: {out}");
        assert!(out.contains("  …\n"), "unchanged runs fold: {out}");
        assert!(out.ends_with("+ new line\n"), "{out}");
    }

    #[test]
    fn same_text_is_no_change() {
        assert_eq!(what_changed("a\nb", "a\nb"), "No change: both versions are the same.");
    }
}
