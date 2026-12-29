//! Running plugins and their panels, as the macOS app's
//! `PluginPanelController` + `DeclarativePanelModel`: the shared
//! `korupsi-plugin-client` starts `plugin-host`, which spawns the plugin
//! (one instance per plugin and folder). The plugin draws its panel by
//! sending a view tree (`ui:render`, `ui:patch`, `ui:setValues`); clicks
//! and typing go back as `ui:event`s carrying the inputs' values.
//!
//! The host calls back on its own thread; events are moved to the UI
//! thread, where all of this lives (`with`).
//!
//! A chat's rows may come in a chat log instead of the tree (`chat_log.rs`):
//! `ui:chatLog` then says it changed.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use korupsi_plugin_client::permissions::{instance_name, GrantStore, Request};
use korupsi_plugin_client::{Event, HostClient, InstalledPlugin, Status};
use serde_json::{json, Map, Value};

/// The panel of the plugin being shown.
pub struct Panel {
    pub plugin: InstalledPlugin,
    pub instance: String,
    pub title: String,
    pub root: Option<Value>,
    /// Input values by id, sent with every action.
    pub values: Map<String, Value>,
    /// Open disclosures and menus, by node path.
    pub expanded: HashSet<String>,
    /// Waiting for the user to allow what the plugin asks for.
    pub asking: bool,
    /// What the user allowed it (editor access is checked per request).
    pub grants: korupsi_plugin_client::Grants,
    /// Why it isn't running (crashed, refused…), shown in the panel.
    pub problem: Option<String>,
    /// `editor:event`s waiting for the plugin to start (a file opened in
    /// its custom editor before the user allowed it).
    pending: Vec<Value>,
    /// Actions sent before then (a chat link that opened the panel).
    pending_actions: Vec<String>,
}

#[derive(Default)]
pub struct Plugins {
    client: Option<HostClient>,
    grants: Option<GrantStore>,
    pub panel: Option<Panel>,
    /// Bumped on every change the panel should redraw for.
    pub generation: u64,
    /// Vibe: the window shows the plugin's inspector values itself.
    host_chrome: bool,
}

crate::window::window_local! {
    static PLUGINS: RefCell<Plugins> = RefCell::new(Plugins::default());
    /// Called on the UI thread after an event changed the panel (`true` = full
    /// panel redraw needed; `false` = only `ui:chatLog` rows changed).
    static ON_CHANGE: RefCell<Option<Box<dyn Fn(bool)>>> = const { RefCell::new(None) };
}

crate::window::window_local! {
    static ON_EDITOR_REQUEST: RefCell<Option<Box<dyn Fn(String, Value)>>> = const { RefCell::new(None) };
}

static PHONE_SYNC_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Records whether any paired phone is currently connected so newly opened
/// Makelar Code panels enable live `_phone` publishing immediately.
pub fn set_phone_sync_active(on: bool) {
    PHONE_SYNC_ACTIVE.store(on, Ordering::SeqCst);
}

/// Who answers plugins' `editor:request`s (instance, `{id, method, params}`).
pub fn on_editor_request(f: impl Fn(String, Value) + 'static) {
    ON_EDITOR_REQUEST.with(|c| *c.borrow_mut() = Some(Box::new(f)));
}

pub fn with<R>(f: impl FnOnce(&mut Plugins) -> R) -> R {
    PLUGINS.with(|p| f(&mut p.borrow_mut()))
}

/// As `with`, or None while the plugins are already in use further up the
/// stack (for what may run from inside a `with`, as an editor refresh).
pub fn try_with<R>(f: impl FnOnce(&mut Plugins) -> R) -> Option<R> {
    PLUGINS.with(|p| p.try_borrow_mut().ok().map(|mut p| f(&mut p)))
}

/// What to run after the panel changed (`full`: false when only `ui:chatLog`
/// arrived, so the host can skip full panel/sidebar/disk work).
pub fn on_change(f: impl Fn(bool) + 'static) {
    ON_CHANGE.with(|c| *c.borrow_mut() = Some(Box::new(f)));
}

fn changed(full: bool) {
    with(|p| p.generation += 1);
    ON_CHANGE.with(|c| {
        if let Some(f) = c.borrow().as_ref() {
            f(full);
        }
    });
}

fn grants_file() -> Option<PathBuf> {
    crate::recent::settings_dir().map(|d| d.join("plugin-grants.json"))
}

/// The plugins that have a panel (agents, Sheets…), installed first.
pub fn panel_plugins() -> Vec<InstalledPlugin> {
    crate::sidebar::plugins().0.into_iter().map(|p| p.info).filter(|p| p.has_ui && p.runs_code()).collect()
}

/// The plugin that shows files like `path` in its own editor
/// (`contributes.customEditors`), if one is installed.
pub fn custom_editor_for(path: &Path) -> Option<InstalledPlugin> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    panel_plugins().into_iter().find(|p| {
        std::fs::read_to_string(p.folder.join("plugin.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_some_and(|v| {
                v["contributes"]["customEditors"].as_array().into_iter().flatten().any(|e| {
                    e["extensions"].as_array().into_iter().flatten().any(|x| x.as_str().is_some_and(|x| x.eq_ignore_ascii_case(&ext)))
                })
            })
    })
}

/// The panel title and logo the manifest gives (`ui.title`).
fn ui_title(plugin: &InstalledPlugin) -> String {
    std::fs::read_to_string(plugin.folder.join("plugin.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["ui"]["title"].as_str().map(str::to_owned))
        .unwrap_or_else(|| plugin.name.clone())
}

impl Plugins {
    fn client(&mut self) -> Result<&HostClient, String> {
        if self.client.is_none() {
            let binary = korupsi_plugin_client::locate_host().ok_or("plugin-host wasn't found next to the app")?;
            // The window this host serves (window.rs): its events are
            // handled there.
            let window = crate::window::current();
            self.client = Some(HostClient::new(binary, move |event| {
                // Host thread → UI thread.
                let _ = slint::invoke_from_event_loop(move || {
                    let _w = crate::window::enter(window);
                    handle(event);
                });
            }));
        }
        self.client.as_ref().ok_or_else(|| "plugin-host didn't start".to_string())
    }

    fn grants(&mut self) -> &mut GrantStore {
        self.grants.get_or_insert_with(|| GrantStore::open(grants_file().unwrap_or_else(|| PathBuf::from("plugin-grants.json"))))
    }

    /// Shows `plugin`'s panel for `workspace`, starting it (or asking first).
    pub fn open(&mut self, plugin: InstalledPlugin, workspace: &Path) {
        if self.panel.as_ref().is_some_and(|p| p.plugin.name == plugin.name && p.instance == instance_name(&plugin.name, workspace)) {
            return;
        }
        let instance = instance_name(&plugin.name, workspace);
        // The one it replaces stops, as closing its panel does.
        self.close();
        let title = ui_title(&plugin);
        let ws = workspace.to_string_lossy().into_owned();
        let granted = self.grants().grants(&plugin, &ws);
        self.panel = Some(Panel {
            plugin,
            instance,
            title,
            root: None,
            values: Map::new(),
            expanded: HashSet::new(),
            asking: granted.is_none(),
            grants: granted.unwrap_or_default(),
            problem: None,
            pending: Vec::new(),
            pending_actions: Vec::new(),
        });
        if let Some(grants) = granted {
            self.spawn(workspace, grants);
        }
    }

    /// The user's answer to the permission request.
    pub fn decide(&mut self, allow: bool, workspace: &Path) {
        let ws = workspace.to_string_lossy().into_owned();
        let Some(plugin) = self.panel.as_ref().map(|p| p.plugin.clone()) else { return };
        if let Err(e) = self.grants().record(&plugin, &ws, allow) {
            eprintln!("plugin grants: {e}");
        }
        let grants = self.grants().grants(&plugin, &ws).unwrap_or_default();
        if let Some(p) = self.panel.as_mut() {
            p.asking = false;
        }
        if allow {
            self.spawn(workspace, grants);
        } else if let Some(p) = self.panel.as_mut() {
            p.problem = Some("Not allowed for this folder.".into());
        }
    }

    fn spawn(&mut self, workspace: &Path, grants: korupsi_plugin_client::Grants) {
        if let Some(p) = self.panel.as_mut() {
            p.grants = grants;
        }
        let Some((plugin, instance)) = self.panel.as_ref().map(|p| (p.plugin.clone(), p.instance.clone())) else { return };
        let ws = workspace.to_string_lossy().into_owned();
        let result = self.client().and_then(|c| c.spawn(&plugin, &instance, Some(&ws), grants));
        match result {
            // The plugin draws its first screen; the host keeps messages
            // in order, so this follows the spawn.
            Ok(()) => {
                self.send_opened();
                let pending = self.panel.as_mut().map(|p| std::mem::take(&mut p.pending)).unwrap_or_default();
                for event in pending {
                    self.editor_event(event);
                }
                let actions = self.panel.as_mut().map(|p| std::mem::take(&mut p.pending_actions)).unwrap_or_default();
                for action in actions {
                    self.action(&action);
                }
            }
            Err(e) => {
                if let Some(p) = self.panel.as_mut() {
                    p.problem = Some(e);
                }
            }
        }
    }

    /// `panel:opened`, with `hostChrome` in Vibe: the plugin then publishes
    /// what the window shows itself (`_changes`, `_tasks`, `_plan`,
    /// `_context`, `_usage`), as for the macOS Vibe window.
    fn send_opened(&mut self) {
        let event = if self.host_chrome { json!({ "type": "panel:opened", "hostChrome": 1 }) } else { json!({ "type": "panel:opened" }) };
        self.send(event);
        if PHONE_SYNC_ACTIVE.load(Ordering::SeqCst) {
            self.editor_event(json!({ "type": "phone:sync", "enabled": true }));
        }
    }

    /// Vibe on or off: tells a running panel again.
    pub fn set_host_chrome(&mut self, on: bool) {
        if self.host_chrome == on {
            return;
        }
        self.host_chrome = on;
        if self.panel.as_ref().is_some_and(|p| !p.asking && p.problem.is_none()) {
            self.send_opened();
        }
    }

    fn send(&mut self, params: Value) {
        let Some(instance) = self.panel.as_ref().map(|p| p.instance.clone()) else { return };
        if let Ok(c) = self.client() {
            if let Err(e) = c.ui_event(&instance, params) {
                eprintln!("plugin ui event: {e}");
            }
        }
    }

    /// An `editor:event` for the panel's plugin (`customFileOpen`…); kept
    /// until it runs if it's waiting for the user's permission.
    pub fn editor_event(&mut self, params: Value) {
        let Some(panel) = self.panel.as_mut() else { return };
        if panel.asking {
            panel.pending.push(params);
            return;
        }
        let instance = panel.instance.clone();
        if let Ok(c) = self.client() {
            if let Err(e) = c.editor_event(&instance, params) {
                eprintln!("plugin editor event: {e}");
            }
        }
    }

    /// Answers request `id` of `instance` (requests without an id get none).
    pub fn reply(&mut self, instance: &str, id: &Value, result: Result<Value, String>) {
        if id.is_null() {
            return;
        }
        let message = match result {
            Ok(v) => json!({ "id": id, "result": v }),
            Err(e) => json!({ "id": id, "error": e }),
        };
        if let Ok(c) = self.client() {
            if let Err(e) = c.editor_response(instance, message) {
                eprintln!("plugin editor response: {e}");
            }
        }
    }

    /// A button or submit: the action with every input's value.
    pub fn action(&mut self, action: &str) {
        let Some(panel) = self.panel.as_mut() else { return };
        if panel.asking {
            panel.pending_actions.push(action.to_owned());
            return;
        }
        let values: Map<String, Value> = panel.values.iter().filter(|(k, _)| !k.starts_with('_')).map(|(k, v)| (k.clone(), v.clone())).collect();
        self.send(json!({ "type": "action", "action": action, "values": values }));
    }

    pub fn set_value(&mut self, id: &str, value: Value) {
        if let Some(p) = self.panel.as_mut() {
            p.values.insert(id.to_owned(), value);
        }
    }

    pub fn remove_value(&mut self, id: &str) {
        if let Some(p) = self.panel.as_mut() {
            p.values.remove(id);
        }
    }

    pub fn toggle_expanded(&mut self, path: &str) {
        if let Some(p) = self.panel.as_mut() {
            if !p.expanded.remove(path) {
                if path.starts_with(crate::plugin_view::SUBMENU) {
                    p.expanded.retain(|k| !k.starts_with(crate::plugin_view::SUBMENU));
                }
                p.expanded.insert(path.to_owned());
            }
        }
    }

    /// Closes every open menu (a pick was made), keeping disclosures.
    pub fn close_menus(&mut self) {
        // Opened long texts ("Show all", `~all`) are no menus.
        if let Some(p) = self.panel.as_mut() {
            p.expanded.retain(|k| k.ends_with("~all"));
        }
    }

    /// Closes the panel and stops its plugin.
    pub fn close(&mut self) {
        crate::chat_log::close();
        if let Some(p) = self.panel.take() {
            self.stop(&p.instance);
        }
    }

    /// `name`'s panel is the one open.
    pub fn is_open(&self, name: &str) -> bool {
        self.panel.as_ref().is_some_and(|p| p.plugin.name == name)
    }

    /// Opens the open plugin afresh: a new process, the same grants.
    pub fn restart(&mut self, workspace: &Path) {
        let Some(plugin) = self.panel.as_ref().map(|p| p.plugin.clone()) else { return };
        self.close();
        self.open(plugin, workspace);
    }

    /// Forgets what the open plugin was allowed here and asks again.
    pub fn review_permissions(&mut self, workspace: &Path) {
        let Some(plugin) = self.panel.as_ref().map(|p| p.plugin.clone()) else { return };
        if let Err(e) = self.grants().forget(&plugin.name, &workspace.to_string_lossy()) {
            eprintln!("plugin grants: {e}");
        }
        self.close();
        self.open(plugin, workspace);
    }

    /// An uninstalled plugin's grants go with it, in every folder.
    pub fn forget_everywhere(&mut self, name: &str) {
        if let Err(e) = self.grants().forget_all(name) {
            eprintln!("plugin grants: {e}");
        }
    }

    fn stop(&self, instance: &str) {
        if let Some(c) = self.client.as_ref() {
            if let Err(e) = c.kill(instance) {
                eprintln!("plugin stop: {e}");
            }
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(c) = self.client.take() {
            c.shutdown();
        }
    }

    /// What the permission prompt lists.
    pub fn request_summary(&self) -> (String, Vec<String>) {
        let Some(p) = self.panel.as_ref() else { return Default::default() };
        let reason = p.plugin.permissions["reason"].as_str().unwrap_or_default().to_owned();
        (reason, Request::of(&p.plugin).summary().into_iter().map(str::to_owned).collect())
    }
}

/// One host event, on the UI thread.
fn handle(event: Event) {
    let mut phone_snapshot: Option<Value> = None;
    // None = no redraw, Some(false) = chat log only, Some(true) = full panel redraw.
    let redraw: Option<bool> = with(|p| {
        let panel = p.panel.as_mut()?;
        match event {
            Event::Message { plugin, payload } if payload["method"] == "editor:request" => {
                // Answered by the app (plugin_editor.rs), which may ask the user first.
                let instance = plugin;
                let params = payload["params"].clone();
                let _ = slint::invoke_from_event_loop(crate::window::in_window!(move || {
                    ON_EDITOR_REQUEST.with(|f| {
                        if let Some(f) = f.borrow().as_ref() {
                            f(instance, params);
                        }
                    })
                }));
                None
            }
            Event::Message { plugin, payload } if plugin == panel.instance => {
                let params = &payload["params"];
                match payload["method"].as_str() {
                    Some("ui:render") => {
                        panel.root = Some(params["root"].clone());
                        panel.problem = None;
                        if std::env::var_os("KORUPSI_DUMP_PLUGIN_UI").is_some() {
                            let _ = std::fs::write(std::env::temp_dir().join("korupsi-plugin-ui.json"), serde_json::to_string_pretty(&params["root"]).unwrap_or_default());
                        }
                        Some(true)
                    }
                    Some("ui:patch") => {
                        if let (Some(root), Some(id)) = (panel.root.as_mut(), params["id"].as_str()) {
                            replace_node(root, id, &params["node"]);
                        }
                        Some(true)
                    }
                    // The chat log changed: fast-path read without full panel work.
                    Some("ui:chatLog") => Some(false),
                    Some("ui:notify") => {
                        let title = params["title"].as_str().unwrap_or("Korupsi");
                        let body = params["body"].as_str().unwrap_or("");
                        let attention = params["urgency"] == "attention";
                        crate::notify::post(title, body, attention, params["sound"] != false);
                        None
                    }
                    Some("ui:setValues") => {
                        let mut non_phone = false;
                        for (k, v) in params["values"].as_object().into_iter().flatten() {
                            if k == "_phone" {
                                phone_snapshot = Some(v.clone());
                            } else {
                                non_phone = true;
                            }
                            panel.values.insert(k.clone(), v.clone());
                        }
                        non_phone.then_some(true)
                    }
                    _ => None,
                }
            }
            Event::Status { plugin, status } if plugin == panel.instance => {
                panel.problem = match status {
                    Status::Running { .. } => None,
                    // Idle and user stops start again on the next action.
                    Status::Exited { reason } if matches!(reason.as_str(), "idle" | "user" | "shutdown") => None,
                    Status::Exited { reason } => Some(format!("The plugin stopped ({reason}).")),
                    Status::Disabled => Some("The plugin crashed repeatedly and was stopped.".into()),
                    Status::Failed { message } => Some(message),
                };
                Some(true)
            }
            Event::Error { plugin: Some(plugin), message } if plugin == panel.instance => {
                panel.problem = Some(message);
                Some(true)
            }
            Event::Error { plugin: None, message } => {
                panel.problem = Some(format!("Plugin host: {message}"));
                Some(true)
            }
            _ => None,
        }
    });
    if let Some(snapshot) = phone_snapshot {
        crate::handle_plugin_phone_snapshot(snapshot);
    }
    if let Some(full) = redraw {
        changed(full);
    }
}

/// Replaces the node whose `id` is `id` (a `ui:patch`).
fn replace_node(tree: &mut Value, id: &str, with: &Value) -> bool {
    if tree["id"].as_str() == Some(id) {
        *tree = with.clone();
        return true;
    }
    tree.get_mut("children")
        .and_then(Value::as_array_mut)
        .is_some_and(|children| children.iter_mut().any(|c| replace_node(c, id, with)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_replaces_by_id() {
        let mut tree = json!({"type": "vstack", "children": [
            {"type": "text", "id": "a", "props": {"text": "old"}},
            {"type": "hstack", "children": [{"type": "text", "id": "b", "props": {"text": "x"}}]},
        ]});
        assert!(replace_node(&mut tree, "b", &json!({"type": "text", "id": "b", "props": {"text": "new"}})));
        assert_eq!(tree["children"][1]["children"][0]["props"]["text"], "new");
        assert!(!replace_node(&mut tree, "zzz", &json!({})));
    }
}
