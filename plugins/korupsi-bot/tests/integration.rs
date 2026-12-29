//! Real-process integration tests for `plugins/korupsi-bot`:
//! 1. Drives the compiled `korupsi-bot` binary over JSON-RPC 2.0 stdin/stdout just
//!    as `plugin-host` does (initialize -> ping -> panel:opened -> playbook
//!    import -> inline SOUL/MEMORY edits -> clean EOF shutdown).
//! 2. Drives the compiled `korupsi-bot --harness-mcp --bot-id chief-of-staff`
//!    stdio subprocess over MCP JSON-RPC 2.0 (initialize -> ping -> tools/list).
//! 3. Replays sanitized Codex JSONL fixture through `agent-runtime`.
#![expect(clippy::unwrap_used, reason = "integration test: a failed step fails the test")]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_runtime::codex::Translator as CodexTranslator;
use agent_runtime::{Event, TodoStatus};
use serde_json::{json, Value};

fn bot_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_korupsi-bot"))
}

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("kbot-it-{label}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn real_plugin_process_speaks_korupsi_protocol_and_persists_state() {
    let root = temp_dir("protocol");
    let data_dir = root.join("plugin-data").join("korupsi-bot-test");
    let shared_dir = root.join("kbot-home");
    std::fs::create_dir_all(&data_dir).unwrap();

    let mut child = Command::new(bot_bin())
        .env("KORUPSI_BOT_HOME", &shared_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn korupsi-bot binary");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let mut read_json = || -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "plugin closed stdout unexpectedly");
        serde_json::from_str(line.trim()).expect("valid JSON-RPC line")
    };

    // 1. Initialize handshake.
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "hostVersion": "0.1.1",
            "workspace": root.to_string_lossy(),
            "permissions": { "workspace": "readwrite", "network": { "allowed": true }, "fullAccess": true, "editor": "edit" },
            "dataDirectory": data_dir.to_string_lossy(),
        }
    });
    writeln!(stdin, "{init}").unwrap();
    stdin.flush().unwrap();
    let init_reply = read_json();
    assert_eq!(init_reply["id"], 1);

    // 2. Heartbeat ping -> pong (may arrive after async engine-probe ui:render).
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"ping","params":{{}}}}"#).unwrap();
    stdin.flush().unwrap();
    let mut got_pong = false;
    for _ in 0..8 {
        let msg = read_json();
        if msg["id"] == 2 {
            assert_eq!(msg["result"], "pong");
            got_pong = true;
            break;
        }
    }
    assert!(got_pong, "expected pong reply to heartbeat ping");

    // 3. Open panel -> verify Roster renders starter Chief of Staff.
    writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"ui:event","params":{{"type":"panel:opened"}}}}"#).unwrap();
    stdin.flush().unwrap();
    let mut saw_roster = false;
    for _ in 0..8 {
        let msg = read_json();
        if msg["method"] == "ui:render" && msg.to_string().contains("Chief of Staff") {
            saw_roster = true;
            break;
        }
    }
    assert!(saw_roster, "expected Roster ui:render containing Chief of Staff");

    // 4. Import the sample Engineering Squad playbook via UI actions.
    let load_sample = json!({
        "jsonrpc": "2.0",
        "method": "ui:event",
        "params": { "type": "action", "action": "load_sample_playbook:engineering", "values": {} }
    });
    writeln!(stdin, "{load_sample}").unwrap();
    let apply = json!({
        "jsonrpc": "2.0",
        "method": "ui:event",
        "params": { "type": "action", "action": "apply_playbook", "values": {} }
    });
    writeln!(stdin, "{apply}").unwrap();
    // 5. Save inline SOUL.md & MEMORY.md edits for Chief of Staff.
    let save_soul = json!({
        "jsonrpc": "2.0",
        "method": "ui:event",
        "params": {
            "type": "action",
            "action": "save_soul:chief-of-staff",
            "values": { "profile_soul_edit": "# Chief\nAlways verify before shipping.\n" }
        }
    });
    writeln!(stdin, "{save_soul}").unwrap();
    let save_mem = json!({
        "jsonrpc": "2.0",
        "method": "ui:event",
        "params": {
            "type": "action",
            "action": "save_memory:chief-of-staff",
            "values": { "profile_memory_edit": "# Memory\n- Rust workspace uses edition 2021.\n" }
        }
    });
    writeln!(stdin, "{save_mem}").unwrap();
    stdin.flush().unwrap();

    // Close stdin -> plugin must exit cleanly with status 0.
    drop(stdin);
    let status = child.wait().expect("wait for korupsi-bot exit");
    assert!(status.success(), "korupsi-bot should exit cleanly on stdin EOF: {status}");

    // Verify disk state persisted cleanly.
    let soul = std::fs::read_to_string(shared_dir.join("bots/chief-of-staff/SOUL.md")).unwrap();
    assert!(soul.contains("Always verify before shipping."));
    let mem = std::fs::read_to_string(shared_dir.join("bots/chief-of-staff/MEMORY.md")).unwrap();
    assert!(mem.contains("edition 2021"));
    assert!(shared_dir.join("bots/engineering-chief/bot.json").is_file());
    let routines_raw = std::fs::read_to_string(shared_dir.join("bots/engineering-chief/routines.json")).unwrap();
    let routines: Value = serde_json::from_str(&routines_raw).unwrap();
    assert_eq!(routines[0]["enabled"], false, "imported routines must remain paused");

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn real_harness_mcp_subcommand_speaks_mcp_jsonrpc() {
    let mut child = Command::new(bot_bin())
        .args(["--harness-mcp", "--bot-id", "chief-of-staff"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn korupsi-bot --harness-mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let mut read_json = || -> Value {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        serde_json::from_str(line.trim()).unwrap()
    };

    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"ping","params":{{}}}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{{}}}}"#).unwrap();
    stdin.flush().unwrap();

    let init = read_json();
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "kbot-harness");

    let ping = read_json();
    assert_eq!(ping["id"], 2);

    let list = read_json();
    assert_eq!(list["id"], 3);
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.len() >= 13);
    assert!(tools.iter().any(|t| t["name"] == "roster_delegate_task"));
    assert!(tools.iter().any(|t| t["name"] == "trigger"));
    assert!(tools.iter().any(|t| t["name"] == "propose_profile"));
    assert!(tools.iter().any(|t| t["name"] == "skill_manage"));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn codex_fixture_replays_cleanly_through_agent_runtime() {
    let fixture = include_str!("fixtures/codex-session.jsonl");
    let mut translator = CodexTranslator::new("gpt-5-codex");
    let events: Vec<Event> = fixture.lines().flat_map(|l| translator.parse_line(l)).collect();
    assert!(events.iter().any(|e| matches!(e, Event::Init { session_id, .. } if session_id == "thr_kbot_v1_001")));
    assert!(events.iter().any(|e| matches!(e, Event::ToolUse { name, .. } if name == "mcp__korupsi_bot__roster_list_bots")));
    assert!(events.iter().any(|e| matches!(e, Event::Todos(t) if t.len() == 2 && t.iter().all(|x| x.status == TodoStatus::Completed))));
    assert!(events.iter().any(|e| matches!(e, Event::Text(t) if t.contains("ready for v1"))));
    assert!(events.iter().any(|e| matches!(e, Event::Result { is_error: false, .. })));
}
