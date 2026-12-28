//! A small, blocking Chrome DevTools Protocol client over one WebSocket
//! (RFC 6455, client side: frames masked, one request at a time).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use base64::Engine;
use korupsi_phone::codec::{self, Frame};
use serde_json::{json, Value};

/// Largest message read (a full-page screenshot fits).
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// Why a connection to Chrome failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// Nothing listens: Chrome is closed or its remote debugging is off.
    NotListening(String),
    /// Something listens but never let us in: Chrome may be waiting for the person to click Allow.
    NoAnswer(String),
}

pub struct Cdp {
    stream: TcpStream,
    buffer: Vec<u8>,
    next_id: u64,
    timeout: Duration,
}

impl Cdp {
    /// Opens `ws://127.0.0.1:{port}{path}`. Chrome's own "Allow remote
    /// debugging" switch asks the person to allow the connection, so the
    /// handshake may wait on them for a while.
    pub fn connect(port: u16, path: &str, handshake_timeout: Duration) -> Result<Self, ConnectError> {
        use ConnectError::NoAnswer;
        let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| ConnectError::NotListening(format!("port {port}: {e}")))?;
        stream.set_nodelay(true).ok();
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(|e| NoAnswer(format!("RNG error: {e}")))?;
        let key = base64::engine::general_purpose::STANDARD.encode(key);
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).map_err(|e| NoAnswer(e.to_string()))?;
        stream.set_read_timeout(Some(handshake_timeout)).ok();
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
            let n = stream.read(&mut chunk).map_err(|e| NoAnswer(format!("no answer: {e}")))?;
            if n == 0 {
                return Err(NoAnswer("Chrome closed the connection: it was refused.".into()));
            }
            buffer.extend_from_slice(&chunk[..n]);
            if buffer.len() > 16 * 1024 {
                return Err(NoAnswer("Chrome sent an unexpected answer.".into()));
            }
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
        if !head.starts_with("HTTP/1.1 101") {
            let status = head.lines().next().unwrap_or_default().to_string();
            return Err(NoAnswer(format!("Chrome refused the connection ({status}).")));
        }
        buffer.drain(..head_end);
        Ok(Self { stream, buffer, next_id: 0, timeout: Duration::from_secs(30) })
    }

    /// Sends `method` (to a page when `session` is set) and returns its
    /// `result`; events that arrive meanwhile are dropped.
    pub fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            message["sessionId"] = json!(s);
        }
        self.send_text(&message.to_string())?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now()).ok_or_else(|| format!("Chrome did not answer {method} in time."))?;
            let text = self.read_message(left)?;
            let Ok(reply) = serde_json::from_str::<Value>(&text) else { continue };
            if reply["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(err) = reply.get("error") {
                return Err(format!("{method}: {}", err["message"].as_str().unwrap_or("failed")));
            }
            return Ok(reply["result"].clone());
        }
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        let frame = masked_frame(codec::TEXT, text.as_bytes())?;
        self.stream.write_all(&frame).map_err(|e| format!("Lost the Chrome connection: {e}"))
    }

    /// One whole text message (continuation frames joined; pings answered).
    fn read_message(&mut self, wait: Duration) -> Result<String, String> {
        let mut message: Vec<u8> = Vec::new();
        let deadline = Instant::now() + wait;
        loop {
            match codec::take_frame(&mut self.buffer, MAX_MESSAGE) {
                Err(_) => return Err("Chrome sent a message that is too large.".into()),
                Ok(Some(Frame { fin, opcode, payload })) => match opcode {
                    codec::PING => {
                        let pong = masked_frame(codec::PONG, &payload)?;
                        self.stream.write_all(&pong).map_err(|e| e.to_string())?;
                    }
                    codec::CLOSE => return Err("Chrome closed the connection.".into()),
                    codec::PONG => {}
                    _ => {
                        message.extend_from_slice(&payload);
                        if message.len() > MAX_MESSAGE {
                            return Err("Chrome sent a message that is too large.".into());
                        }
                        if fin {
                            return Ok(String::from_utf8_lossy(&message).into_owned());
                        }
                    }
                },
                Ok(None) => {
                    let left = deadline.checked_duration_since(Instant::now()).ok_or("Chrome did not answer in time.")?;
                    self.stream.set_read_timeout(Some(left.max(Duration::from_millis(1)))).ok();
                    let mut chunk = [0u8; 64 * 1024];
                    let n = self.stream.read(&mut chunk).map_err(|e| format!("Chrome did not answer in time: {e}"))?;
                    if n == 0 {
                        return Err("Chrome closed the connection.".into());
                    }
                    self.buffer.extend_from_slice(&chunk[..n]);
                }
            }
        }
    }
}

impl Drop for Cdp {
    fn drop(&mut self) {
        if let Ok(close) = masked_frame(codec::CLOSE, &[]) {
            let _ = self.stream.write_all(&close);
        }
    }
}

/// A whole client frame: clients must mask what they send.
fn masked_frame(opcode: u8, payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut mask = [0u8; 4];
    getrandom::fill(&mut mask).map_err(|e| format!("RNG error: {e}"))?;
    let mut out = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => out.push(0x80 | n as u8),
        n if n <= u16::MAX as usize => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_port_and_a_silent_one_fail_differently() {
        // Nothing listening: Chrome is closed or sharing is off.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        assert!(matches!(Cdp::connect(port, "/devtools/browser", Duration::from_millis(300)), Err(ConnectError::NotListening(_))));
        // Listening but never answering: Chrome waiting on the person's Allow.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let held = std::thread::spawn(move || {
            silent.accept().map(|(s, _)| {
                std::thread::sleep(Duration::from_millis(800));
                drop(s);
            })
        });
        assert!(matches!(Cdp::connect(port, "/devtools/browser", Duration::from_millis(300)), Err(ConnectError::NoAnswer(_))));
        let _ = held.join();
    }

    #[test]
    fn a_masked_frame_unmasks_to_its_payload() {
        for len in [0usize, 5, 125, 126, 70_000] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut buf = masked_frame(codec::TEXT, &payload).unwrap();
            assert_ne!(buf[1] & 0x80, 0, "client frames are masked");
            let frame = codec::take_frame(&mut buf, MAX_MESSAGE).unwrap().unwrap();
            assert_eq!(frame.payload, payload);
            assert!(frame.fin);
            assert!(buf.is_empty());
        }
    }
}
