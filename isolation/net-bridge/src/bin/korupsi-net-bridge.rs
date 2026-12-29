//! `korupsi-net-bridge`: runs inside an isolated container
//! (`docker exec -i <cid> /opt/korupsi/korupsi-net-bridge`), listens on
//! `127.0.0.1:18081` and relays every connection over stdin/stdout frames to
//! the host's network gate. It never connects anywhere itself.

use std::collections::HashMap;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use korupsi_net_bridge::{read_frame, write_frame, CLOSE, DATA, MAX_PAYLOAD, OPEN, PROXY_PORT};

type Out = Arc<Mutex<BufWriter<io::Stdout>>>;
type Conns = Arc<Mutex<HashMap<u32, TcpStream>>>;

fn main() {
    let listener = match TcpListener::bind(("127.0.0.1", PROXY_PORT)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("korupsi-net-bridge: listen on 127.0.0.1:{PROXY_PORT}: {e}");
            std::process::exit(1);
        }
    };
    let out: Out = Arc::new(Mutex::new(BufWriter::new(io::stdout())));
    let conns: Conns = Arc::default();

    {
        let (out, conns) = (out.clone(), conns.clone());
        thread::spawn(move || accept(listener, out, conns));
    }

    // From the host: bytes for a connection, or its end. The host gone
    // (stdin closed) ends the bridge.
    let mut input = BufReader::new(io::stdin());
    while let Ok(Some((kind, id, payload))) = read_frame(&mut input) {
        let stream = conns.lock().unwrap_or_else(PoisonError::into_inner).get(&id).and_then(|s| s.try_clone().ok());
        let Some(mut stream) = stream else { continue };
        match kind {
            DATA
                if stream.write_all(&payload).is_err() => {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            CLOSE => {
                let _ = stream.shutdown(Shutdown::Both);
                conns.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            }
            _ => {}
        }
    }
    std::process::exit(0);
}

fn accept(listener: TcpListener, out: Out, conns: Conns) {
    let mut next: u32 = 0;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        next = next.wrapping_add(1);
        let id = next;
        let Ok(reader) = stream.try_clone() else { continue };
        conns.lock().unwrap_or_else(PoisonError::into_inner).insert(id, stream);
        if send(&out, OPEN, id, &[]).is_err() {
            return;
        }
        let (out, conns) = (out.clone(), conns.clone());
        thread::spawn(move || relay(reader, id, out, conns));
    }
}

/// The connection's bytes to the host, then its end.
fn relay(mut reader: TcpStream, id: u32, out: Out, conns: Conns) {
    let mut buf = vec![0u8; MAX_PAYLOAD];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if send(&out, DATA, id, &buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = send(&out, CLOSE, id, &[]);
    conns.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
}

fn send(out: &Out, kind: u8, id: u32, payload: &[u8]) -> io::Result<()> {
    write_frame(&mut *out.lock().unwrap_or_else(PoisonError::into_inner), kind, id, payload)
}
