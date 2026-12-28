//! Optional local HTTP Bot API (`127.0.0.1:8801`, **disabled by default**),
//! gated by per-bot bearer keys stored in OS Keychain.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agent_backends::keychain;
use serde_json::{json, Value};

pub const DEFAULT_BOT_API_PORT: u16 = 8801;

pub type BotApiHandler = Arc<dyn Fn(&str, &str) -> Result<String, String> + Send + Sync + 'static>;

pub struct BotApiServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for BotApiServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

pub fn get_or_create_bot_api_key(bot_id: &str) -> String {
    let acct = format!("korupsi-bot-api:{bot_id}");
    if let Some(existing) = keychain::get(&acct) {
        return existing;
    }
    let tok = korupsi_phone::pairing::new_token();
    let _ = keychain::set(&acct, &tok);
    tok
}

impl BotApiServer {
    pub fn start(port: u16, handler: BotApiHandler) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
            .map_err(|e| format!("Failed to bind Bot API: {e}"))?;
        let bound_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                let h = Arc::clone(&handler);
                std::thread::spawn(move || {
                    let _ = serve_bot_api_conn(stream, &h);
                });
            }
        });

        Ok(Self { port: bound_port, stop })
    }
}

fn serve_bot_api_conn(mut stream: TcpStream, handler: &BotApiHandler) -> Result<(), String> {
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut req_line = String::new();
    reader.read_line(&mut req_line).map_err(|e| e.to_string())?;
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 || parts[0] != "POST" {
        return write_json(&mut stream, 405, &json!({ "error": "Method not allowed" }));
    }
    let path = parts[1];
    let Some(bot_id) = path
        .strip_prefix("/v1/bots/")
        .and_then(|r| r.strip_suffix("/message"))
    else {
        return write_json(&mut stream, 404, &json!({ "error": "Not found" }));
    };

    let mut content_len = 0usize;
    let mut bearer = String::new();
    loop {
        let mut hdr = String::new();
        let n = reader.read_line(&mut hdr).map_err(|e| e.to_string())?;
        if n == 0 || hdr == "\r\n" || hdr == "\n" {
            break;
        }
        if let Some((k, v)) = hdr.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            if kl == "content-length" {
                content_len = v.trim().parse().unwrap_or(0);
            } else if kl == "authorization" {
                bearer = v.trim().strip_prefix("Bearer ").unwrap_or(v.trim()).to_string();
            }
        }
    }

    let expected = get_or_create_bot_api_key(bot_id);
    if bearer.is_empty() || !korupsi_phone::pairing::constant_time_eq(&bearer, &expected) {
        return write_json(&mut stream, 401, &json!({ "error": "Unauthorized" }));
    }

    let mut body = vec![0u8; content_len.min(256 * 1024)];
    reader.read_exact(&mut body).map_err(|e| e.to_string())?;
    let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let prompt = payload["prompt"].as_str().or_else(|| payload["message"].as_str()).unwrap_or_default();
    match handler(bot_id, prompt) {
        Ok(reply) => write_json(&mut stream, 200, &json!({ "ok": true, "reply": reply })),
        Err(err) => write_json(&mut stream, 400, &json!({ "ok": false, "error": err })),
    }
}

fn write_json(stream: &mut TcpStream, status: u16, body: &Value) -> Result<(), String> {
    let raw = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Method Not Allowed",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
        raw.len()
    );
    stream.write_all(resp.as_bytes()).map_err(|e| e.to_string())
}
