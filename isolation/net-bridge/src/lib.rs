//! The frames `korupsi-net-bridge` (inside an isolated container) and the
//! host's network gate (`korupsi_isolation::net_gate`) exchange over the
//! bridge's stdin and stdout.
//!
//! The container runs with `--network=none`; its only way out is this
//! stdio pipe. The bridge listens on `127.0.0.1:PROXY_PORT` (programs find
//! it through `HTTPS_PROXY`) and relays each connection's bytes as they are:
//! it decides nothing, so code that replaces it gains nothing. The host reads
//! the proxy request, asks its policy (or the user), and connects.
//!
//! A frame: kind (1 byte), connection id (u32, big-endian), payload length
//! (u32, big-endian), payload.

use std::io::{self, Read, Write};

/// The port the bridge listens on, inside the container.
pub const PROXY_PORT: u16 = 18081;

/// A new connection (no payload).
pub const OPEN: u8 = 1;
/// Bytes for a connection.
pub const DATA: u8 = 2;
/// A connection ended (no payload).
pub const CLOSE: u8 = 3;

/// The largest payload one frame carries.
pub const MAX_PAYLOAD: usize = 64 * 1024;

/// Writes one frame and flushes it.
pub fn write_frame(w: &mut impl Write, kind: u8, id: u32, payload: &[u8]) -> io::Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "payload too large"))?;
    let mut head = [0u8; 9];
    head[0] = kind;
    head[1..5].copy_from_slice(&id.to_be_bytes());
    head[5..9].copy_from_slice(&len.to_be_bytes());
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

/// Reads one frame; `None` at a clean end of the stream.
pub fn read_frame(r: &mut impl Read) -> io::Result<Option<(u8, u32, Vec<u8>)>> {
    let mut head = [0u8; 9];
    match r.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let id = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
    let len = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("frame of {len} bytes")));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Some((head[0], id, payload)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_end_cleanly() {
        let mut buf = Vec::new();
        write_frame(&mut buf, OPEN, 7, b"").unwrap();
        write_frame(&mut buf, DATA, 7, b"CONNECT a:443 HTTP/1.1\r\n\r\n").unwrap();
        write_frame(&mut buf, CLOSE, 7, b"").unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_frame(&mut r).unwrap(), Some((OPEN, 7, vec![])));
        assert_eq!(read_frame(&mut r).unwrap().unwrap().2, b"CONNECT a:443 HTTP/1.1\r\n\r\n");
        assert_eq!(read_frame(&mut r).unwrap(), Some((CLOSE, 7, vec![])));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }

    #[test]
    fn an_oversized_frame_is_refused() {
        let mut head = vec![DATA, 0, 0, 0, 1];
        head.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(read_frame(&mut head.as_slice()).is_err());
    }
}
