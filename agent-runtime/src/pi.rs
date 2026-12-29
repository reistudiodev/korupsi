//! Pi RPC agent runtime wrapper (`agent_backends::pi`), unlocking tool-using
//! API & local providers (OpenRouter, Anthropic, OpenAI, DeepSeek, Mistral,
//! Ollama) over Makelar's RPC mode when the `makelar` binary is installed.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use agent_backends::backend::Backend;
use agent_backends::events::Event as Makelar;
use agent_backends::pi::{self, StartOptions};
use agent_backends::settings::Settings;
use serde_json::Value;

use crate::event::Event;
use crate::grok::Translator;
use crate::op::Op;

static GENERATION: AtomicU64 = AtomicU64::new(5 << 32);

pub struct PiEngine {
    pub generation: u64,
    backend: Backend,
    translator: Arc<Mutex<Translator>>,
    events: mpsc::Sender<Delivery>,
}

enum Delivery {
    Event(Event),
    Exit(String),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PiEngine {
    pub fn send(&self, op: &Op) -> io::Result<()> {
        match op {
            Op::Prompt { text, images, .. } => {
                let imgs: Vec<_> = images.iter().map(|i| (i.path.clone(), i.media_type.clone(), i.data.clone())).collect();
                self.backend.prompt(text, &imgs)
            }
            Op::Answer { request_id, reply } => {
                let answer = lock(&self.translator).reply(request_id, reply);
                match answer {
                    Some(ans) => self.backend.reply(request_id, &ans),
                    None => Ok(()),
                }
            }
            Op::Interrupt { .. } => self.backend.abort(),
            Op::SetMode { .. } => Ok(()),
            Op::Control { request_id, .. } => {
                let _ = self.events.send(Delivery::Event(Event::ControlResponse {
                    request_id: request_id.clone(),
                    error: Some("Not supported by Pi engine.".into()),
                    response: Value::Null,
                }));
                Ok(())
            }
        }
    }
}

impl Drop for PiEngine {
    fn drop(&mut self) {
        self.backend.kill();
    }
}

pub fn is_available(custom_path: Option<&str>) -> bool {
    pi::locate(custom_path).is_ok()
}

#[expect(clippy::too_many_arguments, reason = "each argument is a separate pi launch setting")]
pub fn start(
    settings: &Settings,
    api_key: Option<&str>,
    data_dir: &Path,
    workspace: Option<&str>,
    resume: Option<&str>,
    custom_makelar: Option<&str>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<PiEngine, String> {
    let install = pi::locate(custom_makelar)?;
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let exts = pi::install_extensions(data_dir, false, false, true).map_err(|e| e.to_string())?;
    let session_dir = data_dir.join("pi-sessions");
    std::fs::create_dir_all(&session_dir).map_err(|e| e.to_string())?;

    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let translator = Arc::new(Mutex::new(Translator::new(&settings.model)));
    let (tx, rx) = mpsc::channel::<Delivery>();
    std::thread::spawn(move || {
        for item in rx {
            match item {
                Delivery::Event(ev) => on_event(ev),
                Delivery::Exit(err) => return on_exit(err, generation),
            }
        }
    });

    let (events, exits, reader) = (tx.clone(), tx.clone(), Arc::clone(&translator));
    let deliver = move |ev: Makelar| {
        for out in lock(&reader).event(ev) {
            let _ = events.send(Delivery::Event(out));
        }
    };
    let exited = move |stderr: String| {
        let _ = exits.send(Delivery::Exit(stderr));
    };

    let opts = StartOptions {
        install: &install,
        settings,
        api_key,
        workspace,
        session_dir: Some(&session_dir),
        resume,
        extensions: &exts,
        rtk: None,
        graph: None,
        trust_project: false,
        mcp_enabled: true,
    };
    let session = pi::Session::start(opts, deliver, exited).map_err(|e| e.to_string())?;
    Ok(PiEngine {
        generation,
        backend: Backend::Pi(session),
        translator,
        events: tx,
    })
}
