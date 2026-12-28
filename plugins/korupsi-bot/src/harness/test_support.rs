//! Running the real [`Harness`] in tests, with engines that are shell scripts
//! (`/bin/sh -c`): a plain-text one answers each prompt once, a stream-json
//! one speaks Claude's `stream-json` and can take tool steps before it
//! answers. Nothing here reaches a real CLI or the network.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_runtime::custom::CustomProtocol;
use agent_runtime::RuntimeKind;

use super::{lock, Harness};
use crate::state::AppState;
use crate::store::roster::{self, BotRole, CustomCliConfig, NewBotInput};
use crate::store::{now_secs, Store};

/// A fresh store under the temp folder.
pub fn store(tag: &str) -> (Store, PathBuf) {
    let dir = std::env::temp_dir().join(format!("kbot-test-{tag}-{}-{}", std::process::id(), now_secs()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(dir.clone());
    store.init().unwrap();
    (store, dir)
}

/// Bot `name` in `department`, its engine `script` speaking `protocol`.
pub fn create_scripted_bot(store: &Store, name: &str, department: &str, script: &str, protocol: CustomProtocol) -> String {
    let mut bot = roster::create_bot(
        store,
        NewBotInput {
            name: name.into(),
            title: String::new(),
            department: department.into(),
            icon: String::new(),
            role: BotRole::Member,
            engine: RuntimeKind::Custom,
            soul_md: format!("# {name}"),
            cwd: None,
            skill_ids: Vec::new(),
        },
    )
    .unwrap();
    bot.custom_cli = Some(CustomCliConfig { binary: "/bin/sh".into(), args: vec!["-c".into(), script.into()], protocol });
    roster::save_bot(store, &bot).unwrap();
    bot.id
}

/// A store with one bot ("Watcher", Ops) answering each prompt with what
/// plain-text `script` prints.
pub fn harness_with(tag: &str, script: &str) -> (Arc<Harness>, String, PathBuf) {
    let (store, dir) = store(tag);
    let id = create_scripted_bot(&store, "Watcher", "Ops", script, CustomProtocol::PlainText);
    (Harness::new(AppState::new(store)), id, dir)
}

/// Another bot in a running harness.
pub fn add_bot(harness: &Harness, name: &str, department: &str, script: &str, protocol: CustomProtocol) -> String {
    let store = lock(&harness.state).store.clone();
    let id = create_scripted_bot(&store, name, department, script, protocol);
    lock(&harness.state).reload_from_disk();
    id
}

/// A stream-json engine: for every message it gets, `steps` tool calls
/// (a `Bash` use and its result each), then `reply` and the turn's result.
/// Each message is also appended to `log` when given.
pub fn stream_script(steps: usize, reply: &str, log: Option<&Path>) -> String {
    let reply = reply.replace(['\'', '"', '%'], "");
    let keep = log.map(|p| format!("printf '%s\\n' \"$line\" >> '{}';", p.display())).unwrap_or_default();
    format!(
        "while IFS= read -r line; do {keep} i=0; while [ $i -lt {steps} ]; do i=$((i+1)); \
         printf '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"t%s\",\"name\":\"Bash\",\"input\":{{\"command\":\"echo %s\"}}}}]}}}}\\n' $i $i; \
         printf '{{\"type\":\"user\",\"message\":{{\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t%s\",\"content\":\"ok\"}}]}}}}\\n' $i; \
         done; \
         printf '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{reply}\"}}]}}}}\\n'; \
         printf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"{reply}\"}}\\n'; \
         done"
    )
}

/// An OpenAI-compatible endpoint on loopback answering every chat
/// completion with `answer` (the room decider, `decide`, thread titles).
/// Returns its base URL (`http://127.0.0.1:<port>/v1`).
pub fn fake_completions(answer: &str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = serde_json::json!({ "choices": [{ "message": { "role": "assistant", "content": answer } }] }).to_string();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            // The whole request first: closing on unread bytes resets the
            // connection before the client reads the answer.
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
            loop {
                let text = String::from_utf8_lossy(&got);
                if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|n| n.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    if rest.len() >= len {
                        break;
                    }
                }
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            }
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

/// A streaming chat-completions model on loopback (an "Ollama") that
/// answers request n with `turns[n]`: each a list of `data:` events. Past
/// the last, it repeats the last. Returns its base URL.
#[cfg(unix)]
pub fn fake_sse_model(turns: Vec<Vec<serde_json::Value>>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for (n, sock) in listener.incoming().flatten().enumerate() {
            let mut reader = BufReader::new(sock.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = reader.read_exact(&mut body);
            let events = &turns[n.min(turns.len() - 1)];
            let sse: String = events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n";
            let mut sock = sock;
            let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{sse}").as_bytes());
        }
    });
    format!("http://127.0.0.1:{port}/v1")
}

/// One streamed tool call (OpenAI format).
#[cfg(unix)]
pub fn sse_tool_call(id: &str, name: &str, args: serde_json::Value) -> Vec<serde_json::Value> {
    vec![serde_json::json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": id, "type": "function", "function": { "name": name, "arguments": args.to_string() } }] } }] })]
}

/// One streamed answer (OpenAI format).
#[cfg(unix)]
pub fn sse_text(text: &str) -> Vec<serde_json::Value> {
    vec![serde_json::json!({ "choices": [{ "delta": { "content": text } }] })]
}

/// Bot `name` on an API provider (`base_url`, no key) with `trust`.
#[cfg(unix)]
pub fn add_api_bot(harness: &Harness, name: &str, base_url: &str, trust: crate::store::roster::TrustPolicy) -> String {
    let id = add_bot(harness, name, "Eng", "true", CustomProtocol::PlainText);
    let store = lock(&harness.state).store.clone();
    let mut bot = roster::load_bot(&store, &id).unwrap();
    bot.engine = RuntimeKind::Api;
    bot.api_provider = Some("ollama".into());
    bot.api_base_url = Some(base_url.into());
    bot.model = "fake".into();
    bot.trust = trust;
    roster::save_bot(&store, &bot).unwrap();
    lock(&harness.state).reload_from_disk();
    id
}

/// Waits up to `ms` for `cond`.
pub fn wait_for(ms: u64, cond: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    cond()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::transcript::EntryKind;

    #[test]
    fn a_new_session_gets_the_conversation_so_far() {
        let (harness, _, dir) = harness_with("rebuild", "cat >/dev/null");
        let log = dir.join("prompts.log");
        let bot = add_bot(&harness, "Writer", "Eng", &stream_script(0, "Drafted the intro.", Some(&log)), CustomProtocol::StreamJson);
        let replies = |n: usize| {
            wait_for(5_000, || lock(&harness.state).live.get(&bot).is_some_and(|l| !l.busy && l.transcript.iter().filter(|e| e.kind == EntryKind::Assistant).count() >= n))
        };
        harness.send_prompt(&bot, "You", "Write the intro about otters").unwrap();
        assert!(replies(1));
        // Same engine, next turn: it remembers by itself, nothing is rebuilt.
        harness.send_prompt(&bot, "You", "Shorter please").unwrap();
        assert!(replies(2));
        // As after switching its AI: the engine is gone, and this one (a custom CLI) can't resume.
        lock(&harness.engines).remove(&bot);
        harness.send_prompt(&bot, "You", "Now the conclusion").unwrap();
        assert!(replies(3));
        let sent = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = sent.lines().collect();
        assert_eq!(lines.len(), 3, "{sent}");
        assert!(!lines[0].contains("Earlier in this conversation") && !lines[1].contains("Earlier in this conversation"));
        assert!(lines[2].contains("Earlier in this conversation"), "{}", lines[2]);
        assert!(lines[2].contains("Write the intro about otters") && lines[2].contains("Drafted the intro."));
        let rebuilt = &lines[2][..lines[2].find("Now the conclusion").unwrap()];
        assert!(!rebuilt.is_empty(), "the history comes before the new message");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_open_page_is_what_this_means() {
        let (harness, _, dir) = harness_with("open-page", "cat >/dev/null");
        let log = dir.join("prompts.log");
        let bot = add_bot(&harness, "Designer", "Eng", &stream_script(0, "Done.", Some(&log)), CustomProtocol::StreamJson);
        let done = |n: usize| {
            wait_for(5_000, || lock(&harness.state).live.get(&bot).is_some_and(|l| !l.busy && l.transcript.iter().filter(|e| e.kind == EntryKind::Assistant).count() >= n))
        };
        {
            let mut s = lock(&harness.state);
            let mut card = crate::store::transcript::TranscriptEntry::notice("page1", "Pricing page", false);
            card.card = Some(crate::store::transcript::InteractiveCard::Html { title: "Pricing \"v2\"".into(), body: "<h1>Plans</h1>".into() });
            let live = s.live.entry(bot.clone()).or_default();
            live.transcript.push(card);
            live.open_page = Some(("page1".into(), "Pricing \"v2\"".into()));
        }
        harness.send_prompt(&bot, "You", "Make this cheaper").unwrap();
        assert!(done(1));
        lock(&harness.state).live.get_mut(&bot).unwrap().open_page = None;
        harness.send_prompt(&bot, "You", "Thanks").unwrap();
        assert!(done(2));
        let sent = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = sent.lines().collect();
        assert!(lines[0].contains("next to the chat") && lines[0].contains("Pricing  v2"), "{}", lines[0]);
        assert!(!lines[1].contains("next to the chat"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_bot_changes_a_setting_the_person_asked_for_with_undo() {
        let (harness, _, dir) = harness_with("app-settings", "cat >/dev/null");
        let ada = add_bot(&harness, "Ada", "Eng", "cat >/dev/null", CustomProtocol::StreamJson);
        let said = harness.handle_mcp_tool(&ada, "", "app_settings", serde_json::json!({ "action": "set", "key": "max_concurrent_bots", "value": 7 })).unwrap();
        assert!(said.contains("Applied at once"), "{said}");
        let store = lock(&harness.state).store.clone();
        assert_eq!(lock(&harness.state).config.max_concurrent_bots, 7);
        assert_eq!(store.load_config().max_concurrent_bots, 7, "saved");
        let change = crate::store::changes::load_changes(&store, &ada).pop().unwrap();
        crate::store::changes::undo_change(&store, &ada, &change.id).unwrap();
        assert_eq!(store.load_config().max_concurrent_bots, crate::store::GlobalConfig::default().max_concurrent_bots);
        // Keys and safety rules are the person's.
        let refused = harness.handle_mcp_tool(&ada, "", "app_settings", serde_json::json!({ "action": "set", "key": "safety_floor", "value": "off" }));
        assert!(refused.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_fact_one_bot_learns_reaches_every_bot() {
        let (harness, _, dir) = harness_with("about-me", "cat >/dev/null");
        let ada = add_bot(&harness, "Ada", "Eng", "cat >/dev/null", CustomProtocol::StreamJson);
        let bo = add_bot(&harness, "Bo", "Ops", "cat >/dev/null", CustomProtocol::StreamJson);
        let said = harness.handle_mcp_tool(&ada, "", "about_me", serde_json::json!({ "action": "learn", "fact": "Works from Jakarta, prefers Bahasa Indonesia" })).unwrap();
        assert!(said.starts_with("Added"), "{said}");
        let (store, bo_cfg) = {
            let s = lock(&harness.state);
            (s.store.clone(), s.bot(&bo).cloned().unwrap())
        };
        let prompt = crate::harness::context::build_system_prompt(&store, &bo_cfg, &[], "", false);
        assert!(prompt.contains("learned by Ada · Works from Jakarta"), "Bo reads what Ada learned");
        harness.handle_mcp_tool(&bo, "", "about_me", serde_json::json!({ "action": "forget", "fact": "Jakarta" })).unwrap();
        let prompt = crate::harness::context::build_system_prompt(&store, &bo_cfg, &[], "", false);
        assert!(!prompt.contains("Works from Jakarta"), "the forgotten fact is gone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stream_json_engine_takes_tool_steps_then_answers() {
        let (harness, _, dir) = harness_with("stream-engine", "cat >/dev/null");
        let bot = add_bot(&harness, "Builder", "Eng", &stream_script(3, "All done.", None), CustomProtocol::StreamJson);
        harness.send_prompt(&bot, "You", "Build it").unwrap();
        let done = wait_for(5_000, || lock(&harness.state).live.get(&bot).is_some_and(|l| !l.busy && l.transcript.iter().any(|e| e.kind == EntryKind::Assistant && e.text == "All done.")));
        assert!(done, "{:?}", lock(&harness.state).live.get(&bot).map(|l| l.transcript.clone()));
        let s = lock(&harness.state);
        let live = s.live.get(&bot).unwrap();
        assert_eq!(live.run_steps.len(), 3, "{:?}", live.run_steps);
        let totals = live.trace.totals();
        assert_eq!(totals.tool_uses, 3, "{:?}", live.trace.steps);
        assert!(totals.ai_steps >= 1 && live.trace.ended_ms.is_some(), "{:?}", live.trace.steps);
        assert_eq!(live.transcript.iter().filter(|e| e.kind == EntryKind::ToolCall).count(), 3);
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_real_tool_heavy_turn_starts_its_own_skill_review() {
        let (harness, _, dir) = harness_with("learn-e2e", "cat >/dev/null");
        let log = dir.join("asked.log");
        let bot = add_bot(&harness, "Builder", "Eng", &stream_script(crate::harness::auto_learn::MIN_STEPS, "Shipped.", Some(&log)), CustomProtocol::StreamJson);
        {
            let mut s = lock(&harness.state);
            s.config.auto_learn_skills = true;
            s.config.skill_authoring = true;
        }
        harness.send_prompt(&bot, "You", "Release the crate").unwrap();
        let reviewed = wait_for(8_000, || std::fs::read_to_string(&log).is_ok_and(|l| l.contains("background review")));
        assert!(reviewed, "{}", std::fs::read_to_string(&log).unwrap_or_default());
        // Its thread goes once the review is in; none shows meanwhile or after.
        assert!(wait_for(8_000, || lock(&harness.state).bot(&bot).is_some_and(|b| b.threads.iter().all(|t| !t.hidden))));
        let _ = std::fs::remove_dir_all(dir);
    }
}
