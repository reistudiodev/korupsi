//! Context window estimation, tool-output pruning, and structured conversation
//! compaction for Direct API sessions (`OpenAiCompatEngine`).

use serde_json::{json, Value};

use crate::openai_compat::ApiProtocol;

/// Heuristic context window size (tokens) for common cloud and local models.
pub fn context_window_for_model(model: &str) -> u64 {
    let m = model.to_ascii_lowercase();
    if m.contains("gemini") || m.contains("gpt-4.1") || m.contains("[1m]") {
        1_000_000
    } else if m.contains("claude") || m.contains("gpt-5") || m.contains("o3") || m.contains("o4") || m.contains("codex") {
        200_000
    } else if m.contains("deepseek") || m.contains("gpt-4o") || m.contains("qwen") || m.contains("kimi") || m.contains("grok") {
        128_000
    } else if m.contains("ollama") || m.contains("lmstudio") || m.contains("local") || m.contains(":7b") || m.contains(":8b") {
        32_000
    } else {
        128_000
    }
}

/// Fast approximate token count for an array of OpenAI or Anthropic messages.
pub fn estimate_messages_tokens(messages: &[Value]) -> u64 {
    let bytes: usize = messages.iter().map(|m| m.to_string().len() + 16).sum();
    (bytes as u64) / 4
}

/// Stage-1 lightweight compaction: truncates large tool outputs older than the
/// last `keep_recent` messages down to a concise pointer so context stays lean
/// without losing recent working state. Returns the number of pruned blocks.
pub fn prune_old_tool_outputs(messages: &mut [Value], keep_recent: usize, max_old_bytes: usize) -> usize {
    if messages.len() <= keep_recent {
        return 0;
    }
    let cutoff = messages.len() - keep_recent;
    let mut pruned = 0usize;
    for msg in &mut messages[..cutoff] {
        // OpenAI format: { "role": "tool", "content": "..." }
        if msg["role"].as_str() == Some("tool") {
            if let Some(s) = msg["content"].as_str() {
                if s.len() > max_old_bytes {
                    msg["content"] = json!(truncate_tool_text(s, max_old_bytes));
                    pruned += 1;
                }
            }
            continue;
        }
        // Anthropic format: { "role": "user", "content": [ { "type": "tool_result", "content": "..." } ] }
        if let Some(blocks) = msg["content"].as_array_mut() {
            for b in blocks {
                if b["type"].as_str() == Some("tool_result") {
                    if let Some(s) = b["content"].as_str() {
                        if s.len() > max_old_bytes {
                            b["content"] = json!(truncate_tool_text(s, max_old_bytes));
                            pruned += 1;
                        }
                    }
                }
            }
        }
    }
    pruned
}

fn truncate_tool_text(s: &str, limit: usize) -> String {
    let head_len = (limit / 2).min(s.len());
    let mut end = head_len;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n… [pruned old tool output: {} bytes total — re-read file or re-run tool if needed]",
        &s[..end],
        s.len()
    )
}

/// Builds a compact extractive summary of `messages` as a reliable offline
/// fallback when an LLM summarization request isn't available or fails.
pub fn extractive_summary(messages: &[Value]) -> String {
    let mut out = String::from("Earlier conversation summary:\n");
    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("unknown");
        if role == "tool" {
            continue;
        }
        let text = extract_message_text(msg);
        let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
        if first_line.is_empty() {
            continue;
        }
        let clipped: String = first_line.chars().take(180).collect();
        out.push_str(&format!("- {role}: {clipped}\n"));
        if out.len() > 3_500 {
            out.push_str("- … (older messages omitted)\n");
            break;
        }
    }
    out
}

/// Prompt sent to the model when performing Stage-2 structured compaction.
pub fn compaction_prompt(messages: &[Value]) -> String {
    let mut transcript = String::new();
    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("unknown");
        let text = extract_message_text(msg);
        if text.trim().is_empty() {
            continue;
        }
        let clipped: String = text.chars().take(1_200).collect();
        transcript.push_str(&format!("[{role}]\n{clipped}\n\n"));
        if transcript.len() > 24_000 {
            break;
        }
    }
    format!(
        "Summarize the conversation above into a concise handoff so work can continue seamlessly.\n\
         Include: (1) Goal, (2) Key decisions, (3) Files modified/read, (4) Test/build status, (5) Next steps.\n\
         Keep under 500 words.\n\n{transcript}"
    )
}

/// Stage-2 compaction: replaces older messages before a safe turn boundary with
/// a structured `<compacted-context>` user/assistant pair while preserving the
/// last `keep_tail` messages (never splitting an assistant tool_call from its tool results).
pub fn compact_messages_with_summary(
    protocol: ApiProtocol,
    messages: &[Value],
    summary: &str,
    keep_tail: usize,
) -> Vec<Value> {
    if messages.len() <= keep_tail.max(2) {
        return messages.to_vec();
    }
    // Find a safe split point starting on a plain user message (not a tool_result).
    let mut split = messages.len().saturating_sub(keep_tail);
    while split < messages.len() && !is_plain_user_message(protocol, &messages[split]) {
        split += 1;
    }
    if split == 0 {
        return messages.to_vec();
    }
    let mut out = Vec::with_capacity(messages.len() - split + 2);
    out.push(json!({
        "role": "user",
        "content": format!("<compacted-context>\n{}\n</compacted-context>", summary.trim())
    }));
    out.push(json!({
        "role": "assistant",
        "content": "Understood. I have the compacted context and will continue from here."
    }));
    out.extend_from_slice(&messages[split..]);
    out
}

fn is_plain_user_message(protocol: ApiProtocol, msg: &Value) -> bool {
    if msg["role"].as_str() != Some("user") {
        return false;
    }
    match protocol {
        ApiProtocol::OpenAi => true,
        ApiProtocol::Anthropic => {
            !msg["content"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|b| b["type"].as_str() == Some("tool_result")))
        }
    }
}

fn extract_message_text(msg: &Value) -> String {
    if let Some(s) = msg["content"].as_str() {
        return s.to_string();
    }
    if let Some(arr) = msg["content"].as_array() {
        return arr
            .iter()
            .filter_map(|b| b["text"].as_str().or_else(|| b["content"].as_str()))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

/// Whether background compaction should run based on token fill ratio.
pub fn should_compact_in_background(tokens: u64, window: u64, threshold: f64) -> bool {
    window > 0 && (tokens as f64 / window as f64) >= threshold
}

/// Non-blocking background compaction: prunes old tool outputs
/// and replaces older turns with an extractive `<compacted-context>` pair.
pub fn background_compact(protocol: ApiProtocol, messages: &mut [Value], keep_tail: usize) -> Vec<Value> {
    prune_old_tool_outputs(messages, keep_tail, 1024);
    let summary = extractive_summary(messages);
    compact_messages_with_summary(protocol, messages, &summary, keep_tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prunes_only_old_large_tool_outputs() {
        let big = "x".repeat(5_000);
        let mut msgs = vec![
            json!({ "role": "user", "content": "read" }),
            json!({ "role": "tool", "tool_call_id": "c1", "content": big }),
            json!({ "role": "assistant", "content": "done" }),
            json!({ "role": "user", "content": "read again" }),
            json!({ "role": "tool", "tool_call_id": "c2", "content": big }),
        ];
        let pruned = prune_old_tool_outputs(&mut msgs, 2, 1_000);
        assert_eq!(pruned, 1);
        assert!(msgs[1]["content"].as_str().unwrap().contains("pruned old tool output"));
        assert_eq!(msgs[4]["content"].as_str().unwrap().len(), 5_000);
    }

    #[test]
    fn compacts_on_safe_user_boundary_without_splitting_tool_pairs() {
        let msgs = vec![
            json!({ "role": "user", "content": "step 1" }),
            json!({ "role": "assistant", "content": [{ "type": "tool_use", "id": "t1", "name": "read_file", "input": {} }] }),
            json!({ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "ok" }] }),
            json!({ "role": "assistant", "content": "finished step 1" }),
            json!({ "role": "user", "content": "step 2" }),
            json!({ "role": "assistant", "content": "working on step 2" }),
        ];
        // keep_tail = 4 lands on index 2 (tool_result), so it advances safely to index 4 ("step 2").
        let compacted = compact_messages_with_summary(ApiProtocol::Anthropic, &msgs, "Did step 1", 4);
        assert_eq!(compacted.len(), 4);
        assert!(compacted[0]["content"].as_str().unwrap().contains("<compacted-context>"));
        assert_eq!(compacted[2]["content"].as_str(), Some("step 2"));
    }

    #[test]
    fn background_compaction_triggers_above_threshold_and_reduces_history() {
        assert!(!should_compact_in_background(50_000, 200_000, 0.75));
        assert!(should_compact_in_background(160_000, 200_000, 0.75));
        let mut msgs: Vec<Value> = (0..12)
            .map(|i| json!({ "role": if i % 2 == 0 { "user" } else { "assistant" }, "content": format!("turn {i} {}", "x".repeat(200)) }))
            .collect();
        let compacted = background_compact(ApiProtocol::OpenAi, &mut msgs, 4);
        assert!(compacted.len() < 12);
        assert!(compacted[0]["content"].as_str().unwrap().contains("<compacted-context>"));
    }
}
