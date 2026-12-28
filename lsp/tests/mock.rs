//! The manager against a scripted server (`mock_server.py`): documents
//! open and change, diagnostics come back, requests are answered, and a
//! crashed server is started again with its documents.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use korupsi_lsp::{Config, Event, Lsp, Position, Range, Severity, TextChange};
use ropey::Rope;
use serde_json::json;

fn mock_config() -> Config {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/mock_server.py");
    Config::with_overrides(&json!({ "servers": { "mock": {
        "command": "python3", "args": [script], "languages": ["mock"], "extensions": ["mock"], "rootMarkers": ["mock.toml"],
    } } }).to_string())
}

fn diagnostics(rx: &mpsc::Receiver<Event>) -> Vec<korupsi_lsp::Diagnostic> {
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("diagnostics arrive") {
            Event::Diagnostics { items, .. } => return items,
            _ => continue,
        }
    }
}

#[test]
fn documents_sync_and_diagnostics_requests_and_a_restart() {
    if std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("no python3: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("korupsi-lsp-mock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.mock");
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let lsp = Lsp::new(mock_config(), move |e| {
        let _ = tx.lock().unwrap().send(e);
    });

    let text = Rope::from_str("fine\nan error here\n");
    lsp.open(&file, &dir, text.clone());
    let d = diagnostics(&rx);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].severity, Severity::Error);
    assert_eq!(d[0].range.start, Position::new(1, 3));

    // An incremental change: "fine" → "warn".
    let change = TextChange { range: Some(Range { start: Position::new(0, 0), end: Position::new(0, 4) }), text: "warn".into() };
    let after = Rope::from_str("warn\nan error here\n");
    lsp.change(&file, change, after);
    let d = diagnostics(&rx);
    assert_eq!(d.iter().map(|d| d.severity).collect::<Vec<_>>(), vec![Severity::Warning, Severity::Error]);
    let uri = korupsi_lsp::path_to_uri(&file);
    let text_there = lsp.request(&file, "mock/text", json!({ "uri": uri })).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(text_there, "warn\nan error here\n", "the server's copy matches");

    let hover = lsp
        .request(&file, "textDocument/hover", json!({ "textDocument": { "uri": uri }, "position": { "line": 1, "character": 4 } }))
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    assert_eq!(hover["contents"]["value"], "hover at 1:4");
    let caps = lsp.capabilities(&file).recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(caps["completionProvider"]["triggerCharacters"][0], ".");

    // It crashes: started again, the file opened again (as it is now).
    let change = TextChange { range: Some(Range { start: Position::new(0, 0), end: Position::new(0, 0) }), text: "crash ".into() };
    lsp.change(&file, change, Rope::from_str("crash warn\nan error here\n"));
    let mut restarted = false;
    for _ in 0..20 {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Event::Message(m) if m.contains("starting it again") => restarted = true,
            _ => {}
        }
        if restarted {
            break;
        }
    }
    assert!(restarted);

    // A file the server doesn't serve gets an error, not a hang.
    let other = dir.join("b.txt");
    let answer = lsp.request(&other, "textDocument/hover", json!({})).recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(answer.is_err());
    lsp.stop_all();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_missing_server_is_told_once() {
    let config = Config::with_overrides(&json!({ "servers": { "nope": {
        "command": "korupsi-no-such-server", "languages": ["nope"], "extensions": ["nope"],
    } } }).to_string());
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let lsp = Lsp::new(config, move |e| {
        let _ = tx.lock().unwrap().send(e);
    });
    let dir = std::env::temp_dir();
    lsp.open(&dir.join("x.nope"), &dir, Rope::from_str(""));
    lsp.open(&dir.join("y.nope"), &dir, Rope::from_str(""));
    let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(&first, Event::Message(m) if m.contains("isn't installed")), "{first:?}");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "once");
}
