//! Misbehaves on request so plugin-host's resource limits can be tested.
//! `ui:event {type: "stress", mode}`: `loop` burns CPU, `leak` grows memory,
//! `hang` stops answering (including heartbeats), `crash` aborts.
//! `--crash-on-start` exits immediately, for the restart circuit breaker.

use std::time::Duration;

use korupsi_plugin_sdk::{run, send_ui_update, Plugin};
use serde_json::{json, Value};

#[derive(Default)]
struct Stress {
    workspace: Option<String>,
}

fn path(params: &Value) -> &str {
    params["path"].as_str().unwrap_or("")
}

fn probe(result: std::io::Result<()>) {
    send_ui_update(match result {
        Ok(()) => json!({ "type": "probe", "ok": true }),
        Err(e) => json!({ "type": "probe", "ok": false, "error": e.to_string() }),
    });
}

impl Plugin for Stress {
    fn on_initialize(&mut self, params: &korupsi_plugin_sdk::protocol::InitializeParams) {
        self.workspace = params.workspace.clone();
    }

    fn on_ui_event(&mut self, params: Value) {
        if params["type"] != "stress" {
            return;
        }
        match params["mode"].as_str() {
            Some("loop") => {
                let mut x: u64 = 0;
                loop {
                    x = std::hint::black_box(x.wrapping_add(1));
                }
            }
            Some("leak") => {
                let mut hoard: Vec<Vec<u8>> = Vec::new();
                loop {
                    // Touch every page so it counts toward the footprint.
                    hoard.push(vec![1u8; 8 * 1024 * 1024]);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Some("hang") => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
            Some("crash") => std::process::abort(),
            // Sandbox probes: report whether the OS allowed the operation.
            Some("read") => probe(std::fs::read(path(&params)).map(|_| ())),
            Some("write") => probe(std::fs::write(path(&params), b"x")),
            // Bounded connect: Windows AppContainer WFP silently drops blocked
            // SYN packets (~21s Winsock timeout) instead of failing right away.
            Some("connect") => {
                let result = params["addr"]
                    .as_str()
                    .unwrap_or("")
                    .parse::<std::net::SocketAddr>()
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
                    .and_then(|addr| std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)))
                    .map(|_| ());
                probe(result);
            }
            Some("whoami") => send_ui_update(json!({
                "type": "whoami",
                "cwd": std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default(),
                "workspace": self.workspace,
            })),
            _ => send_ui_update(json!({ "type": "stress:ready" })),
        }
    }
}

fn main() {
    if std::env::args().any(|a| a == "--crash-on-start") {
        std::process::exit(3);
    }
    run(Stress::default());
}
