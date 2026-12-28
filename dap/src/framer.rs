//! DAP's wire format: `Content-Length: N\r\n\r\n` then N bytes of JSON.

use serde_json::Value;

#[derive(Default)]
pub struct Framer {
    buffer: Vec<u8>,
}

pub fn encode(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

impl Framer {
    /// Adds bytes from the adapter; returns every message now complete.
    pub fn append(&mut self, data: &[u8]) -> Vec<Value> {
        self.buffer.extend_from_slice(data);
        let mut out = Vec::new();
        while let Some(header_end) = find(&self.buffer, b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&self.buffer[..header_end]);
            let Some(length) = content_length(&header) else {
                // Not a header we understand: skip it.
                self.buffer.drain(..header_end + 4);
                continue;
            };
            let end = header_end + 4 + length;
            if self.buffer.len() < end {
                break;
            }
            if let Ok(msg) = serde_json::from_slice::<Value>(&self.buffer[header_end + 4..end]) {
                out.push(msg);
            }
            self.buffer.drain(..end);
        }
        out
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn content_length(header: &str) -> Option<usize> {
    header.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim().eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_split_and_joined_messages() {
        let a = encode(&json!({"seq": 1, "type": "event", "event": "stopped"}));
        let b = encode(&json!({"seq": 2, "type": "response", "body": {"x": "é"}}));
        let all: Vec<u8> = [a.clone(), b.clone()].concat();
        let mut f = Framer::default();
        // Byte by byte: nothing until each message is whole.
        let mut got = Vec::new();
        for byte in &all {
            got.extend(f.append(std::slice::from_ref(byte)));
        }
        assert_eq!(got.len(), 2);
        assert_eq!(got[1]["body"]["x"], "é");
        let mut f = Framer::default();
        assert_eq!(f.append(&[b"X-Junk: 1\r\n\r\n".as_slice(), &a].concat()).len(), 1);
    }
}
