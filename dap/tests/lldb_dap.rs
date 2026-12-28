//! The client against a real adapter: lldb-dap, if this machine has it
//! (Xcode or LLVM). Skipped otherwise.

use korupsi_dap::{launch, DapClient, DapEvent};
use serde_json::json;
use std::process::{Command, Stdio};
use std::time::Duration;

#[test]
fn initializes_lldb_dap() {
    let env = korupsi_dap::env::load();
    let Some(executable) = launch::locate_lldb_dap(&env) else {
        eprintln!("lldb-dap not found; skipped");
        return;
    };
    // Prebuilt Windows LLVM installs ship lldb-dap.exe linked against a Python
    // DLL (e.g. python310.dll) that may not be present, exiting immediately
    // with STATUS_DLL_NOT_FOUND (0xc0000135). Skip if the binary can't run.
    let runnable = Command::new(&executable)
        .arg("--help")
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match runnable {
        Ok(status) if status.success() => {}
        other => {
            eprintln!("lldb-dap at {} cannot run ({other:?}); skipped", executable.display());
            return;
        }
    }
    let adapter = launch::Adapter { executable: executable.clone(), args: vec![], is_tcp: false, is_lldb_default: true };
    let (tx, rx) = std::sync::mpsc::channel::<DapEvent>();
    let client = DapClient::start(&adapter, &std::env::temp_dir(), &env, move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    let caps = client
        .begin("initialize", json!({ "adapterID": "lldb", "clientID": "korupsi", "linesStartAt1": true, "pathFormat": "path" }))
        .wait_timeout(Duration::from_secs(20))
        .unwrap_or_else(|e| {
            let events: Vec<_> = rx.try_iter().collect();
            panic!("initialize failed for {}: {e} (events: {events:?})", executable.display());
        });
    assert_eq!(caps["supportsConfigurationDoneRequest"], true);
    // An invalid request is answered with an error, not silence. (An unknown
    // command makes LLVM 18–20 lldb-dap abort its loop without replying and
    // deadlock in teardown when no target was launched.)
    let err = client
        .begin("stepIn", json!({ "threadId": 999_999 }))
        .wait_timeout(Duration::from_secs(10))
        .expect_err("stepping an unknown thread should fail");
    assert!(!err.contains("didn't answer") && !err.contains("has exited"), "unexpected error: {err}");
    // Bounded wait: lldb-dap answers disconnect and may then block joining its
    // event thread if no launch/attach happened.
    let _ = client.begin("disconnect", json!({ "terminateDebuggee": true })).wait_timeout(Duration::from_secs(5));
    client.terminate();
    // After it's gone, requests fail right away.
    assert!(client.begin("threads", json!({})).wait_timeout(Duration::from_secs(2)).is_err());
}
