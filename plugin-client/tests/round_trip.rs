//! The real plugin-host and chat-plugin, driven through the client.

use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use korupsi_plugin_client::{Event, Grants, HostClient, InstalledPlugin, Status};
use serde_json::json;

/// Builds plugin-host and chat-plugin into their own target dir, so this
/// doesn't contend with the cargo running the tests.
fn bin_dir() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let target = root.join("target/plugin-client-tests");
    let status = Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "plugin-host", "-p", "chat-plugin"])
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(&root)
        .status()
        .expect("run cargo build");
    assert!(status.success());
    target.join("debug")
}

#[test]
fn spawns_talks_to_and_stops_a_plugin() {
    let bins = bin_dir();
    let exe = |name: &str| bins.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() });
    let (tx, rx) = mpsc::channel();
    let logs = std::env::temp_dir().join(format!("korupsi-plugin-client-{}", std::process::id()));
    let client = HostClient::new(exe("plugin-host"), move |e| {
        let _ = tx.send(e);
    })
    .with_log_dir(logs);

    let examples = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/chat-plugin");
    let mut plugin = InstalledPlugin::read(&examples).unwrap();
    plugin.entry = exe("chat-plugin");
    // Full access: no OS sandbox needed, so this runs on every platform.
    client.spawn(&plugin, "chat#test", None, Grants { full_access: true, ..Grants::default() }).unwrap();

    let wait = |want: &dyn Fn(&Event) -> bool| loop {
        let e = rx.recv_timeout(Duration::from_secs(20)).expect("event from plugin-host");
        if want(&e) {
            return e;
        }
    };
    wait(&|e| matches!(e, Event::Status { status: Status::Running { .. }, .. }));
    assert!(client.is_running("chat#test"));

    client.ui_event("chat#test", json!({ "type": "ping" })).unwrap();
    wait(&|e| matches!(e, Event::Message { payload, .. } if payload["params"]["type"] == "pong"));

    client.kill("chat#test").unwrap();
    wait(&|e| matches!(e, Event::Status { status: Status::Exited { .. }, .. }));
    assert_eq!(client.status("chat#test"), Some(Status::Exited { reason: "user".into() }));
    client.shutdown();
}
