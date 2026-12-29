//! The ACP Registry page (`/acp`): the official registry's
//! agents to install with one click (`agent_runtime::acp_registry`), the
//! installed ones to start a chat with or remove, and the sessions an ACP
//! agent keeps, to open here.

use std::time::Duration;

use agent_runtime::acp::AcpSessionInfo;
use agent_runtime::acp_registry::{self, Agent, Installed};
use korupsi_plugin_sdk::app::{Ui, Values};
use korupsi_plugin_sdk::view::*;

use crate::agent::kind::EngineKind;
use crate::state::{Change, State};
use crate::{lock, value, ClaudePanel};

/// An agent's saved sessions: None while asked, then the list or an error.
pub type SessionList = Option<Result<Vec<AcpSessionInfo>, String>>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RegistryPage {
    /// The registry's list (the one kept last time while it downloads).
    pub agents: Vec<Agent>,
    pub installed: Vec<Installed>,
    pub query: String,
    /// It's being downloaded.
    pub loading: bool,
    /// The agent being installed or removed.
    pub busy: Option<String>,
    pub message: Option<(String, bool)>,
    /// An ACP engine's sessions: (its engine id, its label, the list, or
    /// None while it's asked).
    pub sessions: Option<(String, String, SessionList)>,
}

impl RegistryPage {
    pub fn new() -> Self {
        RegistryPage { agents: acp_registry::cached().unwrap_or_default(), installed: acp_registry::installed(), loading: true, ..Default::default() }
    }

    fn installed(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|i| i.id == id)
    }
}

impl ClaudePanel {
    /// Opens the page (or reads the registry again).
    pub(crate) fn open_acp_registry(&mut self) {
        {
            let mut s = lock(&self.state);
            let keep = s.acp_registry.take().map(|p| (p.query, p.sessions)).unwrap_or_default();
            s.acp_registry = Some(RegistryPage { query: keep.0, sessions: keep.1, ..RegistryPage::new() });
            s.settings_open = false;
            s.history_open = false;
            s.usage_open = false;
            s.welcome_open = false;
            s.diagnostics = None;
        }
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let got = acp_registry::fetch();
            if let Some(page) = &mut lock(&state).acp_registry {
                page.loading = false;
                match got {
                    Ok(agents) => page.agents = agents,
                    Err(e) => page.message = Some((e, true)),
                }
            }
            renderer.mark(Change::Full);
        });
    }

    /// The page's actions; false when `action` isn't one.
    pub(crate) fn acp_registry_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        let (name, id) = action.split_once(':').unwrap_or((action, ""));
        match name {
            "acp_open" => self.open_acp_registry(),
            "acp_close" => lock(&self.state).acp_registry = None,
            "acp_search" => {
                if let Some(page) = &mut lock(&self.state).acp_registry {
                    page.query = value(values, "acp_query").trim().to_owned();
                }
            }
            "acp_sessions_close" => {
                if let Some(page) = &mut lock(&self.state).acp_registry {
                    page.sessions = None;
                }
            }
            "acp_install" => self.acp_install(id),
            "acp_remove" => {
                let (id, name) = (id.to_owned(), lock(&self.state).acp_registry.as_ref().and_then(|p| p.installed(id).map(|i| i.name.clone())).unwrap_or_else(|| id.to_owned()));
                let result = acp_registry::uninstall(&id);
                if result.is_ok() {
                    agent_runtime::acp::unregister(&id);
                }
                if let Some(page) = &mut lock(&self.state).acp_registry {
                    page.installed = acp_registry::installed();
                    page.message = Some(match result {
                        Ok(()) => (format!("Removed {name}. Chats with it stay in History."), false),
                        Err(e) => (e, true),
                    });
                }
                self.check_engines();
            }
            "acp_sessions" => self.acp_list_sessions(id),
            // "<engine id>|<session id>": a new tab resuming it.
            "acp_session_open" => {
                let Some((kind, session)) = id.split_once('|').and_then(|(k, s)| Some((EngineKind::from_id(k)?, s.to_owned()))) else { return true };
                let mut tab = lock(&self.state).for_new_tab();
                tab.set_engine(kind);
                tab.session_id = Some(session);
                tab.custom_title = lock(&self.state)
                    .acp_registry
                    .as_ref()
                    .and_then(|p| p.sessions.as_ref())
                    .and_then(|(_, _, list)| list.as_ref()?.as_ref().ok()?.iter().find(|s| Some(&s.session_id) == tab.session_id.as_ref())?.title.clone());
                if self.open_tab(tab) {
                    lock(&self.state).push(crate::state::ItemKind::Notice {
                        text: format!("Opened a {} session. Your next message resumes it there with what it already had.", kind.label()),
                        is_error: false,
                    });
                }
            }
            _ => return false,
        }
        let _ = ui;
        true
    }

    fn acp_install(&mut self, id: &str) {
        let agent = {
            let mut s = lock(&self.state);
            let Some(page) = &mut s.acp_registry else { return };
            if page.busy.is_some() {
                return;
            }
            let Some(agent) = page.agents.iter().find(|a| a.id == id).cloned() else { return };
            page.busy = Some(agent.id.clone());
            page.message = None;
            agent
        };
        let (state, renderer, tabs) = (self.state.clone(), self.renderer.clone(), self.tabs.clone());
        let (data_dir, workspace) = {
            let s = lock(&self.state);
            (s.data_dir.clone(), s.workspace.clone())
        };
        std::thread::spawn(move || {
            let result = acp_registry::install(&agent).inspect(|installed| {
                agent_runtime::acp::register(installed);
            });
            if let Some(page) = &mut lock(&state).acp_registry {
                page.busy = None;
                page.installed = acp_registry::installed();
                page.message = Some(match &result {
                    Ok(i) if i.distribution == "binary" && !i.verified => (format!("Installed {} {}. The registry gives no checksum for it, so the download wasn't checked. Start a chat with it from New Chat or the engine menu.", i.name, i.version), false),
                    Ok(i) => (format!("Installed {} {}. Start a chat with it from New Chat or the engine menu; it signs in the first time it runs if it needs to.", i.name, i.version), false),
                    Err(e) => (e.clone(), true),
                });
            }
            renderer.mark(Change::Full);
            if result.is_ok() {
                crate::run_engine_checks(data_dir.as_deref(), workspace.as_deref(), &tabs, &renderer);
            }
        });
    }

    /// Asks the ACP engine `engine_id` for the sessions it keeps here.
    fn acp_list_sessions(&mut self, engine_id: &str) {
        let Some(kind) = EngineKind::from_id(engine_id) else { return };
        let Some(preset) = kind.acp_preset() else { return };
        let workspace = {
            let mut s = lock(&self.state);
            let ws = s.session_cwd.clone().or_else(|| s.workspace.clone());
            if let Some(page) = &mut s.acp_registry {
                page.sessions = Some((kind.id(), kind.label().to_owned(), None));
            }
            ws
        };
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let result = (|| {
                let cwd = workspace.ok_or("Open a project folder first: sessions are listed per folder.")?;
                let config = crate::engine::config::EngineConfig::load(kind, Some(&cwd));
                let binary = agent_runtime::acp::locate_preset_binary(preset.id, config.path.as_deref()).ok_or_else(|| format!("{} isn't installed.", preset.label))?;
                let args: Vec<String> = preset.default_args.iter().map(|a| (*a).to_owned()).collect();
                let mut env: Vec<(String, String)> = preset.env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
                env.extend(config.launch_env(kind));
                agent_runtime::acp::list_sessions(&binary, &args, &env, &cwd, Duration::from_secs(30))
            })();
            if let Some(page) = &mut lock(&state).acp_registry {
                if let Some((id, _, list)) = &mut page.sessions {
                    if *id == kind.id() {
                        *list = Some(result);
                    }
                }
            }
            renderer.mark(Change::Full);
        });
    }
}

/// The ACP engines and whether each can run now, for the page.
pub fn acp_engines(s: &State) -> Vec<(EngineKind, bool)> {
    EngineKind::all().into_iter().filter(|k| matches!(k, EngineKind::Acp(_))).map(|k| (k, s.engine_status(k).ready)).collect()
}

/// The engine an installed agent runs as.
pub fn engine_of(id: &str) -> Option<EngineKind> {
    EngineKind::from_id(&format!("acp:{}{id}", agent_runtime::acp::REGISTRY_PREFIX))
}

/// `acp`: the ACP engines that can run now (`ready`), for listing their
/// sessions.
pub fn view(page: &RegistryPage, acp: &[(EngineKind, bool)]) -> Node {
    let head = hstack([
        button("Done", "acp_close").icon("chevron.left").borderless(),
        spacer(),
        label("ACP Registry", "square.grid.3x3").font("headline"),
        spacer(),
        button("Refresh", "acp_open").icon("arrow.clockwise").borderless().disabled(page.loading),
    ])
    .spacing(8.0)
    .padding(10.0);
    let mut sections = Vec::new();
    if let Some((engine, title, list)) = &page.sessions {
        sections.push(section(&format!("{title}: Sessions"), sessions_rows(engine, list)));
    }
    let mut top = vec![text("Coding agents from the official Agent Client Protocol registry. They are third-party code: check an agent's source and license before installing it. Binaries are checked against the registry's SHA-256; npx and uvx agents run the exact version it lists.").font("caption").foreground("secondary")];
    if let Some((text_, is_error)) = &page.message {
        top.push(text(text_).font("caption").foreground(if *is_error { "red" } else { "green" }).selectable());
    }
    if page.loading {
        top.push(activity("Reading the registry…"));
    }
    sections.insert(0, section("", top));
    if !page.installed.is_empty() {
        let rows = page.installed.iter().map(|i| {
            let engine = engine_of(&i.id);
            let check = if i.distribution == "binary" && !i.verified { " · no checksum" } else { "" };
            hstack([
                vstack([text(&i.name).font("headline"), text(&format!("{} · {}{check}", i.version, i.distribution)).font("caption").foreground("secondary")]).spacing(2.0).align("leading"),
                spacer(),
                button("New Chat", &engine.map(|k| format!("engine:{}", k.id())).unwrap_or_default()).disabled(engine.is_none()),
                button("Sessions…", &engine.map(|k| format!("acp_sessions:{}", k.id())).unwrap_or_default()).disabled(engine.is_none()),
                button("Remove", &format!("acp_remove:{}", i.id)).borderless().disabled(page.busy.is_some()),
            ])
            .spacing(6.0)
        });
        sections.push(section("Installed", rows));
    }
    let others: Vec<Node> = acp
        .iter()
        .filter(|(k, ready)| *ready && k.acp_preset().is_some_and(|p| !p.id.starts_with(agent_runtime::acp::REGISTRY_PREFIX)))
        .map(|(k, _)| hstack([text(k.label()), spacer(), button("Sessions…", &format!("acp_sessions:{}", k.id())).borderless()]).spacing(6.0))
        .collect();
    if !others.is_empty() {
        sections.push(section("Your Other ACP Agents", others));
    }
    let platform = acp_registry::platform();
    let found = acp_registry::search(&page.agents, &page.query);
    let mut rows = vec![hstack([text_field("acp_query", "Search agents").value(page.query.as_str()).on_submit("acp_search"), button("Search", "acp_search")]).spacing(6.0)];
    if found.is_empty() && !page.loading {
        rows.push(text(if page.agents.is_empty() { "The registry couldn't be read." } else { "No agent matches." }).font("caption").foreground("secondary"));
    }
    for a in found {
        let how = acp_registry::method(a, platform);
        let have = page.installed(&a.id);
        let action = match (have, &how) {
            (_, None) => button("Not for This Computer", "").disabled(true),
            (Some(i), Some(_)) if i.version == a.version => button("Installed", "").disabled(true),
            (Some(_), Some(_)) => button(&format!("Update to {}", a.version), &format!("acp_install:{}", a.id)).disabled(page.busy.is_some()),
            (None, Some(_)) => button("Install", &format!("acp_install:{}", a.id)).prominent().disabled(page.busy.is_some()),
        };
        let action = if page.busy.as_deref() == Some(a.id.as_str()) { activity("Working…") } else { action };
        let mut detail = vec![a.version.clone()];
        if let Some(m) = &how {
            detail.push(m.label().into());
        }
        if let Some(l) = &a.license {
            detail.push(l.clone());
        }
        if !a.authors.is_empty() {
            detail.push(a.authors.join(", "));
        }
        let mut info = vec![text(&a.name).font("headline"), text(&detail.join(" · ")).font("caption").foreground("secondary")];
        if !a.description.is_empty() {
            info.push(text(&a.description).font("caption").max_lines(2));
        }
        let mut row = vec![vstack(info).spacing(2.0).align("leading"), spacer()];
        if let Some(src) = a.repository.as_ref().or(a.website.as_ref()) {
            row.push(button("Source", &format!("open_url:{src}")).icon("arrow.up.right.square").icon_only().borderless().help(src));
        }
        row.push(action);
        rows.push(hstack(row).spacing(6.0));
    }
    sections.push(section("Registry", rows));
    vstack([head, divider(), form(sections)]).spacing(0.0)
}

fn sessions_rows(engine: &str, list: &Option<Result<Vec<AcpSessionInfo>, String>>) -> Vec<Node> {
    let close = hstack([spacer(), button("Hide", "acp_sessions_close").borderless()]);
    let mut rows = match list {
        None => vec![activity("Asking the agent…")],
        Some(Err(e)) => vec![text(e).font("caption").foreground("red").selectable()],
        Some(Ok(list)) if list.is_empty() => vec![text("It keeps no sessions for this folder.").font("caption").foreground("secondary")],
        Some(Ok(list)) => list
            .iter()
            .map(|s| {
                let title = s.title.clone().unwrap_or_else(|| s.session_id.clone());
                let when = s.updated_at.as_deref().map(|t| t.get(..16).unwrap_or(t).replace('T', " ")).unwrap_or_default();
                hstack([
                    vstack([text(&title).max_lines(1), text(&when).font("caption").foreground("secondary")]).spacing(2.0).align("leading"),
                    spacer(),
                    button("Open", &format!("acp_session_open:{engine}|{}", s.session_id)),
                ])
                .spacing(6.0)
            })
            .collect(),
    };
    rows.push(close);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, version: &str) -> Agent {
        Agent {
            id: id.into(),
            name: id.to_uppercase(),
            version: version.into(),
            npx: Some(acp_registry::Package { package: format!("{id}@{version}"), ..Default::default() }),
            ..Agent::default()
        }
    }

    #[test]
    fn the_page_offers_install_update_and_sessions() {
        let page = RegistryPage {
            agents: vec![agent("goose", "1.0.0"), agent("amp", "2.0.0")],
            installed: vec![Installed { id: "amp".into(), name: "AMP".into(), version: "1.0.0".into(), distribution: "npx".into(), program: "npx".into(), ..Default::default() }],
            sessions: Some(("acp:opencode".into(), "OpenCode".into(), Some(Ok(vec![AcpSessionInfo { session_id: "s1".into(), title: Some("Fix it".into()), ..Default::default() }])))),
            ..Default::default()
        };
        let json = view(&page, &[]).to_json().to_string();
        assert!(json.contains("acp_install:goose"), "not installed: Install");
        assert!(json.contains("Update to 2.0.0"), "an older one installed: Update");
        assert!(json.contains("acp_remove:amp"));
        assert!(json.contains("acp_session_open:acp:opencode|s1") && json.contains("Fix it"));
    }
}
