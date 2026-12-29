//! A phone's whole visit: pair with the code, then use the token.
#![expect(clippy::unwrap_used, reason = "integration test: a failed step fails the test")]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use korupsi_phone::{bridge::Bridge, codec};
use serde_json::{json, Value};

#[derive(Debug)]
struct Phone {
    stream: TcpStream,
    inbox: Vec<u8>,
}

impl Phone {
    fn connect(port: u16, query: &str) -> Result<Phone, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(stream, "GET /?{query} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n").unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).map_err(|e| e.to_string())? == 0 {
                break;
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        if !head.starts_with("HTTP/1.1 101") {
            return Err(head);
        }
        Ok(Phone { stream, inbox: Vec::new() })
    }

    fn send(&mut self, v: Value) {
        // Clients mask their frames.
        let payload = v.to_string().into_bytes();
        let mask = [7u8, 1, 9, 3];
        let mut frame = vec![0x81];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame).unwrap();
    }

    /// The next message of `kind` (others skipped).
    fn expect(&mut self, kind: &str) -> Value {
        let mut buf = [0u8; 65536];
        loop {
            while let Some(frame) = codec::take_frame(&mut self.inbox, 1 << 24).unwrap() {
                let v: Value = serde_json::from_slice(&frame.payload).unwrap();
                if v["type"] == kind {
                    return v;
                }
            }
            let n = self.stream.read(&mut buf).expect("message from the bridge");
            assert!(n > 0, "bridge closed while waiting for {kind}");
            self.inbox.extend_from_slice(&buf[..n]);
        }
    }
}

#[test]
fn pairs_and_runs_commands() {
    let dir = std::env::temp_dir().join(format!("korupsi-bridge-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let bridge = Bridge::with_port(dir.join("phone.json"), port);
    bridge.set_theme(json!({ "id": "default-light", "label": "Default Light", "isDark": false, "colors": { "background": "#F8FAFB" } }));
    bridge.set_folder(dir.clone());
    bridge.start();
    assert_eq!(bridge.status(), korupsi_phone::Status::Listening);
    // The port it got (the asked one may have been taken meanwhile).
    let port = bridge.port();
    std::thread::sleep(Duration::from_millis(200));

    // Wrong credentials are refused.
    assert!(Phone::connect(port, "pin=000000x").unwrap_err().contains("401"));

    // Pairing by code hands out a token for this phone alone.
    let (code, _) = bridge.code().current();
    let mut phone = Phone::connect(port, &format!("pin={code}&device=Test%20Phone")).unwrap();
    let paired = phone.expect("paired");
    let own = paired["token"].as_str().unwrap().to_owned();
    assert_ne!(own, bridge.token());
    assert!(!std::fs::read_to_string(dir.join("phone.json")).unwrap().contains(&own), "only a hash is saved");
    let welcome = phone.expect("welcome");
    assert_eq!(welcome["scope"], "full");
    assert_eq!(welcome["cwd"], dir.to_string_lossy().as_ref());
    assert_eq!(welcome["theme"]["id"], "default-light");
    assert_eq!(welcome["theme"]["isDark"], false);
    // The phone is listed right after `welcome` goes out, so it may lag a bit.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while bridge.phones().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(bridge.phones().len(), 1);
    assert!(bridge.is_paired());

    // Live theme switch broadcasts immediately to connected phones.
    bridge.set_theme(json!({ "id": "neubrutalism", "label": "Neubrutalism", "isDark": false, "colors": { "background": "#FFFDF5" } }));
    let theme_msg = phone.expect("theme");
    assert_eq!(theme_msg["id"], "neubrutalism");

    // Push registration & appState messages are accepted cleanly.
    phone.send(json!({ "type": "registerPush", "expoPushToken": "ExponentPushToken[test-token]", "privacyMode": true }));
    phone.send(json!({ "type": "appState", "active": false }));

    phone.send(json!({ "type": "ping" }));
    phone.expect("pong");
    phone.send(json!({ "type": "listDir" }));
    let listing = phone.expect("dir");
    assert!(listing["entries"].as_array().unwrap().iter().any(|e| e["name"] == "sub" && e["dir"] == true));

    phone.send(json!({ "type": "exec", "id": "r1", "command": "echo hello-phone" }));
    let out = phone.expect("execOutput");
    assert!(out["data"].as_str().unwrap().contains("hello-phone"));
    assert_eq!(phone.expect("execExit")["code"], 0);
    drop(phone);

    // The code is used up; the phone's own token works.
    assert!(Phone::connect(port, &format!("pin={code}")).is_err());
    let mut again = Phone::connect(port, &format!("token={own}")).unwrap();
    again.expect("welcome");
    let listed = bridge.devices();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Test Phone");
    let id = listed[0].id.clone();

    // Chat Only: no shell; the phone is told, and is refused.
    bridge.set_device_scope(&id, korupsi_phone::Scope::Chat);
    assert_eq!(again.expect("scope")["scope"], "chat");
    again.send(json!({ "type": "exec", "id": "r2", "command": "echo nope" }));
    assert!(again.expect("error")["message"].as_str().unwrap().contains("Chat Only"));
    drop(again);

    // The QR's shared token: a newer app gets its own token, an older one
    // is listed once as "Older Korupsi app".
    let mut scanned = Phone::connect(port, &format!("token={}&v=2&device=Tablet", bridge.token())).unwrap();
    let second = scanned.expect("paired")["token"].as_str().unwrap().to_owned();
    assert_ne!(second, own);
    drop(scanned);
    for _ in 0..2 {
        Phone::connect(port, &format!("token={}", bridge.token())).unwrap().expect("welcome");
    }
    assert_eq!(bridge.devices().len(), 3);

    // Revoking one phone leaves the others paired.
    bridge.revoke_device(&id);
    std::thread::sleep(Duration::from_millis(100));
    assert!(Phone::connect(port, &format!("token={own}")).unwrap_err().contains("401"));
    Phone::connect(port, &format!("token={second}")).unwrap().expect("welcome");
    // Revoking the older app renews the QR token; phones with their own keep working.
    let qr = bridge.token();
    bridge.revoke_device(korupsi_phone::devices::LEGACY);
    assert_ne!(bridge.token(), qr);
    assert!(Phone::connect(port, &format!("token={qr}")).is_err());
    Phone::connect(port, &format!("token={second}")).unwrap().expect("welcome");
    // A new bridge on the same file still knows the phones.
    assert_eq!(Bridge::with_port(dir.join("phone.json"), 1).devices().len(), 1);

    // A reset forgets every phone.
    let old = bridge.token();
    bridge.reset_pairing();
    std::thread::sleep(Duration::from_millis(200));
    assert!(Phone::connect(port, &format!("token={old}")).is_err());
    assert!(Phone::connect(port, &format!("token={second}")).is_err());
    assert!(bridge.devices().is_empty());
    bridge.stop();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn takes_the_next_port_when_its_own_is_in_use() {
    let held = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let dir = std::env::temp_dir().join(format!("korupsi-phone-port-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bridge = korupsi_phone::Bridge::with_port(dir.join("phone.json"), port);
    bridge.start();
    assert_eq!(bridge.status(), korupsi_phone::Status::Listening);
    assert_ne!(bridge.port(), port, "moved off the port in use");
    assert!(bridge.pair_url().contains(&format!("port={}", bridge.port())));
    bridge.stop();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn desktop_live_sync_pushes_sessions_progress_and_routes_commands() {
    use std::sync::{Arc, Mutex};
    use korupsi_phone::{DesktopCommand, DesktopWorkspaceSnapshot};

    let dir = std::env::temp_dir().join(format!("korupsi-phone-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let bridge = Bridge::with_port(dir.join("phone.json"), port);
    bridge.set_folder(dir.clone());

    let commands: Arc<Mutex<Vec<DesktopCommand>>> = Arc::new(Mutex::new(Vec::new()));
    let cmd_sink = commands.clone();
    bridge.set_desktop_handler(move |cmd| {
        cmd_sink.lock().unwrap().push(cmd);
    });

    bridge.start();
    let port = bridge.port();
    std::thread::sleep(Duration::from_millis(150));

    let mut phone = Phone::connect(port, &format!("token={}", bridge.token())).unwrap();
    phone.expect("welcome");

    // Connecting triggers PhoneCountChanged(1).
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !commands.lock().unwrap().iter().any(|c| matches!(c, DesktopCommand::PhoneCountChanged(1)))
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(commands.lock().unwrap().iter().any(|c| matches!(c, DesktopCommand::PhoneCountChanged(1))));

    // Desktop creates a new chat & starts waiting for response -> pushed immediately to mobile!
    let snap1 = DesktopWorkspaceSnapshot::from_phone_value(
        dir.clone(),
        &json!({
            "current": "draft:1",
            "running": true,
            "sessions": [{
                "id": "draft:1",
                "title": "Fix sync",
                "timestamp": 1700000000.0,
                "messages": 1,
                "running": true,
                "waiting": false,
                "current": true,
                "live": true,
                "engine": "codex",
                "status": "Waiting for response…"
            }],
            "liveChats": {
                "draft:1": {
                    "id": "draft:1",
                    "title": "Fix sync",
                    "running": true,
                    "waiting": false,
                    "status": "Waiting for response…",
                    "engine": "codex",
                    "items": [{ "kind": "user", "id": "i0", "text": "Fix sync" }]
                }
            }
        }),
    );
    bridge.update_desktop_state(1, snap1);

    let pushed_sessions = phone.expect("sessions");
    assert_eq!(pushed_sessions["sessions"][0]["id"], "draft:1");
    assert_eq!(pushed_sessions["sessions"][0]["running"], true);
    assert_eq!(pushed_sessions["sessions"][0]["status"], "Waiting for response…");

    // Phone opens draft:1 -> receives immediate chatSnapshot + busy=true.
    phone.send(json!({ "type": "openSession", "id": "draft:1" }));
    let snap_msg = phone.expect("chatSnapshot");
    assert_eq!(snap_msg["id"], "draft:1");
    assert_eq!(snap_msg["busy"], true);
    assert_eq!(snap_msg["statusText"], "Waiting for response…");
    assert_eq!(snap_msg["items"][0]["text"], "Fix sync");

    // Desktop streams assistant response and promotes draft:1 -> sess-99.
    let snap2 = DesktopWorkspaceSnapshot::from_phone_value(
        dir.clone(),
        &json!({
            "current": "sess-99",
            "running": true,
            "sessions": [{
                "id": "sess-99",
                "title": "Fix sync",
                "timestamp": 1700000005.0,
                "messages": 2,
                "running": true,
                "waiting": true,
                "current": true,
                "live": true,
                "engine": "codex",
                "status": "Waiting for approval (Bash)"
            }],
            "liveChats": {
                "sess-99": {
                    "id": "sess-99",
                    "promotedFrom": "draft:1",
                    "title": "Fix sync",
                    "running": true,
                    "waiting": true,
                    "status": "Waiting for approval (Bash)",
                    "engine": "codex",
                    "items": [
                        { "kind": "user", "id": "i0", "text": "Fix sync" },
                        { "kind": "assistant", "id": "i1", "text": "Checking files…", "streaming": true },
                        { "kind": "permission", "id": "req-7", "tool": "Bash", "input": { "command": "cargo test" } }
                    ]
                }
            }
        }),
    );
    bridge.update_desktop_state(1, snap2);

    let updated_snap = phone.expect("chatSnapshot");
    assert_eq!(updated_snap["id"], "sess-99");
    assert_eq!(updated_snap["promotedFrom"], "draft:1");
    assert_eq!(updated_snap["waiting"], true);
    assert_eq!(updated_snap["items"].as_array().unwrap().len(), 3);

    // Phone answers permission, interrupts, and sends a chat -> routed to DesktopCommand.
    phone.send(json!({ "type": "permission", "requestId": "req-7", "allow": true }));
    phone.send(json!({ "type": "interrupt" }));
    phone.send(json!({ "type": "chat", "text": "Looks good" }));

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while commands.lock().unwrap().len() < 4 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let recorded = commands.lock().unwrap().clone();
    assert!(recorded.iter().any(|c| matches!(c, DesktopCommand::AnswerPermission { request_id, allow: true, .. } if request_id == "req-7")));
    assert!(recorded.iter().any(|c| matches!(c, DesktopCommand::Interrupt { session_id: Some(id), .. } if id == "sess-99")));
    assert!(recorded.iter().any(|c| matches!(c, DesktopCommand::SendChat { session_id: Some(id), text, .. } if id == "sess-99" && text == "Looks good")));

    drop(phone);
    bridge.stop();
    std::fs::remove_dir_all(&dir).ok();
}
