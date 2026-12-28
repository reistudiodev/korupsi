//! Unified workspace backend abstracting Local disk workspaces vs Zero-Host-Files
//! Isolated container workspaces (`korupsi-isolation`).
//!
//! When a window opens an isolated session, every file tree read, buffer load,
//! save, search, git status/diff, and dev-port scan routes through [`IsoClient`]
//! so zero untrusted repository files ever touch the host Mac's filesystem.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use korupsi_isolation::{
    ContainerRuntime, DockerCompatRuntime, FsEntry, GitStatusEntry, ImagePreset, IngestSource,
    IsoClient, IsoSession, IsolationConfig, ListeningPort, NetEvent, NetGate, NetReason,
    NetVerdict, NetworkProfile, SearchMatch, SessionHealth,
};
use korupsi_plugin_sdk::trust::WorkspaceTrust;
use slint::{Model, ModelRc, VecModel};

use crate::{AppWindow, FileItem, NetHost};

crate::window::window_local! {
    static ACTIVE_SESSION: RefCell<Option<(IsoSession, korupsi_isolation::RuntimeProvider)>> = const { RefCell::new(None) };
    static EXPANDED_DIRS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// What was copied in, for Copy Again after something outside wiped it.
    static SOURCE: RefCell<Option<IngestSource>> = const { RefCell::new(None) };
    /// Checks every few seconds that nothing outside Korupsi restarted,
    /// stopped or removed the container.
    static WATCH: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    /// The container's network gate: its mode and the user's answers.
    static NET_GATE: RefCell<Option<Arc<NetGate>>> = const { RefCell::new(None) };
    /// Every address the gate saw, as the Network panel lists it.
    static NET_ROWS: RefCell<Vec<NetRow>> = const { RefCell::new(Vec::new()) };
    /// Counts the waiting addresses' seconds down in the panel.
    static NET_TICK: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// One address (host and port) and what happened to it last.
struct NetRow {
    host: String,
    port: u16,
    verdict: NetVerdict,
    reason: NetReason,
    detail: String,
    /// Connections decided.
    count: i32,
    /// When it started waiting for the user.
    asked_at: Option<std::time::Instant>,
    last_seen: std::time::Instant,
}

/// The host of a Git URL (`https://user@github.com:443/org/repo.git` →
/// `github.com`).
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split(':').next()?.trim();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// What the title bar and the dialog call a network mode.
#[must_use]
pub fn network_label(network: NetworkProfile) -> &'static str {
    match network {
        NetworkProfile::Offline => "Offline",
        NetworkProfile::Ask => "Ask",
        NetworkProfile::RegistryOnly => "Registry",
        NetworkProfile::Open => "Open",
    }
}

/// The active session's container: (id, its workspace folder).
#[must_use]
pub fn active_container() -> Option<(String, String)> {
    ACTIVE_SESSION.with(|s| {
        s.borrow().as_ref().map(|(session, _)| (session.container_id().as_str().to_owned(), session.config().workspace_dir.clone()))
    })
}

/// `raw` (a path an engine's chat or a link names) as a path relative to
/// the isolated container's workspace: `/workspace/src/a.rs` or `src/a.rs`
/// → `src/a.rs`. `None` without a container, or outside its workspace.
#[must_use]
pub fn container_rel(raw: &str) -> Option<String> {
    ACTIVE_SESSION.with(|s| {
        let borrow = s.borrow();
        let (session, _) = borrow.as_ref()?;
        let wd = session.config().workspace_dir.trim_end_matches('/').to_owned();
        let rel = match raw.strip_prefix(&format!("{wd}/")) {
            Some(rel) => rel.to_owned(),
            None if !raw.starts_with('/') && !raw.contains("://") => raw.trim_start_matches("./").to_owned(),
            None => return None,
        };
        (!rel.is_empty() && !rel.split('/').any(|part| part == "..")).then_some(rel)
    })
}

/// The editor's path for a file in the container's workspace.
#[must_use]
pub fn iso_path(rel: &str) -> Option<String> {
    ACTIVE_SESSION.with(|s| s.borrow().as_ref().map(|(session, _)| format!("korupsi-iso://{}/{rel}", session.config().session_id)))
}

/// A container file for the review sheet: (text at the last commit, text
/// now). A file git doesn't have yet (new or untracked) shows as all added;
/// with no git at all, as it is.
#[must_use]
pub fn container_review_texts(rel: &str) -> Option<(String, String)> {
    let client = ACTIVE_SESSION.with(|s| s.borrow().as_ref().map(|(session, _)| session.client()))?;
    let now = client.read_to_string(rel).ok()?;
    let before = match client.git_head_text(rel).ok().flatten() {
        Some(head) => head,
        None => {
            let untracked = client.git_status().unwrap_or_default().iter().any(|e| e.rel_path == rel && (e.index == '?' || e.index == 'A'));
            if untracked { String::new() } else { now.clone() }
        }
    };
    Some((before, now))
}

/// The user's answer about a waiting `host` in the Network panel.
pub fn answer_network(app: &AppWindow, host: &str, allow: bool, remember: bool) {
    if let Some(gate) = NET_GATE.with(|g| g.borrow().clone()) {
        gate.answer(host, allow, remember);
    }
    // The gate reports each waiting connection as it is let go; the card
    // goes now rather than after them.
    settle_rows(host, allow, NetReason::Answer);
    refresh_net_panel(app);
}

/// Allow or Block on a listed address: remembered for the container.
pub fn flip_network(app: &AppWindow, host: &str, allow: bool) {
    if let Some(gate) = NET_GATE.with(|g| g.borrow().clone()) {
        gate.answer(host, allow, true);
    }
    settle_rows(host, allow, NetReason::Rule);
    refresh_net_panel(app);
}

/// The Network panel's mode buttons: 0 Offline, 1 Ask, 2 Registry, 3 Open.
pub fn set_network_mode(app: &AppWindow, mode: i32) {
    let network = match mode {
        0 => NetworkProfile::Offline,
        2 => NetworkProfile::RegistryOnly,
        3 => NetworkProfile::Open,
        _ => NetworkProfile::Ask,
    };
    if let Some(gate) = NET_GATE.with(|g| g.borrow().clone()) {
        gate.set_mode(network);
    }
    app.set_iso_network_mode(mode);
    app.set_iso_network_label(network_label(network).into());
}

/// Clears the panel's list (the waiting addresses stay; so do the rules).
pub fn clear_network(app: &AppWindow) {
    NET_ROWS.with(|r| r.borrow_mut().retain(|row| row.verdict == NetVerdict::Waiting));
    refresh_net_panel(app);
}

fn settle_rows(host: &str, allow: bool, reason: NetReason) {
    NET_ROWS.with(|rows| {
        for row in rows.borrow_mut().iter_mut().filter(|r| r.host == host) {
            row.verdict = if allow { NetVerdict::Allowed } else { NetVerdict::Blocked };
            row.reason = reason;
            row.asked_at = None;
        }
    });
}

/// A connection the gate decided (or is asking about), on the UI thread.
fn record_net_event(app: &AppWindow, event: NetEvent) {
    if event.host.is_empty() {
        // The bridge itself failed: say so.
        app.set_status(format!("🔒 Isolated network: {}", event.detail).into());
        return;
    }
    let now = std::time::Instant::now();
    let asking = event.verdict == NetVerdict::Waiting;
    NET_ROWS.with(|rows| {
        let mut rows = rows.borrow_mut();
        let i = rows.iter().position(|r| r.host == event.host && r.port == event.port).unwrap_or_else(|| {
            rows.push(NetRow { host: event.host.clone(), port: event.port, verdict: event.verdict, reason: event.reason, detail: String::new(), count: 0, asked_at: None, last_seen: now });
            rows.len() - 1
        });
        let row = &mut rows[i];
        row.last_seen = now;
        if asking {
            row.asked_at = Some(now);
        } else {
            row.count += 1;
            row.asked_at = None;
        }
        row.verdict = event.verdict;
        row.reason = event.reason;
        row.detail = event.detail;
    });
    if asking {
        // A question with a deadline: show it.
        app.set_iso_net_shown(true);
        app.set_status(format!("🔒 {}:{} wants to connect — Allow or Block in the Network panel", event.host, event.port).into());
    }
    refresh_net_panel(app);
}

/// The Network panel's lists and counts, from the rows.
pub fn refresh_net_panel(app: &AppWindow) {
    let (filter, query) = (app.get_iso_net_filter(), app.get_iso_net_query().to_lowercase());
    let (mut waiting, mut hosts, mut allowed, mut blocked) = (Vec::new(), Vec::new(), 0, 0);
    NET_ROWS.with(|rows| {
        let rows = rows.borrow();
        let mut order: Vec<&NetRow> = rows.iter().collect();
        order.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
        for row in order {
            match row.verdict {
                NetVerdict::Waiting => {
                    let waited = row.asked_at.map_or(0, |at| at.elapsed().as_secs());
                    waiting.push(net_host(row, korupsi_isolation::net_gate::ASK_TIMEOUT.as_secs().saturating_sub(waited)));
                    continue;
                }
                NetVerdict::Allowed => allowed += 1,
                NetVerdict::Blocked => blocked += 1,
            }
            let shown = match filter {
                1 => row.verdict == NetVerdict::Allowed,
                2 => row.verdict == NetVerdict::Blocked,
                _ => true,
            };
            if shown && (query.is_empty() || row.host.contains(&query)) {
                hosts.push(net_host(row, 0));
            }
        }
    });
    app.set_iso_net_waiting(ModelRc::new(VecModel::from(waiting)));
    app.set_iso_net_hosts(ModelRc::new(VecModel::from(hosts)));
    app.set_iso_net_allowed(allowed);
    app.set_iso_net_blocked(blocked);
}

fn net_host(row: &NetRow, seconds_left: u64) -> NetHost {
    let allowed = row.verdict == NetVerdict::Allowed;
    let note = match row.reason {
        NetReason::Engine => "Chat engine".to_owned(),
        NetReason::Registry => "Package registry".to_owned(),
        NetReason::Mode if allowed => "Open mode".to_owned(),
        NetReason::Mode => "Offline mode".to_owned(),
        NetReason::Rule if allowed => "You allowed it".to_owned(),
        NetReason::Rule => "You blocked it".to_owned(),
        NetReason::Answer if allowed => "You allowed it · just now".to_owned(),
        NetReason::Answer => "You blocked it · just now".to_owned(),
        NetReason::NoAnswer => "No answer · blocked".to_owned(),
        NetReason::Forbidden => format!("Never reachable · {}", row.detail),
        NetReason::Unreachable => "Allowed, but it didn't answer".to_owned(),
        NetReason::Asking => "Waiting for your answer".to_owned(),
    };
    let tag = match row.reason {
        NetReason::Engine => "engine",
        NetReason::Registry => "registry",
        _ if row.port == 80 => "http",
        _ => "",
    };
    NetHost {
        host: row.host.clone().into(),
        port: i32::from(row.port),
        state: match row.verdict {
            NetVerdict::Allowed => 0,
            NetVerdict::Blocked => 1,
            NetVerdict::Waiting => 2,
        },
        tag: tag.into(),
        count: row.count.max(1),
        note: note.into(),
        seconds_left: i32::try_from(seconds_left).unwrap_or(0),
        risky: is_drop_site(&row.host),
    }
}

/// Paste, webhook and tunnel sites: where stolen keys are often sent.
fn is_drop_site(host: &str) -> bool {
    const SITES: &[&str] = &[
        "pastebin.com", "hastebin.com", "paste.ee", "ghostbin.", "rentry.co", "transfer.sh",
        "webhook.site", "requestbin", "pipedream.net", "ngrok", "beeceptor.com", "interact.sh",
        "oast.", "burpcollaborator.net", "api.telegram.org",
    ];
    SITES.iter().any(|s| host.contains(s))
}

/// Ticks the waiting addresses' countdowns while any are waiting.
fn start_net_tick(app: &AppWindow) {
    let weak = app.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), crate::window::in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        if app.get_iso_net_waiting().row_count() > 0 {
            refresh_net_panel(&app);
        }
    }));
    NET_TICK.with(|t| *t.borrow_mut() = Some(timer));
}

/// Returns `true` when this window has an active isolated container session.
#[must_use]
pub fn is_active() -> bool {
    ACTIVE_SESSION.with(|s| s.borrow().is_some())
}

/// Parses a virtual isolated path `korupsi-iso://<session_id>/<rel_path>` and
/// returns the relative path inside `/workspace`.
#[must_use]
pub fn parse_iso_virtual_path(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let rest = raw.strip_prefix("korupsi-iso://")?;
    let (_, rel) = rest.split_once('/')?;
    Some(rel.to_owned())
}

/// Reads a UTF-8 file directly from the active isolated container (zero host disk).
pub fn read_active_file(rel_path: &str) -> std::io::Result<String> {
    ACTIVE_SESSION.with(|s| {
        let borrow = s.borrow();
        let Some((session, _)) = borrow.as_ref() else {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no active isolated session"));
        };
        session
            .client()
            .read_to_string(rel_path)
            .map_err(|e| std::io::Error::other(e.to_string()))
    })
}

/// Writes bytes directly into the active isolated container (zero host disk).
pub fn write_active_file(rel_path: &str, bytes: &[u8]) -> Result<(), String> {
    ACTIVE_SESSION.with(|s| {
        let borrow = s.borrow();
        let Some((session, _)) = borrow.as_ref() else {
            return Err("no active isolated session".into());
        };
        session
            .client()
            .write_file(rel_path, bytes)
            .map_err(|e| e.to_string())
    })
}

/// Toggles folder expansion inside the isolated Explorer tree.
pub fn toggle_iso_dir(rel_path: &str) {
    EXPANDED_DIRS.with(|set| {
        let mut set = set.borrow_mut();
        if !set.remove(rel_path) {
            set.insert(rel_path.to_owned());
        }
    });
}

/// Builds the flattened Explorer [`FileItem`] list directly from the active
/// isolated container's `/workspace` (zero host disk contact).
#[must_use]
pub fn list_active_file_items() -> Vec<FileItem> {
    ACTIVE_SESSION.with(|s| {
        let borrow = s.borrow();
        let Some((session, _)) = borrow.as_ref() else {
            return Vec::new();
        };
        let sid = session.config().session_id.clone();
        let client = session.client();
        let expanded = EXPANDED_DIRS.with(|e| e.borrow().clone());
        let mut out = Vec::new();
        walk_iso_tree(&client, &sid, "", 0, &expanded, &mut out);
        out
    })
}

fn walk_iso_tree(
    client: &IsoClient,
    sid: &str,
    rel: &str,
    depth: i32,
    expanded: &HashSet<String>,
    out: &mut Vec<FileItem>,
) {
    let Ok(entries) = client.list_dir(rel) else { return };
    for e in entries {
        let is_exp = e.is_dir && expanded.contains(&e.rel_path);
        out.push(FileItem {
            name: e.name.into(),
            path: format!("korupsi-iso://{sid}/{}", e.rel_path).into(),
            depth,
            is_dir: e.is_dir,
            expanded: is_exp,
            ignored: e.ignored,
        });
        if is_exp {
            walk_iso_tree(client, sid, &e.rel_path, depth + 1, expanded, out);
        }
    }
}

/// Returns the active [`WorkspaceBackend`] for the current window.
#[must_use]
pub fn active_backend(local_root: &Path) -> WorkspaceBackend {
    ACTIVE_SESSION.with(|s| match s.borrow().as_ref() {
        Some((session, _)) => WorkspaceBackend::Isolated(session.client()),
        None => WorkspaceBackend::Local(local_root.to_path_buf()),
    })
}

/// When an isolated container session is active in this window, returns PTY
/// [`editor_core::terminal::Options`] configured to `exec -it` into the
/// container with `block_clipboard: true` (never spawning a host shell).
#[must_use]
pub fn active_terminal_options() -> Option<editor_core::terminal::Options> {
    ACTIVE_SESSION.with(|s| {
        let borrow = s.borrow();
        let (session, provider) = borrow.as_ref()?;
        let spec = korupsi_isolation::IsolatedTerminalSpec::build(
            provider,
            session.container_id(),
            &session.config().workspace_dir,
        );
        Some(editor_core::terminal::Options {
            shell: Some((spec.program, spec.args)),
            cwd: None,
            env: spec.env,
            block_clipboard: spec.block_clipboard,
            ..Default::default()
        })
    })
}

/// Formats `text` for `rel_path` inside the active isolated container (if any).
pub fn format_in_active_container(rel_path: &str, text: &str) -> Option<Result<String, String>> {
    ACTIVE_SESSION.with(|s| {
        let borrow = s.borrow();
        let (session, _) = borrow.as_ref()?;
        Some(session.format_file(rel_path, text).map_err(|e| e.to_string()))
    })
}

/// Opens the "Isolation Mode" dialog and probes the container runtime
/// (Kiri priority #1 → OrbStack → Colima → Docker) off the UI thread.
pub fn open_dialog(app: &AppWindow) {
    app.set_iso_shown(true);
    app.set_iso_runtime("Detecting…".into());
    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let res = DockerCompatRuntime::detect()
            .and_then(|rt| rt.probe())
            .map(|info| format!("{} {}", info.kind.display_name(), info.server_version))
            .map_err(|e| e.to_string());
        let _ = tx.send(res);
    });
    let weak = app.as_weak();
    let timer = std::rc::Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(40), move || {
        let Ok(res) = rx.try_recv() else { return };
        keep.stop();
        let Some(app) = weak.upgrade() else { return };
        match res {
            Ok(label) => {
                app.set_iso_runtime(label.into());
                if !app.get_iso_active() {
                    app.set_iso_status("Ready — container will run non-root with zero host secrets.".into());
                }
            }
            Err(err) => {
                app.set_iso_runtime("Not found".into());
                app.set_iso_status(err.into());
            }
        }
    });
}

/// Opens native file/folder picker for Archive (`1`) or Copy Local Folder (`2`).
pub fn browse_source(app: &AppWindow, source_kind: i32) {
    let picked = match source_kind {
        1 => rfd::FileDialog::new()
            .set_title("Choose Untrusted Archive")
            .add_filter("Archives", &["zip", "tar", "gz", "tgz"])
            .pick_file(),
        2 => rfd::FileDialog::new()
            .set_title("Choose Folder to Copy into Isolated Container")
            .pick_folder(),
        _ => None,
    };
    if let Some(path) = picked {
        if source_kind == 2 {
            let detected = korupsi_isolation::detect_stack_from_folder(&path);
            app.set_iso_detected_hint(
                format!("Auto-detected: {} ({}) via {}", detected.label, detected.image, detected.marker).into(),
            );
        }
        app.set_iso_source_input(path.to_string_lossy().into_owned().into());
    }
}

/// Launches a hardened isolated container session off the UI thread and updates
/// both Lock In and Vibe UI badges once ready, invoking `on_ready` on the UI thread.
pub fn launch(
    app: &AppWindow,
    source_kind: i32,
    raw_source: &str,
    network_mode: i32,
    image_preset: i32,
    custom_image: &str,
    on_ready: impl Fn(&AppWindow, Option<String>) + 'static,
) {
    let trimmed = raw_source.trim().to_owned();
    let source = if trimmed.is_empty() {
        None
    } else {
        Some(match source_kind {
            0 => IngestSource::GitUrl {
                url: trimmed.clone(),
                branch: None,
            },
            1 => IngestSource::Archive {
                path: PathBuf::from(&trimmed),
            },
            _ => IngestSource::LocalFolder {
                path: PathBuf::from(&trimmed),
            },
        })
    };

    let network = match network_mode {
        0 => NetworkProfile::Offline,
        2 => NetworkProfile::RegistryOnly,
        3 => NetworkProfile::Open,
        _ => NetworkProfile::Ask,
    };
    let network_label = network_label(network).to_owned();

    let image_ref = match image_preset {
        0 => {
            if let Some(IngestSource::LocalFolder { path }) = &source {
                let detected = korupsi_isolation::detect_stack_from_folder(path);
                app.set_iso_detected_hint(
                    format!("Auto-detected: {} ({}) via {}", detected.label, detected.image, detected.marker).into(),
                );
                detected.image.to_owned()
            } else {
                "alpine:3.21".to_owned()
            }
        }
        1 => "node:22-alpine".to_owned(),
        2 => "python:3.12-alpine".to_owned(),
        3 => "eclipse-temurin:21-jdk-alpine".to_owned(),
        4 => "golang:1.23-alpine".to_owned(),
        5 => "php:8.3-cli-alpine".to_owned(),
        6 => "rust:alpine".to_owned(),
        7 => {
            let custom = custom_image.trim();
            if custom.is_empty() || custom.contains(char::is_whitespace) {
                app.set_iso_status("Enter a valid custom container image (e.g. maven:3.9-eclipse-temurin-21-alpine)".into());
                return;
            }
            custom.to_owned()
        }
        _ => "alpine:3.21".to_owned(),
    };

    app.set_iso_busy(true);
    app.set_iso_status(format!("Launching hardened {image_ref} ({network_label})…").into());

    let mut kept_source = source.clone();
    // The network gate: every connection of the container comes through it.
    let gate = {
        let weak = app.as_weak();
        let window = crate::window::current();
        NetGate::new(network, move |event| {
            let _ = weak.upgrade_in_event_loop(move |app| {
                let _w = crate::window::enter(window);
                record_net_event(&app, event);
            });
        })
    };
    // Allow all container-supported engines' API/sign-in hosts; engines can be
    // added or signed in from Settings → Engine / Account & Plan at any time.
    for engine in korupsi_isolation::accounts::ISO_ENGINES {
        for host in engine.hosts {
            gate.allow_engine_host(host);
        }
    }
    let engines = crate::iso_accounts::launch_engines();
    let kept_gate = gate.clone();
    let prep_weak = app.as_weak();
    let (tx, rx) = std::sync::mpsc::channel::<
        Result<(IsoSession, korupsi_isolation::RuntimeProvider, String, usize, usize), String>,
    >();
    std::thread::spawn(move || {
        let result = (|| {
            let rt = Arc::new(DockerCompatRuntime::detect().map_err(|e| e.to_string())?);
            let rt_engines: Arc<dyn ContainerRuntime> = rt.clone();
            let provider = rt.provider().clone();
            let info = rt.probe().map_err(|e| e.to_string())?;
            rt.ensure_image(&image_ref).map_err(|e| e.to_string())?;
            let cfg = IsolationConfig {
                image: ImagePreset::Custom(image_ref),
                network,
                ..IsolationConfig::default()
            };
            // git and bash first (Alpine images have neither): git is needed
            // for Git URL clones and diffs; bash is required by Claude Code's
            // Bash tool.
            let git = korupsi_isolation::engines::ensure_git(rt.as_ref());
            let _ = korupsi_isolation::engines::ensure_bash(rt.as_ref());
            // A Git URL is cloned once the network is up, its host allowed
            // (the user typed it); anything else goes in at launch.
            let clone_host = match &source {
                Some(IngestSource::GitUrl { url, .. }) => {
                    git.map_err(|e| format!("git couldn't be put into the container: {e}"))?;
                    Some(url_host(url).ok_or("That Git URL has no host.")?)
                }
                _ => None,
            };
            let first = if clone_host.is_some() { None } else { source.as_ref() };
            let (mut session, mut report) = IsoSession::launch(rt, cfg, first).map_err(|e| e.to_string())?;
            // No bridge binary: the container keeps no network at all.
            if let Some(bridge) = korupsi_isolation::find_bridge_binary(&info.os_arch).and_then(|p| std::fs::read(p).ok()) {
                session.start_network(&gate, bridge);
            }
            if let (Some(host), Some(src)) = (clone_host, source.as_ref()) {
                if !session.wait_for_network(Duration::from_secs(20)) {
                    return Err("The container's network didn't come up, so the repository couldn't be cloned.".into());
                }
                gate.answer(&host, true, true);
                report = session.ingest(src).map_err(|e| e.to_string())?;
            }
            prepare_engines(rt_engines.clone(), info.os_arch.clone(), engines, session.container_id().clone(), prep_weak);
            let rt_label = format!("{} {}", info.kind.display_name(), info.server_version);
            Ok((session, provider, rt_label, report.files_copied, report.skipped_symlinks.len()))
        })();
        let _ = tx.send(result);
    });

    let weak = app.as_weak();
    let timer = std::rc::Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
        let Ok(res) = rx.try_recv() else { return };
        keep.stop();
        let Some(app) = weak.upgrade() else { return };
        app.set_iso_busy(false);
        match res {
            Ok((session, provider, rt_label, files, skipped_links)) => {
                let sid = session.config().session_id.clone();
                // Plugins learn about the container from the marker in this
                // window's session folder (`enter_isolated_folder`), not from
                // this process's environment: that is shared by every window,
                // and a plain window's engines must keep running on this Mac.

                ACTIVE_SESSION.with(|slot| *slot.borrow_mut() = Some((session, provider)));
                EXPANDED_DIRS.with(|e| e.borrow_mut().clear());
                SOURCE.with(|s| *s.borrow_mut() = kept_source.take());
                NET_GATE.with(|g| *g.borrow_mut() = Some(kept_gate.clone()));
                NET_ROWS.with(|r| r.borrow_mut().clear());
                app.set_iso_network_mode(match network {
                    NetworkProfile::Offline => 0,
                    NetworkProfile::Ask => 1,
                    NetworkProfile::RegistryOnly => 2,
                    NetworkProfile::Open => 3,
                });
                refresh_net_panel(&app);
                start_net_tick(&app);
                app.set_iso_problem("".into());
                start_watch(&app);
                app.set_iso_active(true);
                app.set_iso_session_id(sid.clone().into());
                app.set_iso_network_label(network_label.clone().into());
                app.set_iso_runtime(rt_label.into());
                app.set_iso_shown(false);
                app.set_welcome(false);
                app.set_folder_name(format!("isolated-{sid}").into());
                let items = list_active_file_items();
                let first_file = items
                    .iter()
                    .find(|f| !f.is_dir)
                    .map(|f| f.path.to_string());
                app.set_files(ModelRc::new(VecModel::from(items)));
                let msg = if skipped_links > 0 {
                    format!("🔒 Isolated ({sid}) ready · {files} files copied · {skipped_links} symlink(s) blocked")
                } else {
                    format!("🔒 Isolated ({sid}) ready · {network_label}")
                };
                app.set_iso_status(msg.clone().into());
                app.set_status(msg.into());
                on_ready(&app, first_file);
            }
            Err(err) => {
                app.set_iso_status(format!("Failed: {err}").into());
            }
        }
    });
}

/// Destroys the active isolated container & ephemeral workspace for this window.
/// Returns the host local folder path that was isolated (if any) so the caller
/// never restores an untrusted folder as a trusted host workspace.
pub fn destroy(app: &AppWindow) -> Option<PathBuf> {
    let old = ACTIVE_SESSION.with(|slot| slot.borrow_mut().take());
    EXPANDED_DIRS.with(|e| e.borrow_mut().clear());
    crate::iso_accounts::forget();
    if let Some((session, _)) = old {
        std::thread::spawn(move || {
            // Engines refresh their sign-ins in there: keep the newest.
            if let Ok(runtime) = korupsi_isolation::detect_best_runtime() {
                let target = korupsi_isolation::ContainerTarget { runtime, id: session.container_id().clone(), workdir: "/workspace".into(), host_root: None };
                for engine in korupsi_isolation::accounts::ISO_ENGINES {
                    korupsi_isolation::accounts::save_back(&target, engine.id);
                }
            }
            let _ = session.destroy();
        });
    }
    let isolated_local = match SOURCE.with(|s| s.borrow_mut().take()) {
        Some(IngestSource::LocalFolder { path }) => Some(path),
        _ => None,
    };
    WATCH.with(|w| w.borrow_mut().take());
    NET_GATE.with(|g| g.borrow_mut().take());
    NET_ROWS.with(|r| r.borrow_mut().clear());
    NET_TICK.with(|t| t.borrow_mut().take());
    app.set_iso_net_shown(false);
    refresh_net_panel(app);
    app.set_iso_problem("".into());
    app.set_iso_active(false);
    app.set_iso_session_id("".into());
    app.set_files(ModelRc::new(VecModel::from(Vec::<FileItem>::new())));
    app.set_iso_status("Isolated container destroyed.".into());
    app.set_status("Isolated container destroyed".into());
    isolated_local
}

/// Puts Claude Code's Linux build into the engines volume, off the UI
/// thread (the first time it downloads about 340 MB): Makelar runs it
/// inside the container (`korupsi_isolation::engines`).
/// Puts the engines chosen at Launch into the container, with their
/// isolation sign-ins, off the UI thread.
fn prepare_engines(runtime: Arc<dyn ContainerRuntime>, os_arch: String, engines: Vec<String>, id: korupsi_isolation::ContainerId, weak: crate::window::WeakApp) {
    let window = crate::window::current();
    let say = {
        let weak = weak.clone();
        move |text: String| {
            let _ = weak.upgrade_in_event_loop(move |app| app.set_status(text.into()));
        }
    };
    std::thread::spawn(move || {
        let mut ready = Vec::new();
        for engine in engines.iter().filter_map(|e| korupsi_isolation::accounts::iso_engine(e)) {
            say(format!("🔒 Putting {} into the container…", engine.label));
            match install_engine(runtime.as_ref(), &os_arch, engine.id) {
                Ok(version) => ready.push(format!("{} {version}", engine.label)),
                Err(e) => say(format!("🔒 {} couldn't be put into the container: {e}", engine.label)),
            }
        }
        let target = korupsi_isolation::ContainerTarget { runtime: runtime.clone(), id, workdir: "/workspace".into(), host_root: None };
        for id in &engines {
            if let Err(e) = korupsi_isolation::accounts::restore_files(&target, id) {
                eprintln!("isolation: {id}'s sign-in couldn't be put into the container: {e}");
            }
        }
        if !ready.is_empty() {
            say(format!("🔒 Ready inside the container: {}", ready.join(", ")));
        }
        let _ = weak.upgrade_in_event_loop(move |app| {
            let _w = crate::window::enter(window);
            crate::iso_accounts::reload(&app);
        });
    });
}

/// Puts engine `id` (`accounts::ISO_ENGINES`) into the engines volume;
/// its version.
pub fn install_engine(runtime: &dyn ContainerRuntime, os_arch: &str, id: &str) -> Result<String, String> {
    let cache = korupsi_plugin_sdk::dirs::cache_root().unwrap_or_else(std::env::temp_dir).join("isolation-engines");
    match id {
        "claude" => korupsi_isolation::ensure_claude(runtime, os_arch, &cache),
        "codex" => korupsi_isolation::ensure_codex(runtime, os_arch, &cache),
        "antigravity" => korupsi_isolation::ensure_agy(runtime, os_arch, &cache),
        _ => {
            let npm = korupsi_isolation::npm_engine(id).ok_or_else(|| format!("{id} can't run in the container"))?;
            korupsi_isolation::ensure_npm_engine(runtime, npm).map(|()| npm.package.to_owned())
        }
    }
    .map_err(|e| e.to_string())
}

/// Lets `hosts` through this window's network gate (an engine's API and
/// sign-in), as its own.
pub fn allow_engine_hosts(hosts: &[&str]) {
    NET_GATE.with(|g| {
        if let Some(gate) = g.borrow().as_ref() {
            for host in hosts {
                gate.allow_engine_host(host);
            }
        }
    });
}

/// Every 3 s, off the UI thread: has something outside Korupsi (the Kiri
/// app's Restart, `docker stop`) restarted, stopped or removed the container?
/// A restart empties its tmpfs workspace, so the Explorer would just go blank.
fn start_watch(app: &AppWindow) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let weak = app.as_weak();
    let window = crate::window::current();
    let checking = Arc::new(AtomicBool::new(false));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(3), crate::window::in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        // Shown already, or being copied again.
        if app.get_iso_problem() != "" || app.get_iso_busy() || checking.load(Ordering::Relaxed) {
            return;
        }
        let Some(watch) = ACTIVE_SESSION.with(|s| s.borrow().as_ref().map(|(session, _)| session.watch())) else { return };
        checking.store(true, Ordering::Relaxed);
        let (weak, checking) = (weak.clone(), checking.clone());
        std::thread::spawn(move || {
            let health = watch.check();
            let started_at = (health == SessionHealth::Restarted).then(|| watch.started_at()).flatten();
            let _ = weak.upgrade_in_event_loop(move |app| {
                let _w = crate::window::enter(window);
                checking.store(false, Ordering::Relaxed);
                if health == SessionHealth::Restarted {
                    // The workspace volume kept its files: note it, and take
                    // this start as the one to compare with from now on.
                    ACTIVE_SESSION.with(|s| {
                        if let Some((session, _)) = s.borrow_mut().as_mut() {
                            session.set_started_at(started_at);
                        }
                    });
                    app.set_status("🔒 The container was restarted outside Korupsi — its files are kept; Terminal and the chat engine start again.".into());
                    return;
                }
                show_health(&app, &health);
            });
        });
    }));
    WATCH.with(|w| *w.borrow_mut() = Some(timer));
}

/// Says what happened to the container, with Copy Again when it can be refilled.
fn show_health(app: &AppWindow, health: &SessionHealth) {
    if !is_active() || app.get_iso_busy() {
        return;
    }
    let (text, refillable) = match health {
        SessionHealth::Restarted => return,
        SessionHealth::Stopped => ("The container was stopped outside Korupsi. Its files are kept.", true),
        SessionHealth::Gone => ("The container was removed outside Korupsi.", false),
        SessionHealth::Fine | SessionHealth::Unknown => return,
    };
    app.set_iso_problem(text.into());
    app.set_iso_problem_can_copy(refillable && SOURCE.with(|s| s.borrow().is_some()));
    app.set_status(text.into());
    let items = if refillable { list_active_file_items() } else { Vec::new() };
    app.set_files(ModelRc::new(VecModel::from(items)));
}

/// Copy Again: starts the container if it stopped and copies the same source
/// in again, then `on_ready` (as after Launch) with the first file.
pub fn copy_again(app: &AppWindow, on_ready: impl Fn(&AppWindow, Option<String>) + 'static) {
    let Some(source) = SOURCE.with(|s| s.borrow().clone()) else { return };
    let Some(watch) = ACTIVE_SESSION.with(|s| s.borrow().as_ref().map(|(session, _)| session.watch())) else { return };
    app.set_iso_busy(true);
    app.set_iso_status("Copying the source in again…".into());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(watch.refill(&source).map_err(|e| e.to_string()));
    });
    let weak = app.as_weak();
    let timer = std::rc::Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), crate::window::in_window!(move || {
        let Ok(res) = rx.try_recv() else { return };
        keep.stop();
        let Some(app) = weak.upgrade() else { return };
        app.set_iso_busy(false);
        match res {
            Ok((report, started_at)) => {
                ACTIVE_SESSION.with(|s| {
                    if let Some((session, _)) = s.borrow_mut().as_mut() {
                        session.set_started_at(started_at);
                    }
                });
                EXPANDED_DIRS.with(|e| e.borrow_mut().clear());
                app.set_iso_problem("".into());
                let items = list_active_file_items();
                let first_file = items.iter().find(|f| !f.is_dir).map(|f| f.path.to_string());
                app.set_files(ModelRc::new(VecModel::from(items)));
                let msg = if report.files_copied > 0 {
                    format!("🔒 Started again · copied in again ({} files)", report.files_copied)
                } else {
                    "🔒 Started again · files kept".to_owned()
                };
                app.set_iso_status(msg.clone().into());
                app.set_status(msg.into());
                on_ready(&app, first_file);
            }
            Err(err) => {
                app.set_iso_problem(format!("Copying again failed: {err}").into());
            }
        }
    }));
}

/// Active storage & execution backend for a desktop editor window.
#[derive(Clone)]
pub enum WorkspaceBackend {
    /// Standard local filesystem workspace.
    Local(PathBuf),
    /// Zero-Host-Files isolated container workspace.
    Isolated(Arc<IsoClient>),
}

/// Visual status metadata rendered in the titlebar / status bar for an active
/// workspace backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolationBadge {
    pub label: String,
    pub network_label: String,
    pub session_id: String,
    pub tinted: bool,
}

impl WorkspaceBackend {
    #[must_use]
    pub fn is_isolated(&self) -> bool {
        matches!(self, Self::Isolated(_))
    }

    #[must_use]
    pub fn trust(&self) -> WorkspaceTrust {
        match self {
            Self::Local(root) => korupsi_plugin_sdk::trust::for_workspace(root),
            Self::Isolated(_) => WorkspaceTrust::Isolated,
        }
    }

    /// Returns badge info when running in Isolation Mode (`None` for local).
    #[must_use]
    pub fn isolation_badge(&self) -> Option<IsolationBadge> {
        match self {
            Self::Local(_) => None,
            Self::Isolated(client) => Some(IsolationBadge {
                label: "ISOLATED".into(),
                network_label: network_label(client.network()).into(),
                session_id: client.session_id().to_owned(),
                tinted: true,
            }),
        }
    }

    /// Lists entries under `rel_path` (empty string / `"."` = workspace root).
    pub fn list_dir(&self, rel_path: &str) -> Result<Vec<FsEntry>, String> {
        match self {
            Self::Local(root) => list_local_dir(root, rel_path),
            Self::Isolated(client) => client.list_dir(rel_path).map_err(|e| e.to_string()),
        }
    }

    /// Reads UTF-8 text of `rel_path`.
    pub fn read_to_string(&self, rel_path: &str) -> Result<String, String> {
        match self {
            Self::Local(root) => std::fs::read_to_string(root.join(rel_path)).map_err(|e| e.to_string()),
            Self::Isolated(client) => client.read_to_string(rel_path).map_err(|e| e.to_string()),
        }
    }

    /// Writes `bytes` to `rel_path`.
    pub fn write_file(&self, rel_path: &str, bytes: &[u8]) -> Result<(), String> {
        match self {
            Self::Local(root) => {
                let target = root.join(rel_path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(target, bytes).map_err(|e| e.to_string())
            }
            Self::Isolated(client) => client.write_file(rel_path, bytes).map_err(|e| e.to_string()),
        }
    }

    /// Deletes a file or folder at `rel_path`.
    pub fn delete_path(&self, rel_path: &str) -> Result<(), String> {
        match self {
            Self::Local(root) => {
                let target = root.join(rel_path);
                if target.is_dir() {
                    std::fs::remove_dir_all(target).map_err(|e| e.to_string())
                } else {
                    std::fs::remove_file(target).map_err(|e| e.to_string())
                }
            }
            Self::Isolated(client) => client.delete_path(rel_path).map_err(|e| e.to_string()),
        }
    }

    /// Searches workspace files for `query`.
    pub fn search_grep(&self, query: &str, max_matches: usize) -> Result<Vec<SearchMatch>, String> {
        match self {
            Self::Local(_) => Ok(Vec::new()),
            Self::Isolated(client) => client
                .search_grep(query, max_matches)
                .map_err(|e| e.to_string()),
        }
    }

    /// Returns git status entries from inside the isolated container (empty for Local,
    /// which continues using `korupsi-git` directly).
    pub fn git_status(&self) -> Result<Vec<GitStatusEntry>, String> {
        match self {
            Self::Local(_) => Ok(Vec::new()),
            Self::Isolated(client) => client.git_status().map_err(|e| e.to_string()),
        }
    }

    /// Returns unified git diff from inside the isolated container.
    pub fn git_diff(&self, staged: bool) -> Result<String, String> {
        match self {
            Self::Local(_) => Ok(String::new()),
            Self::Isolated(client) => client.git_diff(staged).map_err(|e| e.to_string()),
        }
    }

    /// Returns TCP listening ports discovered inside the container.
    pub fn listening_ports(&self) -> Result<Vec<ListeningPort>, String> {
        match self {
            Self::Local(_) => Ok(Vec::new()),
            Self::Isolated(client) => client.listening_ports().map_err(|e| e.to_string()),
        }
    }
}

fn list_local_dir(root: &Path, rel_path: &str) -> Result<Vec<FsEntry>, String> {
    let dir = if rel_path.is_empty() || rel_path == "." {
        root.to_path_buf()
    } else {
        root.join(rel_path)
    };
    let read = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), ".git" | ".DS_Store" | ".hg" | ".svn" | "Thumbs.db") {
            continue;
        }
        let path = item.path();
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        entries.push(FsEntry {
            name,
            rel_path: rel,
            is_dir: meta.is_dir(),
            size: if meta.is_file() { meta.len() } else { 0 },
            ignored: false,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}
