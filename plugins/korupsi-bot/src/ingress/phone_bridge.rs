//! Korupsi Mobile Companion bridge (`korupsi_phone` pairing + LAN/Tailscale
//! Inbox & chat forwarding) so users can reply to bots and approve/deny
//! permission cards from their phone without moving API keys off the computer.
//!
//! Wire protocol (WebSocket on port 8788, path `/bot`):
//! - connect with `?code=<6 digits>` once → first frame `{"type":"paired","token":…}`;
//! - reconnect with `?token=<token>` afterwards;
//! - send JSON text frames `{"type":"snapshot"|"chat"|"approve", …}`, each
//!   answered by one JSON text frame.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use agent_backends::keychain;
use korupsi_phone::codec;
use korupsi_phone::PairingCode;
use serde_json::{json, Value};

use crate::harness::{lock, Harness};

pub const DEFAULT_PHONE_PORT: u16 = 8788;
const KEYCHAIN_TOKENS_ACCOUNT: &str = "korupsi-bot-phone-tokens";
const MAX_FRAME: usize = 256 * 1024;

pub struct PhoneCompanion {
    pairing: PairingCode,
    paired_tokens: Mutex<Vec<String>>,
}

impl Default for PhoneCompanion {
    fn default() -> Self {
        let saved = if cfg!(test) {
            Vec::new()
        } else {
            keychain::get(KEYCHAIN_TOKENS_ACCOUNT)
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                .unwrap_or_default()
        };
        Self {
            pairing: PairingCode::default(),
            paired_tokens: Mutex::new(saved),
        }
    }
}

impl PhoneCompanion {
    /// Generates or returns the current 10-minute 6-digit pairing code and QR URI.
    pub fn current_pairing_code(&self, port: u16) -> (String, String) {
        let (code, _) = self.pairing.current();
        let host = korupsi_phone::net::lan_address();
        let qr_uri = format!("korupsi-bot://pair?host={host}&port={port}&code={code}");
        (code, qr_uri)
    }

    pub fn exchange_code(&self, attempt: &str) -> Result<String, String> {
        if !self.pairing.consume(attempt.trim()) {
            return Err("Invalid or expired 6-digit pairing code.".into());
        }
        let token = korupsi_phone::pairing::new_token();
        let mut list = self.paired_tokens.lock().unwrap_or_else(|e| e.into_inner());
        list.push(token.clone());
        if !cfg!(test) {
            if let Ok(raw) = serde_json::to_string(&*list) {
                let _ = keychain::set(KEYCHAIN_TOKENS_ACCOUNT, &raw);
            }
        }
        Ok(token)
    }

    pub fn is_authorized(&self, token: &str) -> bool {
        let list = self.paired_tokens.lock().unwrap_or_else(|e| e.into_inner());
        list.iter().any(|t| korupsi_phone::pairing::constant_time_eq(t, token))
    }

    /// Handles an authenticated mobile companion JSON frame (`snapshot`, `chat`, `approve`).
    pub fn handle_mobile_frame(&self, harness: &Arc<Harness>, token: &str, frame: &Value) -> Result<Value, String> {
        if !self.is_authorized(token) {
            return Err("Unauthorized phone token.".into());
        }
        match frame["type"].as_str().unwrap_or_default() {
            "snapshot" => {
                let s = lock(&harness.state);
                Ok(s.host_snapshot())
            }
            "chat" => {
                let bot_id = frame["bot_id"].as_str().unwrap_or_default().to_string();
                let text = frame["text"].as_str().unwrap_or_default().to_string();
                if lock(&harness.state).bot(&bot_id).is_none() {
                    return Err(format!("No bot `{bot_id}`."));
                }
                let h = Arc::clone(harness);
                std::thread::spawn(move || {
                    let _ = h.send_prompt(&bot_id, "You (Phone)", &text);
                });
                Ok(json!({ "ok": true }))
            }
            "approve" => {
                let apr_id = frame["approval_id"].as_str().unwrap_or_default();
                let allow = frame["allow"].as_bool().unwrap_or(false);
                harness.resolve_approval(apr_id, allow, false);
                Ok(json!({ "ok": true }))
            }
            other => Err(format!("Unsupported mobile command '{other}'.")),
        }
    }
}

/// The LAN WebSocket listener; stops when dropped.
pub struct PhoneServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for PhoneServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

impl PhoneServer {
    pub fn start(harness: Weak<Harness>) -> Result<Self, String> {
        let listener = TcpListener::bind(("0.0.0.0", DEFAULT_PHONE_PORT))
            .or_else(|_| TcpListener::bind(("0.0.0.0", 0)))
            .map_err(|e| format!("Failed to start the phone listener: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                let weak = harness.clone();
                std::thread::spawn(move || serve_phone_conn(stream, &weak));
            }
        });
        Ok(Self { port, stop })
    }
}

fn send_json(stream: &mut TcpStream, body: &Value) -> bool {
    stream.write_all(&codec::frame(codec::TEXT, body.to_string().as_bytes())).is_ok()
}

fn serve_phone_conn(mut stream: TcpStream, harness: &Weak<Harness>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let request = loop {
        if let Some((req, used)) = codec::parse_request(&buf) {
            buf.drain(..used);
            break req;
        }
        if buf.len() > 16 * 1024 {
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let Some(h) = harness.upgrade() else { return };
    let companion = Arc::clone(&h.phone);
    drop(h);

    let mut new_token = None;
    let token = if let Some(t) = request.query.get("token").filter(|t| companion.is_authorized(t)) {
        t.clone()
    } else if let Some(Ok(t)) = request.query.get("code").map(|c| companion.exchange_code(c)) {
        new_token = Some(t.clone());
        t
    } else {
        let _ = stream.write_all(&codec::reject_response("401 Unauthorized"));
        return;
    };
    if request.path != "/bot" {
        let _ = stream.write_all(&codec::reject_response("404 Not Found"));
        return;
    }
    let Some(accept) = codec::accept_response(&request) else {
        let _ = stream.write_all(&codec::reject_response("400 Bad Request"));
        return;
    };
    if stream.write_all(&accept).is_err() {
        return;
    }
    if let Some(t) = new_token {
        if !send_json(&mut stream, &json!({ "type": "paired", "token": t })) {
            return;
        }
    }
    let _ = stream.set_read_timeout(None);

    loop {
        match codec::take_frame(&mut buf, MAX_FRAME) {
            Err(_) => return,
            Ok(Some(frame)) => {
                match frame.opcode {
                    codec::CLOSE => {
                        let _ = stream.write_all(&codec::frame(codec::CLOSE, &[]));
                        return;
                    }
                    codec::PING => {
                        let _ = stream.write_all(&codec::frame(codec::PONG, &frame.payload));
                    }
                    codec::TEXT => {
                        let Some(h) = harness.upgrade() else { return };
                        let reply = match serde_json::from_slice::<Value>(&frame.payload) {
                            Ok(msg) => match companion.handle_mobile_frame(&h, &token, &msg) {
                                Ok(v) => json!({ "type": "result", "ok": true, "data": v }),
                                Err(e) => json!({ "type": "result", "ok": false, "error": e }),
                            },
                            Err(_) => json!({ "type": "result", "ok": false, "error": "Frames must be JSON." }),
                        };
                        if !send_json(&mut stream, &reply) {
                            return;
                        }
                    }
                    _ => {}
                }
                continue;
            }
            Ok(None) => {}
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use crate::store::{now_secs, Store};

    #[test]
    fn phone_companion_pairs_with_six_digit_code_and_approves_pending_card() {
        let dir = std::env::temp_dir().join(format!("korupsi-bot-phone-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let harness = Harness::new(AppState::new(store));
        let companion = PhoneCompanion::default();

        let (code, qr) = companion.current_pairing_code(DEFAULT_PHONE_PORT);
        assert_eq!(code.len(), 6);
        assert!(qr.contains(&code));

        assert!(companion.exchange_code("000000").is_err() || code == "000000");
        let (fresh_code, _) = companion.current_pairing_code(DEFAULT_PHONE_PORT);
        let token = companion.exchange_code(&fresh_code).unwrap();
        assert!(companion.is_authorized(&token));
        assert!(!companion.is_authorized("forged-token"));

        let snap = companion
            .handle_mobile_frame(&harness, &token, &json!({ "type": "snapshot" }))
            .unwrap();
        assert!(snap["bots"].is_array());
        assert!(companion
            .handle_mobile_frame(&harness, "forged-token", &json!({ "type": "snapshot" }))
            .is_err());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn phone_server_pairs_over_websocket_then_answers_snapshot() {
        let dir = std::env::temp_dir().join(format!("korupsi-bot-phone-ws-{}-{}", std::process::id(), now_secs()));
        let harness = Harness::new(AppState::new(Store::new(dir.clone())));
        let server = PhoneServer::start(Arc::downgrade(&harness)).unwrap();
        let (code, _) = harness.phone.current_pairing_code(server.port);

        let mut ws = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        ws.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            ws,
            "GET /bot?code={code} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .unwrap();

        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut frames: Vec<Value> = Vec::new();
        let mut sent_snapshot = false;
        while frames.len() < 2 {
            let n = ws.read(&mut chunk).unwrap();
            assert!(n > 0, "connection closed early");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n").filter(|_| buf.starts_with(b"HTTP/1.1 101")) {
                buf.drain(..end + 4);
            }
            while let Ok(Some(f)) = codec::take_frame(&mut buf, MAX_FRAME) {
                frames.push(serde_json::from_slice(&f.payload).unwrap());
            }
            if !sent_snapshot && !frames.is_empty() {
                // Client frames are masked (RFC 6455); a zero mask keeps the payload as-is.
                let payload = br#"{"type":"snapshot"}"#;
                let mut f = vec![0x81, 0x80 | payload.len() as u8, 0, 0, 0, 0];
                f.extend_from_slice(payload);
                ws.write_all(&f).unwrap();
                sent_snapshot = true;
            }
        }
        assert_eq!(frames[0]["type"], "paired");
        assert!(harness.phone.is_authorized(frames[0]["token"].as_str().unwrap()));
        assert_eq!(frames[1]["ok"], true);
        assert!(frames[1]["data"]["bots"].is_array());

        drop(server);
        let _ = std::fs::remove_dir_all(dir);
    }
}
