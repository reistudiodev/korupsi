//! Custom CLI runtime adapter for Bring-Your-Own-Agent scripts and binaries.
//!
//! Supports two protocols:
//! - [`CustomProtocol::PlainText`]: runs `<binary> <args>` once per prompt,
//!   passing the prompt via stdin and streaming stdout as assistant text.
//! - [`CustomProtocol::StreamJson`]: runs a long-lived process speaking
//!   Claude-compatible `stream-json` lines on stdin/stdout.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::claude_events;
use crate::claude_wire;
use crate::event::Event;
use crate::op::Op;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CustomProtocol {
    #[default]
    PlainText,
    StreamJson,
}

#[derive(Debug, Clone, Default)]
pub struct CustomOptions {
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workspace: Option<String>,
    pub protocol: CustomProtocol,
    pub system_prompt: Option<String>,
}

enum Mode {
    PlainText {
        tx: mpsc::Sender<PlainMsg>,
        active_child: Arc<Mutex<Option<Child>>>,
        stopped: Arc<AtomicBool>,
    },
    StreamJson {
        child: Arc<Mutex<Child>>,
        stdin: Mutex<ChildStdin>,
    },
}

enum PlainMsg {
    Prompt(String),
    Stop,
}

pub struct CustomEngine {
    pub generation: u64,
    mode: Mode,
}

static GENERATION: AtomicU64 = AtomicU64::new(4 << 32);

impl CustomEngine {
    pub fn start(
        options: CustomOptions,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String, u64) + Send + 'static,
    ) -> Result<Self, String> {
        if options.binary.as_os_str().is_empty() {
            return Err("Custom CLI binary path is not configured.".into());
        }
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        match options.protocol {
            CustomProtocol::StreamJson => Self::start_stream_json(generation, options, on_event, on_exit),
            CustomProtocol::PlainText => Self::start_plain_text(generation, options, on_event, on_exit),
        }
    }

    fn start_stream_json(
        generation: u64,
        options: CustomOptions,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String, u64) + Send + 'static,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(&options.binary);
        cmd.args(&options.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(ws) = options.workspace.as_deref().filter(|w| !w.is_empty()) {
            cmd.current_dir(ws);
        }
        if let Some(prompt) = options.system_prompt.as_deref().filter(|s| !s.is_empty()) {
            cmd.env("KORUPSI_BOT_SYSTEM_PROMPT", prompt);
        }
        for (k, v) in &options.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("Failed to start custom CLI: {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| "Custom CLI has no stdin".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "Custom CLI has no stdout".to_string())?;
        let stderr = child.stderr.take().ok_or_else(|| "Custom CLI has no stderr".to_string())?;
        let child = Arc::new(Mutex::new(child));

        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let tail_w = tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("custom-cli: {line}");
                let mut t = tail_w.lock().unwrap_or_else(|e| e.into_inner());
                t.push(line);
                if t.len() > 8 {
                    t.remove(0);
                }
            }
        });

        let waiter = child.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                for ev in claude_events::parse(&line) {
                    on_event(ev);
                }
            }
            let _ = waiter.lock().unwrap_or_else(|e| e.into_inner()).wait();
            let err = tail.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
            on_exit(err, generation);
        });

        Ok(Self { generation, mode: Mode::StreamJson { child, stdin: Mutex::new(stdin) } })
    }

    fn start_plain_text(
        generation: u64,
        options: CustomOptions,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String, u64) + Send + 'static,
    ) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<PlainMsg>();
        let active_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let stopped = Arc::new(AtomicBool::new(false));
        let child_slot = active_child.clone();
        let stop_flag = stopped.clone();

        std::thread::spawn(move || {
            let mut last_err = String::new();
            for msg in rx {
                match msg {
                    PlainMsg::Stop => break,
                    PlainMsg::Prompt(prompt) => {
                        let started = Instant::now();
                        let mut cmd = Command::new(&options.binary);
                        cmd.args(&options.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
                        if let Some(ws) = options.workspace.as_deref().filter(|w| !w.is_empty()) {
                            cmd.current_dir(ws);
                        }
                        if let Some(sys) = options.system_prompt.as_deref().filter(|s| !s.is_empty()) {
                            cmd.env("KORUPSI_BOT_SYSTEM_PROMPT", sys);
                        }
                        for (k, v) in &options.env {
                            cmd.env(k, v);
                        }
                        let mut child = match cmd.spawn() {
                            Ok(c) => c,
                            Err(e) => {
                                last_err = format!("Failed to start custom CLI: {e}");
                                on_event(Event::Result {
                                    is_error: true,
                                    text: last_err.clone(),
                                    cost_usd: None,
                                    duration_ms: Some(started.elapsed().as_millis() as u64),
                                    context_window: None,
                                });
                                continue;
                            }
                        };
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(prompt.as_bytes());
                            let _ = stdin.write_all(b"\n");
                        }
                        let stdout = child.stdout.take();
                        let stderr = child.stderr.take();
                        *child_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);

                        let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
                        let tail_w = stderr_tail.clone();
                        let err_thread = stderr.map(|se| {
                            std::thread::spawn(move || {
                                for line in BufReader::new(se).lines().map_while(Result::ok) {
                                    let mut t = tail_w.lock().unwrap_or_else(|e| e.into_inner());
                                    t.push(line);
                                    if t.len() > 8 {
                                        t.remove(0);
                                    }
                                }
                            })
                        });

                        let mut full = String::new();
                        if let Some(so) = stdout {
                            for line in BufReader::new(so).lines().map_while(Result::ok) {
                                if !full.is_empty() {
                                    full.push('\n');
                                    on_event(Event::TextDelta("\n".into()));
                                }
                                full.push_str(&line);
                                on_event(Event::TextDelta(line));
                            }
                        }
                        let status = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take().and_then(|mut c| c.wait().ok());
                        if let Some(h) = err_thread {
                            let _ = h.join();
                        }
                        let tail = stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
                        if !full.is_empty() {
                            on_event(Event::Text(full));
                        }
                        if !stop_flag.load(Ordering::Relaxed) {
                            let failed = status.is_some_and(|s| !s.success());
                            on_event(Event::Result {
                                is_error: failed,
                                text: if failed { tail.clone() } else { String::new() },
                                cost_usd: None,
                                duration_ms: Some(started.elapsed().as_millis() as u64),
                                context_window: None,
                            });
                        }
                        last_err = tail;
                    }
                }
            }
            on_exit(last_err, generation);
        });

        Ok(Self { generation, mode: Mode::PlainText { tx, active_child, stopped } })
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        match &self.mode {
            Mode::PlainText { tx, active_child, .. } => match op {
                Op::Prompt { text, .. } => tx.send(PlainMsg::Prompt(text.clone())).map_err(|e| io::Error::other(e.to_string())),
                Op::Interrupt { .. } => {
                    if let Some(child) = active_child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        let _ = child.kill();
                    }
                    Ok(())
                }
                Op::Answer { .. } | Op::SetMode { .. } | Op::Control { .. } => Ok(()),
            },
            Mode::StreamJson { stdin, child } => match op {
                Op::Interrupt { .. } => {
                    let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
                    Ok(())
                }
                other => {
                    if let Some(msg) = claude_wire::message(other) {
                        let mut out = stdin.lock().unwrap_or_else(|e| e.into_inner());
                        writeln!(out, "{msg}")?;
                        out.flush()?;
                    }
                    Ok(())
                }
            },
        }
    }
}

impl Drop for CustomEngine {
    fn drop(&mut self) {
        match &self.mode {
            Mode::PlainText { tx, active_child, stopped } => {
                stopped.store(true, Ordering::Relaxed);
                let _ = tx.send(PlainMsg::Stop);
                if let Some(child) = active_child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    let _ = child.kill();
                }
            }
            Mode::StreamJson { child, .. } => {
                let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn plain_text_custom_cli_echoes_prompt_as_text_and_result() {
        let (tx, rx) = mpsc::channel();
        let (bin, args) = if cfg!(windows) {
            (PathBuf::from("cmd"), vec!["/C".into(), "more".into()])
        } else {
            (PathBuf::from("/bin/cat"), Vec::new())
        };
        let engine = CustomEngine::start(
            CustomOptions { binary: bin, args, protocol: CustomProtocol::PlainText, ..CustomOptions::default() },
            move |ev| {
                let _ = tx.send(ev);
            },
            |_, _| {},
        )
        .unwrap();
        engine.send(&Op::prompt("hello custom", &[])).unwrap();

        let mut got_text = false;
        let mut got_result = false;
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(3)) {
            match ev {
                Event::Text(t) if t.contains("hello custom") => got_text = true,
                Event::Result { is_error: false, .. } => {
                    got_result = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(got_text, "expected Text event from custom CLI");
        assert!(got_result, "expected clean Result event from custom CLI");
    }
}
