//! Just enough HTTP and WebSocket (RFC 6455) for the phone: parse the
//! upgrade request, answer it, read and write frames.

use std::collections::HashMap;

use base64::Engine;
use sha1::{Digest, Sha1};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub path: String,
    pub query: HashMap<String, String>,
    /// Lowercased names.
    pub headers: HashMap<String, String>,
}

/// A complete GET request at the start of `buffer`, and its length.
pub fn parse_request(buffer: &[u8]) -> Option<(Request, usize)> {
    let end = buffer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buffer[..end]);
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    if first.next()? != "GET" {
        return None;
    }
    let target = first.next()?;
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
        .collect();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect();
    Some((Request { path: path.to_owned(), query, headers }, end + 4))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or(()) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The 101 answer to a WebSocket upgrade; `None` if it isn't one.
pub fn accept_response(request: &Request) -> Option<Vec<u8>> {
    if request.headers.get("upgrade")?.to_lowercase() != "websocket" {
        return None;
    }
    let key = request.headers.get("sec-websocket-key")?;
    let digest = Sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    let accept = base64::engine::general_purpose::STANDARD.encode(digest);
    let mut head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n");
    if let Some(offered) = request.headers.get("sec-websocket-protocol").and_then(|p| p.split(',').next()) {
        head.push_str(&format!("Sec-WebSocket-Protocol: {}\r\n", offered.trim()));
    }
    head.push_str("\r\n");
    Some(head.into_bytes())
}

pub fn reject_response(status: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").into_bytes()
}

pub const CONTINUATION: u8 = 0;
pub const TEXT: u8 = 1;
pub const CLOSE: u8 = 8;
pub const PING: u8 = 9;
pub const PONG: u8 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooLarge;

/// Takes one whole frame off the front of `buffer` (unmasking it).
pub fn take_frame(buffer: &mut Vec<u8>, limit: usize) -> Result<Option<Frame>, TooLarge> {
    if buffer.len() < 2 {
        return Ok(None);
    }
    let fin = buffer[0] & 0x80 != 0;
    let opcode = buffer[0] & 0x0F;
    let masked = buffer[1] & 0x80 != 0;
    let (mut length, mut offset) = ((buffer[1] & 0x7F) as u64, 2usize);
    if length == 126 {
        if buffer.len() < 4 {
            return Ok(None);
        }
        length = u16::from_be_bytes([buffer[2], buffer[3]]) as u64;
        offset = 4;
    } else if length == 127 {
        if buffer.len() < 10 {
            return Ok(None);
        }
        let mut be = [0u8; 8];
        be.copy_from_slice(&buffer[2..10]);
        length = u64::from_be_bytes(be);
        offset = 10;
    }
    if length > limit as u64 {
        return Err(TooLarge);
    }
    let mask_len = if masked { 4 } else { 0 };
    let total = offset + mask_len + length as usize;
    if buffer.len() < total {
        return Ok(None);
    }
    let mask: Vec<u8> = buffer[offset..offset + mask_len].to_vec();
    let mut payload = buffer[offset + mask_len..total].to_vec();
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    buffer.drain(..total);
    Ok(Some(Frame { fin, opcode, payload }))
}

/// A whole, unmasked frame (servers don't mask).
pub fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => out.push(n as u8),
        n if n <= u16::MAX as usize => {
            out.push(126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake() {
        // RFC 6455's example key.
        let req = b"GET /ws?token=a%2Bb&pin=123456 HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\nextra";
        let (r, used) = parse_request(req).unwrap();
        assert_eq!(&req[used..], b"extra");
        assert_eq!(r.path, "/ws");
        assert_eq!(r.query["token"], "a+b");
        assert_eq!(r.query["pin"], "123456");
        // A stray % before non-ASCII text must not panic.
        assert_eq!(percent_decode("%é"), "%é");
        let answer = String::from_utf8(accept_response(&r).unwrap()).unwrap();
        assert!(answer.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert!(parse_request(b"POST / HTTP/1.1\r\n\r\n").is_none());
        assert!(parse_request(b"GET / HTTP/1.1\r\n").is_none(), "incomplete");
    }

    #[test]
    fn frames() {
        // A masked client frame "Hi".
        let mask = [1u8, 2, 3, 4];
        let mut buf = vec![0x81, 0x80 | 2, 1, 2, 3, 4, b'H' ^ mask[0], b'i' ^ mask[1]];
        let f = take_frame(&mut buf, 100).unwrap().unwrap();
        assert_eq!((f.fin, f.opcode, f.payload.as_slice()), (true, TEXT, &b"Hi"[..]));
        assert!(buf.is_empty());
        for len in [5, 300, 70_000] {
            let mut out = frame(TEXT, &vec![b'x'; len]);
            assert_eq!(take_frame(&mut out, 1 << 20).unwrap().unwrap().payload.len(), len);
        }
        let mut big = frame(TEXT, &[0; 300]);
        assert_eq!(take_frame(&mut big, 100), Err(TooLarge));
        let mut partial = frame(TEXT, b"hello")[..4].to_vec();
        assert_eq!(take_frame(&mut partial, 100), Ok(None));
    }
}
