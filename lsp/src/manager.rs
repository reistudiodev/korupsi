//! Every language server the editor uses, run from one worker thread:
//! documents open, change, save and close here; a server is started the
//! first time a document of its language opens under a project root, and
//! started again (its documents opened again) if it crashes, up to three
//! times in three minutes. Calls never block: they queue for the worker,
//! and answers come back on channels; what servers send unasked comes out
//! as [`Event`]s on the callback.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ropey::Rope;
use serde_json::{json, Value};

use crate::client::{LspClient, Reply, ServerEvent};
use crate::config::{root_for, Config};
use crate::error::LspError;
use crate::types::{Diagnostic, TextChange};

/// How long a server may take to answer `initialize` (rust-analyzer on a
/// big workspace answers fast; indexing comes after, as progress).
const INIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The problems a server found in a file (all of them: replaces any before).
    Diagnostics { path: PathBuf, items: Vec<Diagnostic> },
    /// What a server is doing ("Indexing 40%"); empty when it's idle.
    Status { server: String, text: String },
    /// Something the user should be told (a server isn't installed, crashed,
    /// or asked to show a message).
    Message(String),
    /// A server asks for a `WorkspaceEdit` to be applied (a code action's
    /// command did its work this way); answer with whether it was.
    ApplyEdit { edit: Value, respond: Responder },
}

/// Answers a server's request (`Event::ApplyEdit`) once.
#[derive(Clone)]
pub struct Responder(Arc<dyn Fn(bool) + Send + Sync>);

impl Responder {
    pub fn answer(&self, applied: bool) {
        (self.0)(applied)
    }
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Responder")
    }
}

impl PartialEq for Responder {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

enum Cmd {
    Configure(Config),
    Open { path: PathBuf, workspace: PathBuf, text: Rope },
    Change { path: PathBuf, change: TextChange, text: Rope },
    Save { path: PathBuf },
    Close { path: PathBuf },
    Request { path: PathBuf, method: String, params: Value, reply: Reply },
    Capabilities { path: PathBuf, reply: Sender<Option<Value>> },
    /// A server's process ended (from its reader thread).
    Exited { key: Key, client: usize },
    StopAll,
}

/// A server per (its name, project root).
type Key = (String, PathBuf);

/// The language servers: cheap to clone, every clone talks to one worker.
#[derive(Clone)]
pub struct Lsp {
    tx: Sender<Cmd>,
}

impl Lsp {
    pub fn new(config: Config, on_event: impl Fn(Event) + Send + Sync + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker_tx = tx.clone();
        std::thread::Builder::new()
            .name("korupsi-lsp".into())
            .spawn(move || Worker::new(config, Arc::new(on_event), worker_tx).run(rx))
            .expect("the LSP thread starts");
        Self { tx }
    }

    pub fn configure(&self, config: Config) {
        let _ = self.tx.send(Cmd::Configure(config));
    }

    /// A file opened in the editor; `workspace` is the folder open in its
    /// window (where to stop looking for a project root).
    pub fn open(&self, path: &Path, workspace: &Path, text: Rope) {
        let _ = self.tx.send(Cmd::Open { path: path.to_owned(), workspace: workspace.to_owned(), text });
    }

    /// The text changed: `change` from the text sent last, `text` the
    /// whole text now.
    pub fn change(&self, path: &Path, change: TextChange, text: Rope) {
        let _ = self.tx.send(Cmd::Change { path: path.to_owned(), change, text });
    }

    pub fn save(&self, path: &Path) {
        let _ = self.tx.send(Cmd::Save { path: path.to_owned() });
    }

    pub fn close(&self, path: &Path) {
        let _ = self.tx.send(Cmd::Close { path: path.to_owned() });
    }

    /// A request about the open file `path`; the answer comes on the
    /// returned channel (an error when no server serves the file).
    pub fn request(&self, path: &Path, method: &str, params: Value) -> Receiver<Result<Value, LspError>> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.send(Cmd::Request { path: path.to_owned(), method: method.to_owned(), params, reply });
        rx
    }

    /// The capabilities of the server serving `path` (`None`: none does).
    pub fn capabilities(&self, path: &Path) -> Receiver<Option<Value>> {
        let (reply, rx) = mpsc::channel();
        let _ = self.tx.send(Cmd::Capabilities { path: path.to_owned(), reply });
        rx
    }

    /// Stops every server (the app quits).
    pub fn stop_all(&self) {
        let _ = self.tx.send(Cmd::StopAll);
    }
}

struct Server {
    client: Option<Arc<LspClient>>,
    /// 0 none, 1 whole text, 2 incremental changes.
    sync: u64,
    restarts: Vec<Instant>,
    /// Why it isn't running (not installed, crashed too often).
    failed: Option<String>,
}

struct Doc {
    key: Key,
    language: String,
    version: i64,
    text: Rope,
}

struct Worker {
    config: Config,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    tx: Sender<Cmd>,
    servers: HashMap<Key, Server>,
    docs: HashMap<PathBuf, Doc>,
    /// Servers the user was told about (not installed): told once.
    told: HashSet<String>,
}

impl Worker {
    fn new(config: Config, on_event: Arc<dyn Fn(Event) + Send + Sync>, tx: Sender<Cmd>) -> Self {
        Self { config, on_event, tx, servers: HashMap::new(), docs: HashMap::new(), told: HashSet::new() }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        while let Ok(cmd) = rx.recv() {
            match cmd {
                Cmd::Configure(config) => {
                    // Servers started under the old settings keep running
                    // for the files they have; new ones use these.
                    self.config = config;
                    self.told.clear();
                }
                Cmd::Open { path, workspace, text } => self.open(path, &workspace, text),
                Cmd::Change { path, change, text } => self.change(&path, change, text),
                Cmd::Save { path } => {
                    if let Some((client, _)) = self.client_for(&path) {
                        client.notify("textDocument/didSave", json!({ "textDocument": { "uri": crate::path_to_uri(&path) } }));
                    }
                }
                Cmd::Close { path } => {
                    if let Some((client, _)) = self.client_for(&path) {
                        client.notify("textDocument/didClose", json!({ "textDocument": { "uri": crate::path_to_uri(&path) } }));
                    }
                    self.docs.remove(&path);
                    (self.on_event)(Event::Diagnostics { path, items: Vec::new() });
                }
                Cmd::Request { path, method, params, reply } => match self.client_for(&path) {
                    Some((client, _)) => {
                        client.request(&method, params, reply);
                    }
                    None => {
                        let _ = reply.send(Err(LspError::NoServer));
                    }
                },
                Cmd::Capabilities { path, reply } => {
                    let _ = reply.send(self.client_for(&path).map(|(c, _)| c.capabilities()));
                }
                Cmd::Exited { key, client } => self.exited(key, client),
                Cmd::StopAll => {
                    for server in self.servers.values_mut() {
                        if let Some(c) = server.client.take() {
                            c.stop();
                        }
                    }
                    self.servers.clear();
                    self.docs.clear();
                }
            }
        }
    }

    fn client_for(&self, path: &Path) -> Option<(Arc<LspClient>, u64)> {
        let doc = self.docs.get(path)?;
        let server = self.servers.get(&doc.key)?;
        Some((server.client.clone()?, server.sync))
    }

    fn open(&mut self, path: PathBuf, workspace: &Path, text: Rope) {
        if self.docs.contains_key(&path) {
            return;
        }
        let Some(language) = self.config.language_of(&path) else { return };
        let Some(cfg) = self.config.server_for(&language).cloned() else { return };
        let root = root_for(&path, workspace, &cfg.root_markers, cfg.outermost_root);
        let key = (cfg.name.clone(), root);
        if !self.servers.contains_key(&key) {
            let server = self.start(&key);
            self.servers.insert(key.clone(), server);
        }
        self.docs.insert(path.clone(), Doc { key, language, version: 1, text });
        self.did_open(&path);
    }

    fn did_open(&self, path: &Path) {
        let Some(doc) = self.docs.get(path) else { return };
        let Some((client, _)) = self.client_for(path) else { return };
        client.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": crate::path_to_uri(path), "languageId": doc.language, "version": doc.version, "text": doc.text.to_string() } }),
        );
    }

    fn change(&mut self, path: &Path, change: TextChange, text: Rope) {
        let Some(doc) = self.docs.get_mut(path) else { return };
        doc.version += 1;
        doc.text = text;
        let version = doc.version;
        let Some((client, sync)) = self.client_for(path) else { return };
        let changes = match sync {
            0 => return,
            2 => vec![change.to_json()],
            _ => vec![json!({ "text": self.docs[path].text.to_string() })],
        };
        client.notify("textDocument/didChange", json!({ "textDocument": { "uri": crate::path_to_uri(path), "version": version }, "contentChanges": changes }));
    }

    /// Starts and initializes the server for `key`, or says why it can't.
    fn start(&mut self, key: &Key) -> Server {
        let mut server = Server { client: None, sync: 0, restarts: Vec::new(), failed: None };
        let Some(cfg) = self.config.servers.iter().find(|s| s.name == key.0).cloned() else { return server };
        let env = korupsi_dap::env::load();
        let Some(program) = cfg.commands.iter().find_map(|c| korupsi_dap::env::find(c, &env)) else {
            let why = format!("{} isn't installed ({}).", cfg.name, cfg.install_hint);
            self.tell_once(&cfg.name, &why);
            server.failed = Some(why);
            return server;
        };
        (self.on_event)(Event::Status { server: cfg.name.clone(), text: "Starting…".into() });
        let on_event = self.on_event.clone();
        let (tx, name, exit_key) = (self.tx.clone(), cfg.name.clone(), key.clone());
        // Which client an exit is from: a restarted server's old one may
        // report late.
        let token = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let token_in = token.clone();
        // The client, for answering its requests (set once it exists).
        let me: Arc<std::sync::OnceLock<std::sync::Weak<LspClient>>> = Arc::default();
        let me_in = me.clone();
        let started = LspClient::start(&program, &cfg.args, &key.1, move |event| match event {
            ServerEvent::Diagnostics { uri, items, .. } => {
                if let Some(path) = crate::uri_to_path(&uri) {
                    on_event(Event::Diagnostics { path, items });
                }
            }
            ServerEvent::Progress { title, message, done, .. } => {
                let text = if done { String::new() } else { [title, message].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" ") };
                on_event(Event::Status { server: name.clone(), text });
            }
            ServerEvent::Log { text, shown: true } => on_event(Event::Message(format!("{name}: {}", text.trim()))),
            ServerEvent::Log { .. } => {}
            ServerEvent::Request { id, method, params } if method == "workspace/applyEdit" => {
                let client = me_in.clone();
                let respond = Responder(Arc::new(move |applied: bool| {
                    if let Some(c) = client.get().and_then(std::sync::Weak::upgrade) {
                        c.respond(&id, json!({ "applied": applied }));
                    }
                }));
                on_event(Event::ApplyEdit { edit: params["edit"].clone(), respond });
            }
            ServerEvent::Request { .. } => {}
            ServerEvent::Exited { .. } => {
                let _ = tx.send(Cmd::Exited { key: exit_key.clone(), client: token_in.load(std::sync::atomic::Ordering::Relaxed) });
            }
        });
        let client = match started {
            Ok(c) => Arc::new(c),
            Err(e) => {
                let e = e.to_string();
                self.tell_once(&cfg.name, &e);
                server.failed = Some(e);
                return server;
            }
        };
        token.store(Arc::as_ptr(&client) as usize, std::sync::atomic::Ordering::Relaxed);
        let _ = me.set(Arc::downgrade(&client));
        match client.initialize(&key.1, &cfg.initialization_options, INIT_TIMEOUT) {
            Ok(answer) => {
                let sync = &answer["capabilities"]["textDocumentSync"];
                server.sync = sync.as_u64().or_else(|| sync["change"].as_u64()).unwrap_or(1);
                server.client = Some(client);
                (self.on_event)(Event::Status { server: cfg.name.clone(), text: String::new() });
            }
            Err(e) => {
                client.stop();
                // A rustup stub ("Unknown binary 'rust-analyzer'") says why on stderr.
                let why = format!("{} didn't start: {e}", cfg.name);
                self.tell_once(&cfg.name, &format!("{why} Install it: {}.", cfg.install_hint));
                server.failed = Some(why);
            }
        }
        server
    }

    fn tell_once(&mut self, name: &str, text: &str) {
        if self.told.insert(name.to_owned()) {
            (self.on_event)(Event::Message(text.to_owned()));
        }
    }

    /// A server ended: started again (its files opened again) unless it
    /// keeps crashing, or it was stopped on purpose.
    fn exited(&mut self, key: Key, client: usize) {
        let Some(server) = self.servers.get_mut(&key) else { return };
        let Some(current) = server.client.as_ref() else { return };
        if Arc::as_ptr(current) as usize != client {
            return;
        }
        server.client = None;
        let now = Instant::now();
        server.restarts.retain(|t| now.duration_since(*t) < Duration::from_secs(180));
        if server.restarts.len() >= 3 {
            let why = format!("{} keeps stopping; it was not started again.", key.0);
            server.failed = Some(why.clone());
            (self.on_event)(Event::Message(why));
            return;
        }
        let mut restarts = std::mem::take(&mut server.restarts);
        restarts.push(now);
        (self.on_event)(Event::Message(format!("{} stopped; starting it again.", key.0)));
        self.told.remove(&key.0);
        let mut fresh = self.start(&key);
        fresh.restarts = restarts;
        self.servers.insert(key.clone(), fresh);
        let paths: Vec<PathBuf> = self.docs.iter().filter(|(_, d)| d.key == key).map(|(p, _)| p.clone()).collect();
        for path in paths {
            if let Some(doc) = self.docs.get_mut(&path) {
                doc.version += 1;
            }
            self.did_open(&path);
        }
    }
}
