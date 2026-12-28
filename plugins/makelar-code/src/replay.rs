//! Replays recorded Claude Code sessions (`tests/fixtures/*.jsonl`, made by
//! `scripts/record-claude-fixtures.sh`) through the parser and `State`, and
//! compares what the panel would hold with `tests/snapshots/<name>.txt`.
//! A safety net for refactors: the snapshot only changes when behaviour does.
//!
//! After a deliberate change: `UPDATE_SNAPSHOTS=1 cargo test -p makelar-code replay`.

use std::fmt::Write;
use std::path::PathBuf;

use crate::events::parse;
use crate::state::{Decision, ItemKind, State};

const FIXTURES: &[(&str, &str)] = &[
    ("ask-user-question", include_str!("../tests/fixtures/ask-user-question.jsonl")),
    ("background-task", include_str!("../tests/fixtures/background-task.jsonl")),
    ("bash-always-allow", include_str!("../tests/fixtures/bash-always-allow.jsonl")),
    ("interrupt", include_str!("../tests/fixtures/interrupt.jsonl")),
    ("plan-mode", include_str!("../tests/fixtures/plan-mode.jsonl")),
    ("queued-message", include_str!("../tests/fixtures/queued-message.jsonl")),
    ("resume", include_str!("../tests/fixtures/resume.jsonl")),
    ("subagent", include_str!("../tests/fixtures/subagent.jsonl")),
    ("text-reply", include_str!("../tests/fixtures/text-reply.jsonl")),
    ("write-denied-then-allowed", include_str!("../tests/fixtures/write-denied-then-allowed.jsonl")),
];

fn short(text: &str) -> String {
    let one_line = text.replace('\n', "⏎");
    match one_line.char_indices().nth(80) {
        Some((cut, _)) => format!("{}…", &one_line[..cut]),
        None => one_line,
    }
}

fn replay(name: &str, fixture: &str) -> State {
    let mut state = State::new();
    state.begin_turn(format!("<{name}>"), Vec::new(), None);
    for event in fixture.lines().flat_map(parse) {
        state.apply(event);
    }
    state
}

/// What the panel holds, without times or anything else that differs per run.
fn snapshot(state: &State) -> String {
    let mut out = String::new();
    for item in &state.items {
        let line = match &item.kind {
            ItemKind::User { text, images, .. } => format!("user {} images={}", short(text), images.len()),
            ItemKind::Thought { secs } => format!("thought finished={}", secs.is_some()),
            ItemKind::Assistant { text, streaming } => format!("assistant streaming={streaming} {}", short(text)),
            ItemKind::Tool { name, input, outcome, .. } => {
                let outcome = match outcome {
                    None => "pending".to_string(),
                    Some((text, is_error)) => format!("error={is_error} {}", short(text)),
                };
                format!("tool {name} {} -> {outcome}", short(&input.to_string()))
            }
            ItemKind::Permission { tool_name, decision, suggestions, .. } => {
                format!("permission {tool_name} {decision:?} suggestions={}", !suggestions.is_null())
            }
            ItemKind::Notice { text, is_error } => format!("notice error={is_error} {}", short(text)),
            ItemKind::Aside { question, answer, failed } => {
                format!("aside {} answered={} failed={failed}", short(question), answer.is_some())
            }
        };
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "--");
    let _ = writeln!(out, "running={}", state.running);
    let _ = writeln!(out, "session={}", state.session_id.as_deref().unwrap_or("-"));
    let _ = writeln!(out, "model={}", state.model);
    let _ = writeln!(out, "mode={}", state.permission_mode);
    let _ = writeln!(out, "cost_known={}", state.total_cost_usd > 0.0);
    let _ = writeln!(out, "mcp_servers={}", state.mcp_servers.len());
    for task in &state.tasks {
        let _ = writeln!(out, "task {} {} {} bg={}", task.kind, task.status, short(&task.description), task.backgrounded);
    }
    for agent in &state.subagents {
        let _ = writeln!(out, "subagent {} {:?} output={}", agent.name, agent.status, agent.output.is_some());
    }
    for todo in &state.todos {
        let _ = writeln!(out, "todo {:?} {}", todo.status, short(&todo.content));
    }
    for queued in &state.queued {
        let _ = writeln!(out, "queued {}", short(&queued.text));
    }
    out
}

fn snapshot_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots").join(format!("{name}.txt"))
}

#[test]
fn replays_match_their_snapshots() {
    let update = std::env::var_os("UPDATE_SNAPSHOTS").is_some();
    let mut failures = Vec::new();
    for (name, fixture) in FIXTURES {
        let got = snapshot(&replay(name, fixture));
        let path = snapshot_path(name);
        if update {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("no snapshot {}; run with UPDATE_SNAPSHOTS=1", path.display()));
        if got != want {
            failures.push(format!("== {name}\n-- want\n{want}-- got\n{got}"));
        }
    }
    assert!(failures.is_empty(), "replays changed:\n{}", failures.join("\n"));
}

#[test]
fn replays_are_deterministic() {
    for (name, fixture) in FIXTURES {
        assert_eq!(snapshot(&replay(name, fixture)), snapshot(&replay(name, fixture)), "{name}");
    }
}

#[test]
fn every_fixture_is_replayed() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut on_disk: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".jsonl").map(str::to_string))
        .collect();
    on_disk.sort();
    let listed: Vec<String> = FIXTURES.iter().map(|(n, _)| n.to_string()).collect();
    assert_eq!(on_disk, listed, "add new fixtures to FIXTURES");
}

/// Grok Build runs recorded for Makelar Code (`agent-backends/tests/fixtures/grok`),
/// through its ACP layer and `engine::makelar` into this panel's state, as
/// the Grok engine runs them, up to the end of the first turn (as
/// Makelar Code's own `grok_snapshots`); approvals answered with `answer`
/// (F3-T02).
const GROK_FIXTURES: &[(&str, &str, &str)] = &[
    ("ask-user-question", "Allow", include_str!("../../../agent-backends/tests/fixtures/grok/ask-user-question.jsonl")),
    ("cancelled", "Allow", include_str!("../../../agent-backends/tests/fixtures/grok/cancelled.jsonl")),
    ("edit-command-write-load", "Allow", include_str!("../../../agent-backends/tests/fixtures/grok/edit-command-write-load.jsonl")),
    ("permission-rejected", "Deny", include_str!("../../../agent-backends/tests/fixtures/grok/permission-rejected.jsonl")),
];

fn grok_replay(name: &str, answer: &str, fixture: &str) -> State {
    use crate::agent::kind::EngineKind;
    use crate::agent::op::Reply;
    use crate::engine::makelar::Translator;
    use agent_backends::acp::Core;

    let mut core = Core::new("/workspace", "ask", "mock-1", None);
    core.start();
    let mut translator = Translator::new("mock-1");
    let mut state = State::new();
    state.set_engine(EngineKind::Makelar);
    state.begin_turn(format!("<grok-{name}>"), Vec::new(), None);
    let mut pending: Vec<agent_backends::events::Event> = Vec::new();
    for line in fixture.lines() {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        if record["dir"] == "send" && record["msg"]["method"] == "session/prompt" {
            pending.extend(core.prompt("go").events);
        }
        if record["dir"] == "recv" {
            pending.extend(core.receive(&record["msg"]).events);
        }
        while !pending.is_empty() {
            for event in translator.event(pending.remove(0)) {
                let asked = match &event {
                    crate::agent::event::Event::PermissionRequest { request_id, input, .. } => Some((request_id.clone(), input.clone())),
                    _ => None,
                };
                let settled = matches!(event, crate::agent::event::Event::Result { .. });
                state.apply(event);
                // Some recordings go on with a second process (a reload): another Core's.
                if settled {
                    return state;
                }
                // The user answers each card as it shows.
                if let Some((id, input)) = asked {
                    let (decision, reply) = match answer {
                        "Deny" => (Decision::Denied, Reply::Deny { message: "no".into() }),
                        _ => (Decision::Allowed, Reply::Allow { input }),
                    };
                    state.decide(&id, decision);
                    if let Some(answer) = translator.reply(&id, &reply) {
                        pending.extend(core.reply(&id, &answer).events);
                    }
                }
            }
        }
    }
    state
}

#[test]
fn grok_replays_match_their_snapshots() {
    let update = std::env::var_os("UPDATE_SNAPSHOTS").is_some();
    let mut failures = Vec::new();
    for (name, answer, fixture) in GROK_FIXTURES {
        let got = snapshot(&grok_replay(name, answer, fixture));
        assert_eq!(got, snapshot(&grok_replay(name, answer, fixture)), "{name} replays the same twice");
        let path = snapshot_path(&format!("grok-{name}"));
        if update {
            std::fs::write(&path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("no snapshot {}; run with UPDATE_SNAPSHOTS=1", path.display()));
        if got != want {
            failures.push(format!("== grok-{name}\n-- want\n{want}-- got\n{got}"));
        }
    }
    assert!(failures.is_empty(), "replays changed:\n{}", failures.join("\n"));
}
