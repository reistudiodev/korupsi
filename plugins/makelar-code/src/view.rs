//! The panel, described for the editor's native (SwiftUI) renderer.

use korupsi_plugin_sdk::view::*;

use crate::agent::kind::EngineKind;
use serde_json::Value;

use korupsi_plugin_sdk::markdown::rich_text;
use crate::events::{self, Todo, TodoStatus, ASK_TOOL, TODO_TOOL};
use crate::links;
use crate::state::{Decision, Item, ItemKind, State, SubagentStatus, CONTEXT_FULL};
use crate::tabs::TabInfo;

/// Models offered under the input (full model ids, passed to `--model`);
/// "default" lets Claude Code pick.
pub const MODELS: &[(&str, &str)] = &[
    ("default", "Default model"),
    ("claude-fable-5-1", "Fable 5.1"),
    ("claude-opus-5-5", "Opus 5.5"),
    ("claude-sonnet-5-5", "Sonnet 5.5"),
    ("claude-haiku-5-5", "Haiku 5.5"),
];

/// Node id of the activity line (patched every second while Claude works).
pub const STATUS_ID: &str = "status";

/// Input value carrying `sessions_value`. The "_" keeps it out of the values
/// the panel sends back with every action.
pub const SESSIONS_VALUE: &str = "_sessions";

/// The workspace's conversations for a host that lists them itself (the
/// sidebar of Vibe mode), sent as the input value `SESSIONS_VALUE`. As in
/// History, without the archived ones; a host drawing the chrome gets
/// those too (marked, for its Archived filter), each row's state (unread,
/// open in tab `tab`, running, its worktree and group) and the groups.
pub fn sessions_value(s: &State, tabs: &[TabInfo]) -> Value {
    use serde_json::json;
    let sessions: Vec<Value> = s
        .sessions
        .iter()
        .filter(|sess| s.host_chrome || !s.meta.archived.contains_key(&sess.id))
        .map(|sess| {
            // A rename during a run reaches the transcript later.
            let renamed = s.custom_title.as_deref().filter(|_| s.session_id.as_deref() == Some(sess.id.as_str()));
            let title = renamed.unwrap_or(&sess.title);
            let mut row = json!({
                "id": sess.id,
                "title": if title.is_empty() { "Untitled conversation" } else { title },
                "timestamp": sess.timestamp,
                "messages": sess.message_count,
            });
            if s.host_chrome {
                let tab = tabs.iter().position(|t| t.session.as_deref() == Some(sess.id.as_str()));
                let open = tab.map(|n| &tabs[n]);
                row["unread"] = json!(s.meta.unread.contains(&sess.id) || open.is_some_and(|t| t.unread));
                row["tab"] = json!(tab);
                row["running"] = json!(open.is_some_and(|t| t.running));
                row["waiting"] = json!(open.is_some_and(|t| t.waiting));
                row["background"] = json!(open.is_some_and(|t| t.background));
                row["worktree"] = json!(sess.worktree.as_deref().map(|d| d.rsplit('/').next().unwrap_or(d)));
                row["group"] = json!(s.meta.group_of(&sess.id));
                // Linked to a pull request: its heading counts it.
                row["pr"] = json!(s.meta.links_of(&sess.id).iter().any(|l| l.kind == "pr"));
                // Its PR is watched: an eye on the row.
                row["watched"] = json!(s.pr_watched.iter().any(|w| w.0 == sess.id));
                row["archived"] = json!(s.meta.archived.contains_key(&sess.id));
                let ws = s.workspace.as_deref().unwrap_or_default();
                row["pinned"] = json!(s.projects.pinned.contains(&sess.id));
                row["pinRank"] = json!(s.projects.pin_rank(&sess.id));
                row["project"] = json!(s.projects.of_session(&sess.id, ws));
                let busy = open.is_some_and(|t| t.running || t.waiting);
                let unread = row["unread"].as_bool().unwrap_or(false);
                // Its worktree's work merged, or its PR (A4).
                let done = sess.worktree.as_deref().is_some_and(|d| s.worktrees.iter().any(|w| w.dir == d && (w.merged || w.pr_merged)));
                standing(&mut row, &s.projects, &sess.id, sess.timestamp, busy, unread, open.is_some_and(|t| t.failed), done);
            }
            row
        })
        .collect();
    let mut value = json!({ "sessions": sessions, "current": s.session_id, "running": s.running });
    // The host keeps the computer awake while any tab works.
    value["keepAwake"] = json!(s.ui.keep_awake && (s.running || tabs.iter().any(|t| t.running)));
    if s.host_chrome {
        let groups: Vec<Value> = s
            .meta
            .groups
            .iter()
            .map(|(name, ids)| {
                let style = s.meta.group_styles.get(name).cloned().unwrap_or_default();
                json!({ "name": name, "count": ids.len(), "color": style.color, "icon": style.icon, "tint": style.tint })
            })
            .collect();
        value["groups"] = json!(groups);
        // The other projects' conversations: opened in a
        // window on their folder.
        let others: Vec<Value> = s
            .other_sessions
            .iter()
            .map(|(folder, sess, running, unread, group)| {
                let mut row = json!({
                    "id": sess.id,
                    "title": if sess.title.is_empty() { "Untitled conversation" } else { &sess.title },
                    "timestamp": sess.timestamp,
                    "folder": folder,
                    "running": running,
                    "unread": unread,
                    "group": group,
                    "pinned": s.projects.pinned.contains(&sess.id),
                    "pinRank": s.projects.pin_rank(&sess.id),
                    "project": s.projects.of_session(&sess.id, folder),
                });
                standing(&mut row, &s.projects, &sess.id, sess.timestamp, *running, *unread, false, false);
                row
            })
            .collect();
        value["others"] = json!(others);
        value["projects"] = s.projects.value();
        value["grouping"] = json!(if s.projects.grouping.is_empty() { "date" } else { &s.projects.grouping });
    }
    value
}

/// Input values carrying `worktrees_value` and `usage_value`.
pub const WORKTREES_VALUE: &str = "_worktrees";
pub const USAGE_VALUE: &str = "_usage";

/// Where a conversation's row stands: `settled`, or
/// `snoozedUntil` (seconds since 1970; the host wakes it then), and
/// whether it may settle by itself.
#[expect(clippy::too_many_arguments, reason = "each argument is one signal of the conversation's standing")]
fn standing(row: &mut Value, p: &crate::projects::Projects, id: &str, last_active: u64, busy: bool, unread: bool, failed: bool, done: bool) {
    use crate::projects::Standing;
    use serde_json::json;
    match p.standing_done(id, last_active, busy, unread, failed, done, crate::session_meta::now()) {
        Standing::Snoozed(until) => row["snoozedUntil"] = json!(until),
        Standing::Settled => row["settled"] = json!(true),
        Standing::Active => {}
    }
    row["neverSettle"] = json!(p.never_settle.contains(id));
}

/// The workspace's worktrees (measured on a worker, `State::worktrees`):
/// how far each is ahead of its base, whether it's merged, and the
/// conversation working in it, running or not.
pub fn worktrees_value(s: &State, tabs: &[TabInfo]) -> Value {
    use serde_json::json;
    let items: Vec<Value> = s
        .worktrees
        .iter()
        .map(|w| {
            let session = s.sessions.iter().filter(|x| x.worktree.as_deref() == Some(w.dir.as_str())).max_by_key(|x| x.timestamp);
            let running = tabs.iter().any(|t| t.running && t.worktree.as_deref() == Some(w.dir.as_str()));
            json!({
                "name": w.name, "dir": w.dir, "branch": w.branch, "base": w.base, "ahead": w.ahead,
                "changes": w.changes, "merged": w.merged, "running": running, "session": session.map(|x| &x.id),
            })
        })
        .collect();
    json!({ "items": items })
}

/// The plan's 5-hour limit, for the sidebar's meter: only on a Claude Code
/// tab of a signed-in account (other engines have no such limit).
pub fn usage_value(s: &State) -> Value {
    let q = &s.quota.five_hour;
    match q.used_pct {
        Some(percent) if s.engine == EngineKind::Claude && s.auth_status.logged_in && s.caps.allows("usage") => {
            serde_json::json!({ "label": "5-hour limit", "percent": percent, "detail": q.description, "plan": s.quota.plan_name })
        }
        _ => Value::Null,
    }
}

/// Input value carrying `toolbar_value`.
pub const TOOLBAR_VALUE: &str = "_toolbar";

/// A recording's text for the host's composer (`voice_transcribe`):
/// `{seq, text}` or `{seq, error}`; a new `seq` is a new one.
pub const VOICE_VALUE: &str = "_voice";

/// What the panel publishes for the host ("_" values), each sent only when
/// it changes (`render::publish_values`). The conversation list always (an
/// older Vibe lists it); the rest only for a host that draws the chrome.
pub fn host_values(s: &State, tabs: &[TabInfo]) -> Vec<(&'static str, Value)> {
    let mut values = vec![(SESSIONS_VALUE, sessions_value(s, tabs))];
    if s.host_chrome {
        values.push((TOOLBAR_VALUE, toolbar_value(s)));
        values.push((WORKTREES_VALUE, worktrees_value(s, tabs)));
        values.push((USAGE_VALUE, usage_value(s)));
        values.push((CHANGES_VALUE, changes_value(s)));
        values.push((CHANGES_DIFF_VALUE, s.changes_preview.clone().unwrap_or(Value::Null)));
        values.push((TASKS_VALUE, tasks_value(s)));
        values.push((PLAN_VALUE, plan_value(s)));
        values.push((CONTEXT_VALUE, context_value(s)));
        values.extend(crate::host_settings::values(s));
        values.extend(crate::host_sheets::values(s));
    }
    values
}

/// The actions of the header the host's toolbar offers; `actions` in
/// `toolbar_value` keeps those this tab's engine allows.
const TOOLBAR_ACTIONS: &[&str] = &[
    "fork", "export", "toggle_tasks", "toggle_customize", "toggle_usage", "open_terminal", "remote_toggle", "toggle_feedback",
    // The host's Settings page can be filled (`host_settings`), and its
    // sheets (`host_sheets`).
    "settings_open", "sheet_open",
];

/// The header of the shown conversation, for a host that draws it
/// natively (Vibe's toolbar): its title and menus, engine, branch or
/// worktree, and the counts on its chips. Nothing here changes while a
/// reply streams.
pub fn toolbar_value(s: &State) -> Value {
    use serde_json::json;
    let busy = s.running || s.git_busy;
    let engines: Vec<Value> = s
        .offered_engines()
        .into_iter()
        .map(|kind| json!({ "id": kind.id(), "label": kind.label(), "icon": kind.icon(), "ready": s.engine_status(kind).ready }))
        .collect();
    // A worktree tab merges into the workspace's other branches.
    let worktree = s.worktree_dir().map(|dir| {
        let own = s.worktree_branch.as_deref();
        let targets: Vec<&String> = s.git_branches.iter().filter(|b| Some(b.as_str()) != own).collect();
        json!({ "name": dir.rsplit('/').next().unwrap_or("worktree"), "dir": dir, "branch": own, "targets": targets })
    });
    let bookmarks: Vec<Value> = s.bookmarked().into_iter().map(|(id, line)| json!({ "id": id, "line": line })).collect();
    let actions: Vec<&str> = TOOLBAR_ACTIONS.iter().copied().filter(|a| s.caps.allows(a)).collect();
    let group = s.session_id.as_deref().and_then(|id| s.meta.group_of(id));
    json!({
        "title": s.conversation_title(),
        "session": s.session_id,
        "running": s.running,
        "busy": busy,
        "pushing": s.push_cancel.is_some(),
        "engine": s.engine.id(),
        "engines": engines,
        "branch": s.git_branch,
        "branches": s.git_branches,
        "worktree": worktree,
        "files": s.changes.len(),
        "added": s.changes.iter().map(|c| c.added).sum::<usize>(),
        "removed": s.changes.iter().map(|c| c.removed).sum::<usize>(),
        "tasks": crate::background::running(s),
        // The project's actions, by name: `run_script:<n>`.
        "scripts": s.scripts.iter().map(crate::project_actions::title).collect::<Vec<_>>(),
        // ⌘⌥1…9: the index each runs, or -1.
        "scriptKeys": crate::project_actions::keys(&s.scripts),
        "agents": s.subagents.len(),
        "signIn": !s.auth_status.logged_in && !s.ui.disable_login_prompt,
        "focusView": s.focus_view,
        "transcript": s.transcript,
        "remote": s.remote_url.is_some(),
        "remoteAvailable": s.remote_available,
        "reopenTab": !s.meta.closed.is_empty(),
        // A fork's original, for Merge Back.
        "mergeBack": s.fork_point.as_ref().map(|p| p.parent_title.as_str()),
        "group": group,
        "groups": s.meta.groups.keys().collect::<Vec<_>>(),
        "bookmarks": bookmarks,
        "actions": actions,
    })
}

/// Input values of the host's inspector.
pub const CHANGES_VALUE: &str = "_changes";
pub const CHANGES_DIFF_VALUE: &str = "_changes_diff";
pub const TASKS_VALUE: &str = "_tasks";
pub const PLAN_VALUE: &str = "_plan";
pub const CONTEXT_VALUE: &str = "_context";

/// The files this conversation changed and, in a git repository, what
/// isn't committed there (both measured on a worker), each with its path
/// from the chat's folder.
pub fn changes_value(s: &State) -> Value {
    use serde_json::json;
    let folder = s.worktree_dir().or_else(|| s.workspace.clone());
    let rows = |files: &[crate::changes::FileChange]| -> Vec<Value> {
        files
            .iter()
            .map(|c| {
                let relative = [folder.as_deref(), s.workspace.as_deref()]
                    .into_iter()
                    .flatten()
                    .find_map(|dir| c.path.strip_prefix(dir).filter(|p| p.starts_with('/')))
                    .map(|p| p.trim_start_matches('/'))
                    .unwrap_or(&c.path);
                json!({ "path": c.path, "relative": relative, "status": c.status, "added": c.added, "removed": c.removed })
            })
            .collect()
    };
    // One list per repository, named by its folder from the chat's (or
    // its own name when the chat works inside it). The commit box's draft
    // and failure belong to the repository it was for; busy blocks all.
    let repos: Vec<Value> = s
        .git_changes
        .iter()
        .map(|g| {
            let name = folder
                .as_deref()
                .and_then(|dir| g.root.strip_prefix(dir.trim_end_matches('/')))
                .map(|p| p.trim_start_matches('/'))
                .filter(|p| !p.is_empty())
                .map(String::from)
                .unwrap_or_else(|| std::path::Path::new(&g.root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| g.root.clone()));
            let mine = s.commit_root.as_deref().is_none_or(|r| r == g.root);
            json!({
                "root": g.root, "name": name, "branch": g.branch, "branches": g.branches, "files": rows(&g.files),
                "draft": if mine { s.commit_draft.clone() } else { None }, "busy": s.commit_busy,
                "pushing": s.push_cancel.is_some(),
                "error": if mine { s.commit_error.clone() } else { None },
            })
        })
        .collect();
    json!({ "files": rows(&s.changes), "git": repos.first().cloned(), "repos": repos })
}

/// Background commands and agents, and the subagents at work. No elapsed
/// time: it would change every second.
pub fn tasks_value(s: &State) -> Value {
    use serde_json::json;
    let items: Vec<Value> = s
        .tasks
        .iter()
        // A subagent shows once, as a subagent (with its model and steps).
        .filter(|t| !s.subagents.iter().any(|a| a.id == t.tool_use_id))
        .map(|t| {
            let kind = if t.kind.contains("agent") { "agent" } else { "bash" };
            json!({ "id": t.task_id, "kind": kind, "title": t.description, "status": t.status, "running": t.running(), "background": t.backgrounded })
        })
        .collect();
    let subagents: Vec<Value> = s
        .subagents
        .iter()
        .map(|a| {
            let steps = s.subagent_steps.get(&a.id).map_or(0, |st| st.iter().filter(|l| l.starts_with('→')).count());
            json!({
                "id": a.id, "name": a.name, "description": a.description, "status": crate::host_sheets::subagent_status(a),
                "model": crate::host_sheets::subagent_model(s, a), "steps": steps, "started": a.started_at, "seconds": a.duration_secs,
            })
        })
        .collect();
    json!({ "items": items, "agents": s.subagents.len(), "subagents": subagents })
}

/// The plan Claude proposed last (its approval request), the to-dos and
/// the bookmarks.
pub fn plan_value(s: &State) -> Value {
    use serde_json::json;
    let plan = s.items.iter().rev().find_map(|i| match &i.kind {
        ItemKind::Permission { request_id, tool_name, input, decision, .. } if tool_name == "ExitPlanMode" => {
            let state = match decision {
                Decision::Pending => "pending",
                Decision::Denied => "rejected",
                _ => "approved",
            };
            input["plan"].as_str().map(|plan| json!({ "id": request_id, "text": plan, "state": state }))
        }
        _ => None,
    }).or_else(|| {
        // Cross-engine plan detection (<plan>…</plan> or ## Implementation Plan).
        s.items.iter().rev().find_map(|i| match &i.kind {
            ItemKind::Assistant { text, .. } => {
                if let (Some(a), Some(b)) = (text.find("<plan>"), text.find("</plan>")) {
                    if b > a + 6 {
                        return Some(json!({ "id": format!("item-{}", i.id), "text": text[a + 6..b].trim(), "state": "proposed" }));
                    }
                }
                if text.contains("## Implementation Plan") || text.contains("# Implementation Plan") {
                    return Some(json!({ "id": format!("item-{}", i.id), "text": text.trim(), "state": "proposed" }));
                }
                None
            }
            _ => None,
        })
    });
    let todos: Vec<Value> = s
        .todos
        .iter()
        .map(|t| {
            let status = match t.status {
                TodoStatus::Completed => "done",
                TodoStatus::InProgress => "now",
                TodoStatus::Pending => "todo",
            };
            json!({ "text": t.content, "active": t.active_form, "status": status })
        })
        .collect();
    let bookmarks: Vec<Value> = s.bookmarked().into_iter().map(|(id, line)| json!({ "id": id, "line": line })).collect();
    json!({ "plan": plan, "todos": todos, "bookmarks": bookmarks })
}

/// The context window, what goes with the next message, and the MCP
/// servers.
pub fn context_value(s: &State) -> Value {
    use serde_json::json;
    let window = s.context_window.or(s.antigravity_window.filter(|_| s.engine == EngineKind::Antigravity));
    let name = |p: &str| p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_string();
    let mut attachments: Vec<Value> = Vec::new();
    attachments.extend(s.pending_files.iter().enumerate().map(|(n, p)| json!({ "kind": "file", "label": name(p), "path": p, "remove": format!("remove_file:{n}") })));
    attachments.extend(s.pending_images.iter().enumerate().map(|(n, _)| json!({ "kind": "image", "label": format!("Image {}", n + 1), "remove": format!("remove_image:{n}") })));
    attachments.extend(s.extra_context.iter().enumerate().map(|(n, (label, _))| json!({ "kind": "text", "label": label, "remove": format!("remove_context:{n}") })));
    let mcp: Vec<Value> = s
        .mcp_servers
        .iter()
        .map(|m| json!({ "name": m.name, "status": m.status, "tools": m.tools, "error": m.error }))
        .collect();
    // What fills the window, by kind (Claude Code's `get_context_usage`).
    let categories: Vec<Value> = s
        .context_usage
        .iter()
        .flat_map(|c| &c.categories)
        .filter(|(_, n, _)| *n > 0)
        .map(|(name, n, kind)| json!({ "name": name, "tokens": n, "kind": kind }))
        .collect();
    let est_cost = s.session_estimated_cost();
    let artifacts = crate::artifacts::to_json(&crate::artifacts::extract_from_items(&s.items));
    json!({
        "used": s.context_tokens,
        "categories": categories,
        "window": window,
        "full": s.context_full(),
        "sessionCostUsd": est_cost,
        "sessionTokens": s.session_tokens(),
        "sessionBudgetUsd": s.ui.session_budget_usd,
        "budgetExceeded": s.ui.session_budget_usd > 0.0 && est_cost >= s.ui.session_budget_usd,
        "attachments": attachments,
        "artifacts": artifacts,
        "mcp": mcp,
        "thread": thread_details(s),
        "compact": s.caps.allows("context_compact"),
        "reconnect": s.caps.allows("mcp_reconnect"),
        "customize": s.caps.allows("toggle_customize"),
    })
}

/// The thread details card: where the chat works (worktree,
/// branch), its Pull Request as last checked, the folder's running dev
/// servers and the plan's limit.
fn thread_details(s: &State) -> Value {
    use serde_json::json;
    let root = s.session_cwd.clone().or_else(|| s.workspace.clone());
    let mut servers: Vec<Value> = root
        .as_deref()
        .map(dev_servers)
        .unwrap_or_default()
        .into_iter()
        .map(|(name, url)| json!({ "name": name, "url": url, "stop": format!("preview_stop:{name}") }))
        .collect();
    // Others listening in the folder: started by the agent or a terminal (K8).
    if let Some(r) = root.as_deref() {
        let r = korupsi_plugin_sdk::dirs::canonicalize(std::path::Path::new(r)).unwrap_or_else(|_| r.into());
        for l in crate::dev_ports::listening_in(&r) {
            let url = format!("http://localhost:{}", l.port);
            if servers.iter().any(|s| s["url"].as_str().is_some_and(|u| u.ends_with(&format!(":{}", l.port)))) {
                continue;
            }
            servers.push(json!({ "name": format!("{} :{}", l.command, l.port), "url": url, "stop": format!("port_stop:{}", l.pid) }));
        }
    }
    let worktree = s.worktree_dir();
    let mut v = json!({
        "branch": s.worktree_branch.clone().or_else(|| s.git_branch.clone()),
        "worktree": worktree.as_deref().map(|d| d.rsplit('/').next().unwrap_or(d).to_owned()),
        "pr": s.pr_status.as_ref().map(|p| json!({
            "number": p.number, "title": p.title, "url": p.url, "state": p.state, "checks": p.checks, "review": p.review,
        })),
        "checkPr": worktree.is_some(),
        "servers": servers,
        "usage": usage_value(s),
        // The issues and PRs it's linked to.
        "links": s.session_id.as_deref().and_then(|id| s.meta.links.get(id)).into_iter().flatten().map(|l| json!({
            "kind": l.kind, "provider": l.provider, "key": l.key, "title": l.title, "url": l.url,
        })).collect::<Vec<_>>(),
    });
    // The rows turned off in Settings ▸ General ▸ Thread Details.
    for id in &s.ui.thread_rows_hidden {
        let keys: &[&str] = match id.as_str() {
            "branch" => &["branch", "worktree"],
            "pr" => &["pr", "checkPr"],
            "links" => &["links"],
            "servers" => &["servers"],
            "usage" => &["usage"],
            _ => &[],
        };
        for k in keys {
            v[*k] = Value::Null;
        }
    }
    v
}

/// The folder's running dev servers (name, url), read at most every two
/// seconds: the values are built on every change.
fn dev_servers(root: &str) -> Vec<(String, Option<String>)> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    type Cache = Option<(String, Instant, Vec<(String, Option<String>)>)>;
    static CACHE: Mutex<Cache> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((r, at, list)) = cache.as_ref() {
        if r == root && at.elapsed() < Duration::from_secs(2) {
            return list.clone();
        }
    }
    let list: Vec<(String, Option<String>)> =
        korupsi_plugin_sdk::preview::running(std::path::Path::new(root)).into_iter().map(|r| (r.name, r.url)).collect();
    *cache = Some((root.to_owned(), Instant::now(), list.clone()));
    list
}

/// The panel. `tabs`: the open conversations (a strip when there are
/// several), `active` the one shown.
/// The panel, without what this tab's engine doesn't offer
/// (`Capabilities::allows`): every view goes out through here, `item` or
/// `chat_blocks`.
pub fn root(s: &State, tabs: &[TabInfo], active: usize) -> Node {
    offered(any_root(s, tabs, active), s)
}

fn offered(node: Node, s: &State) -> Node {
    node.retain_actions(&|action| s.caps.allows(action))
}

fn any_root(s: &State, tabs: &[TabInfo], active: usize) -> Node {
    // The source-control hub and Automations.
    if s.scm.open {
        return crate::scm_view::view(s);
    }
    if s.automation.open {
        return crate::automation_view::view(s);
    }
    if s.tree_open {
        return crate::session_tree::tree_view(s);
    }
    if s.swarm_open {
        return crate::swarm_view::swarm_view(s);
    }
    if s.customize_open {
        return crate::customize_view::customize_view(s);
    }
    if s.tasks_open {
        return tasks_view(s);
    }
    if s.feedback_open {
        return feedback_view(s);
    }
    if s.history_open {
        return history_view(s);
    }
    if s.usage_open {
        return usage_view(s);
    }
    if s.welcome_open {
        return welcome_view(s);
    }
    if let Some(d) = &s.devices {
        return crate::devices::view(&d.list, &d.missing, d.busy.as_deref(), &d.message);
    }
    if let Some(page) = &s.acp_registry {
        return crate::acp_registry_page::view(page, &crate::acp_registry_page::acp_engines(s));
    }
    if let Some((procs, errors)) = &s.diagnostics {
        let log = s.data_dir.as_deref().map(|d| crate::extras::log_path(std::path::Path::new(d)).to_string_lossy().into_owned());
        return crate::diagnostics::view(procs, errors, log.as_deref());
    }
    if s.settings_open {
        return settings_view(s);
    }
    if s.agent_map_open {
        return agent_map_modal(s);
    }
    // A host drawing its own toolbar (`host_chrome`) leaves these out
    // where the panel fills the window; it asks for names in dialogs.
    let chrome = |node: Node| if s.host_chrome { node.hidden_in_window() } else { node };
    let mut rows = vec![chrome(header(s))];
    if tabs.len() > 1 {
        rows.push(chrome(tab_strip(tabs, active)));
    }
    if s.renaming {
        rows.push(chrome(rename_bar(s)));
    }
    if s.worktree_naming {
        rows.push(chrome(
            hstack([
                text_field("worktree_name", "Name, e.g. fix-parser · empty: named from your first message").on_submit("worktree_create"),
                button("Create Tab", "worktree_create").prominent(),
                button("Cancel", "worktree_cancel").borderless(),
            ])
            .spacing(6.0)
            .padding(8.0)
            .id("worktree-bar"),
        ));
    }
    rows.extend([chrome(divider()), body(s)]);
    if let Some(bar) = pending_approvals_card(s) {
        rows.push(bar);
    }
    rows.push(composer(s));
    vstack(rows).spacing(0.0)
}

/// A worktree tab's branch chip: bring its work into another branch
/// (uncommitted), push it as a branch named like the worktree, or remove it.
fn worktree_menu(s: &State, dir: &str, busy: bool) -> Node {
    let name = dir.rsplit('/').next().unwrap_or("worktree");
    let own = s.worktree_branch.as_deref();
    let targets: Vec<Node> = s
        .git_branches
        .iter()
        .filter(|b| Some(b.as_str()) != own)
        .map(|b| button(b, &format!("bring_to:{b}")).disabled(busy))
        .collect();
    let mut items = Vec::new();
    if !targets.is_empty() {
        items.push(section("Bring Changes Into (Uncommitted)", targets));
        items.push(divider());
    }
    if s.push_cancel.is_some() {
        items.push(button("Cancel Push", "git_cancel").icon("xmark.circle"));
    } else {
        items.push(button(&format!("Push as Branch “{}”", clip_middle(name, 24)), "worktree_push").icon("arrow.up.circle").disabled(busy));
    }
    items.push(button("Create Pull Request", "worktree_create_pr").icon("arrow.triangle.pull").disabled(busy));
    items.push(button("Check PR Status & CI", "worktree_pr_status").icon("checkmark.circle").disabled(busy));
    items.push(button("Fix PR Comments", "worktree_fix_pr_comments").icon("text.bubble").disabled(busy));
    items.push(button("Merge PR & Cleanup", "worktree_merge_pr").icon("arrow.triangle.merge").disabled(busy));
    items.push(button("Review Pull Requests…", "scm_open:prs").icon("text.magnifyingglass"));
    items.push(divider());
    items.push(button("Remove Worktree…", "worktree_remove").icon("trash").disabled(busy));
    let branch = own.map(|b| format!(" on {b}")).unwrap_or_default();
    menu(&format!("⎇ {}", clip_middle(name, 28)), items)
        .icon("arrow.triangle.branch")
        .chip()
        .help(&format!("{name} — this tab works in its own git worktree{branch}. Bring its changes over, push or remove it here."))
}

/// The open conversations: click to show one, × to close it.
fn tab_strip(tabs: &[TabInfo], active: usize) -> Node {
    let mut row = Vec::new();
    for (n, tab) in tabs.iter().enumerate() {
        let mut title: String = tab.title.chars().take(18).collect();
        if tab.title.chars().count() > 18 {
            title.push('…');
        }
        let mut chip = button(&title, &format!("tab:{n}")).chip().help(&tab.title);
        chip = if tab.waiting {
            chip.icon("exclamationmark.circle.fill")
        } else if tab.running {
            chip.icon("circle.dotted")
        } else if tab.unread {
            chip.icon("circle.fill")
        } else {
            chip
        };
        if n == active {
            chip = chip.prominent();
        }
        row.push(chip);
        row.push(button("Close Tab", &format!("close_tab:{n}")).icon("xmark").icon_only().borderless().help("Close this tab (its agent stops)"));
    }
    row.push(spacer());
    hstack(row).spacing(2.0).padding(6.0).id("tab-strip")
}

/// Renaming the conversation: its title, Save and Cancel.
fn rename_bar(s: &State) -> Node {
    hstack([
        text_field("rename_title", "Conversation title").value(s.conversation_title()).on_submit("rename_save"),
        button("Save", "rename_save").prominent(),
        button("Cancel", "rename_cancel").borderless(),
    ])
    .spacing(6.0)
    .padding(8.0)
    .id("rename-bar")
}

/// Header chips take their full text width, so long names are capped here:
/// `feature/very-long-…-ticket-123` keeps both the prefix and the tail.
fn clip_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let tail = (max - 1) / 2;
    let head = max - 1 - tail;
    format!("{}…{}", chars[..head].iter().collect::<String>(), chars[chars.len() - tail..].iter().collect::<String>())
}

fn clip_end(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    format!("{}…", text.chars().take(max - 1).collect::<String>().trim_end())
}

/// The conversation switcher on the left, Settings and New on the right.
/// Matches the clean header layout of Google Antigravity:
/// - Conversation menu chip on left
/// - Sign In button (only when logged out)
/// - Subagents chip (if any running)
/// - Icon-only borderless buttons: Plan & Usage ("chart.bar"), Settings ("gearshape"), New Conversation ("square.and.pencil")
fn header(s: &State) -> Node {
    let conv_title = s.conversation_title();
    let saved = s.session_id.is_some();
    let mut conv_items = vec![
        button("New Conversation", "new").icon("square.and.pencil").disabled(s.running),
        button("New Tab", "new_tab").icon("plus.square.on.square"),
        divider(),
        button("Rename…", "rename").icon("pencil"),
        button("Regenerate Title", "title_regenerate").icon("sparkles").disabled(s.items.is_empty()),
        button("Fork to New Tab", "fork").icon("arrow.triangle.branch").disabled(!saved),
    ];
    if let Some(point) = &s.fork_point {
        conv_items.push(button(&format!("Merge Back into “{}”", point.parent_title), "merge_back").icon("arrow.triangle.merge").disabled(s.running).help("What this fork did goes to the chat it came from, with its next message"));
    }
    conv_items.extend([
        button("Export…", "export").icon("square.and.arrow.up").disabled(!saved || s.running),
        divider(),
        button("Review All Changes…", "review_all").icon("doc.on.doc"),
        button("Reopen Closed Tab", "reopen_tab").icon("arrow.uturn.backward.square").disabled(s.meta.closed.is_empty()),
        button("New Worktree Tab…", "worktree_new").icon("arrow.triangle.branch"),
        divider(),
        menu(
            "Transcript",
            [
                button("Normal", "transcript:normal").checked(!s.focus_view && s.transcript == crate::state::TRANSCRIPT_NORMAL),
                button("Verbose", "transcript:verbose").checked(!s.focus_view && s.transcript == crate::state::TRANSCRIPT_VERBOSE),
                button("Hide Successful Steps", "transcript:quiet").checked(!s.focus_view && s.transcript == crate::state::TRANSCRIPT_QUIET),
                button("Focus View", "transcript:focus").checked(s.focus_view),
            ],
        )
        .icon("eye"),
        button("Tasks", "toggle_tasks").icon("list.bullet.rectangle"),
        button("Source Control", "scm_open:changes").icon("arrow.triangle.branch"),
        button("Pull Requests", "scm_open:prs").icon("arrow.triangle.pull"),
        button("Issues", "scm_open:issues").icon("smallcircle.filled.circle"),
        button("Automations", "auto_open").icon("bolt.horizontal"),
        divider(),
        button("Open in Terminal", "open_terminal").icon("terminal").help("Continue this conversation in Terminal with claude"),
        button(if s.remote_url.is_some() { "Stop Remote Control" } else { "Remote Control" }, "remote_toggle")
            .icon("iphone.radiowaves.left.and.right")
            .disabled(!s.remote_available && s.remote_url.is_none()),
        button("Send Feedback…", "toggle_feedback").icon("exclamationmark.bubble"),
        button("Show Logs", "show_logs").icon("doc.text.magnifyingglass"),
        divider(),
    ]);
    let marks = s.bookmarked();
    if !marks.is_empty() {
        conv_items.push(section("Bookmarks", marks.iter().map(|(id, line)| button(line, &format!("jump:{id}")).icon("bookmark"))));
        conv_items.push(divider());
    }
    let recent = s.recent_sessions();
    if !recent.is_empty() {
        for sess in recent {
            let is_cur = s.session_id.as_deref() == Some(&sess.id);
            conv_items.push(button(&sess.title, &format!("open_session:{}", sess.id)).checked(is_cur));
        }
        conv_items.push(divider());
    }
    conv_items.push(button("All History…", "toggle_history").icon("clock.arrow.circlepath"));

    let conv_picker = menu(&clip_end(&conv_title, 32), conv_items)
        .icon("bubble.left.and.bubble.right")
        .chip()
        .help(&format!("{conv_title} — switch conversation"));

    let mut row = vec![conv_picker, engine_menu(s), spacer()];

    // The branch Claude works on: switch it here, or finish a worktree's work.
    if let Some(branch) = &s.git_branch {
        let busy = s.running || s.git_busy;
        if let Some(dir) = s.worktree_dir() {
            row.push(worktree_menu(s, &dir, busy));
        } else {
            let branches = s.git_branches.iter().map(|b| button(b, &format!("checkout:{b}")).checked(b == branch).disabled(s.running));
            let mut items: Vec<Node> = branches.collect();
            items.push(divider());
            if s.push_cancel.is_some() {
                items.push(button("Cancel Push", "git_cancel").icon("xmark.circle"));
            } else {
                items.push(button(&format!("Push “{}”", clip_middle(branch, 24)), "push_branch").icon("arrow.up.circle").disabled(busy));
            }
            items.push(button("New Worktree Tab…", "worktree_new").icon("plus"));
            row.push(
                menu(&clip_middle(branch, 28), items)
                    .icon("arrow.triangle.branch")
                    .chip()
                    .help(&format!("{branch} — switch branch, or start a tab in a new worktree")),
            );
        }
    }

    let background = crate::background::running(s);
    if background > 0 {
        let label = format!("▶ {background} {}", if background == 1 { "task" } else { "tasks" });
        row.push(button(&label, "toggle_tasks").chip().help("What runs in the background: subagents, commands, workflows, swarm workers"));
    }

    if !s.subagents.is_empty() {
        let n = s.subagents.len();
        let agent_label = format!("● {n} {}", if n == 1 { "agent" } else { "agents" });
        row.push(button(&agent_label, "toggle_agent_map").chip().help("Open Agent Map"));
    }

    if !s.auth_status.logged_in && !s.ui.disable_login_prompt {
        row.push(
            button("Sign In", "auth_login_claudeai")
                .icon("person.crop.circle.badge.exclamationmark")
                .chip()
                .prominent()
                .help("Sign in with your Anthropic account to use Claude Code"),
        );
    }

    if s.swarm_board.is_some() {
        row.push(button("Swarm", "toggle_swarm").icon("person.3").chip().help("Open Cross-Engine Swarm Overview"));
    }

    // The host opens these as its own (Settings ▸ Customize, its Plan &
    // Usage sheet); a host that doesn't gets the panel's screens.
    row.push(
        button("Customize", "open_host_customize")
            .icon("puzzlepiece.extension")
            .icon_only()
            .borderless()
            .help("Customize: plugins, skills, hooks, memory, agents and output style")
            .disabled(s.running),
    );

    row.push(
        button("Plan & Usage", "open_host_usage")
            .icon("chart.bar")
            .icon_only()
            .borderless()
            .help("View Plan, Rate Limits, and Model Usage Details"),
    );

    row.push(
        // The host opens its Settings ▸ Engine for it (the same pages as
        // the window's Settings); a host that doesn't gets the panel's own.
        button("Settings", "open_host_settings")
            .icon("gearshape")
            .icon_only()
            .borderless()
            .help("Settings: account, model, mode and MCP servers (Right-click for JSON)")
            .disabled(s.running)
            .context_menu([
                MenuItem::new("Configure in settings.json…", "open_settings_json").icon("doc.text"),
                MenuItem::new("Open User settings.json…", "open_user_settings_json").icon("person.crop.circle"),
            ]),
    );

    row.push(
        button("New Conversation", "new")
            .icon("square.and.pencil")
            .icon_only()
            .borderless()
            .help("New conversation")
            .disabled(s.running),
    );

    hstack(row).spacing(8.0).padding(8.0)
}

/// "✻ Running Bash… 12s · 450 tokens".
pub fn status(s: &State) -> Node {
    let (doing, detail) = s.activity();
    activity(&doing).subtitle(&detail).id(STATUS_ID)
}

fn mode_icon(mode: &str) -> &'static str {
    match mode {
        "acceptEdits" => "pencil.circle",
        "plan" => "checklist",
        "auto" => "bolt",
        "bypassPermissions" => "exclamationmark.shield",
        _ => "hand.raised",
    }
}

/// What the current mode means, in one line (none for the default).
/// The product's name.
pub const PRODUCT: &str = "Makelar Code";

/// The engines offered, as picker options (id, label).
pub(crate) fn engine_options(s: &State) -> Vec<(String, &'static str)> {
    s.offered_engines().into_iter().map(|k| (k.id(), k.label())).collect()
}

/// `engine_options` as the picker takes them.
pub(crate) fn option_refs<'a>(options: &'a [(String, &'static str)]) -> Vec<(&'a str, &'a str)> {
    options.iter().map(|(id, label)| (id.as_str(), *label)).collect()
}

/// Which engine runs this tab, always visible (whose model and terms
/// apply), as the menu that starts a conversation on another.
fn engine_menu(s: &State) -> Node {
    let engine = s.engine.label();
    // All of them, as in Settings; one that can't run yet opens its
    // settings instead of a conversation that would fail.
    let choices = s.menu_engines().into_iter().map(|kind| {
        let checked = kind == EngineKind::Claude || s.engine_checks.iter().any(|c| c.kind == kind);
        let (title, action) = match (s.engine_status(kind).ready, checked) {
            (true, _) => (kind.label().to_string(), "engine"),
            (false, false) => (format!("{} — Checking…", kind.label()), "engine"),
            (false, true) if kind == s.engine => (format!("{} — Needs Setup", kind.label()), "engine"),
            (false, true) if kind.acp_preset().is_some() => (format!("{} — Not Installed", kind.label()), "engine_settings"),
            (false, true) => (format!("{} — Needs Setup", kind.label()), "engine_settings"),
        };
        button(&title, &format!("{action}:{}", kind.id())).icon(kind.icon()).checked(kind == s.engine)
    });
    // The same conversation on another engine.
    let movable = !s.running && !s.items.is_empty();
    let continues = s.offered_engines().into_iter().filter(|k| *k != s.engine && movable && s.engine_status(*k).ready).map(|kind| button(kind.label(), &format!("continue_with:{}", kind.id())).icon(kind.icon()));
    let continues: Vec<Node> = continues.collect();
    let mut sections = vec![section("New Conversation With", choices)];
    if !continues.is_empty() {
        sections.push(section("Continue This Chat With", continues));
    }
    // More agents.
    sections.push(section("", [button("Browse ACP Registry…", "acp_open").icon("square.grid.3x3")]));
    menu(engine, sections)
        .icon(s.engine.icon())
        .chip()
        .help(&format!("{PRODUCT} runs this conversation on {engine}. Pick an engine to start a new conversation with it."))
}

/// Whether `kind` can run: what it's signed in as, or what's missing and
/// the button that fixes it.
fn engine_status_row(s: &State, kind: EngineKind) -> Node {
    let status = s.engine_status(kind);
    let (icon, color) = if status.ready { ("checkmark.circle.fill", "green") } else { ("exclamationmark.triangle.fill", "orange") };
    let mut row = vec![
        image(icon).foreground(color),
        text(&status.detail).font("caption").foreground("secondary").max_lines(2).help(&status.detail),
        spacer(),
    ];
    if let Some((title, action)) = &status.fix {
        row.push(button(title, action));
    }
    let mut lines = vec![hstack(row).spacing(6.0)];
    if !status.asks {
        lines.push(label("Runs edits and commands without asking (its full-access setting).", "hand.raised.slash").font("caption").foreground("secondary"));
    }
    vstack(lines).spacing(4.0).align("leading")
}

/// The Welcome page: each engine and what it needs, one
/// button for the next thing to set up, and the conversations other tools
/// left in this folder, which continue here.
pub fn welcome_view(s: &State) -> Node {
    let head = hstack([spacer(), label(&format!("Welcome to {PRODUCT}"), "sparkles").font("headline"), spacer()]).padding(10.0);
    let engines = s.offered_engines();
    let ready = engines.iter().filter(|k| s.engine_status(**k).ready).count();
    let mut setup = vec![text(&format!("{ready} of {} engines are ready. Each conversation runs on one; you can switch any time.", engines.len())).font("callout")];
    for kind in &engines {
        setup.push(vstack([label(kind.label(), kind.icon()).font("callout"), text(kind.summary()).font("caption").foreground("secondary"), engine_status_row(s, *kind)]).spacing(3.0).align("leading"));
    }
    let more = ready < engines.len();
    setup.push(
        hstack([
            button("Check Again", "engine_refresh").icon("arrow.clockwise").borderless(),
            spacer(),
            if more { button("Set Up Next", "welcome:next").help("Run the next engine's fix: install it, or sign in") } else { spacer() },
            button("Start", "welcome:done").prominent(),
        ])
        .spacing(8.0),
    );
    let mut found = Vec::new();
    for (engine, label_text) in [(EngineKind::Claude, "Claude Code"), (EngineKind::Codex, "Codex")] {
        let n = s.sessions.iter().filter(|x| x.engine == engine).count();
        if n > 0 {
            found.push(text(&format!("{n} {label_text} conversation{} in this folder, in History: open one to continue it.", if n == 1 { "" } else { "s" })).font("caption"));
        }
    }
    if found.is_empty() {
        found.push(text("None yet. Conversations Claude Code and Codex had in this folder show in History and continue here.").font("caption").foreground("secondary"));
    } else {
        found.push(hstack([spacer(), button("Open History", "toggle_history").borderless()]));
    }
    // Folders agents worked in outside the app: one click makes
    // each a project, its conversations then listed here.
    let mut outside = Vec::new();
    match &s.outside {
        None => outside.push(text("Looking for folders Claude Code and Codex worked in…").font("caption").foreground("secondary")),
        Some(list) => {
            let known = |f: &str| s.projects.of_folder(f).is_some();
            let left: Vec<&crate::outside::Found> = list.iter().filter(|f| !known(&f.folder)).collect();
            if left.is_empty() {
                outside.push(text("Every folder Claude Code and Codex worked in lately is a project here already.").font("caption").foreground("secondary"));
            }
            for f in left {
                let name = std::path::Path::new(&f.folder).file_name().map_or_else(|| f.folder.clone(), |n| n.to_string_lossy().into_owned());
                let detail = format!("{} · {} conversation{} · {}", f.agents.join(" and "), f.conversations, if f.conversations == 1 { "" } else { "s" }, f.folder);
                outside.push(hstack([vstack([text(&name).font("callout"), text(&detail).font("caption").foreground("secondary").max_lines(1)]).spacing(2.0).align("leading"), spacer(), button("Add Project", &format!("project_add:{}", f.folder)).borderless()]).spacing(8.0));
            }
        }
    }
    vstack([head, divider(), form([section("Engines", setup), section("Conversations From Elsewhere", found), section("Found on This Computer", outside)])]).spacing(0.0)
}

/// The welcome's choice: which engine runs this conversation (and the
/// next ones), with whether it's ready.
fn engine_picker(s: &State) -> Node {
    vstack([
        picker("engine_choice", "Run this conversation on", &option_refs(&engine_options(s)))
            .picker_style("segmented")
            .value(s.engine.id())
            .on_change("engine_pick")
            .help("The agent that runs this conversation. New conversations start on it too."),
        text(s.engine.summary()).font("caption").foreground("secondary"),
        engine_status_row(s, s.engine),
    ])
    .spacing(6.0)
    .align("leading")
    .padding(14.0)
    .background("fill")
    .corner_radius(10.0)
    .padding(12.0)
    .column()
    .id("engine-picker")
}

/// Settings ▸ Engine: the default for new conversations, this one's, and
/// whether each is ready.
fn engine_section(s: &State) -> Node {
    let mut rows = vec![
        row("New conversations use", picker("engine_default", "", &option_refs(&engine_options(s))).value(s.default_engine.id()).on_change("engine_default")),
        row("This conversation", label(s.engine.label(), s.engine.icon()).foreground("secondary")),
    ];
    for kind in s.offered_engines() {
        rows.push(vstack([label(kind.label(), kind.icon()).font("callout"), engine_status_row(s, kind)]).spacing(3.0).align("leading"));
    }
    rows.push(hstack([spacer(), button("Check Again", "engine_refresh").icon("arrow.clockwise").borderless().help("Check again whether each engine is installed and signed in")]));
    if s.engine != EngineKind::Claude {
        rows.extend(outcome_line(&s.settings_message));
    }
    group(
        "Engine",
        rows,
        &format!("This conversation runs on {}. A conversation keeps its engine: to use another, pick it in the header's engine menu.", s.engine.label()),
    )
}

/// Why Claude Code can't run, for a tab that runs on it.
pub(crate) fn claude_unavailable(s: &State) -> Option<&String> {
    s.unavailable.as_ref().filter(|_| s.engine == crate::agent::kind::EngineKind::Claude)
}

/// What each mode means, for the mode menu's items.
pub(crate) fn mode_description(mode: &str, who: &str) -> String {
    match mode {
        "acceptEdits" => "Edits apply without asking; commands ask".into(),
        "plan" => "Reads and plans; nothing changes until you approve".into(),
        "auto" => format!("{who} decides what's safe; risky actions ask"),
        "bypassPermissions" => "Nothing asks. Only in a sandbox".into(),
        "dontAsk" => "Only what your rules allow; the rest is denied".into(),
        _ => "Asks before every edit and command".into(),
    }
}

fn mode_hint(mode: &str, who: &str) -> Option<String> {
    match mode {
        "acceptEdits" => Some("File edits apply without asking. Commands still ask.".into()),
        "plan" => Some(format!("{who} reads and plans. Nothing changes until you approve the plan.")),
        "auto" => Some(format!("{who} decides what's safe. Only risky actions ask.")),
        "bypassPermissions" => Some(format!("Nothing asks: {who} runs every edit and command. Use only in a sandbox.")),
        _ => None,
    }
}

/// What the welcome says about approvals: true for the engine's setting.
fn promise(s: &State) -> &'static str {
    if s.engine_status(s.engine).asks {
        "You approve every edit and command."
    } else {
        "It runs edits and commands without asking."
    }
}

fn body(s: &State) -> Node {
    if s.host_chrome {
        if let Some(node) = vibe_empty_chat(s) {
            return node;
        }
    }
    if let Some(reason) = claude_unavailable(s) {
        // Another engine may run instead.
        return vstack([
            empty_state("Claude Code Not Available", "exclamationmark.triangle", reason),
            hstack([button("Try Again", "retry")]).align("center").padding(12.0),
            engine_picker(s),
        ]);
    }
    if s.items.is_empty() {
        let place = s.workspace.as_deref().map(short_name).unwrap_or("your project");
        let welcome = empty_state_with_logo(
            PRODUCT,
            "assets/logo.png",
            "sparkles",
            &format!("Running on {}. Ask it to explain, change or build something in {place}. {}", s.engine.label(), promise(s)),
        );
        // The header's engine menu picks the engine; here only what a
        // not-ready one still needs.
        let mut rows = vec![welcome];
        rows.extend(setup_card(s, s.engine));
        if !s.onboarding_hidden {
            rows.push(onboarding());
        }
        return vstack(rows).spacing(12.0);
    }
    // Every row goes to the chat log first, so the editor can read any of
    // them; this node still carries the
    // window, for an editor that doesn't read the log.
    crate::chat_log::sync(s);
    chat_scroll(s, crate::chat_log::path().as_deref(), crate::chat_log::reader_active())
}

/// A window drawing its own chrome (Vibe): the engine can't run, or a new
/// chat's welcome. The engine is picked in its toolbar, so no picker here;
/// an engine that isn't ready says what it needs in a card instead.
fn vibe_empty_chat(s: &State) -> Option<Node> {
    if let Some(reason) = claude_unavailable(s) {
        return Some(vstack([
            empty_state("Claude Code Isn't Available", "exclamationmark.triangle", reason),
            hstack([
                button("Try Again", "retry").prominent(),
                button("Install Guide", "open_url:https://code.claude.com/docs/en/setup").help("How to install Claude Code"),
            ])
            .spacing(8.0)
            .align("center"),
        ])
        .spacing(12.0)
        .column());
    }
    if !s.items.is_empty() {
        return None;
    }
    let place = s.workspace.as_deref().map(short_name).unwrap_or("your project");
    let running = match model_label(s) {
        Some(model) => format!("{} · {model}", s.engine.label()),
        None => s.engine.label().to_string(),
    };
    let mut rows = vec![empty_state_with_logo(
        PRODUCT,
        "assets/logo.png",
        "sparkles",
        &format!("Running on {running}. Ask it to explain, change or build something in {place}. {}", promise(s)),
    )];
    rows.extend(setup_card(s, s.engine));
    if !s.onboarding_hidden {
        rows.push(vibe_onboarding());
    }
    Some(vstack(rows).spacing(12.0))
}

/// The model this chat runs, for the welcome: "Opus 5.5" (Claude Code's
/// chosen one, or the one it reports), nil when it's the default.
fn model_label(s: &State) -> Option<String> {
    if s.engine != EngineKind::Claude {
        return None;
    }
    let id = if s.model.is_empty() { s.chosen_model.as_str() } else { s.model.as_str() };
    if id.is_empty() || id == "default" {
        return None;
    }
    Some(s.model_label(id).unwrap_or_else(|| id.to_string()))
}

/// An engine that can't run yet, in an empty chat: what it needs and the
/// button that does it. Setting one up happens on the window's Settings
/// page, on that engine's category.
fn setup_card(s: &State, kind: EngineKind) -> Option<Node> {
    // Claude Code's own states cover it (unavailable, the toolbar's Sign
    // In); another engine's only once its check is done ("Checking…").
    if kind == EngineKind::Claude || !s.engine_checks.iter().any(|c| c.kind == kind) {
        return None;
    }
    let status = s.engine_status(kind);
    if status.ready {
        return None;
    }
    let title = match kind {
        EngineKind::Makelar => "Makelar has no connection".to_string(),
        _ => format!("{} needs setup", kind.label()),
    };
    let mut row = vec![
        image(kind.icon()).foreground("accent").font("title2"),
        vstack([text(&title).font("headline"), text(&status.detail).font("caption").foreground("secondary").max_lines(2)]).spacing(2.0).align("leading"),
        spacer(),
    ];
    if let Some((label, action)) = &status.fix {
        let (label, action) = match action.strip_prefix("engine_setup:") {
            Some(id) if kind == EngineKind::Makelar => ("Add Connection…".to_string(), settings_action(id)),
            Some(id) => (label.clone(), settings_action(id)),
            None => (label.clone(), action.clone()),
        };
        row.push(button(&label, &action).prominent());
    }
    Some(hstack(row).spacing(10.0).padding(12.0).background("fill").corner_radius(10.0).bordered().column().id("setup-card"))
}

/// Vibe's Getting started: its links in the head, the tips the window's
/// own controls answer (the + menu, the mode menu, the chat's menu).
fn vibe_onboarding() -> Node {
    let tips = [
        ("at", "Type @ to add a file, or attach files, terminal output and browser tabs with +."),
        ("slash.circle", "Type / for commands and skills; /btw asks a side question."),
        ("hand.raised", "Pick how much Claude may do on its own with the mode menu: Ask, Edit Automatically, Plan, Auto."),
        ("doc.on.doc", "Review each edit before it's applied, change by change, or all at once from Review All Changes in the chat's menu."),
    ];
    let mut rows = vec![hstack([
        text("Getting started").font("headline"),
        spacer(),
        button("Read the Guide", "open_url:https://code.claude.com/docs/en/vs-code").borderless(),
        button("Hide", "onboarding_hide").borderless(),
    ])
    .spacing(8.0)];
    rows.extend(tips.iter().map(|(icon, tip)| label(tip, icon).font("callout")));
    vstack(rows).spacing(8.0).padding(14.0).background("fill").corner_radius(10.0).column().id("onboarding")
}

/// The chat's scroll node. When the editor reads the chat log (`reader`),
/// it names the log and holds no rows; otherwise it holds the window of
/// rows around what's shown, with the actions that move it.
pub(crate) fn chat_scroll(s: &State, log: Option<&str>, reader: bool) -> Node {
    let chat = scroll(Vec::new()).id("chat-body").stick_to_bottom().spacing(16.0).padding(12.0);
    if let (Some(path), true) = (log, reader) {
        return chat.chat_log(path);
    }
    let range = s.chat_range();
    let at_end = range.end == s.items.len();
    let mut blocks = any_chat_blocks(s, range.clone());
    // Earlier messages come in as the top is reached.
    if range.start > 0 && s.host_chrome {
        blocks.insert(
            0,
            hstack([progress(None), text("Loading earlier messages…").font("caption").foreground("secondary")]).spacing(6.0).align("center").id("load-earlier"),
        );
    }
    let mut chat = scroll(blocks).id("chat-body").stick_to_bottom().spacing(16.0).padding(12.0);
    if let Some(path) = log {
        chat = chat.chat_log(path);
    }
    if range.start > 0 {
        chat = chat.on_reach_top("chat_older");
    }
    if !at_end {
        chat = chat.on_reach_bottom("chat_newer", "chat_latest");
    }
    chat
}

/// The id of the activity line under a running turn.
pub const STATUS_ROW_ID: &str = "claude-running-status";

/// The chat's blocks for items `range`: your messages, what Claude did in
/// reply as one timeline per turn, date lines, and the activity line while
/// a turn runs (when the range reaches the end).
pub fn chat_blocks(s: &State, range: std::ops::Range<usize>) -> Vec<Node> {
    any_chat_blocks(s, range).into_iter().map(|block| offered(block, s)).collect()
}

fn any_chat_blocks(s: &State, range: std::ops::Range<usize>) -> Vec<Node> {
    let mut blocks = Vec::new();

    // A timeline's id is its turn's first step, which never changes, also
    // when the window starts midway through the turn: renaming it would
    // rebuild the whole turn whenever the window moves.
    // Each step's item (None: a line of the panel's own), for folding.
    let mut steps: Vec<(Node, Option<&Item>)> = Vec::new();
    let mut hidden = 0usize;
    let mut timeline_first_id = turn_first_step(&s.items[..range.start]);
    // The day of the last message before the window, for the date lines.
    let mut last_day = s.items[..range.start].iter().rev().find_map(user_day);
    // The turn's "Done · 14s" line, when it sits on the reply's row.
    let mut done: Option<&str> = None;
    let flush = |steps: &mut Vec<(Node, Option<&Item>)>, hidden: &mut usize, first_id: Option<String>, blocks: &mut Vec<Node>, finished: bool, done: Option<&str>| {
        if *hidden > 0 {
            let n = std::mem::take(hidden);
            let by = if s.focus_view { "Focus View" } else { "Hide Successful Steps" };
            steps.push((text(&format!("{n} {} hidden by {by}", if n == 1 { "step" } else { "steps" })).font("caption").foreground("tertiary").dot("gray"), None));
        }
        if !steps.is_empty() {
            let first_id = first_id.unwrap_or_else(|| "group".to_string());
            let mut taken = std::mem::take(steps);
            if finished && s.host_chrome && !s.focus_view && s.transcript != crate::state::TRANSCRIPT_VERBOSE {
                taken = fold_steps(taken, &first_id, done);
            }
            blocks.push(timeline(taken.into_iter().map(|(node, _)| node)).id(format!("timeline-{first_id}")));
        }
    };
    for (n, i) in s.items[range.clone()].iter().enumerate() {
        // "Done · 12s · $0.04" right after a reply sits on the reply's
        // action row instead of a step of its own.
        let index = range.start + n;
        if index > 0 && joins_reply(&s.items[index - 1], i) {
            if let ItemKind::Notice { text, .. } = &i.kind {
                done = Some(text);
            }
            continue;
        }
        if let Some(day_n) = user_day(i) {
            flush(&mut steps, &mut hidden, timeline_first_id.take(), &mut blocks, true, done.take());
            // A date line where the day changes (not above the first message).
            if s.ui.show_timestamps && last_day.is_some_and(|d| d != day_n) {
                if let ItemKind::User { at, .. } = &i.kind {
                    blocks.push(day(*at).font("caption").foreground("secondary").align("center").id(format!("day-{}", i.id)));
                }
            }
            last_day = Some(day_n);
            blocks.push(any_item(i, s));
        } else {
            if timeline_first_id.is_none() {
                timeline_first_id = Some(i.id.clone());
            }
            if (s.focus_view && folded(&i.kind)) || (!s.focus_view && s.transcript == crate::state::TRANSCRIPT_QUIET && succeeded(&i.kind)) {
                hidden += 1;
            } else {
                steps.push((any_item(i, s), Some(i)));
            }
        }
    }
    // The last turn while it runs stays open: its current step shows.
    let running_turn = s.running && range.end == s.items.len();
    flush(&mut steps, &mut hidden, timeline_first_id.take(), &mut blocks, !running_turn, done.take());
    if s.running && range.end == s.items.len() {
        blocks.push(status(s).id(STATUS_ROW_ID));
    }
    blocks
}

/// Tools whose steps stay out of a turn's fold: what changed files.
const EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

/// A finished turn's steps in a window that draws its own chrome: what
/// Claude looked at (reads, searches, commands, thoughts, answered
/// requests) folds into one line where the first of them was, "Explored 6
/// files, searched 2 patterns · 14s". Edits, replies, errors and questions
/// stay as they are. Fewer than two such steps aren't worth a fold.
fn fold_steps<'a>(steps: Vec<(Node, Option<&'a Item>)>, first_id: &str, done: Option<&str>) -> Vec<(Node, Option<&'a Item>)> {
    let foldable = |item: Option<&Item>| match item.map(|i| &i.kind) {
        Some(ItemKind::Tool { name, .. }) if EDIT_TOOLS.contains(&name.as_str()) => false,
        Some(kind) => folded(kind),
        None => false,
    };
    let count = steps.iter().filter(|(_, item)| foldable(*item)).count();
    if count < 2 {
        return steps;
    }
    let items: Vec<&Item> = steps.iter().filter_map(|(_, item)| *item).filter(|i| foldable(Some(i))).collect();
    let summary = fold_summary(&items, done);
    let mut out = Vec::new();
    let mut inside = Vec::new();
    let mut at = None;
    for (node, item) in steps {
        if foldable(item) {
            at.get_or_insert(out.len());
            inside.push(node);
        } else {
            out.push((node, item));
        }
    }
    let fold = disclosure(&summary, [vstack(inside).spacing(6.0)]).icon("list.bullet.indent").id(format!("fold-{first_id}"));
    out.insert(at.unwrap_or(0), (fold, None));
    out
}

/// "Explored 6 files, searched 2 patterns, ran 3 commands · 14s".
fn fold_summary(items: &[&Item], done: Option<&str>) -> String {
    let (mut files, mut searches, mut commands, mut agents, mut web, mut other) = (0, 0, 0, 0, 0, 0);
    let time = |text: &str| text.split(" · ").nth(1).filter(|t| t.ends_with('s') || t.ends_with('m')).map(String::from);
    let mut seconds = done.and_then(time);
    for item in items {
        match &item.kind {
            ItemKind::Tool { name, .. } => match name.as_str() {
                "Read" | "Glob" | "LS" | "NotebookRead" => files += 1,
                "Grep" | "ToolSearch" => searches += 1,
                "Bash" | "BashOutput" | "KillShell" => commands += 1,
                "Agent" | "Task" => agents += 1,
                "WebFetch" | "WebSearch" => web += 1,
                _ => other += 1,
            },
            // "Done · 14s · $0.04": the turn's time.
            ItemKind::Notice { text, .. } if text.starts_with("Done") => seconds = time(text),
            _ => {}
        }
    }
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    if files > 0 {
        parts.push(format!("explored {}", plural(files, "file", "files")));
    }
    if searches > 0 {
        parts.push(format!("searched {}", plural(searches, "pattern", "patterns")));
    }
    if commands > 0 {
        parts.push(format!("ran {}", plural(commands, "command", "commands")));
    }
    if agents > 0 {
        parts.push(format!("asked {}", plural(agents, "subagent", "subagents")));
    }
    if web > 0 {
        parts.push(format!("looked up {}", plural(web, "page", "pages")));
    }
    if parts.is_empty() || other > 0 {
        let steps = if parts.is_empty() { items.len() } else { other };
        parts.push(plural(steps, if parts.is_empty() { "step" } else { "other step" }, if parts.is_empty() { "steps" } else { "other steps" }));
    }
    let mut summary = parts.join(", ");
    if let Some(first) = summary.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    match seconds {
        Some(t) => format!("{summary} · {t}"),
        None => summary,
    }
}

/// Your first message after item `id`.
fn next_message_after(s: &State, id: &str) -> Option<String> {
    let index = s.items.iter().position(|i| i.id == id)?;
    s.items[index + 1..].iter().find(|i| matches!(i.kind, ItemKind::User { .. })).map(|i| i.id.clone())
}

/// The newest request waiting for you, which ↩ and esc answer from an
/// empty composer in a window drawing its own chrome.
fn keyed_request(s: &State) -> Option<&str> {
    if !s.host_chrome {
        return None;
    }
    s.items.iter().rev().find_map(|i| match &i.kind {
        ItemKind::Permission { request_id, decision: Decision::Pending, .. } => Some(request_id.as_str()),
        _ => None,
    })
}

/// ↩ and esc for the keyed request: (default, deny); a question has no
/// default.
fn prompt_keys(s: &State) -> Option<(String, String)> {
    let id = keyed_request(s)?;
    let (tool, _) = s.permission_request(id)?;
    Some(match tool.as_str() {
        "ExitPlanMode" => (format!("plan-approve:{id}"), format!("plan-keep:{id}")),
        t if t == ASK_TOOL => (String::new(), format!("ask-dismiss:{id}")),
        // A secret is given with its own button, never by Return.
        t if t == agent_runtime::event::SECRET_TOOL || t == crate::claude_secret_tool() => (String::new(), format!("deny:{id}")),
        _ => (format!("allow:{id}"), format!("deny:{id}")),
    })
}

/// The turn's "Done" line, shown on `reply`'s action row.
fn joins_reply(reply: &Item, next: &Item) -> bool {
    matches!(&reply.kind, ItemKind::Assistant { text, streaming: false } if !text.is_empty())
        && matches!(&next.kind, ItemKind::Notice { text, is_error: false } if text.starts_with("Done"))
}

/// The "Done" line that follows the reply `id`, if any.
fn done_after<'a>(s: &'a State, id: &str) -> Option<&'a str> {
    let index = s.items.iter().rposition(|i| i.id == id)?;
    let next = s.items.get(index + 1)?;
    if !joins_reply(&s.items[index], next) {
        return None;
    }
    match &next.kind {
        ItemKind::Notice { text, .. } => Some(text),
        _ => None,
    }
}

/// Steps Focus View folds away: tool calls, thoughts, answered requests
/// and the "Done" lines. Replies, questions waiting for you and errors stay.
fn folded(kind: &ItemKind) -> bool {
    match kind {
        ItemKind::Tool { .. } | ItemKind::Thought { .. } => true,
        ItemKind::Permission { decision, .. } => *decision != Decision::Pending,
        ItemKind::Notice { is_error, .. } => !is_error,
        _ => false,
    }
}

/// A step Hide Successful Steps leaves out: a finished tool call that
/// didn't fail (an edit stays: it's what changed), a thought, an answered
/// request, a plain notice. Running steps and failures stay.
fn succeeded(kind: &ItemKind) -> bool {
    match kind {
        ItemKind::Tool { name, outcome: Some((_, is_error)), .. } => !*is_error && !EDIT_TOOLS.contains(&name.as_str()),
        ItemKind::Tool { outcome: None, .. } => false,
        other => folded(other),
    }
}

/// The local day (days since 1970) a message of yours was sent on.
fn user_day(i: &Item) -> Option<i64> {
    match &i.kind {
        ItemKind::User { at, .. } => Some(((*at as i64) + utc_offset()).div_euclid(86_400)),
        _ => None,
    }
}

/// This Mac's offset from UTC in seconds (`date +%z`, once).
fn utc_offset() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        korupsi_plugin_sdk::sys::utc_offset_secs()
    })
}

/// "+0700" → 25200.
#[cfg(test)]
fn parse_offset(text: &str) -> Option<i64> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// A few things worth knowing, until dismissed (`hideOnboarding`).
fn onboarding() -> Node {
    let tips = [
        ("at", "Type @ to add a file, or attach files, terminal output and browser tabs with the paperclip."),
        ("slash.circle", "Type / for commands and skills; /btw asks a side question."),
        ("hand.raised", "Pick how much Claude may do on its own with the mode menu (Ask, Edit automatically, Plan, Auto)."),
        ("doc.on.doc", "Review each edit before it's applied, change by change, or all changes at once from the conversation menu."),
        ("command", "⌘⎋ moves between the editor and this box; ⌥⌘K adds the selection."),
    ];
    let mut rows = vec![hstack([text("Getting started").font("headline"), spacer(), button("Hide", "onboarding_hide").borderless()])];
    rows.extend(tips.iter().map(|(icon, tip)| label(tip, icon).font("callout")));
    rows.push(hstack([button("Read the Guide", "open_url:https://code.claude.com/docs/en/vs-code").icon("book"), spacer()]));
    vstack(rows).spacing(8.0).padding(14.0).background("fill").corner_radius(10.0).padding(12.0).column().id("onboarding")
}

/// Feedback for Anthropic about Claude Code (`submit_feedback`).
fn feedback_view(s: &State) -> Node {
    let head = hstack([
        button("Done", "toggle_feedback").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label("Send Feedback", "exclamationmark.bubble").font("headline"),
        spacer(),
    ])
    .spacing(8.0)
    .padding(8.0);
    let mut rows = vec![
        text("Tell Anthropic what went well or wrong with Claude Code. It's sent by Claude Code, as /feedback does.").font("caption").foreground("secondary"),
        text_field("feedback_text", "What happened?").multiline(8),
        toggle("feedback_transcript", "Include this conversation"),
    ];
    rows.extend(outcome_line(&s.feedback_message));
    rows.push(hstack([spacer(), button("Send", "feedback_send").prominent()]));
    vstack([head, divider(), vstack(rows).spacing(10.0).padding(14.0), spacer()]).spacing(0.0)
}

/// The first step of the turn in progress at the end of `items`.
fn turn_first_step(items: &[Item]) -> Option<String> {
    items
        .iter()
        .rev()
        .take_while(|i| !matches!(i.kind, ItemKind::User { .. }))
        .last()
        .map(|i| i.id.clone())
}

/// The input box, as in the Claude Code extension: the field, then a
/// toolbar inside the box with the model · effort chip and the session
/// cost on the left, the permission mode on the right, then send / stop.
fn composer(s: &State) -> Node {
    let who = s.engine.agent_name();
    let placeholder = if s.pending_permissions() > 0 {
        "Answer the request above first…".to_string()
    } else if s.running {
        format!("Message {who} while it works…")
    } else {
        format!("Ask {who}…")
    };
    let vibe = s.host_chrome;
    let mut toolbar = Vec::new();
    // Vibe: + first (attachments, @ and /), the model menu after it.
    let mut attach = Vec::new();
    if vibe {
        attach.push(button("Mention a File", &insert_action("@")).icon("at").help("Type @ and a file's name"));
        if s.caps.slash_commands {
            attach.push(button("Commands & Skills", &insert_action("/")).icon("slash.circle").help("Type / and a command's name"));
        }
        attach.push(divider());
    }
    attach.extend([
        button("Attach Image…", "attach_image").icon("photo"),
        button("Attach Files or Folders…", "attach_files").icon("doc.badge.plus"),
        divider(),
        button("Add Terminal Output", "attach_terminal").icon("terminal"),
        button("Add Diagnostics", "attach_problems").icon("exclamationmark.triangle"),
        button("Add Browser Tabs", "attach_browser").icon("safari"),
        divider(),
        button("Shrink Large Images", "toggle_resize_images").checked(s.ui.resize_images).help("Images over 2000 px are made smaller before they're sent"),
        button("Restart Session", "restart_session")
            .icon("arrow.clockwise")
            .help("Restart the agent process to pick up MCP or skill changes without losing this chat"),
    ]);
    let attach = menu("", attach)
        .icon(if vibe { "plus" } else { "paperclip" })
        .help(if vibe { "Attach, mention a file, or run a command" } else { "Attach images, files or folders" });
    let mut attach = Some(attach);
    if vibe {
        toolbar.extend(attach.take());
    }
    // ⌥⌘M opens it (and ⇧⌘E where it holds the effort too).
    toolbar.push(if s.engine == EngineKind::Antigravity {
        agy_model_menu(s).shortcut("model effort")
    } else if s.engine == EngineKind::Api {
        api_model_menu(s).shortcut("model")
    } else if matches!(s.engine, EngineKind::Codex | EngineKind::Acp(_)) {
        runtime_model_menu(s).shortcut("model")
    } else if s.caps.models {
        model_menu(s).shortcut("model effort")
    } else {
        connection_model(s)
    });
    let est_cost = s.session_estimated_cost();
    if est_cost > 0.0 || s.session_tokens() > 0 {
        let exceeded = s.ui.session_budget_usd > 0.0 && est_cost >= s.ui.session_budget_usd;
        let label = if s.total_cost_usd > 0.0 {
            format!("${:.2}", s.total_cost_usd)
        } else if est_cost > 0.0 {
            format!("~${:.2}", est_cost)
        } else {
            format!("{} tok", s.session_tokens())
        };
        let tip = if s.ui.session_budget_usd > 0.0 {
            format!(
                "Session usage: {} tokens · ~${:.4} (budget ${:.2})",
                s.session_tokens(),
                est_cost,
                s.ui.session_budget_usd
            )
        } else {
            format!("Session usage: {} tokens · ~${:.4}", s.session_tokens(), est_cost)
        };
        toolbar.push(
            text(&label)
                .font("caption")
                .foreground(if exceeded { "warning" } else { "secondary" })
                .help(&tip),
        );
    }
    if !vibe {
        if let Some(node) = context_meter(s) {
            toolbar.push(node);
        }
        toolbar.extend(attach.take());
    }
    toolbar.push(spacer());
    if vibe {
        if let Some(node) = context_ring(s) {
            toolbar.push(node);
        }
    }
    if s.caps.modes {
        toolbar.push(mode_menu(s).shortcut("mode"));
    }

    // The SDK's composer (this function shadows the name).
    let mut menu = s.slash_menu();
    // The panel's own, for every engine.
    if !menu.iter().any(|c| c.name == "goal") {
        menu.push(crate::events::SlashCommand {
            name: "goal".into(),
            description: "Keep working until a goal is met. --check runs a command to prove it; --max sets the turns.".into(),
            argument_hint: "<goal> [--check \"cmd\"]".into(),
        });
    }
    // `/boost`, for every engine.
    menu.retain(|c| c.name != "boost");
    menu.push(crate::events::SlashCommand {
        name: "boost".into(),
        description: "Implement, challenge and verify a hard task on two engines in a new worktree.".into(),
        argument_hint: "<task> [--check \"cmd\"] [--rounds N]".into(),
    });
    // The side chat, for every engine.
    menu.retain(|c| c.name != "btw");
    menu.push(crate::events::SlashCommand {
        name: "btw".into(),
        description: "Ask aside in the side chat. It reads the chat and the code but never joins the conversation (⌘;).".into(),
        argument_hint: "<question>".into(),
    });
    // The source-control hub and Automations.
    for (name, description) in crate::hub_actions::COMMANDS {
        menu.retain(|c| c.name != *name);
        menu.push(crate::events::SlashCommand { name: (*name).into(), description: (*description).into(), argument_hint: String::new() });
    }
    let commands = menu.iter().map(|c| Completion {
        name: &c.name,
        detail: first_sentence(&c.description),
        hint: &c.argument_hint,
    });
    let mut rows = Vec::new();
    // `/goal`: what this conversation keeps going for.
    if let Some(g) = &s.goal {
        let (label_text, action) = if g.paused { ("Resume", "goal_resume") } else { ("Pause", "goal_pause") };
        rows.push(
            hstack([
                label(&g.status(), "bolt").font("caption").foreground(if g.paused { "secondary" } else { "accent" }),
                text(&g.objective).font("caption").foreground("secondary").max_lines(1),
                spacer(),
                button(label_text, action).borderless().font("caption"),
                button("Clear", "goal_clear").borderless().font("caption"),
            ])
            .spacing(6.0)
            .padding(6.0)
            .background("fill")
            .corner_radius(8.0)
            .id("goal-bar"),
        );
    }
    if let Some(todos) = s.open_todos() {
        rows.push(if vibe && !s.todos_open { todo_strip(todos) } else { todo_panel(todos, vibe) });
    }
    if s.side.open {
        rows.push(crate::side_chat::view(&s.side));
    }
    if let Some(bar) = limit_bar(s) {
        rows.push(bar);
    }
    if !s.queued.is_empty() {
        rows.push(queued_panel(s));
    }
    if let Some(strip) = background_strip(s) {
        rows.push(strip);
    }
    if !s.pending_files.is_empty() {
        rows.push(files_bar(s));
    }
    if !s.pasted_keys.is_empty() {
        rows.push(keys_bar(s));
    }
    if !s.extra_context.is_empty() {
        let mut chips = Vec::new();
        for (n, (label_text, content)) in s.extra_context.iter().enumerate() {
            let lines = content.lines().count();
            chips.push(label(&format!("{label_text} ({lines} lines)"), if label_text == "terminal" { "terminal" } else { "safari" }).font("caption").help(&content.chars().take(400).collect::<String>()));
            chips.push(button("Remove", &format!("remove_context:{n}")).icon("xmark.circle.fill").icon_only().borderless().help("Don't send it"));
        }
        chips.push(spacer());
        rows.push(hstack(chips).spacing(4.0).padding(6.0).background("fill").corner_radius(8.0).id("extra-context"));
    }
    if s.context_tip() {
        rows.push(context_tip(s));
    }
    let mut composer = korupsi_plugin_sdk::view::composer("input", &placeholder, toolbar)
            .completions("/", commands)
            .file_mentions()
            // `#` pull requests, `@thread:`, `@model:`.
            .mentions(
                crate::refs::mention_items(
                    &s.workspace.as_deref().map(|w| crate::refs::prs(std::path::Path::new(w))).unwrap_or_default(),
                    &s.sessions,
                    s.session_id.as_deref(),
                    if s.engine == crate::agent::kind::EngineKind::Claude { MODELS } else { &[] },
                )
                .into_iter()
                // `:skill` puts a local skill's instructions in the draft.
                .chain(s.custom_index.skills.iter().filter(|k| k.enabled).map(|k| (":".to_owned(), k.name.clone(), k.description.clone()))),
            )
            .mention_expand(":", "skill_expand")
            .on_paste_keys("keys_pasted")
            .editor_context()
            .images(s.pending_images.iter().map(String::as_str))
            .on_submit("send")
            .busy(s.running)
            .stop_action("stop");
    if s.caps.queue {
        composer = composer.queue_while_busy();
    }
    if let Some((on_return, on_escape)) = prompt_keys(s) {
        composer = composer.prompt_keys(&on_return, &on_escape);
    } else if s.running && s.host_chrome {
        // Esc in the empty composer stops the turn, as the Stop button.
        composer = composer.prompt_keys("", "stop");
    }
    if let Some(next) = s.suggestion.as_deref().filter(|_| !s.running) {
        composer = composer.suggestion(next);
    }
    // ↑ recalls what was sent here, the last 50.
    let sent: Vec<&str> = s.items.iter().filter_map(|i| match &i.kind { ItemKind::User { text, .. } => Some(text.as_str()), _ => None }).collect();
    composer = composer.history(sent[sent.len().saturating_sub(50)..].iter().copied());
    // ⌘⇧↩: send and go to a new draft (A13); ⌥↑: edit the last queued (B1).
    composer = composer.on_submit_and_next("send_and_new");
    if let Some(last) = s.queued.last() {
        composer = composer.on_edit_last(&format!("unqueue:{}", last.uuid));
    }
    rows.push(
        composer
            .send_with_command_return(s.ui.send_with_command_return)
            .scroll_on_send(s.ui.scroll_on_send)
            .editor_context_parts(s.ui.attach_open_file, s.ui.attach_selection)
            .on_attach_file("attach_file")
            .dictation()
            .dictation_record(s.ui.voice_record)
            .mentions_respect_gitignore(s.ui.respect_gitignore)
            .disabled(claude_unavailable(s).is_some()),
    );
    // Vibe's mode menu says what each mode does; only the risky one stays
    // spelled out under the box.
    let hint = mode_hint(&s.permission_mode, s.engine.agent_name()).filter(|_| s.caps.modes && (!vibe || s.permission_mode == "bypassPermissions"));
    if let Some(hint) = hint {
        rows.push(text(&hint).font("caption").foreground("secondary").padding(2.0));
    }
    // In Vibe every row here keeps to the chat's column, as the input box
    // does: the queue, the to-dos and the attachments don't run the
    // window's full width while the messages don't.
    vstack(rows.into_iter().map(|r| r.column()).collect::<Vec<_>>()).spacing(4.0).padding(10.0)
}

/// A usage limit stopped the turn: resume by itself when
/// it resets, or be reminded then.
fn limit_bar(s: &State) -> Option<Node> {
    use crate::state::LimitPlan;
    let hold = s.limit?;
    // "in 2h 5m" (format_reset_time says "resets in 2h 5m").
    let phrase = crate::claude::format_reset_time(None, Some(hold.resets_at));
    let at = if hold.known { phrase.strip_prefix("resets ").unwrap_or(&phrase).to_owned() } else { "in about an hour".to_owned() };
    let (status, buttons) = match hold.plan {
        LimitPlan::Offered => (
            format!("Usage limit reached · resets {at}"),
            vec![
                button("Resume at Reset", "limit_resume").borderless().font("caption").help("Send “continue” by itself when the limit resets"),
                button("Snooze until Reset", "limit_snooze").borderless().font("caption").help("A notification when the limit resets; nothing is sent"),
            ],
        ),
        LimitPlan::Resume => (
            format!("Resumes by itself {at}"),
            vec![button("Resume Now", "limit_now").borderless().font("caption"), button("Cancel", "limit_offer").borderless().font("caption")],
        ),
        LimitPlan::Snooze => (format!("Snoozed: a reminder when it resets {at}"), vec![button("Cancel", "limit_offer").borderless().font("caption")]),
    };
    let mut row = vec![label(&status, "hourglass").font("caption").foreground("warning"), spacer()];
    row.extend(buttons);
    row.push(button("Dismiss", "limit_dismiss").icon("xmark").icon_only().borderless().help("Forget it"));
    Some(hstack(row).spacing(6.0).padding(6.0).background("fill").corner_radius(8.0).id("limit-bar"))
}

/// Files and folders going with the next message (as @-mentions).
/// Pasted API keys: each a chip to check, rename, secure or
/// remove; Secure All, or Paste as Is.
fn keys_bar(s: &State) -> Node {
    let mut rows = vec![hstack([
        label(&format!("{} API {} pasted: secure before sending", s.pasted_keys.len(), if s.pasted_keys.len() == 1 { "key" } else { "keys" }), "key")
            .font("caption")
            .foreground("orange"),
        spacer(),
        button("Paste as Is", "key_raw").borderless().font("caption").help("Put the full keys in the message"),
        button("Secure All", "key_secure_all").prominent().font("caption"),
    ])
    .spacing(6.0)];
    for (n, (name, value)) in s.pasted_keys.iter().enumerate() {
        let duplicate = s.pasted_keys.iter().filter(|(other, _)| other == name).count() > 1;
        rows.push(
            hstack([
                menu(
                    &format!("{name}  {}", korupsi_plugin_sdk::keys::masked(value)),
                    [
                        text_field(&format!("key_name_{n}"), "Name").value(name.clone()).on_submit(&format!("key_rename:{n}")),
                        button("Rename", &format!("key_rename:{n}")),
                        button("Secure Key", &format!("key_secure:{n}")),
                        button("Remove", &format!("key_remove:{n}")).destructive(),
                    ],
                )
                .icon(if duplicate { "exclamationmark.triangle" } else { "key" })
                .chip()
                .help(if duplicate { "Two keys have this name: rename one" } else { "Check, rename or remove it" }),
                spacer(),
                button("Secure", &format!("key_secure:{n}")).borderless().font("caption"),
            ])
            .spacing(6.0),
        );
    }
    vstack(rows).spacing(4.0).padding(8.0).background("fill").corner_radius(8.0).id("pasted-keys")
}

fn files_bar(s: &State) -> Node {
    let mut row = Vec::new();
    for (n, path) in s.pending_files.iter().enumerate() {
        let name = std::path::Path::new(path).file_name().and_then(|f| f.to_str()).unwrap_or(path);
        let icon = if std::path::Path::new(path).is_dir() { "folder" } else { "doc" };
        row.push(label(name, icon).font("caption").help(&relative(path, s)));
        row.push(button("Remove", &format!("remove_file:{n}")).icon("xmark.circle.fill").icon_only().borderless().help("Don't send it"));
    }
    row.push(spacer());
    hstack(row).spacing(4.0).padding(6.0).background("fill").corner_radius(8.0).scroll_x().id("attached-files")
}

/// Messages typed while Claude works, until it takes them; each can be
/// taken back into the composer.
fn queued_panel(s: &State) -> Node {
    if s.host_chrome {
        return vibe_queued(s);
    }
    let mut rows = vec![text(&format!("Queued: {}", queue_note(s))).font("caption").foreground("secondary")];
    if let Some(what) = crate::background::blocking(s) {
        rows.push(text(&format!("Waits for {what}")).font("caption").foreground("secondary"));
    }
    for q in &s.queued {
        let summary = match (q.text.trim(), q.images.len()) {
            ("", 1) => "1 image".to_string(),
            ("", n) => format!("{n} images"),
            (t, _) => t.to_string(),
        };
        rows.push(
            hstack([
                image("arrow.turn.down.right").foreground("secondary"),
                text(&summary).font("callout").max_lines(2),
                spacer(),
                button("Send Now", &format!("steer_now:{}", q.uuid))
                    .icon("arrow.up.circle")
                    .icon_only()
                    .borderless()
                    .help("Stop this turn and send it now"),
                button("Edit", &format!("unqueue:{}", q.uuid))
                    .icon("arrow.uturn.backward.circle")
                    .icon_only()
                    .borderless()
                    .help("Take it back into the composer"),
            ])
            .spacing(6.0),
        );
    }
    vstack(rows).spacing(4.0).padding(8.0).background("fill").corner_radius(8.0).id("queued")
}

/// Vibe's queued messages: one line each, Edit (back into the input) and
/// Remove (dropped).
/// When a queued message reaches the agent.
fn queue_note(s: &State) -> String {
    if s.engine == EngineKind::Antigravity {
        "Antigravity takes these when this turn ends".into()
    } else {
        format!("{} reads these at its next step", s.engine.agent_name())
    }
}

fn vibe_queued(s: &State) -> Node {
    let rows = s.queued.iter().enumerate().map(|(n, q)| {
        let summary = match (q.text.trim(), q.images.len()) {
            ("", 1) => "1 image".to_string(),
            ("", n) => format!("{n} images"),
            (t, _) => t.to_string(),
        };
        let mut row = vec![
            image("clock").foreground("secondary"),
            text(&format!("Queued: “{summary}”")).font("callout").max_lines(2),
            spacer(),
        ];
        if n > 0 {
            row.push(button("Move Up", &format!("queue_up:{}", q.uuid)).icon("arrow.up").icon_only().borderless().help("Send it before the one above"));
        }
        row.extend([
            button("Send Now", &format!("steer_now:{}", q.uuid)).icon("arrow.up.circle").icon_only().borderless().help("Stop this turn and send it now"),
            button("Edit", &format!("unqueue:{}", q.uuid)).icon("pencil").icon_only().borderless().help("Edit: back into the input (⌥↑ for the last)"),
            button("Remove", &format!("dequeue:{}", q.uuid)).icon("xmark").icon_only().borderless().help("Remove from the queue"),
        ]);
        hstack(row).spacing(6.0)
    });
    let mut rows: Vec<Node> = rows.collect();
    // What it waits for, when that's background work.
    if let Some(what) = crate::background::blocking(s) {
        rows.push(button(&format!("Waits for {what}"), "toggle_tasks").icon("hourglass").borderless().font("caption").help("Show the background tasks"));
    }
    vstack(rows).spacing(4.0).padding(8.0).background("fill").corner_radius(8.0).help(&capitalized(&queue_note(s))).id("queued")
}

/// After a turn, the background work still going, one line each, with
/// Output and Stop. Side chats and goals have their own places.
fn background_strip(s: &State) -> Option<Node> {
    if s.running {
        return None;
    }
    let work: Vec<crate::background::Entry> =
        crate::background::entries(s, &[]).into_iter().filter(|e| e.running && e.kind != "Side chat" && e.kind != "Goal").collect();
    if work.is_empty() {
        return None;
    }
    let mut rows = vec![hstack([
        label(&format!("Still working in the background ({})", work.len()), "hourglass").font("caption").foreground("secondary"),
        spacer(),
        button("Tasks", "toggle_tasks").borderless().font("caption"),
    ])];
    for e in work.iter().take(4) {
        let mut line = vec![text(&format!("{} · {}", e.kind, e.title)).font("caption").max_lines(1), spacer()];
        let task = e.task_id.as_deref().and_then(|id| s.tasks.iter().find(|t| t.task_id == id));
        if let Some(t) = task.filter(|t| t.kind != "local_agent") {
            line.push(button("Output", &format!("task_output:{}", t.task_id)).icon("text.alignleft").icon_only().borderless().help("Show what it printed"));
        }
        if let Some(stop) = &e.stop {
            line.push(button("Stop", stop).icon("stop.circle").icon_only().borderless().help("Stop it"));
        }
        rows.push(hstack(line).spacing(6.0));
    }
    if work.len() > 4 {
        rows.push(text(&format!("and {} more", work.len() - 4)).font("caption").foreground("secondary"));
    }
    Some(vstack(rows).spacing(4.0).padding(8.0).background("fill").corner_radius(8.0).id("background-work"))
}

/// The to-do list Claude keeps, above the composer while work is left;
/// `foldable`: it folds back to a line (`todo_strip`).
fn todo_panel(todos: &[Todo], foldable: bool) -> Node {
    let done = todos.iter().filter(|t| t.status == TodoStatus::Completed).count();
    let title = if foldable {
        button("To-dos", "todos_toggle").icon("chevron.down").borderless().font("caption").foreground("secondary").help("Fold the to-dos to one line")
    } else {
        label("To-dos", "checklist").font("caption").foreground("secondary")
    };
    let head = hstack([title, spacer(), text(&format!("{done} of {}", todos.len())).font("caption").foreground("secondary")]);
    let mut rows = vec![head];
    rows.extend(todo_rows(todos));
    vstack(rows).spacing(4.0).padding(8.0).background("fill").corner_radius(8.0).id("todos")
}

/// The to-dos folded to one line: "2 of 4 done ▬▬ Running tests".
fn todo_strip(todos: &[Todo]) -> Node {
    let done = todos.iter().filter(|t| t.status == TodoStatus::Completed).count();
    let now = todos.iter().find(|t| t.status == TodoStatus::InProgress).map(|t| if t.active_form.is_empty() { &t.content } else { &t.active_form });
    let mut row = vec![
        button(&format!("{done} of {} done", todos.len()), "todos_toggle")
            .icon("chevron.right")
            .borderless()
            .font("caption")
            .help("Show the to-dos"),
        progress(Some(done as f64 / todos.len().max(1) as f64)).width(60.0),
    ];
    if let Some(now) = now {
        row.push(text(now).font("caption").foreground("secondary").max_lines(1));
    }
    row.push(spacer());
    hstack(row).spacing(8.0).padding(6.0).background("fill").corner_radius(8.0).id("todos")
}

/// One line per to-do: done ones dimmed, the current one by what it's doing.
fn todo_rows(todos: &[Todo]) -> Vec<Node> {
    todos
        .iter()
        .map(|t| {
            let (icon, color, words) = match t.status {
                TodoStatus::Completed => ("checkmark.circle.fill", "green", t.content.as_str()),
                TodoStatus::InProgress if !t.active_form.is_empty() => ("circle.dotted", "accent", t.active_form.as_str()),
                TodoStatus::InProgress => ("circle.dotted", "accent", t.content.as_str()),
                TodoStatus::Pending => ("circle", "secondary", t.content.as_str()),
            };
            let line = text(words).font("callout");
            let line = match t.status {
                TodoStatus::Completed => line.foreground("secondary"),
                TodoStatus::InProgress => line.font("headline"),
                TodoStatus::Pending => line,
            };
            hstack([image(icon).foreground(color), line]).spacing(6.0).top_aligned()
        })
        .collect()
}

/// "42% context": how full the conversation is, orange from 80% (where
/// `/compact` helps).
fn context_meter(s: &State) -> Option<Node> {
    let used = s.context_used()?;
    let window = s.context_window.or(s.antigravity_window).unwrap_or(0);
    let mut help = format!("{} of {} tokens of context in use", tokens(s.context_tokens), tokens(window));
    if used >= s.context_full() {
        help.push_str(". Type /compact to summarize the conversation and free space.");
    }
    let color = if used >= s.context_full() { "orange" } else { "secondary" };
    Some(text(&format!("{:.0}% context", (used * 100.0).min(100.0))).font("caption").foreground(color).help(&help))
}

/// Vibe's context meter: a ring with the share in use, opening the
/// inspector's Context tab.
fn context_ring(s: &State) -> Option<Node> {
    let used = s.context_used()?;
    let window = s.context_window.or(s.antigravity_window).unwrap_or(0);
    let mut help = format!("{} of {} tokens of context in use", tokens(s.context_tokens), tokens(window));
    if used >= s.context_full() {
        help.push_str(". Compact to summarize the conversation and free space.");
    }
    let color = if used >= s.context_full() { "orange" } else { "secondary" };
    Some(progress(Some(used.min(1.0))).ring(&inspect_action("context")).foreground(color).help(&help))
}

/// Above the input once the conversation is nearly full: every message
/// resends all of it, so a summary or a fresh start costs less.
fn context_tip(s: &State) -> Node {
    let used = s.context_used().unwrap_or(0.0);
    let can_compact = s.slash_menu().iter().any(|c| c.name == "compact");
    // Vibe: one line in the warning colour.
    if s.host_chrome {
        let mut row = vec![
            image("exclamationmark.triangle.fill").foreground("orange"),
            text(&format!("This chat fills {:.0}% of the context window, and every message resends all of it.", (used * 100.0).min(100.0)))
                .font("callout"),
            spacer(),
        ];
        if can_compact {
            row.push(button("Compact", "context_compact").help("Summarize this chat (/compact)"));
        }
        row.push(button("New Conversation", "new").help("This one stays in the sidebar"));
        row.push(button("Not Now", "context_tip_hide").borderless());
        return hstack(row).spacing(8.0).padding(8.0).background("orange").corner_radius(8.0).id("context-tip");
    }
    let advice = if can_compact {
        "Every message resends all of it. Compact to keep a summary, or start a new conversation for a different task."
    } else {
        "Every message resends all of it. Start a new conversation for a different task."
    };
    let mut buttons = Vec::new();
    if can_compact {
        buttons.push(button("Compact", "context_compact").icon("arrow.down.right.and.arrow.up.left").help("Summarize this conversation (/compact)"));
    }
    buttons.push(button("New Conversation", "new").icon("square.and.pencil").help("This one stays in History"));
    buttons.push(spacer());
    buttons.push(button("Not Now", "context_tip_hide").borderless());
    vstack([
        label(&format!("This conversation is {:.0}% full", (used * 100.0).min(100.0)), "gauge.with.dots.needle.67percent").font("headline").foreground("orange"),
        text(advice).font("callout").foreground("secondary"),
        hstack(buttons).spacing(8.0),
    ])
    .spacing(6.0)
    .padding(10.0)
    .background("fill")
    .corner_radius(8.0)
    .align("leading")
    .id("context-tip")
}

/// "41.2k", "1.0M".
fn tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// The model of an engine on the user's connection: chosen there, not here.
/// The API model's menu: each saved connection with its model; picking
/// one makes it the active connection (from the next message).
fn api_model_menu(s: &State) -> Node {
    let Some(settings) = s.makelar_settings.as_ref().filter(|m| !m.connections.is_empty()) else { return connection_model(s) };
    let active = settings.active_connection.as_deref().unwrap_or_default().trim().to_lowercase();
    let rows = settings.connections.iter().map(|c| {
        let label = if c.model.trim().is_empty() { c.name.clone() } else { format!("{} — {}", c.model, c.name) };
        button(&label, &format!("mk_conn_use:{}", c.name)).checked(c.name.trim().to_lowercase() == active)
    });
    let title = settings
        .connections
        .iter()
        .find(|c| c.name.trim().to_lowercase() == active)
        .map(|c| if c.model.trim().is_empty() { c.name.clone() } else { c.model.clone() })
        .unwrap_or_else(|| "Connection's model".into());
    menu(&title, [section("Connection", rows), section("", [button("Edit Connections…", "api_connections").icon("gearshape")])])
        .chip()
        .help("The API model's connection: a change applies from the next message")
}

fn connection_model(s: &State) -> Node {
    let model = if s.model.is_empty() { "Connection's model" } else { &s.model };
    label(model, "cube").font("caption").foreground("secondary").help("Set in Makelar Code's connection settings")
}

/// Codex & ACP model menu: presets + any custom model picked.
fn runtime_model_menu(s: &State) -> Node {
    let current = s.runtime_model();
    let opts = s.runtime_model_options();
    let title = opts
        .iter()
        .find(|(id, _)| id == &current)
        .map(|(_, lbl)| lbl.clone())
        .unwrap_or_else(|| if current == "default" { "Default model".into() } else { current.clone() });
    let rows = opts
        .into_iter()
        .map(|(id, lbl)| button(&lbl, &format!("rt_model:{id}")).checked(id == current));
    menu(&title, [section("Model", rows)])
        .chip()
        .help("Model for this engine: a change applies from the next message")
}

/// "High", "Extra High": a thinking effort's name.
fn agy_effort_label(effort: &str) -> String {
    match effort {
        "xhigh" => "Extra High".into(),
        e => capitalized(e),
    }
}

/// Antigravity's model, as Antigravity shows it: each model the account
/// has with its effort beside it, and its efforts one level in.
fn agy_model_menu(s: &State) -> Node {
    let chosen = antigravity::agy::normalize_model_id(&s.antigravity_model);
    let models = s.agy_model_options().into_iter().map(|(id, label)| {
        let efforts = s.agy_efforts(&id);
        if efforts.is_empty() {
            return button(&label, &format!("agy_pick:{id}")).checked(id == chosen);
        }
        let current = s.agy_effort_for(&id);
        let levels = efforts.iter().map(|e| button(&agy_effort_label(e), &format!("agy_pick:{id}@{e}")).checked(id == chosen && *e == current));
        menu(&label, [section("Thinking effort", levels)]).subtitle(&agy_effort_label(&current))
    });
    let mut title = s.agy_model_label();
    let effort = s.agy_effort_for(&chosen);
    if !effort.is_empty() {
        title = format!("{title} · {}", agy_effort_label(&effort));
    }
    menu(&title, [section("Model", models)]).chip().help("Antigravity's model and thinking effort: a change applies from the next message")
}

/// "Opus 5.5  Medium": model and effort in one menu.
fn model_menu(s: &State) -> Node {
    let mut model_buttons: Vec<Node> = Vec::new();
    if let Some(custom) = &s.custom_model {
        let label = format!("Custom ({custom})");
        model_buttons.push(button(&label, &format!("model:{custom}")).checked(s.chosen_model == *custom));
    }
    for (id, label) in s.model_options() {
        model_buttons.push(button(&label, &format!("model:{id}")).checked(s.chosen_model == id));
    }
    let models = section("Model", model_buttons);
    let mut items = vec![models];
    if !s.effort_levels.is_empty() {
        let levels = std::iter::once("default".to_string()).chain(s.effort_levels.iter().cloned());
        items.push(section(
            "Effort",
            levels.map(|level| {
                let label = if level == "default" { "Default".to_string() } else { capitalized(&level) };
                button(&label, &format!("effort:{level}")).checked(s.chosen_effort == level)
            }),
        ));
    }

    // Fast mode joins them in a window drawing its own chrome.
    let fast = s.fast_mode.as_ref().filter(|_| s.host_chrome && s.caps.allows("fast_mode"));
    if let Some((state, reason)) = fast {
        let on = state == "on";
        let fast_button = button("Fast Mode", "fast_mode").checked(on).disabled(!on && reason.is_some());
        items.push(section("Speed", [fast_button.help("Faster replies from the same model, billed as extra usage")]));
    }

    let title = match &s.custom_model {
        Some(custom) if s.chosen_model == *custom => custom.clone(),
        _ => s.model_label(&s.chosen_model).unwrap_or_else(|| "Default model".into()),
    };

    if s.host_chrome {
        // "Opus 5.5 · High · Fast".
        let mut parts = vec![title.to_string()];
        if s.chosen_effort != "default" {
            parts.push(capitalized(&s.chosen_effort));
        }
        if fast.is_some_and(|(state, _)| state == "on") {
            parts.push("Fast".into());
        }
        return menu(&parts.join(" · "), items).chip().help("Model, effort and fast mode");
    }
    let chip = menu(&title, items).chip().help("Model and effort");
    if s.chosen_effort == "default" { chip } else { chip.subtitle(&capitalized(&s.chosen_effort)) }
}

/// "⚡ Auto": the permission mode.
fn mode_menu(s: &State) -> Node {
    menu(
        s.mode_label(),
        s.offered_modes().into_iter().map(|(id, label)| {
            let item = button(label, &format!("mode:{id}")).checked(s.permission_mode == id);
            if s.host_chrome { item.subtitle(&mode_description(id, s.engine.agent_name())) } else { item }
        }),
    )
    .icon(mode_icon(&s.permission_mode))
    .help("Permission mode")
}

pub(crate) fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// One conversation item, with the item's id so it can be patched alone.
/// Everything but your messages is a timeline step: its dot says how it
/// went (green done, red failed, accent waiting for you) and breathes
/// while in progress.
pub fn item(i: &Item, s: &State) -> Node {
    offered(any_item(i, s), s)
}

fn any_item(i: &Item, s: &State) -> Node {
    let node = match &i.kind {
        ItemKind::User { text: t, images: imgs, at, .. } => {
            let mut parts = Vec::new();
            // A message whose time isn't known shows none (not 1 Jan 1970).
            if s.ui.show_timestamps && *at > 0.0 {
                parts.push(time(*at).font("caption").foreground("tertiary").align("trailing"));
            }
            if !imgs.is_empty() {
                let thumbs: Vec<Node> = imgs.iter().map(|p| image_file(p).width(120.0).height(90.0)).collect();
                parts.push(hstack(thumbs).spacing(8.0).align("leading"));
            }
            if !t.is_empty() {
                parts.push(text(t).selectable().padding(10.0).background("fill").corner_radius(10.0).bordered().align("leading"));
            }
            let menu = [
                MenuItem::new("Rewind to Here…", format!("rewind_confirm:{}", i.id)).icon("arrow.counterclockwise"),
                MenuItem::new("Rewind Code Only", format!("rewind_code:{}", i.id)).icon("arrow.uturn.backward"),
                MenuItem::new("Rewind Conversation Only", format!("rewind_conv:{}", i.id)).icon("trash"),
                MenuItem::new("Review Changes Since Here…", format!("review_turn:{}", i.id)).icon("doc.on.doc"),
            ];
            vstack(parts).spacing(4.0).context_menu(menu)
        }
        ItemKind::Thought { secs } => {
            let label = match secs {
                None => "Thinking…".to_string(),
                Some(secs) => format!("Thought for {}s", secs.round().max(1.0)),
            };
            // The thoughts themselves, when Claude Code sends them.
            let content = match s.thought_texts.get(&i.id).filter(|t| !t.trim().is_empty()) {
                Some(thoughts) => disclosure(&label, [rich_text(thoughts).foreground("secondary")]),
                None => text(&label).foreground("secondary"),
            };
            // A thought whose end never came stops breathing with the turn.
            step(content, "gray", secs.is_none() && s.running)
        }
        ItemKind::Aside { question, answer, failed } => {
            let mut rows = vec![
                hstack([
                    label("Side question", "bubble.left.and.text.bubble.right").font("caption").foreground("secondary"),
                    spacer(),
                    text("Not added to the conversation").font("caption").foreground("tertiary"),
                ]),
                text(question).font("callout").selectable(),
            ];
            rows.push(match (answer, failed) {
                (None, _) => progress(None),
                (Some(a), true) => label(a, "exclamationmark.triangle").font("caption").foreground("red"),
                (Some(a), false) => rich_text(a),
            });
            step(vstack(rows).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0).bordered().align("leading"), "gray", answer.is_none())
        }
        ItemKind::Assistant { text: t, streaming } => {
            let content = match (&s.workspace, t.is_empty(), *streaming) {
                (_, true, _) => progress(None),
                // Finished replies: file references open in the editor.
                (Some(ws), false, false) => rich_text(&links::link_files(t, ws, s.worktree_dir().as_deref())),
                _ => rich_text(t),
            };
            if *streaming || t.is_empty() {
                step(content, "gray", *streaming && s.running)
            } else {
                let mut menu = vec![MenuItem::new("Copy Message", format!("copy:{}", i.id)).icon("doc.on.doc")];
                // Claude Code cuts its session at that reply's message; the
                // others start a conversation told what was said up to it.
                let forkable = if s.engine == EngineKind::Claude { s.reply_uuids.contains_key(&i.id) && s.session_id.is_some() } else { s.caps.fork };
                if forkable && !s.running {
                    menu.push(MenuItem::new("Fork from Here", format!("fork_at:{}", i.id)).icon("arrow.triangle.branch"));
                }
                step(vstack([content, reply_actions(&i.id, s)]).spacing(4.0).align("leading").context_menu(menu), "gray", false)
            }
        }
        ItemKind::Tool { tool_use_id, name, input, outcome } => {
            let dot = match outcome {
                None => "gray",
                Some((_, true)) => "red",
                Some((_, false)) => "green",
            };
            // A tool left without a result (the turn was stopped) is not running.
            step(tool(tool_use_id, name, input, outcome.as_ref(), s), dot, outcome.is_none() && s.running)
        }
        ItemKind::Permission { request_id, tool_name, input, decision, .. } if tool_name == "ExitPlanMode" => {
            let keyed = keyed_request(s) == Some(request_id.as_str());
            let card = plan_approval(request_id, input, decision, keyed, s.host_chrome, s.engine.agent_name());
            step(if keyed { card.bordered() } else { card }, "accent", *decision == Decision::Pending)
        }
        ItemKind::Permission { request_id, tool_name, input, decision, .. } if tool_name == ASK_TOOL => {
            step(ask(request_id, input, decision, s), "accent", *decision == Decision::Pending)
        }
        ItemKind::Permission { request_id, tool_name, input, decision, .. } if tool_name == agent_runtime::event::SECRET_TOOL || *tool_name == crate::claude_secret_tool() => {
            step(secret_card(request_id, input, decision, s), "accent", *decision == Decision::Pending)
        }
        ItemKind::Permission { request_id, tool_name, input, suggestions, decision } => step(
            permission(request_id, tool_name, input, suggestions, decision, s),
            "accent",
            *decision == Decision::Pending,
        ),
        ItemKind::Notice { text: t, is_error: true } => {
            step(label(t, "exclamationmark.triangle.fill").foreground("red").font("callout"), "red", false)
        }
        ItemKind::Notice { text: t, is_error: false } => step(text(t).font("caption").foreground("tertiary"), "gray", false),
    };
    node.id(i.id.clone())
}

/// Under a finished reply: Copy, and Good / Bad (sent to Anthropic by
/// Claude Code, as the extension does) when the reply's id is known.
fn reply_actions(item_id: &str, s: &State) -> Node {
    // A window drawing its own chrome shows them while the pointer is over
    // the reply, unless one is on (copied, rated, bookmarked).
    let hover = |node: Node, on: bool| if s.host_chrome && !on { node.hover_only() } else { node };
    let copied = s.copied.as_deref() == Some(item_id);
    let mut row = vec![
        hover(
            button(if copied { "Copied" } else { "Copy" }, &format!("copy:{item_id}"))
                .icon(if copied { "checkmark" } else { "doc.on.doc" })
                .icon_only()
                .borderless()
                .help(if copied { "Copied" } else { "Copy the reply (Markdown)" }),
            copied,
        ),
        hover(
            button("Read Aloud", &format!("read_aloud:{item_id}"))
                .icon("speaker.wave.2")
                .icon_only()
                .borderless()
                .help("Read this reply aloud (TTS)"),
            false,
        ),
    ];
    // The same buttons on every reply, in the same places: what the engine
    // can do shows; what this reply can't do yet is dimmed, saying why
    // (a reply read back without its id, the last reply, a turn running).
    let uuid = s.reply_uuids.contains_key(item_id);
    if s.engine == crate::agent::kind::EngineKind::Claude {
        let rating = s.ratings.get(item_id).map(String::as_str);
        for (sentiment, icon, help) in [("positive", "hand.thumbsup", "Good response"), ("negative", "hand.thumbsdown", "Bad response")] {
            let chosen = rating == Some(sentiment);
            let why = if chosen { "Rated: click again to clear" } else if uuid { help } else { "Claude Code didn't give this reply an id, so it can't be rated" };
            row.push(hover(
                button(help, &format!("rate:{item_id}:{sentiment}"))
                    .icon(&if chosen { format!("{icon}.fill") } else { icon.to_string() })
                    .icon_only()
                    .borderless()
                    .disabled(!uuid)
                    .help(why),
                chosen,
            ));
        }
    }
    let marked = s.is_bookmarked(item_id);
    row.push(hover(
        button(if marked { "Remove Bookmark" } else { "Bookmark" }, &format!("bookmark:{item_id}"))
            .icon(if marked { "bookmark.fill" } else { "bookmark" })
            .icon_only()
            .borderless()
            .help(if marked { "Remove the bookmark" } else { "Bookmark this reply (find it in the conversation menu)" }),
        marked,
    ));
    // Back to this reply: what came after goes (your next message on).
    if s.host_chrome && s.caps.rewind {
        let next = next_message_after(s, item_id);
        let why = if next.is_some() { "Rewind to this reply: the messages after it, and optionally their file changes, go" } else { "Nothing after this reply to rewind yet" };
        row.push(hover(
            button("Rewind to Here…", &format!("rewind_confirm:{}", next.as_deref().unwrap_or_default()))
                .icon("arrow.counterclockwise")
                .icon_only()
                .borderless()
                .disabled(next.is_none())
                .help(why),
            false,
        ));
    }
    // A copy that goes on from this reply, in a new tab.
    if s.host_chrome && matches!(s.engine, crate::agent::kind::EngineKind::Claude | crate::agent::kind::EngineKind::Antigravity) {
        // Claude Code forks its own session (it needs the reply's id); agy
        // gets a new conversation told what was said.
        let claude = s.engine == crate::agent::kind::EngineKind::Claude;
        let ready = (!claude || (uuid && s.session_id.is_some())) && !s.running;
        let why = if s.running {
            "Fork from Here: when the reply in progress ends"
        } else if ready {
            "Fork from Here: a new chat that goes on from this reply; this one stays as it is"
        } else {
            "Claude Code didn't give this reply an id, so it can't be forked"
        };
        row.push(hover(
            button("Fork from Here", &format!("fork_at:{item_id}"))
                .icon("arrow.triangle.branch")
                .icon_only()
                .borderless()
                .disabled(!ready)
                .help(why),
            false,
        ));
    }
    row.push(spacer());
    if let Some(done) = done_after(s, item_id) {
        row.push(text(done).font("caption").foreground("tertiary"));
    }
    hstack(row).spacing(2.0).foreground("tertiary")
}

fn step(content: Node, dot: &str, in_progress: bool) -> Node {
    let node = content.dot(dot);
    if in_progress { node.pulse() } else { node }
}

/// A finished edit in a window drawing its own chrome: the file, its
/// lines added and removed, Show Diff and a ⋯ menu (as the right-click).
/// What changed is in the diff, so no IN box.
fn edit_row(tool_use_id: &str, name: &str, input: &Value, path: &str, s: &State) -> Node {
    let lines = |key: &str| input[key].as_str().map_or(0, |t| t.lines().count());
    let (added, removed) = match name {
        "Write" => (lines("content"), 0),
        "MultiEdit" => input["edits"].as_array().map_or((0, 0), |edits| {
            edits.iter().fold((0, 0), |(a, r), e| {
                let count = |key: &str| e[key].as_str().map_or(0, |t| t.lines().count());
                (a + count("new_string"), r + count("old_string"))
            })
        }),
        _ => (lines("new_string"), lines("old_string")),
    };
    // Vibe has no editor on screen: opening the file would show the same
    // review as Show Diff, so the diff is the one way in.
    let actions = [
        MenuItem::new("Show Diff", format!("diff:{tool_use_id}")).icon("arrow.left.and.right.square"),
        MenuItem::new("Copy Path", format!("copy_path:{path}")).icon("doc.on.doc"),
        MenuItem::new("Reveal in Finder", format!("reveal:{path}")).icon("folder"),
    ];
    let more = menu("", actions.iter().map(|item| button(&item.text, &item.action).icon(item.system_image.as_deref().unwrap_or_default())))
        .icon("ellipsis.circle")
        .help("More for this edit");
    let mut row = vec![
        image("pencil").foreground("secondary"),
        text(&relative(path, s)).font("code").max_lines(1).help(path),
        text(&format!("+{added}")).font("caption").foreground("green"),
    ];
    if removed > 0 || name != "Write" {
        row.push(text(&format!("−{removed}")).font("caption").foreground(if removed > 0 { "red" } else { "secondary" }));
    }
    row.extend([spacer(), button("Show Diff", &format!("diff:{tool_use_id}")).borderless(), more]);
    hstack(row).spacing(8.0).context_menu(actions.into_iter().chain([MenuItem::open_in(path, None)]))
}

/// "**Bash**  Locate assistant view function", then an IN / OUT box.
fn tool(tool_use_id: &str, name: &str, input: &Value, outcome: Option<&(String, bool)>, s: &State) -> Node {
    // Vibe: a finished edit is one line (its diff is a click away).
    if s.host_chrome && EDIT_TOOLS.contains(&name) && matches!(outcome, Some((_, false))) {
        if let Some((path, _)) = file_target(name, input) {
            return edit_row(tool_use_id, name, input, &path, s);
        }
    }
    // The list as Claude set it, rather than its JSON.
    if name == TODO_TOOL {
        let todos = events::todos(input);
        let mut rows = vec![label("Updated the to-dos", "checklist").font("callout").foreground("secondary")];
        rows.extend(todo_rows(&todos));
        return vstack(rows).spacing(4.0).align("leading");
    }
    let (verb, target, _) = describe(name, input, s);
    // Bash and agents say what they're for; other tools get "Read src/x.rs".
    let summary = input["description"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{verb} {target}").trim().to_string());
    let mut title = vec![text(name).font("headline"), text(&summary).foreground("secondary").max_lines(1)];
    let file = file_target(name, input);
    // Vibe shows the file in a sheet; Lock In opens it in a tab.
    let open_label = if s.host_chrome { "Show File" } else { "Open in Editor" };
    if let Some((path, line)) = file.clone() {
        title.push(spacer());
        if matches!(name, "Edit" | "Write" | "MultiEdit") {
            // Vibe has no editor to jump into.
            if !s.host_chrome {
                title.push(
                    button("Jump to Edit", &format!("jump_edit:{tool_use_id}"))
                        .icon("arrow.right.to.line")
                        .icon_only()
                        .borderless()
                        .help("Open the file at the change (Navigate ▸ Go Back returns)"),
                );
            }
            title.push(
                button("Show Diff", &format!("diff:{tool_use_id}"))
                    .icon("arrow.left.and.right.square")
                    .icon_only()
                    .borderless()
                    .help("Show Diff"),
            );
        }
        title.push(
            button(open_label, &links::open_action(&path, line))
                .icon("arrow.up.forward.square")
                .icon_only()
                .borderless()
                .help(open_label),
        );
    }
    let running = outcome.is_none();
    // A command still running in the foreground can go on in the background.
    if running && name == "Bash" && s.running {
        title.push(spacer());
        let background = button("Run in Background", &format!("background:{tool_use_id}"))
            .icon("arrow.down.right.circle")
            .help(&format!("Run in the background: {} goes on, and you see it under Tasks", s.engine.agent_name()));
        // Vibe: a button that says what it does, beside the command.
        title.push(if s.host_chrome { background } else { background.icon_only().borderless() });
    }
    let task = s.task_for_tool(tool_use_id).filter(|t| t.running());
    if let Some(task) = task.filter(|t| t.kind == "local_agent") {
        title.push(spacer());
        title.push(button("Stop", &format!("stop_task:{}", task.task_id)).icon("stop.circle").help("Stop this subagent; Claude goes on without its answer"));
    }
    let mut title = hstack(title).spacing(8.0);
    // Right-click the step: where the file is, as in the Project navigator.
    if let Some((path, line)) = &file {
        title = title.context_menu([
            MenuItem::new(open_label, links::open_action(path, *line)).icon("arrow.up.forward.square"),
            MenuItem::open_in(path, *line),
            MenuItem::new("Reveal in Finder", format!("reveal:{path}")).icon("folder"),
            MenuItem::new("Copy Path", format!("copy_path:{path}")).icon("doc.on.doc"),
        ]);
    }

    let mut io = vec![io_row("IN", &detail(name, input, s))];
    if let Some((output, is_error)) = outcome {
        if !output.trim().is_empty() {
            io.push(divider());
            io.push(io_row(if *is_error { "ERR" } else { "OUT" }, output));
        }
    }
    let io_box = vstack(io).spacing(8.0).padding(10.0).background("fill").corner_radius(8.0).bordered().align("leading");
    let mut rows = vec![title, io_box];
    // A subagent's own steps (what it wrote and ran).
    if let Some(steps) = s.subagent_steps.get(tool_use_id).filter(|st| !st.is_empty()) {
        let shown = steps.iter().rev().take(40).rev().map(|l| text(l).font("code").max_lines(2).foreground("secondary"));
        let title = if running { format!("Subagent steps ({}) · working", steps.len()) } else { format!("Subagent steps ({})", steps.len()) };
        let mut list = disclosure(&title, shown);
        if running {
            list = list.expanded();
        }
        rows.push(list);
    }
    vstack(rows).spacing(6.0).align("leading")
}

/// One labelled, monospaced row of the IN / OUT box.
fn io_row(label: &str, body: &str) -> Node {
    hstack([
        text(label).font("code").foreground("tertiary"),
        text(body.trim_end()).font("code").selectable().max_lines(6),
    ])
    .spacing(12.0)
    .top_aligned()
    .align("leading")
}

/// When two or more regular tool approvals are pending at once,
/// shows them together in one compact card above the composer with numbered
/// rows and Allow All / Deny All actions.
fn pending_approvals_card(s: &State) -> Option<Node> {
    let pending: Vec<(&str, &str, &Value)> = s
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            ItemKind::Permission { request_id, tool_name, input, decision: Decision::Pending, .. }
                if tool_name != "ExitPlanMode"
                    && tool_name != ASK_TOOL
                    && tool_name != agent_runtime::event::SECRET_TOOL
                    && *tool_name != crate::claude_secret_tool() =>
            {
                Some((request_id.as_str(), tool_name.as_str(), input))
            }
            _ => None,
        })
        .collect();
    if pending.len() < 2 {
        return None;
    }
    let who = s.engine.agent_name();
    let mut rows = vec![label(&format!("{} Pending Approvals · {who}", pending.len()), "hand.raised").font("headline")];
    for (idx, (request_id, tool_name, input)) in pending.iter().enumerate() {
        let (verb, target, _) = describe(tool_name, input, s);
        let summary = if target.is_empty() {
            format!("{}. {tool_name}", idx + 1)
        } else {
            format!("{}. {verb} {target}", idx + 1)
        };
        rows.push(
            hstack([
                text(&summary).font("callout").max_lines(1),
                spacer(),
                button("Deny", &format!("deny:{request_id}")).borderless(),
                button("Allow", &format!("allow:{request_id}")).prominent(),
            ])
            .spacing(6.0),
        );
    }
    rows.push(
        hstack([
            spacer(),
            button("Deny All", "deny_all_pending").borderless(),
            button("Allow All", "allow_all_pending").prominent(),
        ])
        .spacing(8.0),
    );
    Some(
        vstack(rows)
            .spacing(6.0)
            .padding(10.0)
            .background("orange")
            .corner_radius(10.0)
            .bordered()
            .align("leading")
            .id("pending-approvals"),
    )
}

fn permission(request_id: &str, tool_name: &str, input: &Value, suggestions: &Value, decision: &Decision, s: &State) -> Node {
    let (verb, target, _) = describe(tool_name, input, s);
    // A subagent's request, asked here as its parent's.
    let sub = input["_subagent"].as_str().filter(|r| !r.trim().is_empty()).map(|r| format!("subagent “{r}”"));
    let who = sub.unwrap_or_else(|| s.engine.agent_name().to_string());
    let question = match tool_name {
        "Bash" => format!("Allow {who} to run this command?"),
        _ if target.is_empty() => format!("Allow {who} to use {tool_name}?"),
        _ => format!("Allow {who} to {} {target}?", verb.to_lowercase()),
    };
    // The newest request: return and esc answer it from an empty composer.
    let keyed = keyed_request(s) == Some(request_id);
    let footer = match decision {
        Decision::Pending => {
            let mut buttons = vec![spacer(), button(if keyed { "Deny  esc" } else { "Deny" }, &format!("deny:{request_id}"))];
            // Claude Code's own "don't ask again" rule for this kind of call.
            if suggestions.as_array().is_some_and(|s| !s.is_empty()) {
                buttons.push(
                    button("Always Allow", &format!("always:{request_id}"))
                        .help("Allow, and don't ask again for this kind of action in this project"),
                );
            }
            // Makelar's own tools: allowed for the whole project.
            else if s.workspace.is_some() && crate::local_rules::project_allowable(tool_name) {
                buttons.push(
                    button("Always Allow in This Project", &format!("always_project:{request_id}"))
                        .help("Allow it now and in this project's next chats; remove it in Settings ▸ Permissions"),
                );
            }
            buttons.push(button(if keyed { "Allow  return" } else { "Allow" }, &format!("allow:{request_id}")).prominent());
            hstack(buttons).spacing(8.0)
        }
        _ => decided(decision),
    };
    let card = vstack([label(&question, "hand.raised").font("headline"), code(&detail(tool_name, input, s)), footer])
        .spacing(8.0)
        .padding(12.0)
        .background(if *decision == Decision::Pending { "orange" } else { "fill" })
        .corner_radius(10.0)
        .align("leading");
    if keyed { card.bordered() } else { card }
}

/// The file a tool works on, and where (Read's offset is a 1-based line).
fn file_target(name: &str, input: &Value) -> Option<(String, Option<u32>)> {
    if !matches!(name, "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit") {
        return None;
    }
    let path = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str())?;
    let line = (name == "Read").then(|| input["offset"].as_u64()).flatten().and_then(|n| u32::try_from(n).ok());
    Some((path.to_string(), line))
}

/// AskUserQuestion: each question with its options (one or several) and a
/// field for another answer; Submit sends them all. A single one-choice
/// question is answered by picking.
/// The secret an agent asks for: a hidden field; what's typed
/// goes to the agent as a file only, never into the chat.
fn secret_card(request_id: &str, input: &Value, decision: &Decision, s: &State) -> Node {
    let name = input["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or("a secret");
    let who = s.engine.agent_name();
    let head = label(&format!("{who} asks for {name}"), "key.fill").font("headline");
    let mut rows = vec![if s.host_chrome { head.foreground("accent") } else { head }];
    if let Some(reason) = input["reason"].as_str().filter(|r| !r.trim().is_empty()) {
        rows.push(text(reason).font("callout").selectable());
    }
    match decision {
        Decision::Pending => {
            rows.push(text_field(&secret_field(request_id), "Paste or type it here").secure());
            rows.push(text("It isn't shown in the chat or saved with it: the agent gets a file only you can read.").font("caption").foreground("secondary"));
            rows.push(
                hstack([button("Decline", &format!("deny:{request_id}")).borderless(), spacer(), button("Give", &format!("secret-give:{request_id}")).prominent()]).spacing(8.0),
            );
        }
        Decision::Allowed => rows.push(label("Given", "checkmark.circle").foreground("secondary").font("caption")),
        Decision::Expired => rows.push(label("Not answered", "clock.badge.xmark").foreground("secondary").font("caption")),
        _ => rows.push(label("Declined", "xmark.circle").foreground("secondary").font("caption")),
    }
    vstack(rows).spacing(10.0).padding(12.0).background("fill").corner_radius(10.0).align("leading")
}

/// The hidden field of secret request `id`.
pub fn secret_field(request_id: &str) -> String {
    format!("secret-{request_id}")
}

fn ask(request_id: &str, input: &Value, decision: &Decision, s: &State) -> Node {
    let questions = events::ask_questions(input);
    let who = s.engine.agent_name();
    let title = if questions.len() == 1 { format!("{who} has a question") } else { format!("{who} has some questions") };
    let vibe = s.host_chrome;
    let head = label(&title, "questionmark.bubble").font("headline");
    let mut rows = vec![if vibe { head.foreground("accent") } else { head }];
    let pending = *decision == Decision::Pending;
    if !pending {
        match s.ask_answers.get(request_id) {
            Some(answers) => rows.extend(answers.iter().map(|(q, a)| {
                vstack([text(q).font("callout"), label(a, "checkmark.circle").foreground("secondary").font("caption")]).spacing(2.0).align("leading")
            })),
            None if *decision == Decision::Expired => {
                rows.push(label("Not answered", "clock.badge.xmark").foreground("secondary").font("caption"))
            }
            None => rows.push(label("Dismissed", "xmark.circle").foreground("secondary").font("caption")),
        }
        return vstack(rows).spacing(10.0).padding(12.0).background("fill").corner_radius(10.0).align("leading");
    }
    let send = format!("ask-send:{request_id}");
    let one_shot = questions.len() == 1 && !questions[0].multi;
    let picks = s.ask_picks.get(request_id);
    for (q, question) in questions.iter().enumerate() {
        let mut block = Vec::new();
        let pick = if question.multi { "Pick any" } else { "Pick one" };
        // Topic · Provider · Pick mode.
        let head = if question.header.is_empty() {
            format!("{who} · {pick}")
        } else {
            format!("{} · {who} · {pick}", question.header)
        };
        block.push(text(&head).font("caption").foreground("secondary"));
        block.push(text(&question.question).font("callout").selectable());
        for (o, (option, description)) in question.options.iter().enumerate() {
            let numbered = format!("{}. {option}", o + 1);
            let choice = if question.multi {
                let boxed = toggle(&format!("ask-{request_id}-{q}-{o}"), &numbered);
                if vibe { boxed.checkbox() } else { boxed }
            } else {
                let picked = picks.and_then(|p| p.get(q).copied().flatten()) == Some(o);
                let pick = button(&numbered, &format!("ask-pick:{request_id}:{q}:{o}"));
                if one_shot { pick } else { pick.icon(if picked { "largecircle.fill.circle" } else { "circle" }) }
            };
            let mut option_rows = vec![choice];
            if !description.is_empty() {
                option_rows.push(text(description).font("caption").foreground("secondary"));
            }
            block.push(vstack(option_rows).spacing(2.0).align("leading"));
        }
        block.push(text_field(&format!("ask-other-{request_id}-{q}"), "Other answer").on_submit(&send));
        rows.push(vstack(block).spacing(6.0).align("leading"));
    }
    if let Some(files) = s.ask_files.get(request_id).filter(|f| !f.is_empty()) {
        let chips: Vec<Node> = files
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let name = std::path::Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p);
                button(&format!("{name} ✕"), &format!("ask-unattach:{request_id}:{i}")).icon("paperclip")
            })
            .collect();
        rows.push(hstack(chips).spacing(6.0).scroll_x());
    }
    rows.push(
        hstack([
            button("Attach…", &format!("ask-attach:{request_id}")).icon("paperclip").borderless().help("Attach files to include with your answer"),
            spacer(),
            button("Dismiss", &format!("ask-dismiss:{request_id}")).borderless().help(&format!("Don't answer: {who} stops instead of guessing")),
            button("Submit", &send).prominent(),
        ])
        .spacing(8.0),
    );
    let card = vstack(rows).spacing(12.0).padding(12.0).corner_radius(10.0).align("leading");
    // Vibe: waiting cards share one look, the accent border.
    if vibe { card.background("fill").bordered() } else { card.background("orange") }
}

fn decided(decision: &Decision) -> Node {
    let (title, icon) = match decision {
        Decision::AllowedAlways => ("Always allowed", "checkmark.circle"),
        Decision::Allowed => ("Allowed", "checkmark.circle"),
        Decision::Denied => ("Denied", "xmark.circle"),
        Decision::Expired => ("Not answered", "clock.badge.xmark"),
        Decision::Pending => ("Waiting", "clock"),
    };
    label(title, icon).foreground("secondary").font("caption")
}

/// Plan mode's end: Claude shows its plan and asks to start (ExitPlanMode).
fn plan_approval(request_id: &str, input: &Value, decision: &Decision, keyed: bool, vibe: bool, who: &str) -> Node {
    let plan = input["plan"].as_str().unwrap_or_default();
    if vibe {
        return vibe_plan(request_id, plan, decision, keyed, who);
    }
    let footer = match decision {
        Decision::Pending => vstack([
            text_field(&format!("plan-comment-{request_id}"), &format!("Comments for {who} (sent with Keep Planning)")).multiline(4),
            hstack([
                button("Open Plan", &format!("plan_open:{request_id}")).icon("doc.richtext").borderless().help("Read the plan in its own window"),
                button(if keyed { "Keep Planning  esc" } else { "Keep Planning" }, &format!("plan-keep:{request_id}"))
                    .help(&format!("Tell {who} to refine the plan, with your comments")),
                spacer(),
                button(if keyed { "Approve  ↩" } else { "Approve" }, &format!("plan-approve:{request_id}")).help("Start, asking before each edit"),
            ])
            .spacing(8.0),
            hstack([
                spacer(),
                button("Approve & Edit Automatically", &format!("plan-approve-edits:{request_id}"))
                    .prominent()
                    .help("Start, and apply file edits without asking"),
            ]),
        ])
        .spacing(8.0),
        Decision::Denied => label("Kept planning", "checklist").foreground("secondary").font("caption"),
        Decision::Expired => label("Not answered", "clock.badge.xmark").foreground("secondary").font("caption"),
        _ => label("Plan approved", "checkmark.circle").foreground("secondary").font("caption"),
    };
    vstack([label(&format!("{who}'s plan"), "checklist").font("headline").foreground("accent"), rich_text(plan), footer])
        .spacing(10.0)
        .padding(12.0)
        .background(if *decision == Decision::Pending { "secondary" } else { "fill" })
        .corner_radius(10.0)
        .align("leading")
}

/// Vibe's plan card: its head with Open Plan, the plan, comments for Keep
/// Planning, then one row of answers with the keys that give them.
fn vibe_plan(request_id: &str, plan: &str, decision: &Decision, keyed: bool, who: &str) -> Node {
    let pending = *decision == Decision::Pending;
    let head = hstack([
        label(&format!("{who}'s plan"), "checklist").font("headline").foreground("accent"),
        spacer(),
        button("Open Plan", &format!("plan_open:{request_id}")).borderless().help("Read the plan in its own window"),
    ]);
    let mut rows = vec![head, rich_text(plan)];
    if pending {
        rows.push(text_field(&format!("plan-comment-{request_id}"), &format!("Comments for {who} (sent with Keep Planning)")).multiline(2));
        rows.push(
            hstack([
                spacer(),
                button(if keyed { "Keep Planning  esc" } else { "Keep Planning" }, &format!("plan-keep:{request_id}"))
                    .help(&format!("Tell {who} to refine the plan, with your comments")),
                button(if keyed { "Approve  ↩" } else { "Approve" }, &format!("plan-approve:{request_id}")).help("Start, asking before each edit"),
                button("Approve & Edit Automatically", &format!("plan-approve-edits:{request_id}"))
                    .prominent()
                    .help("Start, and apply file edits without asking"),
            ])
            .spacing(8.0),
        );
    } else {
        rows.push(match decision {
            Decision::Denied => label("Kept planning", "checklist").foreground("secondary").font("caption"),
            Decision::Expired => label("Not answered", "clock.badge.xmark").foreground("secondary").font("caption"),
            _ => label("Plan approved", "checkmark.circle").foreground("secondary").font("caption"),
        });
    }
    let card = vstack(rows).spacing(10.0).padding(12.0).background("fill").corner_radius(10.0).align("leading");
    if pending { card.bordered() } else { card }
}

/// (verb, target, SF Symbol) for a tool call.
fn describe(name: &str, input: &Value, s: &State) -> (String, String, &'static str) {
    let path = |key: &str| relative(input[key].as_str().unwrap_or_default(), s);
    let first_line = |key: &str| input[key].as_str().unwrap_or_default().lines().next().unwrap_or_default().to_string();
    match name {
        "Read" => ("Read".into(), path("file_path"), "doc.text"),
        "Write" => ("Write".into(), path("file_path"), "square.and.pencil"),
        "Edit" | "MultiEdit" => ("Edit".into(), path("file_path"), "pencil"),
        "NotebookEdit" => ("Edit".into(), path("notebook_path"), "pencil"),
        "Bash" => ("Run".into(), first_line("command"), "terminal"),
        "Glob" => ("Find".into(), first_line("pattern"), "doc.text.magnifyingglass"),
        "Grep" => ("Search for".into(), first_line("pattern"), "magnifyingglass"),
        "WebFetch" => ("Fetch".into(), first_line("url"), "globe"),
        "WebSearch" => ("Search the web for".into(), first_line("query"), "globe"),
        "TodoWrite" => ("Update the to-do list".into(), String::new(), "checklist"),
        "Task" | "Agent" => ("Run an agent:".into(), first_line("description"), "person.2"),
        other => (other.to_string(), String::new(), "wrench.and.screwdriver"),
    }
}

/// What the tool will do, readable: the command, the new file, or the edit.
fn detail(name: &str, input: &Value, s: &State) -> String {
    let field = |k: &str| input[k].as_str().unwrap_or_default();
    match name {
        "Bash" => field("command").to_string(),
        "Read" | "NotebookRead" => relative(field("file_path"), s),
        "Glob" => field("pattern").to_string(),
        "Grep" => match input["path"].as_str() {
            Some(path) => format!("{}  in {}", field("pattern"), relative(path, s)),
            None => field("pattern").to_string(),
        },
        "WebFetch" => field("url").to_string(),
        "WebSearch" => field("query").to_string(),
        "Write" => format!("{}\n\n{}", relative(field("file_path"), s), first_lines(field("content"), 30)),
        "Edit" => format!(
            "{}\n\n{}\n{}",
            relative(field("file_path"), s),
            prefixed(field("old_string"), "- "),
            prefixed(field("new_string"), "+ ")
        ),
        _ => serde_json::to_string_pretty(input).unwrap_or_default(),
    }
}

fn prefixed(text: &str, prefix: &str) -> String {
    first_lines(text, 20).lines().map(|l| format!("{prefix}{l}")).collect::<Vec<_>>().join("\n")
}

fn first_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= n {
        text.to_string()
    } else {
        format!("{}\n… ({} more lines)", lines[..n].join("\n"), lines.len() - n)
    }
}

/// Paths inside the workspace are shown relative to it.
fn relative(path: &str, s: &State) -> String {
    let Some(ws) = &s.workspace else { return path.to_string() };
    for root in [ws.as_str(), ws.strip_prefix("/private").unwrap_or(ws)] {
        if let Some(rest) = path.strip_prefix(root) {
            return rest.trim_start_matches('/').to_string();
        }
    }
    path.to_string()
}

/// A description's first sentence: the "/" menu shows one line per command,
/// and skills describe themselves at length.
pub(crate) fn first_sentence(text: &str) -> &str {
    let end = text.find(". ").map_or(text.len(), |i| i + 1);
    &text[..end]
}

fn short_name(path: &str) -> &str {
    path.rsplit('/').find(|p| !p.is_empty()).unwrap_or(path)
}

/// Past conversation history panel: lists sessions, search filter, and delete.
fn history_view(s: &State) -> Node {
    let title = label("Conversations", "clock.arrow.circlepath").font("headline");
    let back_btn = button("Back", "toggle_history")
        .icon("chevron.left")
        .borderless()
        .help("Return to conversation");
    let head = hstack([back_btn, spacer(), title, spacer()]).spacing(8.0).padding(8.0);

    let search_bar = text_field("history_input", "Search conversations…")
        .value(s.history_query.as_str())
        .on_change("history_search")
        .on_submit("history_search");
    // All, Unread, Archived, and each group.
    let mut filters: Vec<(String, String)> =
        vec![("all".into(), "All".into()), ("unread".into(), "Unread".into()), ("archived".into(), "Archived".into()), ("cloud".into(), "Cloud".into())];
    filters.extend(s.meta.groups.keys().map(|g| (format!("group:{g}"), g.clone())));
    let filter_refs: Vec<(&str, &str)> = filters.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let filter = picker("history_filter", "Show", &filter_refs).on_change("history_filter");
    let search_box = hstack([search_bar, filter]).spacing(8.0).padding(8.0);

    let query = s.history_query.trim().to_lowercase();
    let shown_filter = s.history_filter.as_str();
    let filtered: Vec<_> = s
        .sessions
        .iter()
        .filter(|sess| query.is_empty() || sess.title.to_lowercase().contains(&query) || sess.id.to_lowercase().contains(&query))
        .filter(|sess| {
            let archived = s.meta.archived.contains_key(&sess.id);
            match shown_filter {
                "archived" => archived,
                "unread" => !archived && s.meta.unread.contains(&sess.id),
                group if group.starts_with("group:") => s.meta.group_of(&sess.id) == Some(&group[6..]),
                _ => !archived,
            }
        })
        .collect();

    let content = if shown_filter == "cloud" {
        cloud_sessions(s)
    } else if filtered.is_empty() {
        if s.sessions.is_empty() {
            empty_state("No Conversations", "clock", "No past conversations found for this workspace.")
        } else {
            empty_state("No Matches", "magnifyingglass", "No conversations here.")
        }
    } else {
        let row = |sess: &crate::history::SessionSummary| session_row(sess, s);
        let mut rows = Vec::new();
        // In "All", grouped ones under their group, then the rest.
        if shown_filter == "all" && !s.meta.groups.is_empty() {
            for name in s.meta.groups.keys() {
                let in_group: Vec<_> = filtered.iter().filter(|x| s.meta.group_of(&x.id) == Some(name.as_str())).collect();
                if !in_group.is_empty() {
                    rows.push(label(name, "folder").font("subheadline").foreground("secondary"));
                    rows.extend(in_group.into_iter().map(|x| row(x)));
                }
            }
            let rest: Vec<_> = filtered.iter().filter(|x| s.meta.group_of(&x.id).is_none()).collect();
            if !rest.is_empty() {
                rows.push(text("Other").font("subheadline").foreground("secondary"));
                rows.extend(rest.into_iter().map(|x| row(x)));
            }
        } else {
            rows.extend(filtered.into_iter().map(row));
        }
        scroll(rows).spacing(8.0).padding(10.0)
    };

    vstack([head, divider(), search_box, divider(), content]).spacing(0.0)
}

/// History ▸ Cloud: the account's sessions on claude.ai/code; open one
/// here (`--teleport`) or on claude.ai.
fn cloud_sessions(s: &State) -> Node {
    if s.remote_loading && s.remote_sessions.is_none() {
        return vstack([hstack([progress(None), text("Reading your cloud sessions…").font("caption").foreground("secondary")]).spacing(6.0).padding(14.0)]);
    }
    if let Some(e) = &s.remote_error {
        return empty_state("Cloud Sessions Unavailable", "icloud.slash", e);
    }
    let list = s.remote_sessions.as_deref().unwrap_or_default();
    if list.is_empty() {
        return empty_state("No Cloud Sessions", "icloud", "Sessions you start on claude.ai/code show here, to continue them in this workspace.");
    }
    let rows = list.iter().map(|r| {
        let mut about = crate::history::format_relative_time(r.updated);
        if let Some(repo) = &r.repo {
            about.push_str(&format!(" · {repo}"));
        }
        if !r.status.is_empty() {
            about.push_str(&format!(" · {}", r.status));
        }
        hstack([
            vstack([text(&r.title).font("body").max_lines(2), text(&about).font("caption").foreground("secondary")]).spacing(2.0).align("leading"),
            spacer(),
            button("Open Here", &format!("cloud_open:{}", r.id)).icon("icloud.and.arrow.down").help("Bring this session into a new tab (Claude Code's teleport)"),
            button("Open on claude.ai", &format!("open_url:https://claude.ai/code/{}", r.id)).icon("arrow.up.right.square").icon_only().borderless(),
        ])
        .spacing(8.0)
        .padding(10.0)
        .background("fill")
        .corner_radius(8.0)
        .bordered()
    });
    scroll(rows).spacing(8.0).padding(10.0)
}

fn session_row(sess: &crate::history::SessionSummary, s: &State) -> Node {
    let is_current = s.session_id.as_deref() == Some(&sess.id);
    let editing = |field: &str, placeholder: &str, value: &str, save: String, cancel: &str| {
        hstack([
            text_field(field, placeholder).value(value).on_submit(&save),
            button("Save", &save).prominent(),
            button("Cancel", cancel).borderless(),
        ])
        .spacing(6.0)
        .padding(10.0)
        .background("fill")
        .corner_radius(8.0)
        .bordered()
    };
    if s.history_renaming.as_deref() == Some(&sess.id) {
        return editing("history_title", "Conversation title", &sess.title, format!("history_rename_save:{}", sess.id), "history_rename_cancel");
    }
    if s.history_grouping.as_deref() == Some(&sess.id) {
        return editing("group_name", "New group name", "", format!("group_new_save:{}", sess.id), "group_new_cancel");
    }
    let title_text = if sess.title.is_empty() { "Untitled conversation" } else { &sess.title };
    let unread = s.meta.unread.contains(&sess.id);
    let archived = s.meta.archived.contains_key(&sess.id);
    let group = s.meta.group_of(&sess.id);
    let mut title_node = text(title_text).font(if unread { "headline" } else { "body" }).max_lines(2);
    if is_current {
        title_node = title_node.foreground("accent");
    }

    let time_str = crate::history::format_relative_time(sess.timestamp);
    let count_str = if sess.message_count == 1 { "1 message".to_string() } else { format!("{} messages", sess.message_count) };
    let mut meta_str = format!("{time_str} · {count_str}");
    if sess.engine != EngineKind::Claude {
        meta_str.push_str(&format!(" · {}", sess.engine.label()));
    }
    if let Some(name) = sess.worktree.as_deref().and_then(|w| w.rsplit('/').next()) {
        meta_str.push_str(&format!(" · ⎇ {name}"));
    }
    if let Some(g) = group {
        meta_str.push_str(&format!(" · {g}"));
    }
    let meta_node = text(&meta_str).font("caption").foreground("secondary");

    let mut info_row = Vec::new();
    if unread {
        info_row.push(image("circle.fill").foreground("accent").help("Unread: it finished while you weren't looking"));
    }
    info_row.push(vstack([title_node, meta_node]).spacing(2.0).align("leading"));
    let info = hstack(info_row).spacing(6.0);
    let open_btn = button("Open", &format!("open_session:{}", sess.id))
        .borderless()
        .icon("arrow.right.circle")
        .help("Resume this conversation");
    let trash_btn = button("Delete", &format!("delete_session:{}", sess.id))
        .borderless()
        .icon("trash")
        .help("Move session to Trash");
    let mut groups: Vec<Node> = s
        .meta
        .groups
        .keys()
        .map(|g| button(g, &format!("group_set:{}:{g}", sess.id)).checked(group == Some(g.as_str())))
        .collect();
    groups.push(button("New Group…", &format!("group_new:{}", sess.id)).icon("folder.badge.plus"));
    if group.is_some() {
        groups.push(button("Remove from Group", &format!("group_clear:{}", sess.id)));
    }
    let more = menu(
        "",
        [
            button("Open in New Tab", &format!("open_session_tab:{}", sess.id)).icon("plus.square.on.square"),
            button("Rename…", &format!("history_rename:{}", sess.id)).icon("pencil"),
            divider(),
            section("Group", groups),
            divider(),
            if archived {
                button("Unarchive", &format!("unarchive:{}", sess.id)).icon("tray.and.arrow.up")
            } else {
                button("Archive", &format!("archive:{}", sess.id)).icon("archivebox")
            },
        ],
    )
    .icon("ellipsis.circle")
    .help("More");

    hstack([info, spacer(), open_btn, more, trash_btn])
        .padding(10.0)
        .background("fill")
        .corner_radius(8.0)
        .bordered()
}

/// Settings ▸ Makelar: its connections and how it behaves.
fn makelar_pane(s: &State) -> Vec<Node> {
    use crate::engine::makelar_setup::{form_for, summary, API_TYPES};
    use agent_backends::settings::{APPROVAL, THINKING};
    let Some(settings) = s.makelar_settings.as_ref() else {
        return vec![group("Makelar", vec![text("Makelar's settings couldn't be read.").foreground("secondary")], "")];
    };
    let active = settings.active_connection.as_deref().unwrap_or_default();
    let mut saved = Vec::new();
    for conn in &settings.connections {
        let in_use = conn.name.trim().eq_ignore_ascii_case(active.trim());
        let status = if in_use {
            label("In Use", "checkmark.circle.fill").font("caption").foreground("green")
        } else {
            button("Use", &format!("mk_conn_use:{}", conn.name)).borderless().help(&format!("Run Makelar on {}", conn.name))
        };
        saved.push(hstack([
            vstack([text(&conn.name).max_lines(1), text(&summary(conn)).font("caption").foreground("secondary").max_lines(1)]).spacing(2.0).align("leading"),
            spacer(),
            status,
            button("Remove", &format!("mk_conn_remove:{}", conn.name)).icon("trash").icon_only().borderless().help(&format!("Remove {} and its key from the Keychain", conn.name)),
        ])
        .spacing(8.0));
    }
    if saved.is_empty() {
        saved.push(text("No connections yet. Add one below.").font("caption").foreground("secondary"));
    }
    let f = form_for(settings);
    let key_state = if s.engine_status(EngineKind::Makelar).ready { label("Saved in Keychain", "checkmark.circle.fill").foreground("green") } else { label("Not set", "key").foreground("secondary") };
    let mut edit = vec![
        row("Name", text_field("mk_name", "e.g. DeepSeek, BytePlus Ark, Local Ollama").value(f.name.as_str())),
        row("Protocol", picker("mk_api_type", "", API_TYPES).value(f.api_type.as_str())),
        row("Base URL", text_field("mk_base_url", "https://api.deepseek.com/v1").value(f.base_url.as_str())),
        row("Model ID", text_field("mk_model", "e.g. deepseek-v4, gpt-5, claude-sonnet-5").value(f.model.as_str())),
        row("API Key", hstack([key_state.font("caption"), text_field("mk_api_key", "Paste to replace").secure().on_submit("mk_conn_save")]).spacing(6.0)),
        hstack([
            button("New Connection", "mk_conn_new").icon("plus").borderless().help("Clear the form to add another connection"),
            spacer(),
            button("Save Connection", "mk_conn_save").icon("checkmark.circle").prominent(),
        ])
        .spacing(8.0),
    ];
    edit.extend(outcome_line(&s.settings_message));
    let thinking: Vec<(&str, &str)> = THINKING.iter().map(|t| (*t, *t)).collect();
    vec![
        group("Connections", saved, "Makelar runs Grok Build on the connection in use. Connections are shared by every workspace."),
        group("Connection", edit, "Saving makes it the one in use. The key is kept in the macOS Keychain, never in a settings file; leave it empty to keep the saved one."),
        group(
            "Behavior",
            vec![
                row("Edits and commands", picker("mk_approval", "", APPROVAL).value(settings.approval.as_str()).on_change("mk_approval")),
                row("Thinking", picker("mk_thinking", "", &thinking).value(settings.thinking.as_str()).on_change("mk_thinking")),
                toggle("mk_ask_user", "Ask clarifying questions").value(settings.ask_user).on_change("mk_ask_user"),
            ],
            "Changes apply from the next message; the conversation goes on.",
        ),
    ]
}

/// Context windows to pick for Antigravity, whose agy doesn't report it.
pub(crate) const AGY_WINDOWS: &[(&str, &str)] = &[("0", "Unknown"), ("128000", "128K"), ("200000", "200K"), ("1000000", "1M"), ("2000000", "2M")];

/// Settings ▸ Antigravity: how it signs in, the model, what's left of the
/// quota, and what it may do without asking (as Antigravity's own Settings).
fn antigravity_pane(s: &State) -> Vec<Node> {
    let offered = s.agy_model_options();
    let models: Vec<(&str, &str)> = offered.iter().map(|(id, label)| (id.as_str(), label.as_str())).collect();
    let window = s.antigravity_window.unwrap_or(0).to_string();
    let mut panes = vec![agy_account(s), agy_api_key(s)];
    panes.push(group(
        "Model",
        vec![
            row("Model", picker("agy_model", "", &models).value(s.antigravity_model.as_str()).on_change("agy_model")),
            row("Context window", picker("agy_window", "", AGY_WINDOWS).value(window.as_str()).on_change("agy_window")),
        ],
        "The Orchestrator models plan with a larger model and hand the work to a faster one. A change applies from the next message. Antigravity doesn't report its model's context window: set it to see how full a conversation is.",
    ));
    if let Some(agy) = &s.agy_settings {
        panes.push(agy_orchestrator(s, agy));
    }
    if !s.agy_api_key {
        panes.extend(agy_usage(s));
    }
    if let Some(agy) = &s.agy_settings {
        panes.extend(agy_permissions(agy));
    }
    panes.extend(agy_skills(s));
    panes
}

/// The Orchestrator models' two roles: agy's `orchestrator` setting.
fn agy_orchestrator(s: &State, agy: &antigravity::settings::AntigravitySettings) -> Node {
    let roles = s.agy_orchestrator_roles();
    let roles: Vec<(&str, &str)> = roles.iter().map(|(id, label)| (id.as_str(), label.as_str())).collect();
    group(
        "Orchestrator",
        vec![
            row("Planner", picker("agy_planner", "", &roles).value(agy.orchestrator_planner.as_str()).on_change("agy_planner")),
            row("Executor", picker("agy_executor", "", &roles).value(agy.orchestrator_executor.as_str()).on_change("agy_executor")),
        ],
        "Used when the model is an Orchestrator: the Planner plans and reviews, the Executor does the work. Shared with agy in the terminal (its /model); applies from the next message.",
    )
}

/// The skills agy loads here: the workspace's, then the global ones,
/// plugins' and built-in, each opening its SKILL.md.
fn agy_skills(s: &State) -> Vec<Node> {
    use antigravity::skills::Scope;
    let refresh = button("Refresh", "agy_skills_refresh").icon("arrow.clockwise").borderless().help("Look for skills again");
    let mut panes = Vec::new();
    for scope in Scope::ALL {
        let skills: Vec<&antigravity::skills::Skill> = s.agy_skills.iter().filter(|k| k.scope == scope).collect();
        let mut rows: Vec<Node> = skills
            .iter()
            .map(|k| {
                let name = match &k.plugin {
                    Some(plugin) => format!("{} · {plugin}", k.name),
                    None => k.name.clone(),
                };
                let mut info = vec![text(&name).max_lines(1)];
                if !k.description.is_empty() {
                    info.push(text(&k.description).font("caption").foreground("secondary").max_lines(2));
                }
                let path = k.path.to_string_lossy();
                hstack([
                    vstack(info).spacing(2.0).align("leading"),
                    spacer(),
                    button("Open", &format!("open_any:{path}")).borderless().help(&path),
                ])
                .spacing(8.0)
            })
            .collect();
        let footer = match scope {
            Scope::Workspace if s.workspace.is_none() => "Open a folder to see its skills.",
            Scope::Workspace => "In .agents/skills/<name>/SKILL.md, from this folder up to the repository's root. A workspace skill replaces a global one of the same name.",
            Scope::Global => "In ~/.gemini/config/skills and ~/.agents/skills: every workspace gets these.",
            Scope::Plugin => "From the plugins installed with agy plugin install.",
            Scope::BuiltIn => "",
        };
        if rows.is_empty() {
            if scope == Scope::BuiltIn || scope == Scope::Plugin {
                continue;
            }
            rows.push(text("None yet.").font("caption").foreground("secondary"));
        }
        if scope == Scope::Workspace {
            rows.push(hstack([spacer(), refresh.clone()]));
        }
        panes.push(group(&format!("Skills: {}", scope.title()), rows, footer));
    }
    panes
}

fn agy_account(s: &State) -> Node {
    let status = s.engine_status(EngineKind::Antigravity);
    let mut rows = vec![engine_status_row(s, EngineKind::Antigravity)];
    if status.ready && !s.agy_api_key {
        rows.push(hstack([spacer(), button("Sign Out", "agy_sign_out").help("Sign Antigravity out of your Google account")]));
    }
    // The code goes to the running agy: only a conversation on it has one.
    let footer = if s.agy_api_key {
        "Antigravity runs on the Gemini API key below; the Google sign-in isn't used."
    } else if s.agy_sign_in_url.is_some() || s.engine == EngineKind::Antigravity {
        rows.push(hstack([text_field("agy_code", "Code from Google's sign-in page").on_submit("agy_code"), button("Submit", "agy_code")]).spacing(6.0));
        "If Google's sign-in page shows a code, paste it here. Google's terms don't allow a personal Google AI plan in other apps: a Gemini API key is the supported way."
    } else {
        "Signing in happens in an Antigravity conversation. Google's terms don't allow a personal Google AI plan in other apps: a Gemini API key is the supported way."
    };
    rows.extend(outcome_line(&s.settings_message));
    group("Google Account", rows, footer)
}

fn agy_api_key(s: &State) -> Node {
    let rows = if s.agy_api_key {
        vec![row(
            "Gemini API key",
            hstack([label("Saved in the Keychain", "key.fill").foreground("secondary"), button("Remove", "agy_key_remove").help("Use the Google sign-in again")]).spacing(6.0),
        )]
    } else {
        vec![row(
            "Gemini API key",
            hstack([text_field("agy_key", "Paste from Google AI Studio").secure().on_submit("agy_key_save"), button("Save", "agy_key_save")]).spacing(6.0),
        )]
    };
    group(
        "Gemini API Key",
        rows,
        "Billed to the key's Google Cloud project, not your Google AI plan. Kept in the Keychain and given to agy for each conversation only. Get one at aistudio.google.com/apikey.",
    )
}

/// What's left of the quota, per model family, as Antigravity's Settings.
fn agy_usage(s: &State) -> Vec<Node> {
    let refresh = button("Refresh", "agy_usage_refresh").icon("arrow.clockwise").borderless().help("Ask Antigravity for its quota again");
    let mut panes = Vec::new();
    match &s.agy_usage {
        None => panes.push(group("Usage", vec![hstack([progress(None), text("Asking Antigravity…").foreground("secondary"), spacer()]).spacing(6.0)], "")),
        Some(Err(e)) => panes.push(group("Usage", vec![hstack([text(e).foreground("secondary"), spacer(), refresh])], "")),
        Some(Ok(usage)) => {
            let now = antigravity::usage::now();
            let mut groups: Vec<&str> = Vec::new();
            for l in &usage.limits {
                if !groups.contains(&l.group.as_str()) {
                    groups.push(&l.group);
                }
            }
            for (n, name) in groups.iter().enumerate() {
                let rows: Vec<Node> = usage
                    .limits
                    .iter()
                    .filter(|l| l.group == *name)
                    .map(|l| {
                        let detail = l.description(now);
                        let title = if detail.is_empty() { vstack([text(&l.title)]) } else { vstack([text(&l.title), text(&detail).font("caption").foreground("secondary")]) };
                        hstack([title.align("leading"), spacer(), text(&format!("{}%", l.remaining_pct)), progress(Some(f64::from(l.remaining_pct) / 100.0)).width(80.0)]).spacing(8.0)
                    })
                    .collect();
                let mut rows = rows;
                if n == 0 {
                    rows.push(hstack([spacer(), if s.agy_usage_loading { progress(None) } else { refresh.clone() }]));
                }
                panes.push(group(name, rows, ""));
            }
            let credits = usage.credits.as_deref().unwrap_or("—");
            let overages = s.agy_settings.as_ref().is_some_and(|a| a.enable_credit_overages);
            let mut rows = vec![
                row("AI credits remaining", text(credits).foreground("secondary")),
                toggle("agy_credits", "Enable AI credit overages").value(overages).on_change("agy_credits"),
            ];
            if let Some(url) = &usage.upgrade_url {
                rows.push(hstack([spacer(), button("Get More Credits…", &format!("open_url:{url}")).borderless()]));
            }
            panes.push(group(
                "Model Credits",
                rows,
                "When on, Antigravity uses your AI credits once you're out of quota. It always uses the quota first.",
            ));
        }
    }
    panes
}

/// What Antigravity may do without asking, and how it takes messages: the
/// keys of agy's settings.json, which agy in a terminal uses too.
fn agy_permissions(agy: &antigravity::settings::AntigravitySettings) -> Vec<Node> {
    use antigravity::settings::{AGENT_MODES, ARTIFACT_REVIEW, QUEUED_MESSAGES, TOOL_PERMISSIONS};
    vec![
        group(
            "Permissions",
            vec![
                row("Agent mode", picker("agy_agent_mode", "", AGENT_MODES).value(agy.agent_mode.as_str()).on_change("agy_agent_mode")),
                row("Tool permission", picker("agy_tool_permission", "", TOOL_PERMISSIONS).value(agy.tool_permission.as_str()).on_change("agy_tool_permission")),
                row("Plans and artifacts", picker("agy_artifact_review", "", ARTIFACT_REVIEW).value(agy.artifact_review.as_str()).on_change("agy_artifact_review")),
                toggle("agy_non_workspace", "Access files outside the workspace").value(agy.non_workspace_access).on_change("agy_non_workspace"),
                toggle("agy_sandbox", "Run commands in a terminal sandbox").value(agy.terminal_sandbox).on_change("agy_sandbox"),
                row(
                    "GCP project",
                    hstack([text_field("agy_gcp", "Optional, e.g. my-project-id").value(agy.gcp_project_id.as_str()).on_submit("agy_gcp"), button("Save", "agy_gcp")]).spacing(6.0),
                ),
            ],
            "Auto approves edits and safe commands and still asks before irreversible ones. Strict asks before every edit, in any mode. Shared with agy in the terminal; applies from the next message.",
        ),
        group(
            "Input",
            vec![
                row("Messages sent while it works", picker("agy_queued", "", QUEUED_MESSAGES).value(agy.queued_messages.as_str()).picker_style("segmented").on_change("agy_queued")),
                toggle("agy_show_thinking", "Show the model's thinking").value(agy.show_thinking).on_change("agy_show_thinking"),
            ],
            "Queue holds a follow-up until the current turn ends; Send Immediately interrupts the agent with it.",
        ),
    ]
}

/// Settings ▸ its tabs: what every engine shares, then each engine's own.
const SETTINGS_PROVIDERS: &[(&str, &str)] = &[("general", "General"), ("claude", "Claude Code"), ("antigravity", "Antigravity"), ("makelar", "Makelar")];

/// Settings ▸ Claude Code ▸ its panes, as System Settings groups its own:
/// (value, title).
const SETTINGS_PANES: &[(&str, &str)] = &[("general", "Model"), ("permissions", "Permissions"), ("mcp", "MCP"), ("account", "Account")];

/// A grouped box with its title above and its explanation under it (the
/// renderer's native section).
fn group(title: &str, rows: Vec<Node>, footer: &str) -> Node {
    let node = section(title, rows);
    if footer.is_empty() { node } else { node.footer(footer) }
}

/// A labeled row: the label leading, its control trailing.
fn row(title: &str, control: Node) -> Node {
    hstack([text(title), spacer(), control]).spacing(8.0)
}

fn settings_head() -> Node {
    let title = label("Settings", "gearshape").font("headline");
    let back_btn = button("Done", "toggle_settings").icon("chevron.left").borderless().help("Return to conversation");
    hstack([back_btn, spacer(), title, spacer()]).spacing(8.0).padding(8.0)
}

pub(crate) fn settings_view(s: &State) -> Node {
    let provider = SETTINGS_PROVIDERS.iter().map(|(v, _)| *v).find(|v| *v == s.settings_provider).unwrap_or("general");
    let providers = picker("settings_provider", "", SETTINGS_PROVIDERS)
        .picker_style("segmented")
        .value(provider)
        .on_change("settings_provider")
        .help("Settings shared by every engine, and each engine's own");
    let mut top = vec![settings_head(), hstack([providers]).padding(8.0)];
    let groups = match provider {
        "claude" if s.engine != EngineKind::Claude => vec![claude_elsewhere(s)],
        "claude" => {
            let pane = SETTINGS_PANES.iter().map(|(v, _)| *v).find(|v| *v == s.settings_pane).unwrap_or("general");
            let panes = picker("settings_pane", "", SETTINGS_PANES).picker_style("segmented").value(pane).on_change("settings_pane").help("Claude Code's settings");
            top.push(hstack([panes]).padding(8.0));
            match pane {
                "permissions" => permissions_pane(s),
                "mcp" => mcp_pane(s),
                "account" => account_pane(s),
                _ => claude_model_pane(s),
            }
        }
        "antigravity" => antigravity_pane(s),
        "makelar" => makelar_pane(s),
        _ => general_pane(s),
    };
    top.push(divider());
    top.push(form(groups));
    vstack(top).spacing(0.0)
}

/// Settings ▸ General: what every engine shares.
fn general_pane(s: &State) -> Vec<Node> {
    vec![engine_section(s), context_tip_group(s), settings_files_group(s)]
}

/// The "nearly full" suggestion above the input: from what percent, or never.
pub(crate) const CONTEXT_TIP_AT: &[(&str, &str)] = &[("0", "Never"), ("60", "60%"), ("70", "70%"), ("80", "80%"), ("90", "90%")];

fn context_tip_group(s: &State) -> Node {
    let at = match s.context_tip_at {
        Some(p) => p.to_string(),
        None => format!("{:.0}", CONTEXT_FULL * 100.0),
    };
    group(
        "Conversations",
        vec![row("Suggest a fresh start at", picker("context_tip_at", "", CONTEXT_TIP_AT).value(at.as_str()).on_change("context_tip_at"))],
        "Every message resends the whole conversation, so a long one costs more each time. Once it fills this much of the model's context window, \
         a note above the input offers to compact it or start a new conversation.",
    )
}

/// Settings ▸ Claude Code, shown from another engine's conversation: its
/// model, permissions and MCP servers belong to a Claude Code session.
fn claude_elsewhere(s: &State) -> Node {
    group(
        "Claude Code",
        vec![
            engine_status_row(s, EngineKind::Claude),
            hstack([button("New Claude Code Conversation", "engine:claude").icon("plus.bubble"), spacer()]),
        ],
        &format!("This conversation runs on {}. Claude Code's model, permissions, MCP servers and account are set from a Claude Code conversation.", s.engine.label()),
    )
}

/// Settings ▸ Claude Code ▸ Model: the model and the code graph.
fn claude_model_pane(s: &State) -> Vec<Node> {
    let mut groups = vec![group("Model & Reasoning", vec![row("Model and effort", model_menu(s))], "A change applies from the next message; the conversation goes on.")];

    let graph_status = if let Some(ref st) = s.graph_status {
        st.as_str()
    } else if !s.graph_available {
        "code-review-graph CLI not found"
    } else {
        "Ready to build"
    };
    let off = !s.graph_available || s.workspace.is_none();
    let graph_btns = if s.graph_building {
        vec![progress(None), text("Building…").font("caption").foreground("secondary"), spacer()]
    } else {
        vec![
            button("Build Graph", "build_graph").icon("network").prominent().disabled(off),
            button("Update", "update_graph").icon("arrow.triangle.2.circlepath").disabled(off),
            spacer(),
            button("Register MCP", "register_graph_mcp").icon("link").borderless().disabled(off),
        ]
    };
    groups.push(group(
        "Code Review Graph",
        vec![
            label(graph_status, if s.graph_available { "network" } else { "exclamationmark.triangle" }).font("callout").foreground(if s.graph_available { "primary" } else { "secondary" }),
            hstack(graph_btns).spacing(8.0),
        ],
        "A knowledge graph (.code-review-graph) of functions, dependencies and tests, so Claude Code finds its way with fewer tokens.",
    ));
    groups
}

/// Permissions: the mode, the rules, the sandbox.
fn permissions_pane(s: &State) -> Vec<Node> {
    let mode_footer = if s.allow_bypass {
        "Each conversation keeps the mode it was last in. makelarCode.claude.initialPermissionMode sets the mode a new one starts in."
    } else {
        "Each conversation keeps the mode it was last in. makelarCode.claude.initialPermissionMode sets the mode a new one starts in; \
         makelarCode.claude.allowDangerouslySkipPermissions adds Bypass permissions."
    };
    let mut groups = vec![group("Permission Mode", vec![row("Mode", mode_menu(s))], mode_footer), rules_section(s)];
    groups.extend(sandbox_group(s));
    groups
}

/// MCP: the servers, then adding one.
fn mcp_pane(s: &State) -> Vec<Node> {
    let footer = if s.mcp_live {
        "Tools and data sources Claude Code connects to, with their status."
    } else {
        "From your configuration. Status appears once Claude Code reports it."
    };
    let import_bar = hstack([
        button("Import from Cursor / Codex / Grok / Antigravity", "mcp_import_agents")
            .icon("square.and.arrow.down")
            .chip()
            .help("Scan other local coding agents' MCP configs and import missing servers (I2)"),
        spacer(),
    ]);
    vec![group("MCP Servers", mcp_section(s), footer), import_bar, mcp_add_form(s)]
}

/// Account: the Anthropic account, the plan, and what comes with it.
fn account_pane(s: &State) -> Vec<Node> {
    let mut groups = vec![auth_group(s), plan_group(s)];
    groups.extend(fast_mode_group(s));
    groups.push(remote_group(s));
    groups.extend(chrome_group(s));
    groups.push(design_group(s));
    groups.extend(status_group(s));
    groups
}

fn auth_group(s: &State) -> Node {
    let badge = if s.auth_status.logged_in {
        label(&s.auth_status.display_identity(), "checkmark.circle.fill").foreground("green")
    } else {
        label("Not signed in", "xmark.circle").foreground("secondary")
    };
    let mut btns = Vec::new();
    if s.auth_status.logged_in {
        btns.push(button("Check Again", "refresh_auth").icon("arrow.clockwise").borderless());
        btns.push(spacer());
        btns.push(button("Sign Out", "auth_logout").icon("rectangle.portrait.and.arrow.right").help("Sign out of your Anthropic account"));
    } else {
        btns.push(button("Sign In in Terminal…", "auth_login_claudeai").prominent().help("Runs Claude Code's own `claude auth login` in Terminal"));
        btns.push(button("Console…", "auth_login_console").help("Runs `claude auth login --console` in Terminal"));
        btns.push(spacer());
        btns.push(button("Check Again", "refresh_auth").icon("arrow.clockwise").borderless());
    }
    let mut rows = vec![row("Account", badge), hstack(btns).spacing(8.0)];
    if !s.auth_status.logged_in {
        rows.push(text("Signing in opens Terminal: Claude Code signs you in itself, and Makelar never sees your sign-in.").font("caption").foreground("secondary"));
    }
    rows.extend(outcome_line(&s.settings_message));
    group("Anthropic Account", rows, "")
}

fn plan_group(s: &State) -> Node {
    let q = &s.quota;
    let window = |used: Option<u8>, left: Option<u8>| match (used, left) {
        (Some(u), Some(r)) => format!("{u}% used, {r}% left"),
        (_, Some(r)) => format!("{r}% left"),
        _ => "—".to_string(),
    };
    let refresh = if s.refreshing_usage {
        hstack([progress(None), text("Refreshing…").font("caption").foreground("secondary")]).spacing(6.0)
    } else {
        button("Refresh", "refresh_usage").icon("arrow.clockwise").borderless().help("Read the plan, its limits and the usage again")
    };
    group(
        "Plan & Usage",
        vec![
            row("Plan", text(&q.plan_name).foreground("accent")),
            row("5-hour limit", text(&window(q.five_hour.used_pct, q.five_hour.remaining_pct)).foreground("secondary")),
            row("Weekly limit", text(&window(q.weekly.used_pct, q.weekly.remaining_pct)).foreground("secondary")),
            hstack([button("Usage Details…", "toggle_usage").icon("chart.bar.fill"), spacer(), refresh]).spacing(8.0),
        ],
        &[q.extra_usage_disclaimer.as_str(), q.last_refreshed.as_str()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · "),
    )
}


/// A line saying how the last change went.
pub(crate) fn outcome_line(message: &Option<(String, bool)>) -> Option<Node> {
    let (text_, is_error) = message.as_ref()?;
    Some(if *is_error {
        label(text_, "exclamationmark.triangle.fill").font("caption").foreground("red")
    } else {
        label(text_, "checkmark.circle").font("caption").foreground("secondary")
    })
}

/// Claude Code's permission rules, by kind, each removable when it lives in
/// a settings file; then a form to add some.
fn rules_section(s: &State) -> Node {
    use crate::permissions::{BEHAVIORS, DESTINATIONS};
    let refresh = button("Refresh", "rules_refresh")
        .icon("arrow.clockwise")
        .icon_only()
        .borderless()
        .help("Read the rules again")
        .disabled(s.rules_loading || claude_unavailable(s).is_some());
    let mut rows = vec![hstack([
        text("Matching tool calls are allowed, asked about or blocked without a prompt. Always Allow adds rules here.").font("caption").foreground("secondary"),
        spacer(),
        refresh,
    ])];
    rows.extend(outcome_line(&s.rules_message));
    match &s.rules {
        None if s.rules_loading => rows.push(hstack([progress(None), text("Reading the rules…").font("caption").foreground("secondary")]).spacing(6.0)),
        None => rows.push(text("Claude Code lists the rules once it's running.").font("caption").foreground("tertiary")),
        Some(rules) if rules.is_empty() => rows.push(text("No rules yet.").font("caption").foreground("tertiary")),
        Some(rules) => {
            for (behavior, title) in BEHAVIORS {
                let group: Vec<Node> = rules
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.behavior == *behavior)
                    .map(|(n, r)| {
                        let detail = if r.description.is_empty() {
                            r.source_label().to_string()
                        } else {
                            format!("{} · {}", r.description, r.source_label())
                        };
                        let mut row = vec![
                            vstack([text(&r.rule).font("code").selectable(), text(&detail).font("caption").foreground("secondary")])
                                .spacing(2.0)
                                .align("leading"),
                            spacer(),
                        ];
                        if r.editable {
                            row.push(
                                button("Remove", &format!("rule_remove:{n}"))
                                    .icon("trash")
                                    .icon_only()
                                    .borderless()
                                    .help("Remove this rule")
                                    .disabled(s.rules_loading),
                            );
                        }
                        hstack(row).spacing(8.0)
                    })
                    .collect();
                if !group.is_empty() {
                    rows.push(text(title).font("subheadline"));
                    rows.extend(group);
                }
            }
        }
    }
    let add = vstack([
        text_field("rule_text", "Rule, e.g. Bash(npm test:*) or WebFetch(domain:docs.rs)").on_submit("rule_add"),
        hstack([
            picker("rule_behavior", "Kind", BEHAVIORS),
            picker("rule_destination", "Save in", DESTINATIONS),
            spacer(),
            button("Add Rule", "rule_add").icon("plus").disabled(s.rules_loading || claude_unavailable(s).is_some()),
        ])
        .spacing(8.0),
    ])
    .spacing(8.0)
    .padding(10.0)
    .background("fill")
    .corner_radius(8.0)
    .bordered();
    rows.push(add);
    group("Permission Rules", rows, "")
}

/// Fast mode, the sandbox, Claude in Chrome, Remote Control, Claude
/// Design, `/status`, and a check of the settings files.
fn fast_mode_group(s: &State) -> Option<Node> {
    let (state, reason) = s.fast_mode.as_ref()?;
    let on = state == "on";
    let why = match reason.as_deref() {
        Some("extra_usage_disabled") => Some("Needs extra usage turned on for your account."),
        Some(_) => Some("Not available for this account or model."),
        None => None,
    };
    let mut rows = vec![row(if on { "On" } else { "Off" }, button(if on { "Turn Off" } else { "Turn On" }, "fast_mode").disabled(!on && why.is_some()))];
    if let Some(why) = why.filter(|_| !on) {
        rows.push(text(why).font("caption").foreground("secondary"));
    }
    Some(group("Fast Mode", rows, "Faster replies from the same model, billed as extra usage."))
}

fn sandbox_group(s: &State) -> Option<Node> {
    let sb = s.sandbox.as_ref()?;
    let mut rows = Vec::new();
    if !sb.supported {
        rows.push(text("Not available on this Mac.").font("caption").foreground("secondary"));
    } else if sb.locked {
        rows.push(label("Set by your organization's settings.", "lock").font("caption").foreground("secondary"));
    } else {
        let current = crate::extras::SANDBOX_MODES.iter().find(|(m, _)| *m == sb.mode).map_or(sb.mode.as_str(), |(_, l)| l);
        rows.push(row("Mode", menu(current, crate::extras::SANDBOX_MODES.iter().map(|(m, l)| button(l, &format!("sandbox_set:{m}")).checked(*m == sb.mode))).help("Sandbox mode")));
        rows.push(hstack([
            text(if sb.unsandboxed_fallback { "Commands that can't run sandboxed may run outside it, asking first." } else { "Commands that can't run sandboxed don't run." }).font("caption"),
            spacer(),
            button(if sb.unsandboxed_fallback { "Don't Allow" } else { "Allow" }, "sandbox_fallback").borderless(),
        ]));
        if !sb.excluded.is_empty() {
            rows.push(text(&format!("Always outside the sandbox: {}", sb.excluded.join(", "))).font("caption").foreground("secondary"));
        }
        rows.push(hstack([text_field("sandbox_command", "Command to run outside the sandbox, e.g. docker").on_submit("sandbox_exclude"), button("Add", "sandbox_exclude")]).spacing(6.0));
    }
    rows.extend(sb.problems.iter().map(|p| label(p, "exclamationmark.triangle").font("caption").foreground("orange")));
    Some(group("Sandbox", rows, "Runs Bash commands with limited file and network access."))
}

fn chrome_group(s: &State) -> Option<Node> {
    let c = s.chrome.as_ref()?;
    let state = match (c.allowed, c.installed, c.connected) {
        (false, ..) => "Not available for this account.",
        (true, false, _) => "The Chrome extension isn't installed.",
        (true, true, false) => "Installed, not connected.",
        (true, true, true) => "Connected.",
    };
    let mut buttons = Vec::new();
    if c.allowed && !c.installed {
        buttons.push(button("Install Extension", &format!("open_url:{}", c.install_url)).icon("arrow.up.right.square"));
    }
    if c.installed && !c.connected && c.reconnect_url.starts_with("https://") {
        buttons.push(button("Reconnect", &format!("open_url:{}", c.reconnect_url)));
    }
    if c.allowed {
        buttons.push(button(if c.enabled_by_default { "Don't Use by Default" } else { "Use by Default" }, "chrome_default"));
    }
    buttons.push(spacer());
    Some(group("Claude in Chrome", vec![row("Status", text(state).foreground("secondary")), hstack(buttons).spacing(8.0)], "Lets Claude browse and test pages in your Chrome."))
}

fn remote_group(s: &State) -> Node {
    let rows = match &s.remote_url {
        Some(url) => vec![row("On", hstack([button("Open", &format!("open_url:{url}")).icon("arrow.up.right.square"), button("Stop", "remote_toggle")]).spacing(8.0))],
        None => vec![row("Off", button("Start", "remote_toggle").disabled(!s.remote_available))],
    };
    group("Remote Control", rows, "Continue this conversation from claude.ai or the Claude app while it runs here.")
}

fn design_group(s: &State) -> Node {
    let rows = match (s.design_signed_in, &s.design_url) {
        (_, Some(url)) => vec![
            text("Finish signing in in your browser; paste a code if the page shows one.").font("caption").foreground("secondary"),
            hstack([text_field("design_code", "Code").on_submit("design_code"), button("Submit", "design_code"), button("Open Page Again", &format!("open_url:{url}")).borderless()]).spacing(6.0),
        ],
        (Some(true), None) => vec![row("Account", label("Signed in", "checkmark.circle").foreground("secondary"))],
        (_, None) => vec![row("Account", button("Sign In", "design_sign_in"))],
    };
    group("Claude Design", rows, "Sign in to use Claude Design from Claude Code.")
}

/// `/status`.
fn status_group(s: &State) -> Option<Node> {
    let sections = s.status_rows.as_ref()?;
    let mut rows = Vec::new();
    for (title, lines) in sections {
        rows.push(text(title).font("subheadline"));
        rows.extend(lines.iter().map(|(k, v)| hstack([text(k).font("caption").foreground("secondary"), spacer(), text(v).font("caption").selectable().max_lines(2)]).spacing(8.0)));
    }
    Some(group("Status", rows, ""))
}

/// The settings files: open them, check them.
fn settings_files_group(s: &State) -> Node {
    let mut rows = vec![hstack([
        button("Workspace settings.json", "open_settings_json").icon("doc.text").help("Open .korupsi/settings.json in the editor"),
        button("User settings.json", "open_user_settings_json").icon("person.crop.circle").help("Open your settings.json in the editor"),
        spacer(),
        button("Check", "check_settings").help("Check Claude Code's settings.json files for mistakes"),
    ])
    .spacing(8.0)];
    if let Some(report) = &s.settings_check {
        if report.is_empty() {
            rows.push(text("No settings files yet.").font("caption").foreground("secondary"));
        }
        for (label_text, path, problems) in report {
            let open = button("Open", &format!("open_any:{path}")).borderless();
            if problems.is_empty() {
                rows.push(hstack([label(&format!("{label_text}: fine"), "checkmark.circle").font("caption"), spacer(), open]));
            } else {
                rows.push(hstack([label(&format!("{label_text}: {} problem(s)", problems.len()), "exclamationmark.triangle").font("caption").foreground("orange"), spacer(), open]));
                rows.extend(problems.iter().map(|p| text(p).font("caption").foreground("secondary")));
            }
        }
    }
    group(
        "Settings Files",
        rows,
        "Custom models, API keys and endpoints: makelarCode.claude.selectedModel and makelarCode.claude.environmentVariables. Claude Code's claudeCode.* keys work too.",
    )
}

/// (SF Symbol, color, words) for a server's status.
fn mcp_status(status: &str) -> (&'static str, &'static str, &'static str) {
    match status {
        "connected" => ("circle.fill", "green", "Connected"),
        "failed" => ("exclamationmark.circle.fill", "red", "Failed"),
        "needs-auth" => ("person.crop.circle.badge.exclamationmark", "orange", "Needs sign-in"),
        "pending" => ("circle.dotted", "secondary", "Connecting"),
        "disabled" => ("pause.circle", "secondary", "Disabled"),
        _ => ("circle", "secondary", "Configured"),
    }
}

fn mcp_section(s: &State) -> Vec<Node> {
    let refresh = button("Refresh", "mcp_refresh")
        .icon("arrow.clockwise")
        .icon_only()
        .borderless()
        .help("Ask Claude Code for the servers' status")
        .disabled(s.mcp_loading || claude_unavailable(s).is_some());
    let count = match s.mcp_servers.len() {
        1 => "1 server".to_string(),
        n => format!("{n} servers"),
    };
    let mut nodes = vec![hstack([text(&count).font("caption").foreground("secondary"), spacer(), refresh])];
    nodes.extend(outcome_line(&s.mcp_message));
    if s.mcp_servers.is_empty() {
        let empty = if s.mcp_loading { "Reading the servers…" } else { "No MCP servers configured yet." };
        nodes.push(text(empty).font("caption").foreground("tertiary").padding(4.0));
        return nodes;
    }
    let cards = s.mcp_servers.iter().map(|srv| {
        let (icon, color, words) = mcp_status(&srv.status);
        let mut about = vec![
            hstack([
                text(&srv.name).font("headline"),
                text(&format!("[{}]", srv.scope.to_uppercase())).font("caption").foreground("secondary"),
                text(&srv.transport).font("caption").foreground("tertiary"),
            ])
            .spacing(6.0),
        ];
        let target = srv.target();
        if !target.trim().is_empty() {
            about.push(text(&target).font("caption").foreground("tertiary").max_lines(1));
        }
        let state = if srv.tools > 0 { format!("{words} · {} tools", srv.tools) } else { words.to_string() };
        about.push(text(&state).font("caption").foreground(color));
        if let Some(error) = &srv.error {
            about.push(text(error).font("caption").foreground("red").max_lines(2).selectable());
        }
        let mut actions = Vec::new();
        if s.mcp_live {
            let disabled = srv.status == "disabled";
            actions.push(button(if disabled { "Enable" } else { "Disable" }, &format!("mcp_toggle:{}", srv.name)).icon(if disabled { "play.circle" } else { "pause.circle" }));
            if !disabled {
                actions.push(button("Reconnect", &format!("mcp_reconnect:{}", srv.name)).icon("arrow.clockwise"));
            }
            if srv.remote() {
                actions.push(button("Sign In…", &format!("mcp_auth:{}", srv.name)).icon("person.crop.circle.badge.checkmark"));
                actions.push(button("Sign Out", &format!("mcp_clear_auth:{}", srv.name)).icon("person.crop.circle.badge.xmark"));
            }
        }
        if srv.removable() {
            if !actions.is_empty() {
                actions.push(divider());
            }
            actions.push(button("Remove", &format!("remove_mcp:{}:{}", srv.scope, srv.name)).icon("trash"));
        }
        let mut row = vec![image(icon).foreground(color), vstack(about).spacing(2.0).align("leading"), spacer()];
        if s.mcp_live && srv.status == "needs-auth" && srv.remote() {
            row.push(button("Sign In", &format!("mcp_auth:{}", srv.name)).prominent());
        }
        if !actions.is_empty() {
            row.push(menu("", actions).icon("ellipsis.circle").help("Server actions"));
        }
        hstack(row).spacing(8.0).top_aligned().padding(8.0).background("fill").corner_radius(8.0).bordered()
    });
    nodes.push(vstack(cards).spacing(6.0));
    nodes
}

fn mcp_add_form(s: &State) -> Node {
    let mut rows = vec![
        hstack([
            text_field("mcp_name", "Name (e.g. memory, sentry)"),
            picker("mcp_transport", "Type", &[("stdio", "Command"), ("http", "HTTP"), ("sse", "SSE")]).on_change("mcp_transport"),
        ])
        .spacing(8.0),
    ];
    if s.mcp_transport == "stdio" {
        rows.push(text_field("mcp_cmd", "Command (e.g. npx, uvx)"));
        rows.push(text_field("mcp_args", "Arguments (e.g. -y @modelcontextprotocol/server-memory)"));
    } else {
        rows.push(text_field("mcp_url", "Address (e.g. https://mcp.sentry.dev/mcp)"));
        rows.push(text_field("mcp_headers", "Headers, optional (Authorization: Bearer …; X-Key: …)"));
        rows.push(text("Servers that use OAuth need no headers: add, then choose Sign In.").font("caption").foreground("secondary"));
    }
    rows.push(
        hstack([
            picker("mcp_scope", "Scope", &[("local", "This project, only me"), ("project", "This project, shared (.mcp.json)"), ("user", "All projects")]),
            spacer(),
            button("Add Server", "add_mcp").icon("plus").prominent(),
        ])
        .spacing(8.0),
    );
    group("Add a Server", rows, "A command it starts (stdio), or an address it connects to (HTTP, SSE).")
}

pub(crate) fn format_model_display(id: &str) -> String {
    for &(m_id, label) in MODELS {
        if m_id == id {
            return format!("Claude {label}");
        }
    }
    id.to_string()
}

fn quota_limit_block(limit: &crate::claude::QuotaLimit) -> Node {
    let mut rows = Vec::new();
    if let Some(rem_pct) = limit.remaining_pct {
        let used_pct = limit.used_pct.unwrap_or_else(|| 100u8.saturating_sub(rem_pct));
        let color = if rem_pct == 0 {
            "red"
        } else if rem_pct <= 15 {
            "orange"
        } else {
            "green"
        };
        rows.push(
            hstack([
                text(&limit.title).font("subheadline"),
                spacer(),
                text(&format!("{used_pct}% used · {rem_pct}% remaining"))
                    .font("monospaced")
                    .foreground(color),
            ])
            .spacing(8.0),
        );
        rows.push(progress(Some(f64::from(used_pct) / 100.0)));
        rows.push(text(&limit.description).font("caption").foreground("secondary"));
    } else {
        rows.push(text(&limit.title).font("subheadline"));
        rows.push(text(&limit.description).font("caption").foreground("secondary"));
    }
    vstack(rows).spacing(6.0)
}

fn model_usage_card(stat: &crate::events::ModelUsageStats) -> Node {
    let total = stat.total_tokens();
    let badge_str = if stat.cost_usd > 0.0 {
        format!("{} tok · ${:.4}", tokens(total), stat.cost_usd)
    } else {
        format!("{} tok", tokens(total))
    };
    let mut rows = vec![
        hstack([
            label(&format_model_display(&stat.model), "cpu")
                .font("subheadline")
                .foreground("primary")
                .max_lines(1),
            spacer(),
            text(&badge_str)
                .font("caption")
                .foreground("accent")
                .max_lines(1),
        ])
        .spacing(8.0),
        text(&format!(
            "Input: {} · Output: {} · Cache Read: {} · Cache Write: {}",
            tokens(stat.input_tokens),
            tokens(stat.output_tokens),
            tokens(stat.cache_read_tokens),
            tokens(stat.cache_creation_tokens),
        ))
        .font("caption")
        .foreground("secondary"),
    ];
    if stat.thinking_tokens > 0 || stat.context_window > 0 {
        let mut extra = vec![format!("ID: {}", stat.model)];
        if stat.thinking_tokens > 0 {
            extra.push(format!("Thinking: {}", tokens(stat.thinking_tokens)));
        }
        if stat.context_window > 0 {
            extra.push(format!("Window: {}", tokens(stat.context_window)));
        }
        rows.push(text(&extra.join(" · ")).font("caption").foreground("tertiary"));
    }
    vstack(rows).spacing(4.0)
}

/// Subagents and background commands of this conversation: status, their
/// output, and Stop while they run.
fn tasks_view(s: &State) -> Node {
    let head = hstack([
        button("Done", "toggle_tasks").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label("Background Tasks", "list.bullet.rectangle").font("headline"),
        spacer(),
    ])
    .spacing(8.0)
    .padding(8.0);
    // The folder's dev servers count too, here only.
    let servers: Vec<(String, Option<String>)> = s
        .session_cwd
        .as_deref()
        .or(s.workspace.as_deref())
        .map(|root| korupsi_plugin_sdk::preview::running(std::path::Path::new(root)).into_iter().map(|r| (r.name, r.url)).collect())
        .unwrap_or_default();
    let list = crate::background::entries(s, &servers);
    let mut rows = Vec::new();
    if list.is_empty() {
        rows.push(empty_state("Nothing in the Background", "list.bullet.rectangle", "Subagents, background commands, workflows, swarm workers, dev servers and the side chat show here while they run."));
    }
    let mut finished_shown = false;
    for e in &list {
        if !e.running && !finished_shown {
            finished_shown = true;
            rows.push(text("Finished").font("caption").foreground("secondary"));
        }
        let (icon, color) = match e.status.as_str() {
            "completed" | "done" => ("checkmark.circle.fill", "green"),
            "failed" | "killed" | "stopped" => ("xmark.circle.fill", "red"),
            "paused" => ("pause.circle", "secondary"),
            _ => ("circle.dotted", "accent"),
        };
        let mut line = vec![
            image(icon).foreground(color),
            vstack([text(&e.title).font("headline").max_lines(2), text(&format!("{} · {}", e.kind, e.status)).font("caption").foreground("secondary")])
                .spacing(2.0)
                .align("leading"),
            spacer(),
        ];
        let task = e.task_id.as_deref().and_then(|id| s.tasks.iter().find(|t| t.task_id == id));
        if let Some(t) = task.filter(|t| t.kind != "local_agent") {
            line.push(button("Output", &format!("task_output:{}", t.task_id)).icon("text.alignleft"));
        }
        if let Some(stop) = &e.stop {
            line.push(button(if e.kind == "Goal" { "Pause" } else { "Stop" }, stop).icon("stop.circle"));
        }
        let mut card = vec![hstack(line).spacing(8.0).top_aligned()];
        if let Some(t) = task {
            if let Some((id, out)) = &s.task_output {
                if *id == t.task_id {
                    card.push(code(if out.trim().is_empty() { "(no output yet)" } else { out }));
                }
            }
            let steps = s.subagent_steps.get(&t.tool_use_id).or_else(|| (t.kind == "shell").then(|| s.subagent_steps.get("shell")).flatten());
            if let Some(steps) = steps.filter(|st| !st.is_empty()) {
                card.push(disclosure(&format!("Live output ({})", steps.len()), steps.iter().rev().take(40).rev().map(|l| text(l).font("code").max_lines(2).foreground("secondary"))));
            }
        }
        rows.push(vstack(card).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0).bordered().align("leading"));
    }
    vstack([head, divider(), scroll(rows).spacing(8.0).padding(12.0)]).spacing(0.0)
}

/// What fills the context window, by kind (`get_context_usage`).
fn context_section(s: &State) -> Vec<Node> {
    let Some(ctx) = &s.context_usage else {
        return vec![text("Shown once this conversation has started.").font("caption").foreground("secondary")];
    };
    let mut rows = vec![hstack([
        text(&format!("{} of {} tokens", tokens(ctx.total), tokens(ctx.max))).font("subheadline"),
        spacer(),
        text(&format!("{:.0}%", ctx.total as f64 * 100.0 / ctx.max.max(1) as f64)).font("monospaced"),
    ])];
    if ctx.max > 0 {
        rows.push(progress(Some((ctx.total as f64 / ctx.max as f64).min(1.0))));
    }
    for (name, n, kind) in &ctx.categories {
        let note = match kind.as_str() {
            "deferred" => " (loaded when used)",
            "buffer" => " (kept free for /compact)",
            _ => "",
        };
        rows.push(hstack([text(&format!("{name}{note}")).font("caption").foreground("secondary"), spacer(), text(&tokens(*n)).font("monospaced")]));
    }
    rows
}

pub fn usage_view(s: &State) -> Node {
    let refresh_btn = if s.refreshing_usage {
        button("Refreshing…", "noop").disabled(true).borderless()
    } else {
        button("Refresh", "refresh_usage")
            .icon("arrow.clockwise")
            .borderless()
            .help("Refresh Plan, Rate Limits, and Model Usage")
    };

    let head = hstack([
        button("Done", "toggle_usage")
            .icon("chevron.left")
            .borderless()
            .help("Return to conversation"),
        spacer(),
        label("Usage", "chart.bar").font("headline"),
        spacer(),
        refresh_btn,
    ])
    .spacing(8.0)
    .padding(10.0);

    let q = &s.quota;

    // 1. Plan & Extra Usage Credits
    let extra_status = if q.extra_usage_enabled {
        label("Enabled", "checkmark.circle.fill").font("caption").foreground("green")
    } else {
        label("Disabled", "circle").font("caption").foreground("secondary")
    };
    let plan_section = vec![
        hstack([
            text(&format!("Your Plan: {}", q.plan_name))
                .font("headline")
                .foreground("accent"),
            spacer(),
            text(&q.last_refreshed).font("caption").foreground("secondary"),
        ]),
        text(&q.upgrade_hint).font("caption").foreground("secondary"),
        hstack([
            button("Open Usage Page", "open_url:https://claude.ai/settings/usage").icon("arrow.up.right.square"),
            button("Usage Credits…", "usage_credits").icon("creditcard").help("Claude Code's /usage-credits: set up usage credits, or ask your admin for more when you hit a limit"),
            spacer(),
        ])
        .spacing(8.0),
        if let Some((message, is_error)) = &s.credits_message {
            text(message).font("caption").foreground(if *is_error { "red" } else { "secondary" }).selectable()
        } else {
            spacer()
        },
        divider(),
        hstack([
            text("Extra Usage Credits").font("subheadline"),
            spacer(),
            extra_status,
        ]),
        text(&q.extra_usage_disclaimer).font("caption").foreground("secondary"),
    ];

    // 2. Rate Limits (5-Hour & Weekly)
    let mut rate_limit_section = vec![
        quota_limit_block(&q.weekly),
        divider(),
        quota_limit_block(&q.five_hour),
    ];
    if !q.weekly_breakdown.is_empty() {
        rate_limit_section.push(divider());
        rate_limit_section.push(text("7-Day Usage Breakdown by Product").font("subheadline"));
        for (prod, pct) in &q.weekly_breakdown {
            rate_limit_section.push(
                hstack([
                    text(prod).font("caption").foreground("secondary"),
                    spacer(),
                    text(&format!("{pct}%")).font("monospaced").foreground("primary"),
                ]),
            );
        }
    }

    // 3. Current Conversation Model Usage
    let mut session_models_section = Vec::new();
    let active_model = if !s.model.is_empty() {
        s.model.as_str()
    } else if let Some(ref custom) = s.custom_model {
        custom.as_str()
    } else {
        s.chosen_model.as_str()
    };
    session_models_section.push(
        hstack([
            text(&format!("Active: {}", format_model_display(active_model))).font("subheadline").max_lines(1),
            spacer(),
            if s.total_cost_usd > 0.0 {
                text(&format!("Cost: ${:.4}", s.total_cost_usd)).font("caption").foreground("accent").max_lines(1)
            } else {
                text(&format!("Context: {} tok", tokens(s.context_tokens))).font("caption").foreground("secondary").max_lines(1)
            },
        ]),
    );
    if s.session_model_usage.is_empty() {
        session_models_section.push(
            text("No model calls recorded in this conversation yet. Send a message to see live per-model token and cost usage.")
                .font("caption")
                .foreground("secondary"),
        );
    } else {
        for stat in &s.session_model_usage {
            session_models_section.push(divider());
            session_models_section.push(model_usage_card(stat));
        }
    }

    // 4. Workspace Model Usage (All Conversations)
    let mut workspace_models_section = Vec::new();
    if s.workspace_model_usage.is_empty() {
        workspace_models_section.push(
            text("No historical model usage found for this workspace yet.")
                .font("caption")
                .foreground("secondary"),
        );
    } else {
        let total_ws_tokens: u64 = s.workspace_model_usage.iter().map(|m| m.total_tokens()).sum();
        let total_ws_cost: f64 = s.workspace_model_usage.iter().map(|m| m.cost_usd).sum();
        workspace_models_section.push(
            hstack([
                text(&format!("{} models across workspace", s.workspace_model_usage.len()))
                    .font("caption")
                    .foreground("secondary")
                    .max_lines(1),
                spacer(),
                text(&format!("{} tok · ${:.4}", tokens(total_ws_tokens), total_ws_cost))
                    .font("caption")
                    .foreground("secondary")
                    .max_lines(1),
            ]),
        );
        for stat in &s.workspace_model_usage {
            workspace_models_section.push(divider());
            workspace_models_section.push(model_usage_card(stat));
        }
    }

    vstack([
        head,
        divider(),
        form([
            section("All Engines", dashboard_section(s)),
            section("Quotas", quota_section(s)),
            section("Context Window (This Conversation)", context_section(s)),
            section("Plan & Credits", plan_section),
            section("Claude Rate Limits", rate_limit_section),
            section("Model Usage (This Conversation)", session_models_section),
            section("Workspace Model Usage (All Sessions)", workspace_models_section),
        ]),
    ])
    .spacing(0.0)
}

/// Every engine's recorded turns: totals per span, cost per
/// day, and the costliest engines and models over the chosen span.
fn dashboard_section(s: &State) -> Vec<Node> {
    use crate::meter::{dashboard, sparkline, DASHBOARD_PERIODS};
    let Some(dir) = s.data_dir.as_deref() else { return vec![text("No data folder.").font("caption").foreground("secondary")] };
    let span = if s.usage_span == 0 { 30 } else { s.usage_span };
    let now = crate::session_meta::now();
    let d = dashboard(std::path::Path::new(dir), None, now, span);
    let money = |c: f64| if c >= 0.01 || c == 0.0 { format!("${c:.2}") } else { format!("${c:.4}") };
    let mut rows = vec![hstack(
        DASHBOARD_PERIODS
            .iter()
            .map(|(label, days)| button(label, &format!("usage_span:{days}")).checked(*days == span).borderless())
            .chain([spacer()]),
    )
    .spacing(4.0)];
    for (label, t) in &d.periods {
        let hit = t.cache_hit().map(|h| format!(" · {h}% cached")).unwrap_or_default();
        rows.push(hstack([
            text(label).font("caption").foreground("secondary"),
            spacer(),
            text(&format!("{} turns · {} tok{hit} · {}", t.turns, tokens(t.tokens()), money(t.cost_usd))).font("monospaced").max_lines(1),
        ]));
    }
    let per_day: Vec<u64> = d.days.iter().map(|(_, t)| (t.cost_usd * 10_000.0) as u64 + if t.cost_usd == 0.0 { t.tokens() / 1000 } else { 0 }).collect();
    if per_day.iter().any(|v| *v > 0) {
        rows.push(divider());
        rows.push(hstack([text(&format!("Last {} days", d.days.len())).font("caption").foreground("secondary"), spacer(), text(&sparkline(&per_day)).font("monospaced")]));
    }
    if d.engines.is_empty() {
        rows.push(text("No turns recorded in this span yet.").font("caption").foreground("secondary"));
        return rows;
    }
    rows.push(divider());
    for (engine, t) in &d.engines {
        let name = crate::agent::kind::EngineKind::from_id(engine).map(|k| k.label().to_string()).unwrap_or_else(|| engine.clone());
        rows.push(hstack([text(&name).font("callout"), spacer(), text(&format!("{} tok · {}", tokens(t.tokens()), money(t.cost_usd))).font("monospaced").foreground("secondary")]));
    }
    rows.push(divider());
    for (model, t) in d.models.iter().take(6) {
        rows.push(hstack([text(&format_model_display(model)).font("caption").max_lines(1), spacer(), text(&format!("{} turns · {}", t.turns, money(t.cost_usd))).font("caption").foreground("secondary")]));
    }
    rows
}

/// What's left of each engine's limits that's known.
fn quota_section(s: &State) -> Vec<Node> {
    let mut rows: Vec<Node> = quota_lines(s)
        .into_iter()
        .map(|(name, left)| hstack([text(&name).font("callout"), spacer(), text(&left).font("monospaced").foreground("secondary")]))
        .collect();
    if rows.is_empty() {
        rows.push(text(NO_QUOTAS).font("caption").foreground("secondary"));
    }
    rows.push(hstack([spacer(), button("Refresh Antigravity", "agy_usage_refresh").borderless()]));
    rows
}

const NO_QUOTAS: &str = "No engine has reported its limits yet: Refresh, open Settings ▸ Antigravity, or use Codex once.";

/// Each engine's limit that's known, and what's left of it ("62% left").
pub fn quota_lines(s: &State) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let q = &s.quota;
    for (name, limit) in [("Claude · 5 hours", &q.five_hour), ("Claude · week", &q.weekly)] {
        if let Some(left) = limit.remaining_pct {
            rows.push((name.to_string(), format!("{left}% left")));
        }
    }
    let asked = s.engine_limits.as_deref().unwrap_or_default();
    if !asked.iter().any(|e| e.engine == "Codex") {
        for l in crate::meter::codex_limits() {
            rows.push((format!("Codex · {}", l.name), format!("{}% left", l.left)));
        }
    }
    for e in asked {
        for l in &e.lines {
            let left = l.used.map(|u| format!("{}% left", 100 - u)).unwrap_or_else(|| l.badge.clone());
            rows.push((format!("{} · {}", e.engine, l.title), left));
        }
    }
    if let Some(Ok(agy)) = &s.agy_usage {
        for l in &agy.limits {
            rows.push((format!("Antigravity · {}", l.group), format!("{}% left", l.remaining_pct)));
        }
        if let Some(c) = &agy.credits {
            rows.push(("Antigravity · credits".to_string(), c.clone()));
        }
    }
    rows
}

pub fn agent_map_modal(s: &State) -> Node {
    let count = s.subagents.len();
    let title = label("Agent map", "network").font("headline");
    let subtitle = text(&format!("{} agents · click an agent for details", count + 1))
        .font("caption")
        .foreground("secondary");
    let close_btn = button("Close", "close_agent_map")
        .icon("xmark")
        .borderless()
        .help("Close agent map");

    let header_bar = hstack([
        vstack([title, subtitle]).spacing(2.0),
        spacer(),
        close_btn,
    ])
    .padding(12.0);

    // Root coordinator card (Left side)
    let root_model = if s.model.is_empty() { s.engine.label() } else { &s.model };
    let root_toks = tokens(s.context_tokens);
    let root_title = text(&s.conversation_title()).font("headline").max_lines(1);
    let root_sub = text(&format!("{root_model} · {root_toks} tokens"))
        .font("caption")
        .foreground("secondary");
    let is_root_selected = s.selected_agent_id.as_deref() == Some("root");

    let root_card = vstack([
        hstack([
            label("Coordinator", "sparkles").font("caption").foreground("accent"),
            spacer(),
            button("Inspect", "select_agent:root").borderless().icon("info.circle"),
        ]),
        root_title,
        root_sub,
    ])
    .spacing(4.0)
    .padding(12.0)
    .background(if is_root_selected { "secondary" } else { "fill" })
    .corner_radius(10.0)
    .bordered();

    // Subagent cards stack (Right side)
    let mut subagent_cards = Vec::new();
    if s.subagents.is_empty() {
        subagent_cards.push(
            vstack([
                text("No subagents active in this conversation").font("subheadline").foreground("secondary"),
                text("When the agent hands work to subagents (its Task or Agent tool), they will be mapped here.")
                    .font("caption")
                    .foreground("tertiary"),
            ])
            .spacing(4.0)
            .padding(14.0)
            .background("fill")
            .corner_radius(8.0)
            .bordered(),
        );
    } else {
        for (idx, subagent) in s.subagents.iter().enumerate() {
            let is_selected = s.selected_agent_id.as_deref() == Some(&subagent.id);
            let is_last = idx == s.subagents.len() - 1;
            let branch = if is_last { "└─ " } else { "├─ " };

            let (status_text, dot_icon, color) = match subagent.status {
                SubagentStatus::Running => ("Running", "circle.fill", "accent"),
                SubagentStatus::Success => ("Completed", "checkmark.circle.fill", "green"),
                SubagentStatus::Failed => ("Failed", "xmark.circle.fill", "red"),
            };

            let duration_str = subagent
                .duration_secs
                .map(|d| {
                    if d < 60.0 {
                        format!("{:.0}s", d)
                    } else {
                        format!("{:.0}m {:.0}s", d / 60.0, d % 60.0)
                    }
                })
                .unwrap_or_else(|| "active".to_string());
            let toks = tokens(subagent.tokens);
            let meta_text = format!("{status_text} · {duration_str} · {toks} tokens");

            let card = hstack([
                text(branch).font("code").foreground("tertiary"),
                label("", dot_icon).foreground(color),
                vstack([
                    text(&subagent.name).font("headline").max_lines(1),
                    text(&meta_text).font("caption").foreground("secondary"),
                ])
                .spacing(2.0),
                spacer(),
                button("Inspect", &format!("select_agent:{}", subagent.id))
                    .icon("arrow.right.circle")
                    .borderless(),
            ])
            .spacing(8.0)
            .padding(10.0)
            .background(if is_selected { "secondary" } else { "fill" })
            .corner_radius(8.0)
            .bordered();

            subagent_cards.push(card);
        }
    }

    // Branching Tree View
    let tree_section = hstack([
        vstack([root_card, spacer()]).spacing(8.0),
        text("──►").font("code").foreground("tertiary").padding(12.0),
        scroll(subagent_cards).spacing(8.0),
    ])
    .spacing(8.0)
    .padding(12.0);

    // Inspector Panel
    let mut modal_children = vec![header_bar, divider(), tree_section];

    if let Some(selected_id) = &s.selected_agent_id {
        modal_children.push(divider());
        if selected_id == "root" {
            let root_inspect = vstack([
                hstack([
                    label("Coordinator Session Details", "sparkles").font("headline"),
                    spacer(),
                    button("Close Details", "deselect_agent").icon("xmark.circle").borderless(),
                ]),
                text(&format!("Conversation: {}", s.conversation_title())).font("body"),
                text(&format!("Model: {} · Context Tokens: {}", root_model, root_toks))
                    .font("caption")
                    .foreground("secondary"),
                text(&format!("Total Subagents Dispatched: {}", count))
                    .font("caption")
                    .foreground("secondary"),
            ])
            .spacing(8.0)
            .padding(12.0)
            .background("fill")
            .corner_radius(8.0)
            .bordered();
            modal_children.push(root_inspect);
        } else if let Some(agent) = s.subagents.iter().find(|a| &a.id == selected_id) {
            let status_badge = match agent.status {
                SubagentStatus::Running => label("Running", "circle.fill").foreground("accent"),
                SubagentStatus::Success => label("Completed", "checkmark.circle.fill").foreground("green"),
                SubagentStatus::Failed => label("Failed", "xmark.circle.fill").foreground("red"),
            };
            let mut details = vec![
                hstack([
                    label(&agent.name, "person.2.fill").font("headline"),
                    spacer(),
                    status_badge,
                    button("Close Details", "deselect_agent").icon("xmark.circle").borderless(),
                ]),
                text("Task Description / Prompt:").font("caption").foreground("secondary"),
                text(&agent.prompt)
                    .font("body")
                    .selectable()
                    .padding(8.0)
                    .background("secondary")
                    .corner_radius(6.0),
            ];
            if let Some(out) = &agent.output {
                details.push(text("Result / Output:").font("caption").foreground("secondary"));
                details.push(
                    text(out)
                        .font("code")
                        .selectable()
                        .max_lines(16)
                        .padding(8.0)
                        .background("secondary")
                        .corner_radius(6.0),
                );
            }
            let agent_inspect = vstack(details)
                .spacing(8.0)
                .padding(12.0)
                .background("fill")
                .corner_radius(8.0)
                .bordered();
            modal_children.push(agent_inspect);
        }
    }

    vstack(modal_children).spacing(0.0)
}

#[cfg(test)]
mod tests {

    use crate::state::{CHAT_PAGE, CHAT_WINDOW};

    #[test]
    fn sessions_value_lists_the_unarchived_conversations() {
        let mut s = State::default();
        s.session_id = Some("b".into());
        s.running = true;
        let sess = |id: &str, title: &str| crate::history::SessionSummary {
            id: id.into(), title: title.into(), timestamp: 5, message_count: 2, path: std::path::PathBuf::new(), renamed: false, worktree: None, engine: crate::agent::kind::EngineKind::Claude,
        };
        s.sessions = vec![sess("a", ""), sess("b", "Fix the bug"), sess("c", "Old spike")];
        s.meta.archive("c");
        let value = sessions_value(&s, &[]);
        assert_eq!(value["current"], "b");
        assert_eq!(value["running"], true);
        assert_eq!(value["sessions"].as_array().map(Vec::len), Some(2));
        assert_eq!(value["sessions"][0]["title"], "Untitled conversation");
        assert_eq!(value["sessions"][1]["id"], "b");
        assert_eq!(value["sessions"][1]["messages"], 2);
        s.custom_title = Some("Renamed".into());
        assert_eq!(sessions_value(&s, &[])["sessions"][1]["title"], "Renamed");
        assert_eq!(value["sessions"][1].get("unread"), None, "an older Vibe gets the rows it knows");
    }

    #[test]
    fn a_host_drawing_the_chrome_gets_each_conversations_state() {
        let mut s = State::default();
        s.host_chrome = true;
        let sess = |id: &str, worktree: Option<&str>| crate::history::SessionSummary {
            id: id.into(), title: id.into(), timestamp: 5, message_count: 2, path: std::path::PathBuf::new(), renamed: false,
            worktree: worktree.map(String::from), engine: crate::agent::kind::EngineKind::Claude,
        };
        s.sessions = vec![sess("a", None), sess("b", Some("/ws/.claude/worktrees/login")), sess("c", None)];
        s.meta.archive("c");
        s.meta.unread.insert("a".into());
        s.meta.set_group("a", Some("Auth"));
        s.meta.set_group("b", Some("Auth"));
        let tabs = [TabInfo { title: "b".into(), running: true, session: Some("b".into()), ..Default::default() }];
        let value = sessions_value(&s, &tabs);
        let rows = value["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "archived ones too, for the Archived filter");
        assert_eq!((rows[0]["unread"].clone(), rows[0]["tab"].clone(), rows[0]["group"].clone()), (json!(true), Value::Null, json!("Auth")));
        assert_eq!((rows[1]["tab"].clone(), rows[1]["running"].clone(), rows[1]["worktree"].clone()), (json!(0), json!(true), json!("login")));
        assert_eq!(rows[2]["archived"], true);
        assert_eq!(value["groups"], json!([{ "name": "Auth", "count": 2, "color": "", "icon": "", "tint": false }]));
    }

    #[test]
    fn worktrees_value_joins_git_with_the_conversations() {
        let mut s = State::default();
        let dir = "/ws/.claude/worktrees/login";
        s.worktrees = vec![crate::worktree::Status {
            name: "login".into(), dir: dir.into(), branch: Some("worktree-login".into()), base: Some("auth".into()), ahead: 3, changes: 0, merged: false, pr_merged: false,
        }];
        let sess = |id: &str, timestamp: u64| crate::history::SessionSummary {
            id: id.into(), title: id.into(), timestamp, message_count: 2, path: std::path::PathBuf::new(), renamed: false, worktree: Some(dir.into()), engine: crate::agent::kind::EngineKind::Claude,
        };
        s.sessions = vec![sess("old", 1), sess("new", 9)];
        let tabs = [TabInfo { running: true, worktree: Some(dir.into()), ..Default::default() }];
        let item = &worktrees_value(&s, &tabs)["items"][0];
        assert_eq!((item["name"].clone(), item["ahead"].clone(), item["base"].clone()), (json!("login"), json!(3), json!("auth")));
        assert_eq!((item["session"].clone(), item["running"].clone()), (json!("new"), json!(true)));
        assert_eq!(worktrees_value(&s, &[])["items"][0]["running"], false);
    }

    #[test]
    fn changes_value_names_files_from_the_workspace() {
        let mut s = State::default();
        s.workspace = Some("/ws".into());
        s.changes = vec![crate::changes::FileChange { path: "/ws/src/a.rs".into(), status: "M", added: 5, removed: 2 }];
        let file = &changes_value(&s)["files"][0];
        assert_eq!((file["relative"].clone(), file["status"].clone(), file["added"].clone()), (json!("src/a.rs"), json!("M"), json!(5)));
        let bar = toolbar_value(&s);
        assert_eq!((bar["files"].clone(), bar["added"].clone(), bar["removed"].clone()), (json!(1), json!(5), json!(2)));
        assert_eq!(changes_value(&s)["git"], Value::Null, "outside git: no second list");
    }

    #[test]
    fn changes_value_lists_what_git_has_uncommitted_beside_the_chat() {
        let mut s = State::default();
        s.workspace = Some("/ws".into());
        s.git_changes = vec![crate::changes::GitChanges {
            root: "/ws".into(),
            branch: Some("auth".into()),
            branches: vec!["auth".into(), "main".into()],
            files: vec![crate::changes::FileChange { path: "/ws/Cargo.toml".into(), status: "M", added: 1, removed: 0 }],
        }];
        let git = &changes_value(&s)["git"];
        assert_eq!((git["branch"].clone(), git["files"][0]["relative"].clone()), (json!("auth"), json!("Cargo.toml")));
        assert_eq!(git["name"], json!("ws"), "the chat's own repository goes by its name");
        assert_eq!(changes_value(&s)["files"], json!([]));
    }

    #[test]
    fn changes_value_groups_the_repositories_inside_the_folder() {
        let mut s = State::default();
        s.workspace = Some("/ws".into());
        let repo = |root: &str, branch: &str| crate::changes::GitChanges {
            root: root.into(),
            branch: Some(branch.into()),
            branches: vec![branch.into()],
            files: vec![crate::changes::FileChange { path: format!("{root}/a.rs"), status: "M", added: 1, removed: 0 }],
        };
        s.git_changes = vec![repo("/ws/backend", "main"), repo("/ws/mobile", "feature/login")];
        s.commit_root = Some("/ws/mobile".into());
        s.commit_draft = Some("Fix login".into());
        let repos = changes_value(&s)["repos"].clone();
        assert_eq!((repos[0]["name"].clone(), repos[1]["name"].clone()), (json!("backend"), json!("mobile")));
        assert_eq!(repos[1]["branch"], json!("feature/login"));
        assert_eq!((repos[0]["draft"].clone(), repos[1]["draft"].clone()), (Value::Null, json!("Fix login")), "the draft stays with its repository");
    }

    #[test]
    fn tasks_value_lists_commands_and_agents_without_a_clock() {
        let mut s = State::default();
        let task = |id: &str, kind: &str, status: &str| crate::state::BgTask {
            task_id: id.into(), tool_use_id: "t".into(), description: format!("{id} task"), kind: kind.into(), status: status.into(), backgrounded: true, output_file: None,
        };
        s.tasks = vec![task("b1", "local_bash", "running"), task("a1", "local_agent", "completed")];
        let v = tasks_value(&s);
        assert_eq!((v["items"][0]["kind"].clone(), v["items"][0]["running"].clone()), (json!("bash"), json!(true)));
        assert_eq!((v["items"][1]["kind"].clone(), v["items"][1]["running"].clone()), (json!("agent"), json!(false)));
        assert!(!v.to_string().contains("elapsed"));
    }

    #[test]
    fn plan_value_has_the_last_plan_and_the_todos() {
        let mut s = State::default();
        assert_eq!(plan_value(&s)["plan"], Value::Null);
        s.push(ItemKind::Permission {
            request_id: "r1".into(), tool_name: "ExitPlanMode".into(), input: json!({ "plan": "1. Do it" }), suggestions: Value::Null, decision: Decision::Pending,
        });
        s.todos = vec![
            Todo { content: "Write".into(), active_form: "Writing".into(), status: TodoStatus::Completed },
            Todo { content: "Test".into(), active_form: "Testing".into(), status: TodoStatus::InProgress },
        ];
        let v = plan_value(&s);
        assert_eq!((v["plan"]["id"].clone(), v["plan"]["text"].clone(), v["plan"]["state"].clone()), (json!("r1"), json!("1. Do it"), json!("pending")));
        assert_eq!(v["todos"].as_array().unwrap().iter().map(|t| t["status"].as_str().unwrap()).collect::<Vec<_>>(), ["done", "now"]);
    }

    #[test]
    fn context_value_has_the_window_attachments_and_servers() {
        let mut s = State::default();
        s.caps = crate::agent::caps::Capabilities::claude();
        s.context_tokens = 76_000;
        s.context_window = Some(200_000);
        s.pending_files = vec!["/ws/src/lib.rs".into()];
        s.extra_context = vec![("Terminal".into(), "ls".into())];
        let v = context_value(&s);
        assert_eq!((v["used"].clone(), v["window"].clone()), (json!(76_000), json!(200_000)));
        assert_eq!((v["attachments"][0]["label"].clone(), v["attachments"][0]["remove"].clone()), (json!("lib.rs"), json!("remove_file:0")));
        assert_eq!(v["attachments"][1]["remove"], "remove_context:0");
        assert_eq!(v["compact"], true);
        assert_eq!(v["categories"], json!([]));
        s.context_usage = Some(crate::extras::ContextUsage {
            categories: vec![("Memory files".into(), 1_200, "used".into()), ("MCP tools".into(), 0, "deferred".into())],
            total: 76_000,
            max: 200_000,
        });
        let v = context_value(&s);
        assert_eq!(v["categories"], json!([{ "name": "Memory files", "tokens": 1_200, "kind": "used" }]), "empty kinds left out");
    }

    /// A turn that read, searched and ran things, then edited a file.
    fn explored_turn(host_chrome: bool) -> State {
        use crate::events::Event;
        let mut s = State::new();
        s.workspace = Some("/private/tmp/ws".into());
        s.host_chrome = host_chrome;
        s.begin_turn("Fix the login".into(), Vec::new(), None);
        for (id, name, input) in [
            ("t1", "Read", json!({ "file_path": "/private/tmp/ws/a.rs" })),
            ("t2", "Read", json!({ "file_path": "/private/tmp/ws/b.rs" })),
            ("t3", "Grep", json!({ "pattern": "login" })),
            ("t4", "Bash", json!({ "command": "cargo test" })),
            ("t5", "Edit", json!({ "file_path": "/private/tmp/ws/a.rs", "old_string": "a", "new_string": "b" })),
        ] {
            s.apply(Event::ToolUse { id: id.into(), name: name.into(), input });
            s.apply(Event::ToolResult { tool_use_id: id.into(), output: "ok".into(), is_error: false });
        }
        s.apply(Event::Text("Fixed.".into()));
        s.push(ItemKind::Notice { text: "Done · 14s · $0.0100".into(), is_error: false });
        s.running = false;
        s
    }

    fn turn_steps(s: &State) -> Vec<Value> {
        let blocks: Vec<Value> = chat_blocks(s, 0..s.items.len()).iter().map(Node::to_json).collect();
        blocks.into_iter().filter(|b| b["type"] == "timeline").flat_map(|t| t["children"].as_array().cloned().unwrap_or_default()).collect()
    }

    #[test]
    fn a_finished_turn_folds_what_claude_looked_at() {
        let s = explored_turn(true);
        let steps = turn_steps(&s);
        let fold = steps.iter().find(|n| n["type"] == "disclosure").expect("a fold");
        assert_eq!(fold["props"]["title"], "Explored 2 files, searched 1 pattern, ran 1 command · 14s");
        assert!(fold.to_string().contains("cargo test"), "the steps are inside");
        let outside = steps.iter().filter(|n| n["type"] != "disclosure").map(|n| n.to_string()).collect::<String>();
        assert!(outside.contains("a.rs") && !outside.contains("cargo test"), "the edit stays outside, the command doesn't");
    }

    #[test]
    fn lock_in_and_a_running_turn_keep_every_step() {
        let lock_in = explored_turn(false);
        assert!(!turn_steps(&lock_in).iter().any(|n| n["type"] == "disclosure"));
        let mut running = explored_turn(true);
        running.running = true;
        assert!(!turn_steps(&running).iter().any(|n| n["type"] == "disclosure"), "the current step shows");
    }

    #[test]
    fn the_fold_summary_names_what_was_done() {
        let tool = |name: &str| Item { id: "x".into(), kind: ItemKind::Tool { tool_use_id: "x".into(), name: name.into(), input: Value::Null, outcome: None } };
        let items = [tool("Read"), tool("Glob"), tool("Agent"), tool("TodoWrite")];
        let refs: Vec<&Item> = items.iter().collect();
        assert_eq!(fold_summary(&refs, None), "Explored 2 files, asked 1 subagent, 1 other step");
        let thought = Item { id: "y".into(), kind: ItemKind::Thought { secs: Some(2.0) } };
        assert_eq!(fold_summary(&[&thought, &thought], Some("Done · 3m · $1")), "2 steps · 3m");
    }

    #[test]
    fn return_and_escape_answer_the_newest_request_only_in_vibe() {
        let mut s = State::default();
        let request = |id: &str, tool: &str| ItemKind::Permission {
            request_id: id.into(), tool_name: tool.into(), input: json!({ "command": "ls", "plan": "Do it" }), suggestions: Value::Null, decision: Decision::Pending,
        };
        s.push(request("r1", "Bash"));
        s.push(request("r2", "Bash"));
        assert_eq!(prompt_keys(&s), None, "Lock In: the keys type");
        s.host_chrome = true;
        assert_eq!(prompt_keys(&s), Some(("allow:r2".into(), "deny:r2".into())), "the newest");
        let ui = composer(&s).to_json().to_string();
        assert!(ui.contains("\"emptyReturn\":\"allow:r2\"") && ui.contains("\"emptyEscape\":\"deny:r2\""));
        let cards: Vec<String> = s.items.iter().map(|i| item(i, &s).to_json().to_string()).collect();
        assert!(cards[1].contains("Allow  return") && !cards[0].contains("Allow  return"), "only the keyed card shows the keys");

        s.push(request("p1", "ExitPlanMode"));
        assert_eq!(prompt_keys(&s), Some(("plan-approve:p1".into(), "plan-keep:p1".into())));
        s.push(request("q1", ASK_TOOL));
        assert_eq!(prompt_keys(&s), Some((String::new(), "ask-dismiss:q1".into())), "a question has no default answer");
    }

    #[test]
    fn escape_stops_a_running_turn_in_vibe_and_queued_messages_move_up() {
        let mut s = State::default();
        s.host_chrome = true;
        assert!(!composer(&s).to_json().to_string().contains("emptyEscape"), "idle: Esc does nothing");
        s.begin_turn("Work".into(), Vec::new(), None);
        assert!(composer(&s).to_json().to_string().contains("\"emptyEscape\":\"stop\""));
        s.push(ItemKind::Permission { request_id: "r1".into(), tool_name: "Bash".into(), input: json!({ "command": "ls" }), suggestions: Value::Null, decision: Decision::Pending });
        assert!(composer(&s).to_json().to_string().contains("\"emptyEscape\":\"deny:r1\""), "a request comes first");

        for (n, t) in ["a", "b", "c"].iter().enumerate() {
            s.queued.push(crate::state::Queued { uuid: format!("q{n}"), text: t.to_string(), images: Vec::new() });
        }
        let ui = vibe_queued(&s).to_json().to_string();
        assert!(!ui.contains("queue_up:q0") && ui.contains("queue_up:q1") && ui.contains("queue_up:q2"), "the first can't go higher");
        assert_eq!(s.move_queued_up("q0"), None);
        let sent_before = s.outbox.len();
        assert_eq!(s.move_queued_up("q2"), Some(s.caps.queue), "Claude Code gives back what it holds");
        let order: Vec<&str> = s.queued.iter().map(|q| q.text.as_str()).collect();
        assert_eq!(order, ["a", "c", "b"]);
        assert!(s.drain_queue, "the panel sends them now");
        if s.caps.queue {
            assert_eq!(s.outbox.len() - sent_before, 3, "each one cancelled with Claude Code");
            assert!(s.queued.iter().all(|q| !q.uuid.starts_with('q')), "new ids");
        }
    }

    #[test]
    fn reply_actions_wait_for_the_pointer_in_vibe() {
        let mut s = explored_turn(true);
        s.caps = crate::agent::caps::Capabilities::claude();
        s.begin_turn("And the tests?".into(), Vec::new(), None);
        let reply = s.items.iter().find(|i| matches!(&i.kind, ItemKind::Assistant { .. })).unwrap().id.clone();
        let actions = reply_actions(&reply, &s).to_json().to_string();
        assert!(actions.contains("hoverOnly"));
        assert!(actions.contains("rewind_confirm:"), "back to this reply");
        s.host_chrome = false;
        let lock_in = reply_actions(&reply, &s).to_json().to_string();
        assert!(!lock_in.contains("hoverOnly") && !lock_in.contains("rewind_confirm:"));
    }

    #[test]
    fn vibes_composer_has_the_plus_menu_the_ring_and_one_model_menu() {
        let mut s = State::default();
        s.caps = crate::agent::caps::Capabilities::claude();
        s.context_tokens = 50_000;
        s.context_window = Some(200_000);
        s.chosen_model = "claude-opus-5-5".into();
        s.chosen_effort = "high".into();
        s.fast_mode = Some(("on".into(), None));
        let lock_in = composer(&s).to_json().to_string();
        assert!(lock_in.contains("paperclip") && lock_in.contains("25% context") && !lock_in.contains("host:"), "Lock In as before");

        s.host_chrome = true;
        let vibe = composer(&s).to_json().to_string();
        assert!(vibe.contains("host:insert:@") && vibe.contains("host:insert:/"), "@ and / in the + menu");
        assert!(vibe.contains("\"style\":\"ring\"") && vibe.contains("host:inspect:context"), "the ring opens Context");
        assert!(!vibe.contains("25% context"));
        assert!(vibe.contains("Opus 5.5 · High · Fast") && vibe.contains("\"action\":\"fast_mode\""), "model, effort and fast mode in one menu");
        assert!(vibe.contains("Asks before every edit and command"), "the modes say what they do");
    }

    #[test]
    fn vibes_todos_start_folded_to_one_line() {
        let mut s = State::default();
        s.todos = vec![
            Todo { content: "Write".into(), active_form: "Writing".into(), status: TodoStatus::Completed },
            Todo { content: "Test".into(), active_form: "Running tests".into(), status: TodoStatus::InProgress },
            Todo { content: "Ship".into(), active_form: "Shipping".into(), status: TodoStatus::Pending },
        ];
        assert!(composer(&s).to_json().to_string().contains("Ship"), "Lock In lists them all");
        s.host_chrome = true;
        let folded = composer(&s).to_json().to_string();
        assert!(folded.contains("1 of 3 done") && folded.contains("Running tests") && !folded.contains("Ship"));
        assert!(folded.contains("todos_toggle"));
        s.todos_open = true;
        let open = composer(&s).to_json().to_string();
        assert!(open.contains("Ship") && open.contains("todos_toggle"), "open, it folds back");
    }

    #[test]
    fn usage_shows_only_for_a_signed_in_claude_code_tab() {
        let mut s = State::default();
        s.caps = crate::agent::caps::Capabilities::claude();
        s.quota.five_hour.used_pct = Some(42);
        assert_eq!(usage_value(&s), Value::Null, "signed out");
        s.auth_status.logged_in = true;
        assert_eq!(usage_value(&s)["percent"], 42);
        s.set_engine(EngineKind::Antigravity);
        assert_eq!(usage_value(&s), Value::Null);
    }

    #[test]
    fn the_toolbar_goes_only_to_a_host_that_draws_it() {
        let mut s = State::default();
        let keys = |s: &State| host_values(s, &[]).into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(keys(&s), [SESSIONS_VALUE], "an older Vibe gets its list only");
        s.host_chrome = true;
        // `_settings`, `_customize` and `_sheet` follow what the host has
        // open (flags other tests change); the rest always go.
        let always: Vec<_> = keys(&s)
            .into_iter()
            .filter(|k| ![crate::host_settings::SETTINGS_VALUE, crate::host_settings::CUSTOMIZE_VALUE, crate::host_sheets::SHEET_VALUE].contains(k))
            .collect();
        assert_eq!(
            always,
            [SESSIONS_VALUE, TOOLBAR_VALUE, WORKTREES_VALUE, USAGE_VALUE, CHANGES_VALUE, CHANGES_DIFF_VALUE, TASKS_VALUE, PLAN_VALUE, CONTEXT_VALUE,
             crate::host_sheets::REWIND_VALUE]
        );
    }

    /// With Settings (and Customize) and each sheet open, a streamed reply
    /// changes no value the host draws: only the chat redraws.
    #[test]
    fn a_streamed_reply_changes_nothing_the_host_draws() {
        use crate::agent::event::Event;
        use crate::{host_settings, host_sheets};
        let mut s = State::default();
        s.host_chrome = true;
        s.begin_turn("hi".into(), Vec::new(), None);
        s.apply(Event::TextDelta("Hel".into()));
        // The pages' values built directly: their open flags are shared
        // with other tests.
        let drawn = |s: &State| {
            let mut values: Vec<_> = host_values(s, &[])
                .into_iter()
                .filter(|(k, _)| ![host_settings::SETTINGS_VALUE, host_settings::CUSTOMIZE_VALUE, host_sheets::SHEET_VALUE].contains(k))
                .collect();
            values.push((host_settings::SETTINGS_VALUE, host_settings::settings_value(s)));
            values.push((host_settings::CUSTOMIZE_VALUE, host_settings::customize_value(s)));
            values.extend(host_sheets::KINDS.iter().map(|kind| (host_sheets::SHEET_VALUE, host_sheets::sheet_value(s, kind))));
            values
        };
        let before = drawn(&s);
        for word in ["lo", " there", ", how", " are you?"] {
            s.apply(Event::TextDelta(word.into()));
        }
        assert_eq!(drawn(&s), before);
    }

    #[test]
    fn toolbar_value_describes_the_header() {
        let mut s = State::default();
        s.caps = crate::agent::caps::Capabilities::claude();
        s.custom_title = Some("Login page".into());
        s.session_id = Some("s1".into());
        s.workspace = Some("/ws".into());
        s.git_branch = Some("auth".into());
        s.git_branches = vec!["auth".into(), "main".into(), "worktree-login".into()];
        s.meta.set_group("s1", Some("Auth feature"));
        s.meta.push_closed("s0");
        let v = toolbar_value(&s);
        assert_eq!(v["title"], "Login page");
        assert_eq!(v["engine"], "claude");
        assert!(v["engines"].as_array().is_some_and(|e| e.len() >= EngineKind::CORE.len()));
        assert_eq!(v["branch"], "auth");
        assert_eq!(v["worktree"], Value::Null, "the workspace itself isn't a worktree");
        assert_eq!(v["files"], 0, "measured on a worker (`changes_value`), not from the steps");
        assert_eq!(v["group"], "Auth feature");
        assert_eq!(v["reopenTab"], true);
        assert!(v["actions"].as_array().unwrap().iter().any(|a| a == "fork"));
        assert_eq!(v["busy"], false);

        s.session_cwd = Some("/ws/.claude/worktrees/login".into());
        s.worktree_branch = Some("worktree-login".into());
        s.git_busy = true;
        let v = toolbar_value(&s);
        assert_eq!(v["worktree"]["name"], "login");
        assert_eq!(v["worktree"]["targets"], json!(["auth", "main"]), "not its own branch");
        assert_eq!(v["busy"], true);
    }

    #[test]
    fn toolbar_actions_follow_the_engine() {
        let mut s = State::default();
        s.caps = crate::agent::caps::Capabilities::none();
        // Settings serves every engine (General, its own category), and so
        // does the Background Tasks pane.
        assert_eq!(toolbar_value(&s)["actions"], json!(["toggle_tasks", "settings_open", "sheet_open"]));
    }

    #[test]
    fn the_header_leaves_the_window_only_to_a_host_that_draws_it() {
        let mut s = State::default();
        s.renaming = true;
        let tabs = [
            TabInfo { title: "a".into(), running: false, waiting: false, unread: false, ..Default::default() },
            TabInfo { title: "b".into(), running: false, waiting: false, unread: false, ..Default::default() },
        ];
        let hidden = |s: &State| {
            let root = root(s, &tabs, 0).to_json();
            root["children"].as_array().unwrap().iter().filter(|c| c["props"]["windowHidden"] == true).count()
        };
        assert_eq!(hidden(&s), 0, "Lock In keeps its header, tabs and rename bar");
        s.host_chrome = true;
        assert_eq!(hidden(&s), 4, "header, tab strip, rename bar and the divider under them");
        let text = root(&s, &tabs, 0).to_json().to_string();
        assert!(text.contains("\"composer\""), "the composer stays");
    }

    /// `count` items, a user message then steps, in turns of `turn` items.
    fn long_chat(count: usize, turn: usize) -> State {
        let mut s = State::default();
        s.items = (0..count)
            .map(|n| Item {
                id: format!("i{n}"),
                kind: if n % turn == 0 {
                    ItemKind::User { text: format!("q{n}"), images: Vec::new(), at: 0.0, checkpoint: None }
                } else {
                    ItemKind::Assistant { text: format!("a{n}"), streaming: false }
                },
            })
            .collect();
        s
    }

    fn body_json(s: &State) -> serde_json::Value {
        body(s).to_json()
    }

    /// Item ids in a panel tree, in order.
    fn item_ids(node: &serde_json::Value, out: &mut Vec<String>) {
        if let Some(id) = node["id"].as_str() {
            if id.starts_with('i') && id[1..].chars().all(|c| c.is_ascii_digit()) {
                out.push(id.to_string());
            }
        }
        for child in node["children"].as_array().into_iter().flatten() {
            item_ids(child, out);
        }
    }

    #[test]
    fn a_long_chat_sends_only_the_window() {
        let s = long_chat(7200, 18);
        let tree = body_json(&s);
        let mut ids = Vec::new();
        item_ids(&tree, &mut ids);
        assert_eq!(ids.len(), CHAT_WINDOW);
        assert_eq!(ids.last().unwrap(), "i7199");
        assert_eq!(tree["props"]["onReachTop"], "chat_older");
        assert_eq!(tree["props"]["anchor"], "bottom", "the virtual chat list");
        assert!(tree["props"].get("onReachBottom").is_none(), "already at the newest");
        assert!(!tree.to_string().contains("load_earlier_turns"));
    }

    #[test]
    fn find_reaches_messages_before_the_window() {
        let mut s = long_chat(7200, 18);
        // A user message before the window; the newest match wins.
        assert!(s.chat_find_older("Q7002"));
        assert_eq!(s.chat_range().end, 7003);
        let mut s = long_chat(7200, 18);
        assert!(s.chat_find_older("q18"), "q1890 matches first");
        assert_eq!(s.chat_range().end, 1891);
        assert!(!s.chat_find_older("nothing like this"));
        let mut s = long_chat(7200, 18);
        assert!(s.chat_find_older("a7000"), "an assistant reply");
        assert_eq!(s.chat_range().end, 7001);
    }

    #[test]
    fn one_huge_turn_is_windowed_too() {
        let s = long_chat(5000, 5000);
        let mut ids = Vec::new();
        item_ids(&body_json(&s), &mut ids);
        assert_eq!(ids.len(), CHAT_WINDOW);
    }

    #[test]
    fn a_short_chat_has_no_paging() {
        let tree = body_json(&long_chat(10, 3));
        assert!(tree["props"].get("onReachTop").is_none());
        assert!(tree["props"].get("onReachBottom").is_none());
    }

    #[test]
    fn moving_the_window_overlaps_and_reaches_both_ends() {
        let mut s = long_chat(300, 18);
        assert!(s.chat_older());
        assert_eq!(s.chat_range(), (300 - CHAT_PAGE - CHAT_WINDOW)..(300 - CHAT_PAGE));
        assert!(s.chat_range().contains(&(300 - CHAT_WINDOW)), "what was on screen stays");
        let tree = body_json(&s);
        assert_eq!(tree["props"]["onReachBottom"], "chat_newer");
        assert_eq!(tree["props"]["onJumpToEnd"], "chat_latest");

        while s.chat_older() {}
        assert_eq!(s.chat_range(), 0..CHAT_WINDOW);
        assert!(body_json(&s)["props"].get("onReachTop").is_none());

        while s.chat_end.is_some() {
            assert!(s.chat_newer());
        }
        assert_eq!(s.chat_range(), (300 - CHAT_WINDOW)..300);
        assert!(!s.chat_newer(), "already following the newest");
    }

    #[test]
    fn a_turn_keeps_its_timeline_id_when_the_window_cuts_it() {
        let mut s = long_chat(400, 200);
        let timeline_id = |s: &State| -> Vec<String> {
            body_json(s)["children"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| c["type"] == "timeline")
                .map(|c| c["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(timeline_id(&s), ["timeline-i201"], "the turn's first step, not the window's");
        s.chat_end = Some(380);
        assert_eq!(timeline_id(&s), ["timeline-i201"]);
        s.chat_end = Some(CHAT_PAGE);
        assert_eq!(timeline_id(&s), ["timeline-i1"]);
    }

    #[test]
    fn the_running_line_shows_only_at_the_newest() {
        let mut s = long_chat(300, 18);
        s.running = true;
        let has_status = |s: &State| body_json(s).to_string().contains("claude-running-status");
        assert!(has_status(&s));
        s.chat_older();
        assert!(!has_status(&s));
    }

    #[test]
    fn sending_and_clearing_return_to_the_newest() {
        let mut s = long_chat(300, 18);
        s.chat_older();
        s.begin_turn("next".into(), Vec::new(), None);
        assert_eq!(s.chat_end, None);
        assert_eq!(s.chat_range().end, 301);
        s.chat_older();
        s.clear();
        assert_eq!(s.chat_end, None);
    }
    use super::*;
    use serde_json::json;

    #[test]
    fn history_view_renders_search_and_sessions() {
        let mut s = state();
        s.history_open = true;
        s.sessions = vec![
            crate::history::SessionSummary {
                id: "sess-1".into(),
                title: "Fix bug in search".into(),
                timestamp: 1729800000,
                message_count: 5,
                path: std::path::PathBuf::from("/tmp/sess-1.jsonl"),
            renamed: false,
                worktree: None, engine: crate::agent::kind::EngineKind::Claude,
            },
        ];
        let json = root(&s, &[], 0).to_json();
        let text = json.to_string();
        assert!(text.contains("Conversations"));
        assert!(text.contains("Search conversations…"));
        assert!(text.contains("Fix bug in search"));
        assert!(text.contains("open_session:sess-1"));
        assert!(text.contains("delete_session:sess-1"));
    }

    fn state() -> State {
        let mut s = State::new();
        s.workspace = Some("/private/tmp/ws".into());
        s
    }

    /// Settings ▸ General, then every pane of Settings ▸ Claude Code on a
    /// Claude Code tab, rendered one after another.
    fn all_panes(s: &mut State) -> String {
        s.settings_open = true;
        s.settings_provider = "general".into();
        let mut text = root(s, &[], 0).to_json().to_string();
        s.settings_provider = "claude".into();
        for (pane, _) in SETTINGS_PANES {
            s.settings_pane = pane.to_string();
            text.push_str(&root(s, &[], 0).to_json().to_string());
        }
        text
    }

    #[test]
    fn settings_come_in_tabs_of_groups() {
        let mut s = state();
        s.settings_open = true;
        let general = root(&s, &[], 0).to_json().to_string();
        for needle in ["settings_provider", "segmented", "Claude Code", "Antigravity", "Makelar", "\"type\":\"form\"", "\"type\":\"section\"", "Engine", "context_tip_at", "Settings Files"] {
            assert!(general.contains(needle), "{needle}");
        }
        assert!(!general.contains("settings_pane") && !general.contains("Model & Reasoning"), "General first, one tab at a time");
        s.settings_provider = "claude".into();
        let claude = root(&s, &[], 0).to_json().to_string();
        assert!(claude.contains("settings_pane") && claude.contains("Model & Reasoning") && !claude.contains("context_tip_at"), "{claude}");
        s.settings_pane = "permissions".into();
        let permissions = root(&s, &[], 0).to_json().to_string();
        assert!(permissions.contains("Permission Rules") && permissions.contains("Permission Mode") && !permissions.contains("Model & Reasoning"));
        s.settings_pane = "nonsense".into();
        assert!(root(&s, &[], 0).to_json().to_string().contains("Model & Reasoning"), "an unknown pane is Model");
        s.settings_provider = "nonsense".into();
        assert!(root(&s, &[], 0).to_json().to_string().contains("context_tip_at"), "an unknown tab is General");
    }

    #[test]
    fn general_settings_set_when_to_suggest_a_fresh_start() {
        let mut s = state();
        s.settings_open = true;
        let default = root(&s, &[], 0).to_json().to_string();
        assert!(default.contains("Suggest a fresh start at") && default.contains("\"value\":\"80\""), "{default}");
        s.context_tip_at = Some(0);
        assert!(root(&s, &[], 0).to_json().to_string().contains("\"value\":\"0\""), "Never");
    }

    #[test]
    fn paths_are_shown_relative_to_the_workspace() {
        assert_eq!(relative("/tmp/ws/src/main.rs", &state()), "src/main.rs");
        assert_eq!(relative("/private/tmp/ws/a.txt", &state()), "a.txt");
        assert_eq!(relative("/etc/hosts", &state()), "/etc/hosts");
    }

    #[test]
    fn slash_menu_lists_commands_with_one_line_each() {
        let mut s = state();
        s.commands = vec![crate::events::SlashCommand {
            name: "compact".into(),
            description: "Free up context. Keeps a summary.".into(),
            argument_hint: "<instructions>".into(),
        }];
        let ui = composer(&s).to_json();
        let box_ = &ui["children"][0]["props"];
        assert_eq!(box_["trigger"], "/");
        assert_eq!(
            box_["completions"],
            json!([
                { "name": "compact", "detail": "Free up context.", "hint": "<instructions>" },
                { "name": "goal", "detail": "Keep working until a goal is met.", "hint": "<goal> [--check \"cmd\"]" },
                { "name": "boost", "detail": "Implement, challenge and verify a hard task on two engines in a new worktree.", "hint": "<task> [--check \"cmd\"] [--rounds N]" },
                { "name": "btw", "detail": "Ask aside in the side chat.", "hint": "<question>" },
                { "name": "scm", "detail": "Source control: diff against uncommitted, the branch, or a commit.", "hint": "" },
                { "name": "pr", "detail": "Pull requests: review files, checks, comments, and an AI review guide.", "hint": "" },
                { "name": "issues", "detail": "This project's issues (GitHub, GitLab, Linear, Jira).", "hint": "" },
                { "name": "automations", "detail": "Webhooks that start tasks or workflows, with their deliveries.", "hint": "" },
                { "name": "workflows", "detail": "Durable workflow runs and the Needs You inbox.", "hint": "" },
                { "name": "cleanup", "detail": "Worktrees that are done with, and deleting them.", "hint": "" },
                { "name": "handoff", "detail": "Continue on another computer: this chat and its unpushed work, in one file.", "hint": "" },
                { "name": "link", "detail": "Link another computer (its address and Connect Phone code) so agents here can hand it tasks.", "hint": "" },
                { "name": "welcome", "detail": "Set up the engines: what each needs, and conversations from elsewhere that continue here.", "hint": "" },
                { "name": "diagnostics", "detail": "Korupsi's processes with their CPU and memory, and the latest failures.", "hint": "" },
                { "name": "acp", "detail": "The ACP Registry: install coding agents with one click, and open the sessions an ACP agent keeps.", "hint": "" },
                { "name": "devices", "detail": "iOS Simulators and Android devices: boot one, open a URL on it, or attach a screenshot of it.", "hint": "" },
                { "name": "ssh", "detail": "Set up a server over SSH: makelar-daemon runs there and its chats are reachable from here (`/ssh user@host`, `/ssh stop user@host`).", "hint": "" },
                { "name": "add-folder", "detail": "Add another folder (repository) to this project: the agent can read and edit it too, from the next session on.", "hint": "" },
                { "name": "watch", "detail": "Watch this chat's pull request: fix failing CI and review comments, auto-merge, archive when merged.", "hint": "" },
                { "name": "triage", "detail": "Triage an issue: a new chat finds out what's wrong with Korupsi here and drafts an issue.", "hint": "" },
                { "name": "fanout", "detail": "One prompt to several engines or models, each in a tab and worktree of its own.", "hint": "" },
                { "name": "fork", "detail": "A new tab with this chat up to the last finished reply.", "hint": "" },
                { "name": "merge", "detail": "In a fork: send what was done here back to the chat it came from, with that chat's next message.", "hint": "" },
                { "name": "tools", "detail": "MCP servers and skills on or off in this chat only (`/tools off github`, `/tools off skill:pdf`, `/tools on …`, `/tools reset`).", "hint": "" },
                { "name": "trust-layout", "detail": "Approve this project's worktree-layout create/remove scripts as they are now (`/trust-layout off` withdraws it).", "hint": "" }
            ])
        );
    }

    fn ask_input() -> Value {
        json!({"questions": [
            {"question": "Which login?", "header": "Auth", "multiSelect": false,
             "options": [{"label": "Email", "description": "Password login"}, {"label": "OAuth"}]},
            {"question": "Extras?", "header": "Extras", "multiSelect": true, "options": [{"label": "2FA"}, {"label": "SSO"}]}
        ]})
    }

    #[test]
    fn ask_card_offers_each_question_and_submits_them_together() {
        let mut s = state();
        s.ask_picks.insert("r1".into(), vec![Some(1), None]);
        let card = ask("r1", &ask_input(), &Decision::Pending, &s).to_json().to_string();
        assert!(card.contains("ask-pick:r1:0:0") && card.contains("ask-pick:r1:0:1"), "{card}");
        assert!(card.contains("largecircle.fill.circle"), "the picked option is marked");
        assert!(card.contains(r#""type":"toggle""#) && card.contains("ask-r1-1-1"), "multi-select as toggles");
        assert!(card.contains("ask-other-r1-0") && card.contains("ask-send:r1") && card.contains("ask-dismiss:r1"));
        assert!(card.contains("Password login") && card.contains("Auth · Claude · Pick one") && card.contains("1. Email") && card.contains("2. OAuth") && card.contains("ask-attach:r1"));
    }

    #[test]
    fn answered_questions_show_the_answers() {
        let mut s = state();
        s.ask_answers.insert("r1".into(), vec![("Which login?".into(), "Email".into())]);
        let card = ask("r1", &ask_input(), &Decision::Allowed, &s).to_json().to_string();
        assert!(card.contains("Email") && !card.contains("ask-send"), "{card}");
        let dismissed = ask("r2", &ask_input(), &Decision::Denied, &s).to_json().to_string();
        assert!(dismissed.contains("Dismissed"));
    }

    #[test]
    fn file_tools_open_in_the_editor() {
        let row = tool("t1", "Read", &json!({ "file_path": "/tmp/ws/src/a.rs", "offset": 40 }), None, &state()).to_json().to_string();
        assert!(row.contains("open:40:/tmp/ws/src/a.rs"), "{row}");
        let edit = tool("t2", "Edit", &json!({ "file_path": "/tmp/ws/src/a.rs", "old_string": "a", "new_string": "b" }), None, &state()).to_json().to_string();
        assert!(edit.contains("diff:t2"), "{edit}");
        assert!(row.contains("reveal:/tmp/ws/src/a.rs") && row.contains("copy_path:/tmp/ws/src/a.rs"), "right-click finds the file: {row}");
        let bash = tool("t3", "Bash", &json!({ "command": "ls" }), None, &state()).to_json().to_string();
        assert!(!bash.contains("open:") && !bash.contains("reveal:"));
    }

    #[test]
    fn the_composer_recalls_sent_prompts_and_edits_the_last_queued() {
        let mut s = state();
        s.begin_turn("first".into(), Vec::new(), None);
        s.queued.push(crate::state::Queued { uuid: "q1".into(), text: "a".into(), images: Vec::new() });
        s.queued.push(crate::state::Queued { uuid: "q2".into(), text: "b".into(), images: Vec::new() });
        let ui = composer(&s).to_json();
        let props = &ui["children"].as_array().unwrap().iter().find(|c| c["type"] == "composer").unwrap()["props"];
        assert_eq!(props["history"], serde_json::json!(["first"]));
        assert_eq!(props["onEditLast"], "unqueue:q2", "⌥↑ takes the newest back");
        assert_eq!(props["onSubmitAndNext"], "send_and_new");
        let text = ui.to_string();
        assert!(text.contains("steer_now:q1") && text.contains("steer_now:q2"), "each queued message can go now");
        assert!(text.contains("\"shortcut\":\"mode\"") || !s.caps.modes);
    }

    #[test]
    fn a_subagents_request_names_it() {
        let mut s = state();
        s.push(ItemKind::Permission {
            request_id: "sub-1-api-1".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": "rm -rf build", "_subagent": "Cleaner" }),
            suggestions: Value::Null,
            decision: Decision::Pending,
        });
        let ui = body_json(&s).to_string();
        assert!(ui.contains("Allow subagent “Cleaner” to run this command?") && ui.contains("allow:sub-1-api-1"), "{ui}");
    }

    #[test]
    fn welcome_lists_engines_and_conversations_from_elsewhere() {
        let mut s = state();
        s.welcome_open = true;
        s.sessions = vec![crate::history::SessionSummary {
            id: "cx".into(), title: "Fix".into(), timestamp: 1, message_count: 2, path: std::path::PathBuf::new(), renamed: false, worktree: None, engine: EngineKind::Codex,
        }];
        let ui = root(&s, &[], 0).to_json().to_string();
        assert!(ui.contains("Welcome to Makelar Code") && ui.contains("welcome:done"), "{ui}");
        assert!(ui.contains("1 Codex conversation in this folder"));
        assert!(ui.contains("engines are ready"));
    }

    #[test]
    fn a_secret_request_has_a_hidden_field() {
        let mut s = state();
        s.push(ItemKind::Permission {
            request_id: "k1".into(),
            tool_name: agent_runtime::event::SECRET_TOOL.into(),
            input: json!({ "name": "Stripe API key", "reason": "to run the payment tests" }),
            suggestions: Value::Null,
            decision: Decision::Pending,
        });
        let ui = body_json(&s).to_string();
        assert!(ui.contains("asks for Stripe API key") && ui.contains("secret-give:k1") && ui.contains("deny:k1"), "{ui}");
        assert!(ui.contains("\"secure\":true"), "the field hides what's typed");
    }

    #[test]
    fn a_usage_limit_offers_to_resume_at_reset() {
        use crate::state::{LimitHold, LimitPlan};
        let mut s = state();
        assert!(!composer(&s).to_json().to_string().contains("limit-bar"));
        let now = crate::scheduler::now_secs();
        s.limit = Some(LimitHold { resets_at: now + 7200, known: true, plan: LimitPlan::Offered });
        let offered = composer(&s).to_json().to_string();
        assert!(offered.contains("limit_resume") && offered.contains("limit_snooze") && offered.contains("Usage limit reached · resets in 2h 0m"), "{offered}");
        s.limit = Some(LimitHold { resets_at: now + 7200, known: true, plan: LimitPlan::Resume });
        let planned = composer(&s).to_json().to_string();
        assert!(planned.contains("Resumes by itself in 2h 0m") && planned.contains("limit_now") && !planned.contains("limit_resume"));
    }

    #[test]
    fn while_claude_works_the_composer_queues() {
        let mut s = state();
        s.begin_turn("go".into(), Vec::new(), None);
        s.queued.push(crate::state::Queued { uuid: "q1".into(), text: "and then this".into(), images: Vec::new() });
        let ui = composer(&s).to_json();
        let text = ui.to_string();
        assert!(text.contains("unqueue:q1") && text.contains("and then this"), "{text}");
        let composer_props = &ui["children"].as_array().unwrap().iter().find(|c| c["type"] == "composer").unwrap()["props"];
        assert_eq!(composer_props["queueWhileBusy"], true);
        assert_eq!(composer_props["busy"], true);
    }

    #[test]
    fn finished_replies_offer_copy_and_rating() {
        let mut s = state();
        s.apply(crate::events::Event::Text("Hi".into()));
        let id = s.items[0].id.clone();
        let reply = item(&s.items[0], &s).to_json().to_string();
        assert!(reply.contains(&format!("copy:{id}")) && reply.contains("rate:") && reply.contains("can't be rated"), "rating stays in its place, dimmed, without a uuid");
        s.apply(crate::events::Event::MessageUuid("m1".into()));
        s.ratings.insert(id.clone(), "negative".into());
        let reply = item(&s.items[0], &s).to_json().to_string();
        assert!(reply.contains(&format!("rate:{id}:positive")) && reply.contains("hand.thumbsdown.fill"), "{reply}");
    }

    #[test]
    fn todo_write_shows_its_list() {
        let input = json!({ "todos": [{ "content": "Write tests", "activeForm": "Writing tests", "status": "in_progress" }] });
        let row = tool("t1", "TodoWrite", &input, None, &state()).to_json().to_string();
        assert!(row.contains("Writing tests") && row.contains("circle.dotted") && !row.contains("\"IN\""), "{row}");
    }

    #[test]
    fn settings_list_rules_and_live_mcp_actions() {
        let mut s = state();
        s.settings_open = true;
        s.mcp_live = true;
        s.rules = Some(vec![crate::permissions::Rule {
            behavior: "allow".into(),
            source: "localSettings".into(),
            rule: "Bash(npm test:*)".into(),
            description: "Any Bash command starting with npm test".into(),
            editable: true,
        }]);
        let mut remote = crate::mcp::McpServer::new("sentry", "", Vec::new(), "user");
        remote.transport = "http".into();
        remote.url = "https://mcp.sentry.dev/mcp".into();
        remote.status = "needs-auth".into();
        s.mcp_servers = vec![remote];
        s.mcp_transport = "http".into();
        let text = all_panes(&mut s);
        for needle in [
            "Permission Rules", "Bash(npm test:*)", "rule_remove:0", "rule_add", "localSettings",
            "mcp_toggle:sentry", "mcp_reconnect:sentry", "mcp_auth:sentry", "Needs sign-in", "remove_mcp:user:sentry", "mcp_url",
        ] {
            assert!(text.contains(needle), "missing {needle}");
        }
        assert!(!text.contains("mcp_cmd"), "an HTTP server has no command");
    }

    #[test]
    fn several_tabs_get_a_strip_and_the_menu_offers_tab_actions() {
        let mut s = state();
        s.session_id = Some("s1".into());
        let tabs = [
            TabInfo { title: "Fix the parser".into(), running: true, waiting: false, unread: false, ..Default::default() },
            TabInfo { title: "A very long conversation title".into(), running: false, waiting: true, unread: false, ..Default::default() },
        ];
        let text = root(&s, &tabs, 1).to_json().to_string();
        for needle in ["tab:0", "tab:1", "close_tab:1", "A very long conver…", "exclamationmark.circle.fill", "new_tab", "fork", "export", "rename", "open_host_customize"] {
            assert!(text.contains(needle), "missing {needle}");
        }
        assert!(!root(&s, &tabs[..1], 0).to_json().to_string().contains("tab-strip"), "one tab: no strip");
        s.renaming = true;
        assert!(root(&s, &[], 0).to_json().to_string().contains("rename_save"));
    }

    #[test]
    fn customize_shows_each_section() {
        let mut s = state();
        s.customize_open = true;
        let waiting = root(&s, &[], 0).to_json().to_string();
        assert!(waiting.contains("customize_section") && waiting.contains("Customize"));
        s.plugins = Some(crate::customize::Plugins {
            installed: vec![crate::customize::InstalledPlugin { id: "logo@m".into(), version: "1.0".into(), scope: "user".into(), enabled: true }],
            available: vec![crate::customize::AvailablePlugin { id: "tdd@m".into(), name: "tdd".into(), description: "Tests first.".into(), marketplace: "m".into(), version: "1".into() }],
            marketplaces: vec![crate::customize::Marketplace { name: "m".into(), source: "GitHub: o/m".into() }],
        });
        let plugins = root(&s, &[], 0).to_json().to_string();
        for needle in ["plugin_act:disable:0", "plugin_act:uninstall:0", "plugin_install:tdd@m", "market_remove:m", "market_add"] {
            assert!(plugins.contains(needle), "missing {needle}");
        }
        s.customize_section = "skills".into();
        s.skills = Some(crate::customize::parse_skills(&json!({ "skills": [
            { "name": "a:pdf", "display_name": "pdf", "description": "PDFs. Long.", "source": "user", "state": "on" },
            { "name": "p:logo", "display_name": "logo", "source": "plugin", "state": "on", "locked_by": "plugin" }] })));
        let skills = root(&s, &[], 0).to_json().to_string();
        assert!(skills.contains("skill_state:off:a:pdf") && skills.contains("On · locked") && !skills.contains("skill_state:off:p:logo"));
        s.customize_section = "hooks".into();
        s.hooks = Some(crate::customize::parse_hooks(&json!({ "hooks": [{ "event": "Stop", "matcher": "", "source": "localSettings", "displayText": "say done",
            "editable": { "matcher": "", "config": { "type": "command", "command": "say done" } } }],
            "eventCatalog": [{ "name": "Stop", "summary": "When Claude stops", "supportsMatcher": false }] })));
        let hooks = root(&s, &[], 0).to_json().to_string();
        assert!(hooks.contains("hook_remove:0") && hooks.contains("hook_add") && !hooks.contains("hook_matcher"), "Stop takes no matcher");
        s.customize_section = "memory".into();
        s.memory = Some(crate::customize::parse_memory(&json!({ "files": [{ "path": "/h/.claude/CLAUDE.md", "label": "User instructions", "exists": false }],
            "auto_memory": { "enabled": true, "toggleable": true } })));
        let memory = root(&s, &[], 0).to_json().to_string();
        assert!(memory.contains("memory_open:files:0") && memory.contains("Create") && memory.contains("memory_auto"));
        s.customize_section = "agents".into();
        s.agents = Some(vec![crate::customize::Agent { name: "reviewer".into(), description: "Reviews.".into(), path: Some("/w/.claude/agents/reviewer.md".into()) }]);
        assert!(root(&s, &[], 0).to_json().to_string().contains("agent_open:0"));
        s.customize_section = "styles".into();
        s.styles = Some(crate::customize::Styles { current: "default".into(), available: vec!["default".into(), "Concise".into()], user_dir: None });
        let styles = root(&s, &[], 0).to_json().to_string();
        assert!(styles.contains("style:Concise") && styles.contains("In Use") && styles.contains("style_add"));
    }

    #[test]
    fn focus_view_folds_steps_and_day_lines_mark_new_days() {
        let mut s = state();
        s.items = vec![
            Item { id: "i0".into(), kind: ItemKind::User { text: "monday".into(), images: Vec::new(), at: 1_000_000.0, checkpoint: None } },
            Item { id: "i1".into(), kind: ItemKind::Tool { tool_use_id: "t".into(), name: "Bash".into(), input: json!({ "command": "ls" }), outcome: Some(("x".into(), false)) } },
            Item { id: "i2".into(), kind: ItemKind::Assistant { text: "Reply".into(), streaming: false } },
            Item { id: "i3".into(), kind: ItemKind::User { text: "tuesday".into(), images: Vec::new(), at: 1_000_000.0 + 2.0 * 86_400.0, checkpoint: None } },
        ];
        let full = body_json(&s).to_string();
        assert!(full.contains("\"command\"") || full.contains("ls"), "tool shown");
        assert!(full.contains("day-i3") && !full.contains("day-i0"), "a line where the day changes, not above the first");
        s.focus_view = true;
        let folded = body_json(&s).to_string();
        assert!(folded.contains("1 step hidden by Focus View") && folded.contains("Reply"));
        s.ui.show_timestamps = false;
        assert!(!body_json(&s).to_string().contains("day-i3"));
        assert_eq!(parse_offset("+0700"), Some(25_200));
        assert_eq!(parse_offset("-0330"), Some(-12_600));
        assert_eq!(parse_offset("UTC"), None);
    }

    #[test]
    fn an_active_goal_has_a_bar_over_the_composer() {
        let mut s = state();
        assert!(!composer(&s).to_json().to_string().contains("goal-bar"));
        s.goal = Some(crate::goal::Goal { objective: "tests pass".into(), check: Some("cargo test".into()), turns: 1, max: 10, paused: false, last: "`cargo test` failed".into() });
        let ui = composer(&s).to_json().to_string();
        assert!(ui.contains("goal-bar") && ui.contains("turn 2 of 10") && ui.contains("goal_pause") && ui.contains("goal_clear"));
        s.goal.as_mut().unwrap().paused = true;
        assert!(composer(&s).to_json().to_string().contains("goal_resume"));
    }

    #[test]
    fn transcript_modes_fold_nothing_or_hide_what_succeeded() {
        let mut s = state();
        s.host_chrome = true;
        let tool = |id: &str, name: &str, failed: bool| Item {
            id: id.into(),
            kind: ItemKind::Tool { tool_use_id: id.into(), name: name.into(), input: json!({ "command": format!("cmd-{id}") }), outcome: Some(("out".into(), failed)) },
        };
        s.items = vec![
            Item { id: "u".into(), kind: ItemKind::User { text: "go".into(), images: Vec::new(), at: 1_000_000.0, checkpoint: None } },
            tool("ok1", "Bash", false),
            tool("ok2", "Read", false),
            tool("bad", "Bash", true),
            tool("ed", "Edit", false),
            Item { id: "r".into(), kind: ItemKind::Assistant { text: "Reply".into(), streaming: false } },
        ];
        // Normal: the finished turn's reads fold into one line.
        let normal = body_json(&s).to_string();
        assert!(normal.contains("\"fold-"), "folded in Normal");
        // Verbose: every step as it is, no fold.
        s.transcript = crate::state::TRANSCRIPT_VERBOSE;
        let verbose = body_json(&s).to_string();
        assert!(!verbose.contains("\"fold-") && verbose.contains("cmd-ok1") && verbose.contains("cmd-bad"));
        // Hide Successful Steps: the failure and the edit stay.
        s.transcript = crate::state::TRANSCRIPT_QUIET;
        let quiet = body_json(&s).to_string();
        assert!(quiet.contains("2 steps hidden by Hide Successful Steps"), "{quiet}");
        assert!(quiet.contains("Reply"));
        // Focus View wins over the mode.
        s.focus_view = true;
        assert!(body_json(&s).to_string().contains("hidden by Focus View"));
    }

    #[test]
    fn the_composer_follows_the_settings_and_shows_attached_files() {
        let mut s = state();
        s.ui.send_with_command_return = true;
        s.ui.scroll_on_send = false;
        s.ui.attach_selection = false;
        s.pending_files = vec!["/private/tmp/ws/src/lib.rs".into()];
        let ui = composer(&s).to_json();
        let props = &ui["children"].as_array().unwrap().iter().find(|c| c["type"] == "composer").unwrap()["props"];
        assert_eq!(props["sendWithCommandReturn"], true);
        assert_eq!(props["scrollOnSend"], false);
        assert_eq!(props["contextSelection"], false);
        assert!(props.get("contextFile").is_none());
        assert_eq!(props["onAttachFile"], "attach_file");
        let text = ui.to_string();
        assert!(text.contains("lib.rs") && text.contains("remove_file:0") && text.contains("attach_files"));
    }

    #[test]
    fn tool_rows_offer_jump_background_and_stop() {
        let mut s = state();
        s.running = true;
        let edit = tool("t1", "Edit", &json!({ "file_path": "/tmp/ws/a.rs", "old_string": "a", "new_string": "b" }), Some(&("ok".into(), false)), &s).to_json().to_string();
        assert!(edit.contains("jump_edit:t1"));
        let bash = tool("t2", "Bash", &json!({ "command": "sleep 9" }), None, &s).to_json().to_string();
        assert!(bash.contains("background:t2"));
        s.tasks.push(crate::state::BgTask { task_id: "a1".into(), tool_use_id: "t3".into(), description: "x".into(), kind: "local_agent".into(), status: "running".into(), backgrounded: false, output_file: None });
        s.subagent_steps.insert("t3".into(), vec!["→ Read a.rs".into()]);
        let agent = tool("t3", "Agent", &json!({ "description": "Look" }), None, &s).to_json().to_string();
        assert!(agent.contains("stop_task:a1") && agent.contains("Subagent steps (1)") && agent.contains("Read a.rs"));
        s.tasks_open = true;
        let tasks = root(&s, &[], 0).to_json().to_string();
        assert!(tasks.contains("stop_task:a1") && tasks.contains("Subagent"));
    }

    #[test]
    fn history_filters_groups_and_archive() {
        let mut s = state();
        s.history_open = true;
        let sess = |id: &str, title: &str| crate::history::SessionSummary {
            id: id.into(), title: title.into(), timestamp: 1_729_800_000, message_count: 2, path: std::path::PathBuf::from("/tmp/x.jsonl"), renamed: false, worktree: None, engine: crate::agent::kind::EngineKind::Claude,
        };
        s.sessions = vec![sess("a", "Parser work"), sess("b", "Old spike"), sess("c", "Docs")];
        s.meta.set_group("a", Some("Parser"));
        s.meta.archive("b");
        s.meta.unread.insert("c".into());
        let all = root(&s, &[], 0).to_json().to_string();
        assert!(all.contains("Parser work") && all.contains("Docs") && !all.contains("Old spike"), "archived ones hidden");
        assert!(all.contains("\"Other\"") && all.contains("group:Parser") && all.contains("group_set:a:Parser") && all.contains("archive:a"));
        s.history_filter = "archived".into();
        let archived = root(&s, &[], 0).to_json().to_string();
        assert!(archived.contains("Old spike") && archived.contains("unarchive:b") && !archived.contains("Docs"));
        s.history_filter = "unread".into();
        let unread = root(&s, &[], 0).to_json().to_string();
        assert!(unread.contains("Docs") && !unread.contains("Parser work"));
        s.history_filter = "all".into();
        s.history_grouping = Some("c".into());
        assert!(root(&s, &[], 0).to_json().to_string().contains("group_new_save:c"));
    }

    #[test]
    fn long_header_names_are_clipped() {
        assert_eq!(clip_middle("main", 28), "main");
        let c = clip_middle("feature/a-very-long-branch-name-for-ticket-1234", 28);
        assert_eq!(c.chars().count(), 28);
        assert!(c.starts_with("feature/") && c.ends_with("1234") && c.contains('…'));
        assert_eq!(clip_end("abcdef", 4), "abc…");
    }

    #[test]
    fn the_header_offers_branches_reviews_and_worktrees() {
        let mut s = state();
        s.git_branch = Some("main".into());
        s.git_branches = vec!["main".into(), "dev".into()];
        s.meta.push_closed("old");
        let text = root(&s, &[], 0).to_json().to_string();
        for needle in ["checkout:dev", "review_all", "reopen_tab", "worktree_new", "push_branch"] {
            assert!(text.contains(needle), "missing {needle}");
        }
        assert!(!text.contains("bring_to"), "a normal tab has no worktree to bring over");
        s.session_cwd = Some("/private/tmp/ws/.claude/worktrees/fix".into());
        s.worktree_branch = Some("worktree-fix".into());
        s.git_branches.push("worktree-fix".into());
        let wt = root(&s, &[], 0).to_json().to_string();
        assert!(wt.contains("⎇ fix") && !wt.contains("checkout:dev"), "a worktree tab doesn't switch the workspace's branch");
        for needle in ["bring_to:main", "bring_to:dev", "worktree_push", "worktree_remove"] {
            assert!(wt.contains(needle), "missing {needle}");
        }
        assert!(!wt.contains("bring_to:worktree-fix") && !wt.contains("push_branch"), "no bringing a worktree into itself");
        s.worktree_naming = true;
        assert!(root(&s, &[], 0).to_json().to_string().contains("worktree_create"));
    }

    #[test]
    fn settings_show_the_system_sections() {
        let mut s = state();
        s.settings_open = true;
        s.fast_mode = Some(("off".into(), Some("extra_usage_disabled".into())));
        s.sandbox = Some(crate::extras::Sandbox { supported: true, mode: "regular".into(), unsandboxed_fallback: true, ..Default::default() });
        s.chrome = Some(crate::extras::Chrome { allowed: true, installed: false, install_url: "https://claude.ai/chrome".into(), ..Default::default() });
        s.status_rows = Some(vec![("Session".into(), vec![("Version".into(), "2.1.310".into())])]);
        s.settings_check = Some(vec![("Project".into(), "/tmp/ws/.claude/settings.json".into(), vec!["“env” should be an object of strings.".into()])]);
        let text = all_panes(&mut s);
        for needle in [
            "Needs extra usage", "sandbox_set:auto-allow", "sandbox_exclude", "open_url:https://claude.ai/chrome", "chrome_default",
            "remote_toggle", "design_sign_in", "2.1.310", "Sign In in Terminal", "Makelar never sees your sign-in", "1 problem(s)", "open_any:/tmp/ws/.claude/settings.json",
        ] {
            assert!(text.contains(needle), "missing {needle}");
        }
        assert!(!text.contains("auth_code"), "the panel doesn't take a sign-in code");
    }

    #[test]
    fn onboarding_feedback_and_composer_extras() {
        let mut s = state();
        let empty = body_json(&s).to_string();
        assert!(empty.contains("Getting started") && empty.contains("onboarding_hide"));
        s.onboarding_hidden = true;
        assert!(!body_json(&s).to_string().contains("Getting started"));
        s.extra_context.push(("terminal".into(), "a\nb".into()));
        s.ui.respect_gitignore = false;
        let ui = composer(&s).to_json();
        let props = &ui["children"].as_array().unwrap().iter().find(|c| c["type"] == "composer").unwrap()["props"];
        assert_eq!(props["dictation"], true);
        assert_eq!(props["mentionsRespectGitIgnore"], false);
        let text = ui.to_string();
        assert!(text.contains("terminal (2 lines)") && text.contains("remove_context:0") && text.contains("attach_browser"));
        s.feedback_open = true;
        let feedback = root(&s, &[], 0).to_json().to_string();
        assert!(feedback.contains("feedback_send") && feedback.contains("feedback_transcript"));
        let plan = plan_approval("p1", &json!({ "plan": "Do it" }), &Decision::Pending, false, false, "Claude").to_json().to_string();
        assert!(plan.contains("plan-comment-p1") && plan.contains("plan_open:p1"));
    }

    /// A chat on another engine names that engine, not Claude.
    #[test]
    fn other_engines_are_not_called_claude() {
        let mut s = state();
        s.set_engine(EngineKind::Makelar);
        let ask = permission("r1", "Bash", &json!({ "command": "ls" }), &json!([]), &Decision::Pending, &s).to_json().to_string();
        assert!(ask.contains("Allow Makelar to run this command?"), "{ask}");
        let input = composer(&s).to_json().to_string();
        assert!(input.contains("Ask Makelar…") && !input.contains("Claude"), "{input}");
        let plan = plan_approval("p1", &json!({ "plan": "Do it" }), &Decision::Pending, false, true, s.engine.agent_name()).to_json().to_string();
        assert!(plan.contains("Makelar's plan") && !plan.contains("Claude"), "{plan}");
    }

    #[test]
    fn history_lists_cloud_sessions() {
        let mut s = state();
        s.history_open = true;
        s.history_filter = "cloud".into();
        s.remote_sessions = Some(vec![crate::remote::RemoteSession { id: "session_1".into(), title: "Fix login".into(), updated: 1_729_800_000, status: "idle".into(), repo: Some("acme/app".into()) }]);
        let text = root(&s, &[], 0).to_json().to_string();
        assert!(text.contains("cloud_open:session_1") && text.contains("open_url:https://claude.ai/code/session_1") && text.contains("acme/app"));
        s.remote_sessions = Some(Vec::new());
        assert!(root(&s, &[], 0).to_json().to_string().contains("No Cloud Sessions"));
        s.usage_open = true;
        s.history_open = false;
        s.credits_message = Some(("Browser opened to manage usage credits.".into(), false));
        let usage = root(&s, &[], 0).to_json().to_string();
        assert!(usage.contains("usage_credits") && usage.contains("Browser opened"));
    }

    #[test]
    fn context_meter_turns_orange_near_full() {
        let mut s = state();
        assert!(context_meter(&s).is_none(), "nothing before a turn reported the window");
        s.context_window = Some(200_000);
        s.context_tokens = 50_000;
        let quarter = context_meter(&s).unwrap().to_json().to_string();
        assert!(quarter.contains("25% context") && quarter.contains("secondary"), "{quarter}");
        s.context_tokens = 170_000;
        let full = context_meter(&s).unwrap().to_json().to_string();
        assert!(full.contains("85% context") && full.contains("orange") && full.contains("/compact"), "{full}");
    }

    /// A state in a window drawing its own chrome (Vibe).
    fn vibe() -> State {
        let mut s = state();
        s.host_chrome = true;
        s
    }

    #[test]
    fn vibes_welcome_has_no_engine_picker_and_its_guide_in_the_head() {
        let mut s = vibe();
        s.model = "claude-opus-5-5".into();
        let welcome = body_json(&s).to_string();
        assert!(welcome.contains("Running on Claude Code · Opus 5.5"), "{welcome}");
        assert!(!welcome.contains("engine_choice"), "the toolbar picks the engine");
        assert!(welcome.contains("Read the Guide") && welcome.contains("onboarding_hide"));
        assert!(!welcome.contains("paperclip") && !welcome.contains("⌘⎋"), "Vibe's own controls");
        let lock_in = body_json(&state()).to_string();
        assert!(!lock_in.contains("engine_choice"), "Lock In picks it in the header too");
    }

    #[test]
    fn an_engine_that_isnt_ready_says_what_it_needs() {
        let mut s = vibe();
        s.set_engine(EngineKind::Makelar);
        assert!(!body_json(&s).to_string().contains("setup-card"), "not while it's being checked");
        s.engine_checks = vec![crate::engine::status::EngineStatus {
            kind: EngineKind::Makelar,
            ready: false,
            detail: "Add a connection first".into(),
            fix: Some(("Set Up…".into(), "engine_setup:makelar".into())),
            asks: true,
        }];
        let welcome = body_json(&s).to_string();
        assert!(welcome.contains("setup-card") && welcome.contains("Makelar has no connection"), "{welcome}");
        assert!(welcome.contains("host:settings:makelar") && welcome.contains("Add Connection…"), "Settings ▸ Makelar: {welcome}");
    }

    #[test]
    fn vibe_says_when_claude_code_isnt_available() {
        let mut s = vibe();
        s.unavailable = Some("The claude command wasn't found.".into());
        let empty = body_json(&s).to_string();
        assert!(empty.contains("Claude Code Isn't Available") && empty.contains("retry") && empty.contains("Install Guide"), "{empty}");
        assert!(!empty.contains("engine_choice"));
    }

    #[test]
    fn a_finished_edit_is_one_line_in_vibe() {
        let input = json!({ "file_path": "/private/tmp/ws/src/a.rs", "old_string": "a\nb", "new_string": "a\nb\nc" });
        let done = Some(("ok".to_string(), false));
        let row = tool("t1", "Edit", &input, done.as_ref(), &vibe()).to_json().to_string();
        assert!(row.contains("src/a.rs") && row.contains("+3") && row.contains("−2"), "{row}");
        for action in ["diff:t1", "reveal:/private/tmp/ws/src/a.rs", "copy_path:/private/tmp/ws/src/a.rs", "ellipsis.circle"] {
            assert!(row.contains(action), "{action}: {row}");
        }
        assert!(!row.contains("jump_edit:") && !row.contains("korupsi-action") && !row.contains("\"open:"), "one way in, the diff: {row}");
        assert!(!row.contains("\"IN\""), "the diff shows what changed");
        let lock_in = tool("t1", "Edit", &input, done.as_ref(), &state()).to_json().to_string();
        assert!(lock_in.contains("\"IN\""), "Lock In keeps its box");
        let failed = tool("t1", "Edit", &input, Some(&("no match".to_string(), true)), &vibe()).to_json().to_string();
        assert!(failed.contains("no match"), "an error stays readable");
    }

    #[test]
    fn vibes_queued_messages_can_be_edited_or_removed() {
        let mut s = vibe();
        s.begin_turn("go".into(), Vec::new(), None);
        s.queued.push(crate::state::Queued { uuid: "q1".into(), text: "and then this".into(), images: Vec::new() });
        let queued = composer(&s).to_json().to_string();
        assert!(queued.contains("Queued: “and then this”") && queued.contains("unqueue:q1") && queued.contains("dequeue:q1"), "{queued}");
    }

    #[test]
    fn vibes_context_tip_is_one_line() {
        let mut s = vibe();
        s.context_window = Some(1_000_000);
        s.context_tokens = 820_000;
        let tip = context_tip(&s).to_json().to_string();
        assert!(tip.contains("fills 82% of the context window") && tip.contains("context_tip_hide") && tip.contains("\"new\""), "{tip}");
    }

    #[test]
    fn vibes_prompt_cards_share_one_look() {
        let plan = plan_approval("p1", &json!({ "plan": "1. Do it" }), &Decision::Pending, true, true, "Claude").to_json().to_string();
        for needle in ["plan_open:p1", "plan-keep:p1", "Approve  ↩", "Keep Planning  esc", "plan-approve-edits:p1", "plan-comment-p1"] {
            assert!(plan.contains(needle), "{needle}: {plan}");
        }
        let card = ask("r1", &ask_input(), &Decision::Pending, &vibe()).to_json().to_string();
        assert!(card.contains("Auth · Claude · Pick one") && card.contains("Extras · Claude · Pick any") && !card.contains("\"orange\""), "{card}");
        assert!(card.contains(r#""toggleStyle":"checkbox""#), "several choices: checkboxes");
        assert!(card.contains("ask-send:r1") && card.contains("ask-dismiss:r1"));
    }

    #[test]
    fn a_long_command_runs_in_the_background_from_a_labelled_button() {
        let mut s = vibe();
        s.begin_turn("go".into(), Vec::new(), None);
        let row = tool("t1", "Bash", &json!({ "command": "cargo build --release" }), None, &s).to_json().to_string();
        assert!(row.contains("background:t1") && !row.contains("iconOnly"), "{row}");
    }

    #[test]
    fn a_nearly_full_conversation_suggests_compacting_or_starting_over() {
        let mut s = state();
        s.context_window = Some(1_000_000);
        s.context_tokens = 500_000;
        assert!(!root(&s, &[], 0).to_json().to_string().contains("context-tip"), "half full: no tip");
        s.context_tokens = 820_000;
        s.commands = vec![crate::events::SlashCommand { name: "compact".into(), description: "Compact".into(), argument_hint: String::new() }];
        let full = root(&s, &[], 0).to_json().to_string();
        assert!(full.contains("82% full") && full.contains("context_compact") && full.contains("context_tip_hide"), "{full}");
        s.commands.clear();
        let no_compact = root(&s, &[], 0).to_json().to_string();
        assert!(no_compact.contains("context-tip") && !no_compact.contains("context_compact"), "no /compact: only a new conversation");
        s.running = true;
        assert!(!root(&s, &[], 0).to_json().to_string().contains("context-tip"), "not mid-turn");
    }

    #[test]
    fn edits_read_like_a_diff() {
        let d = detail("Edit", &json!({ "file_path": "/tmp/ws/a.rs", "old_string": "x", "new_string": "y" }), &state());
        assert_eq!(d, "a.rs\n\n- x\n+ y");
    }

    #[test]
    fn whole_panel_renders_to_valid_json() {
        let mut s = state();
        s.begin_turn("hi".into(), Vec::new(), None);
        s.push(ItemKind::Permission {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": "cargo test" }),
            suggestions: json!([{ "type": "addRules" }]),
            decision: Decision::Pending,
        });
        let json = root(&s, &[], 0).to_json();
        assert_eq!(json["type"], "vstack");
        let text = json.to_string();
        assert!(text.contains("allow:r") && text.contains("always:r") && text.contains("cargo test"));
    }

    #[test]
    fn a_turn_is_your_box_then_a_timeline_then_the_activity_line() {
        let mut s = state();
        s.begin_turn("Locate the view".into(), Vec::new(), None);
        s.apply(crate::events::Event::ToolUse {
            id: "t".into(),
            name: "Bash".into(),
            input: json!({ "command": "grep -n assistant view.rs", "description": "Locate assistant view function" }),
        });
        let json = root(&s, &[], 0).to_json();
        let blocks = &json["children"][2]["children"];
        assert_eq!(blocks[0]["children"][0]["type"], "time", "your message carries its time");
        assert_eq!(blocks[0]["children"][1]["props"]["bordered"], true);
        assert_eq!(blocks[1]["type"], "timeline");
        let tool = &blocks[1]["children"][0];
        assert_eq!(tool["props"]["dot"], "gray");
        assert_eq!(tool["props"]["pulse"], true, "running");
        let text = tool.to_string();
        assert!(text.contains("Locate assistant view function") && text.contains("grep -n assistant view.rs"));
        assert!(text.contains("\"IN\""));
        assert_eq!(blocks[2]["type"], "activity");
        assert_eq!(blocks[2]["props"]["text"], "Running Bash…");
    }

    /// Every item of the transcript in `KORUPSI_TRANSCRIPT` as its chat
    /// node (JSON array) to `KORUPSI_ITEMS_OUT`, for checking which rows
    /// the macOS AppKit renderer draws. `cargo test transcript_items -- --ignored`.
    #[test]
    #[ignore]
    fn transcript_items() {
        let path = std::env::var("KORUPSI_TRANSCRIPT").expect("KORUPSI_TRANSCRIPT");
        let (items, _, _) = crate::history::load_session_items(std::path::Path::new(&path)).expect("transcript");
        let mut s = state();
        s.items = items;
        let nodes: Vec<serde_json::Value> = s.items.iter().map(|i| item(i, &s).to_json()).collect();
        std::fs::write(std::env::var("KORUPSI_ITEMS_OUT").expect("KORUPSI_ITEMS_OUT"), serde_json::to_string(&nodes).unwrap()).unwrap();
    }

    /// Writes the realistic conversation of `chat_fixture` as a chat log
    /// (`claude-chat.kcl`) and its rows as JSON (`claude-chat-rows.json`)
    /// into `KORUPSI_CHATLOG_FIXTURES`, for the macOS reader's tests.
    /// `cargo test chat_log_fixture -- --ignored`.
    #[test]
    #[ignore]
    fn chat_log_fixture() {
        let dir = std::path::PathBuf::from(std::env::var("KORUPSI_CHATLOG_FIXTURES").expect("KORUPSI_CHATLOG_FIXTURES"));
        let s = realistic_chat();
        let rows = crate::chat_log::rows_for(&s);
        let mut log = korupsi_plugin_sdk::chatlog::ChatLog::create(&dir.join("claude-chat.kcl")).unwrap();
        log.set_rows(&rows).unwrap();
        let json: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| json!({ "id": r.id, "node": r.node.to_json(), "step": r.step.map(|st| json!({ "isFirst": st.is_first, "isLast": st.is_last })) }))
            .collect();
        std::fs::write(dir.join("claude-chat-rows.json"), serde_json::to_string_pretty(&json).unwrap()).unwrap();
    }

    /// Writes a realistic conversation's chat body as JSON to the file in
    /// `KORUPSI_CHAT_FIXTURE` (the macOS tests draw it). Run with
    /// `cargo test chat_fixture -- --ignored`.
    #[test]
    #[ignore]
    fn chat_fixture() {
        let s = realistic_chat();
        let path = std::env::var("KORUPSI_CHAT_FIXTURE").expect("KORUPSI_CHAT_FIXTURE");
        std::fs::write(path, serde_json::to_string_pretty(&body_json(&s)).unwrap()).unwrap();
    }

    fn realistic_chat() -> State {
        use crate::events::Event;
        let mut s = state();
        s.begin_turn("Why does the build fail? Look at `src/main.rs`.".into(), Vec::new(), None);
        s.apply(Event::Text("Let me check the build first.".into()));
        s.apply(crate::events::Event::ToolUse { id: "t1".into(), name: "Bash".into(), input: json!({ "command": "cargo build 2>&1 | tail -5", "description": "Build the project" }) });
        s.apply(Event::ToolResult { tool_use_id: "t1".into(), output: "error[E0425]: cannot find value `x` in this scope\n --> src/main.rs:3:13".into(), is_error: false });
        s.apply(crate::events::Event::ToolUse { id: "t2".into(), name: "Read".into(), input: json!({ "file_path": "/private/tmp/ws/src/main.rs" }) });
        s.apply(Event::ToolResult { tool_use_id: "t2".into(), output: "fn main() {\n    let y = 1;\n    println!(\"{x}\");\n}".into(), is_error: false });
        s.apply(crate::events::Event::ToolUse { id: "t3".into(), name: "Edit".into(), input: json!({ "file_path": "/private/tmp/ws/src/main.rs", "old_string": "{x}", "new_string": "{y}" }) });
        s.apply(Event::ToolResult { tool_use_id: "t3".into(), output: "The file has been updated.".into(), is_error: false });
        s.apply(Event::Text("## Fixed\nThe build failed because **`x`** wasn't defined:\n\n- `main` printed `x`\n- only `y` exists\n\n```rust\nprintln!(\"{y}\");\n```\n\nSee [main.rs](src/main.rs).".into()));
        s.push(ItemKind::Notice { text: "Done · 12.4s · $0.0310".into(), is_error: false });
        s.running = false;
        s
    }

    #[test]
    fn the_done_line_sits_on_the_reply_row() {
        let mut s = state();
        s.begin_turn("Hi".into(), Vec::new(), None);
        s.apply(crate::events::Event::Text("Hello there.".into()));
        s.push(ItemKind::Notice { text: "Done · 1.2s · $0.0100".into(), is_error: false });
        s.running = false;
        let json = root(&s, &[], 0).to_json();
        let blocks = &json["children"][2]["children"];
        let steps = blocks[1]["children"].as_array().unwrap();
        assert_eq!(steps.len(), 1, "no step of its own: {steps:?}");
        assert!(steps[0].to_string().contains("Done · 1.2s"));
    }

    #[test]
    fn finished_tools_show_output_and_a_colored_dot() {
        let mut s = state();
        s.begin_turn("x".into(), Vec::new(), None);
        s.apply(crate::events::Event::ToolUse { id: "t".into(), name: "Read".into(), input: json!({ "file_path": "/tmp/ws/a.rs" }) });
        s.apply(crate::events::Event::ToolResult { tool_use_id: "t".into(), output: "fn main() {}".into(), is_error: false });
        let step = item(&s.items[1], &s).to_json();
        assert_eq!(step["props"]["dot"], "green");
        assert!(step["props"].get("pulse").is_none());
        let text = step.to_string();
        assert!(text.contains("\"OUT\"") && text.contains("fn main() {}") && text.contains("a.rs"));
    }

    #[test]
    fn always_allow_needs_suggestions() {
        let mut s = state();
        s.push(ItemKind::Permission {
            request_id: "r".into(),
            tool_name: "Write".into(),
            input: json!({ "file_path": "/tmp/ws/a.txt", "content": "x" }),
            suggestions: Value::Null,
            decision: Decision::Pending,
        });
        assert!(!root(&s, &[], 0).to_json().to_string().contains("always:r"));
    }

    #[test]
    fn plan_requests_get_the_plan_card() {
        let mut s = state();
        s.push(ItemKind::Permission {
            request_id: "p".into(),
            tool_name: "ExitPlanMode".into(),
            input: json!({ "plan": "## Steps\n- Add a test" }),
            suggestions: Value::Null,
            decision: Decision::Pending,
        });
        let text = root(&s, &[], 0).to_json().to_string();
        assert!(text.contains("plan-approve:p") && text.contains("plan-approve-edits:p") && text.contains("plan-keep:p"));
        assert!(text.contains("Add a test"));
    }

    #[test]
    fn settings_show_mode_model_and_effort() {
        let mut s = state();
        s.effort_levels = vec!["low".into(), "high".into()];
        s.permission_mode = "plan".into();
        let text = root(&s, &[], 0).to_json().to_string();
        for needle in [
            "\"composer\"",
            "mode:acceptEdits",
            "model:claude-opus-5-5",
            "effort:high",
            "Opus 5.5",
            "Edit automatically",
            "Nothing changes until you approve",
        ] {
            assert!(text.contains(needle), "missing {needle}");
        }
        // The current choices are checked in their menus.
        assert!(text.contains(r#""checked":true"#));
    }

    /// The screens a tab can show, with a conversation that used tools,
    /// asked, and has a rated reply (what puts most buttons on screen).
    fn screens(caps: crate::agent::caps::Capabilities) -> Vec<String> {
        use crate::agent::event::Event;
        let mut s = state();
        s.caps = caps;
        s.session_id = Some("s1".into());
        s.remote_available = true;
        s.begin_turn("hi".into(), Vec::new(), None);
        s.apply(crate::events::Event::ToolUse { id: "t1".into(), name: "Bash".into(), input: serde_json::json!({ "command": "ls" }) });
        s.apply(Event::Text("Done".into()));
        s.apply(Event::MessageUuid("m1".into()));
        s.apply(Event::TaskStarted { task_id: "k1".into(), tool_use_id: "t1".into(), description: "sleep".into(), kind: "local_bash".into(), backgrounded: true });
        // When it was sent: the same in every render compared.
        for i in &mut s.items {
            if let ItemKind::User { at, .. } = &mut i.kind {
                *at = 0.0;
            }
        }
        let mut out = vec![root(&s, &[], 0).to_json().to_string()];
        out.extend(s.items.iter().map(|i| item(i, &s).to_json().to_string()));
        out.extend(chat_blocks(&s, 0..s.items.len()).iter().map(|b| b.to_json().to_string()));
        for open in [|s: &mut State| s.settings_open = true, |s: &mut State| s.usage_open = true, |s: &mut State| s.tasks_open = true, |s: &mut State| s.history_open = true] {
            let mut screen = std::mem::take(&mut s);
            open(&mut screen);
            out.push(root(&screen, &[], 0).to_json().to_string());
            s = screen;
            s.settings_open = false;
            s.usage_open = false;
            s.tasks_open = false;
            s.history_open = false;
        }
        out
    }

    /// Every action name in a rendered view (`"action":"…"`).
    fn actions(json: &str) -> Vec<String> {
        json.split("\"action\":\"").skip(1).filter_map(|rest| rest.split('"').next()).map(String::from).collect()
    }

    #[test]
    fn without_capabilities_no_engine_feature_shows() {
        let none = crate::agent::caps::Capabilities::none();
        let shown: Vec<String> = screens(none.clone()).iter().flat_map(|j| actions(j)).collect();
        assert!(!shown.is_empty(), "the panel's own actions still show");
        let refused: Vec<&String> = shown.iter().filter(|a| !none.allows(a)).collect();
        assert!(refused.is_empty(), "buttons that would do nothing: {refused:?}");
        for gone in ["fork", "export", "open_terminal", "remote_toggle", "toggle_feedback", "stop_task", "task_output", "rate:", "refresh_usage", "open_host_usage", "open_host_customize"] {
            assert!(!shown.iter().any(|a| a.starts_with(gone)), "{gone} shows without its capability");
        }
        for kept in ["new", "new_tab", "open_host_settings", "toggle_history", "toggle_tasks"] {
            assert!(shown.iter().any(|a| a == kept), "{kept} is the panel's own");
        }
    }

    #[test]
    fn claude_code_sees_the_panel_unchanged() {
        // Claude Code offers every action the panel has, so nothing is dropped.
        let claude = screens(crate::agent::caps::Capabilities::claude());
        let everything = screens(crate::agent::caps::Capabilities::all());
        assert_eq!(claude, everything);
        let shown: Vec<String> = claude.iter().flat_map(|j| actions(j)).collect();
        for present in ["fork", "export", "open_terminal", "toggle_tasks", "refresh_usage", "open_host_usage", "open_host_customize"] {
            assert!(shown.iter().any(|a| a.starts_with(present)), "{present} missing for Claude Code");
        }
    }

    /// The composer's `disabled`, found anywhere in a view.
    fn composer_disabled(node: &serde_json::Value) -> Option<bool> {
        if node["type"] == "composer" {
            return Some(node["props"]["disabled"].as_bool().unwrap_or(false));
        }
        node["children"].as_array()?.iter().find_map(composer_disabled)
    }

    #[test]
    fn claude_code_missing_blocks_a_claude_tab() {
        let mut s = state();
        s.unavailable = Some("Claude Code isn't installed".into());
        let view = root(&s, &[], 0).to_json();
        assert!(view.to_string().contains("Claude Code Not Available"));
        assert_eq!(composer_disabled(&view), Some(true));
    }

    fn ready(kind: crate::agent::kind::EngineKind, ready: bool, asks: bool) -> crate::engine::status::EngineStatus {
        let fix = (!ready).then(|| ("Sign In…".to_string(), format!("engine_sign_in:{}", kind.id())));
        crate::engine::status::EngineStatus { kind, ready, detail: if ready { "me@example.com".into() } else { "Not signed in".into() }, fix, asks }
    }

    #[test]
    fn other_engines_show_only_what_they_do() {
        use crate::agent::kind::EngineKind;
        for kind in [EngineKind::Makelar, EngineKind::Antigravity] {
            let mut s = state();
            s.set_engine(kind);
            // Claude Code missing doesn't block a tab that doesn't run on it.
            s.unavailable = Some("Claude Code isn't installed".into());
            s.commands = vec![crate::events::SlashCommand { name: "compact".into(), description: "Compact".into(), argument_hint: String::new() }];
            let welcome = root(&s, &[], 0).to_json().to_string();
            assert!(welcome.contains(&format!("Running on {}.", kind.label())), "{welcome}");
            assert!(welcome.contains(&format!("Makelar Code runs this conversation on {}", kind.label())));
            assert!(!welcome.contains("Claude Code Not Available"));
            assert!(!welcome.contains("compact"), "no Claude Code commands in the / menu");
            assert_eq!(composer_disabled(&root(&s, &[], 0).to_json()), Some(false), "the composer works");
            s.settings_open = true;
            let mut settings = root(&s, &[], 0).to_json().to_string();
            assert!(settings.contains("engine_default") && settings.contains(&format!("This conversation runs on {}.", kind.label())));
            // Claude Code's own tab only points to a Claude Code conversation.
            s.settings_provider = "claude".into();
            let claude = root(&s, &[], 0).to_json().to_string();
            assert!(claude.contains("engine:claude"), "{claude}");
            settings.push_str(&claude);
            for claude_only in ["Anthropic Account", "auth_login", "refresh_usage", "rule_add", "Permission Mode", "mcp_toggle", "sandbox_set", "remote_toggle", "settings_pane"] {
                assert!(!settings.contains(claude_only), "{kind:?} settings show {claude_only}");
            }
            let shown: Vec<String> = screens(kind.caps()).iter().flat_map(|j| actions(j)).collect();
            for claude_only in ["model:", "mode:", "effort", "open_host_usage", "open_terminal", "rate:"] {
                // agy takes a mode too (from the chat box, on its next start).
                if claude_only == "mode:" && kind == EngineKind::Antigravity {
                    assert!(shown.iter().any(|a| a.starts_with("mode:")), "Antigravity's chat box has the mode menu");
                    continue;
                }
                assert!(!shown.iter().any(|a| a.starts_with(claude_only)), "{kind:?} shows {claude_only}");
            }
        }
    }

    #[test]
    fn each_engines_settings_are_its_own() {
        use crate::agent::kind::EngineKind;
        let mut s = state();
        s.settings_open = true;
        s.set_engine(EngineKind::Makelar);
        let mut mk = agent_backends::settings::Settings::default();
        let form = crate::engine::makelar_setup::ConnectionForm {
            name: "DeepSeek".into(),
            api_type: "openai".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            model: "deepseek-v4".into(),
            api_key: "sk".into(),
        };
        crate::engine::makelar_setup::save_connection(&mut mk, &form, |_, _| Ok(())).unwrap();
        s.makelar_settings = Some(mk);
        s.settings_provider = "makelar".into();
        let makelar = root(&s, &[], 0).to_json().to_string();
        assert!(makelar.contains("OpenAI · deepseek-v4 · api.deepseek.com") && makelar.contains("In Use") && !makelar.contains("agy_model"));
        for edits in ["mk_name", "mk_api_type", "mk_base_url", "mk_model", "mk_api_key", "mk_conn_save", "mk_conn_remove:DeepSeek", "mk_approval", "mk_thinking", "mk_ask_user"] {
            assert!(makelar.contains(edits), "Makelar is set up here: {edits}");
        }
        assert!(!makelar.contains("earlier Makelar Code panel"), "no other panel needed");

        s.set_engine(EngineKind::Antigravity);
        s.antigravity_model = "gemini-4-argon".into();
        s.engine_checks = vec![ready(EngineKind::Antigravity, true, false)];
        s.agy_settings = Some(antigravity::settings::AntigravitySettings::load(None));
        s.settings_provider = "antigravity".into();
        let agy = root(&s, &[], 0).to_json().to_string();
        assert!(!agy.contains("gemini-4-neon"));
        s.agy_models = vec![antigravity::agy::ModelChoice { id: "gemini-4-neon".into(), label: "Gemini 4 Neon".into(), efforts: vec!["low".into(), "medium".into(), "xhigh".into()] }];
        assert!(root(&s, &[], 0).to_json().to_string().contains("gemini-4-neon"), "Settings lists the account's models, from agy");
        let was = s.settings_open;
        s.settings_open = false;
        let chat = root(&s, &[], 0).to_json().to_string();
        assert!(chat.contains("agy_pick:gemini-4-neon@xhigh") && chat.contains("Extra High") && chat.contains("Thinking effort"), "the composer picks Antigravity's model and effort");
        s.agy_models.clear();
        s.settings_open = was;
        for action in ["agy_agent_mode", "agy_tool_permission", "agy_artifact_review", "agy_queued", "agy_sandbox", "agy_gcp"] {
            assert!(agy.contains(action), "Antigravity's {action} is set here");
        }
        assert!(agy.contains("Google Account") && agy.contains("agy_model") && agy.contains("gemini-4-argon") && agy.contains("agy_code"));
        assert!(agy.contains("agy_key_save") && agy.contains("Google's terms"), "a Gemini API key is offered, and why");
        assert!(agy.contains("Asking Antigravity"), "the quota loads");
        s.agy_usage = Some(Ok(antigravity::usage::Usage {
            limits: vec![antigravity::usage::UsageLimit { group: "Gemini Models".into(), title: "Weekly Limit Remaining".into(), remaining_pct: 66, resets_at: None }],
            credits: Some("0".into()),
            upgrade_url: None,
        }));
        let usage = root(&s, &[], 0).to_json().to_string();
        assert!(usage.contains("Gemini Models") && usage.contains("66%") && usage.contains("agy_credits"), "the quota and credits as Antigravity shows them");
        s.agy_api_key = true;
        let keyed = root(&s, &[], 0).to_json().to_string();
        assert!(keyed.contains("agy_key_remove") && !keyed.contains("agy_credits") && !keyed.contains("agy_sign_out"), "on a key: no plan quota, no Google sign-out");
        s.agy_api_key = false;
        s.agy_usage = None;
        assert!(!agy.contains("Connection\""), "no Makelar connection");

        assert!(agy.contains("agy_window"), "its context window is set here");

        // Each engine's tab is there from a conversation on another engine.
        s.set_engine(EngineKind::Claude);
        let agy = root(&s, &[], 0).to_json().to_string();
        assert!(agy.contains("agy_tool_permission") && agy.contains("agy_model") && !agy.contains("agy_code"), "the sign-in code goes to a running agy");
        s.settings_provider = "makelar".into();
        assert!(root(&s, &[], 0).to_json().to_string().contains("mk_conn_save"));
        s.settings_provider = "claude".into();
        let claude = root(&s, &[], 0).to_json().to_string();
        assert!(claude.contains("settings_pane") && claude.contains("Model & Reasoning"), "Claude Code's panes");
    }

    #[test]
    fn the_welcome_picks_the_engine_and_says_if_its_ready() {
        use crate::agent::kind::EngineKind;
        let mut s = state();
        let welcome = root(&s, &[], 0).to_json().to_string();
        assert!(!welcome.contains("engine_choice") && !welcome.contains("Run this conversation on"), "the header's engine menu picks it");
        for needle in ["engine:claude", "engine:antigravity", "engine:makelar"] {
            assert!(welcome.contains(needle), "{needle}");
        }
        s.set_engine(EngineKind::Antigravity);
        s.engine_checks = vec![ready(EngineKind::Antigravity, false, true)];
        let missing = root(&s, &[], 0).to_json().to_string();
        assert!(missing.contains("Not signed in") && missing.contains("engine_sign_in:antigravity"), "the fix is next to it");
        assert!(missing.contains("You approve every edit and command."));
        s.engine_checks = vec![ready(EngineKind::Antigravity, true, false)];
        let full_access = root(&s, &[], 0).to_json().to_string();
        assert!(full_access.contains("It runs edits and commands without asking.") && !full_access.contains("You approve every edit"), "the welcome doesn't promise approvals it won't ask for");
        assert!(!full_access.contains("engine_sign_in"), "ready: nothing to fix");
    }

    #[test]
    fn claude_code_missing_still_offers_the_other_engines() {
        let mut s = state();
        s.unavailable = Some("Claude Code isn't installed".into());
        let text = root(&s, &[], 0).to_json().to_string();
        assert!(text.contains("Claude Code Not Available") && text.contains("engine_pick"));
    }

    #[test]
    fn the_header_starts_a_conversation_on_any_engine() {
        use crate::agent::kind::EngineKind;
        let mut s = state();
        s.set_engine(EngineKind::Makelar);
        s.engine_checks = vec![ready(EngineKind::Antigravity, false, true), ready(EngineKind::Makelar, true, true)];
        s.begin_turn("hi".into(), Vec::new(), None);
        let text = root(&s, &[], 0).to_json().to_string();
        for action in ["engine_settings:claude", "engine_settings:antigravity", "engine:makelar"] {
            assert!(text.contains(action), "{action}");
        }
        assert!(text.contains("New Conversation With") && text.contains("Antigravity — Needs Setup"));
        let gemini = EngineKind::all().into_iter().find(|k| k.label() == "Gemini CLI").unwrap();
        assert!(text.contains("Gemini CLI — Checking…"), "engines not checked yet are listed too: {text}");
        s.engine_checks.push(ready(gemini, false, true));
        let text = root(&s, &[], 0).to_json().to_string();
        assert!(text.contains("Gemini CLI — Not Installed") && text.contains(&format!("engine_settings:{}", gemini.id())), "a missing one leads to its settings");
        assert!(text.contains("\"action\":\"engine:makelar\",\"checked\":true"), "the tab's engine is checked: {text}");
    }

    #[test]
    fn the_model_of_a_connection_is_shown_not_picked() {
        let mut s = state();
        s.set_engine(crate::agent::kind::EngineKind::Makelar);
        s.model = "deepseek-v4".into();
        let text = root(&s, &[], 0).to_json().to_string();
        assert!(text.contains("deepseek-v4") && text.contains("Set in Makelar Code's connection settings"));
    }

    #[test]
    fn welcome_is_makelar_code_running_on_claude_code() {
        let text = root(&state(), &[], 0).to_json().to_string();
        assert!(text.contains("\"Makelar Code\""), "the product's name is the welcome title");
        assert!(text.contains("Running on Claude Code."), "and says which engine runs it");
        assert!(!text.contains("\"Claude Code\",\"assets/logo.png\""), "not Claude Code's own welcome");
    }

    #[test]
    fn header_always_names_the_engine() {
        let mut s = state();
        let empty = root(&s, &[], 0).to_json().to_string();
        s.begin_turn("hi".into(), Vec::new(), None);
        let chatting = root(&s, &[], 0).to_json().to_string();
        for text in [empty, chatting] {
            assert!(text.contains("Makelar Code runs this conversation on Claude Code"), "{text}");
        }
    }

    #[test]
    fn settings_name_makelar_code_keys() {
        let mut s = state();
        let text = all_panes(&mut s);
        assert!(text.contains("makelarCode.claude.initialPermissionMode"));
        assert!(text.contains("makelarCode.claude.selectedModel"));
        assert!(text.contains("claudeCode.* keys work too"));
    }

    #[test]
    fn header_renders_conversation_picker() {
        let mut s = state();
        s.sessions = vec![
            crate::history::SessionSummary {
                id: "sess-abc".into(),
                title: "Refactor database".into(),
                timestamp: 1729900000,
                message_count: 5,
                path: std::path::PathBuf::from("/tmp/sess-abc.jsonl"),
            renamed: false,
                worktree: None, engine: crate::agent::kind::EngineKind::Claude,
            }
        ];
        let json = root(&s, &[], 0).to_json();
        let text = json.to_string();
        assert!(text.contains("Refactor database"));
        assert!(text.contains("open_session:sess-abc"));
        assert!(text.contains("New Conversation"));
        assert!(text.contains("open_host_settings"));
    }

    #[test]
    fn settings_view_renders_mcp_servers_and_add_form() {
        let mut s = state();
        s.settings_open = true;
        s.mcp_servers = vec![
            crate::mcp::McpServer::new("pg-db", "npx", vec!["-y".into(), "postgres-server".into()], "project"),
        ];
        let text = all_panes(&mut s);
        assert!(text.contains("\"Settings\""));
        assert!(text.contains("MCP Servers"));
        assert!(text.contains("pg-db"));
        assert!(text.contains("[PROJECT]"));
        assert!(text.contains("remove_mcp:project:pg-db"));
        assert!(text.contains("Add a Server"));
        assert!(text.contains("add_mcp"));
    }

    #[test]
    fn agent_map_modal_renders_root_and_subagent_tree() {
        let mut s = state();
        s.agent_map_open = true;
        s.subagents = vec![
            crate::state::SubagentNode {
                id: "agent-1".into(),
                name: "frontend-audit".into(),
                prompt: "Audit CSS styles and button contrast".into(),
                description: String::new(),
                model: None,
                started_at: None,
                status: SubagentStatus::Running,
                duration_secs: Some(15.2),
                tokens: 4200,
                output: None,
            },
            crate::state::SubagentNode {
                id: "agent-2".into(),
                name: "database-migration".into(),
                prompt: "Create index on users table".into(),
                description: String::new(),
                model: None,
                started_at: None,
                status: SubagentStatus::Success,
                duration_secs: Some(45.0),
                tokens: 8900,
                output: Some("Migration applied successfully".into()),
            },
        ];
        let json = root(&s, &[], 0).to_json();
        let text = json.to_string();
        assert!(text.contains("Agent map"));
        assert!(text.contains("frontend-audit"));
        assert!(text.contains("database-migration"));
        assert!(text.contains("select_agent:agent-1"));
        assert!(text.contains("select_agent:agent-2"));
        assert!(text.contains("select_agent:root"));
        assert!(text.contains("close_agent_map"));
    }

    #[test]
    fn header_renders_agent_map_chip_and_auth_status() {
        let mut s = state();
        s.auth_status = crate::claude::AuthStatus {
            logged_in: false,
            email: None,
            auth_method: "none".into(),
            subscription_type: None,
            org_name: None,
        };
        s.subagents = vec![
            crate::state::SubagentNode {
                id: "sub-1".into(),
                name: "tester".into(),
                prompt: "run tests".into(),
                description: String::new(),
                model: None,
                started_at: None,
                status: SubagentStatus::Success,
                duration_secs: None,
                tokens: 1200,
                output: None,
            },
        ];
        let json = root(&s, &[], 0).to_json();
        let text = json.to_string();
        assert!(text.contains("● 1 agent"));
        assert!(text.contains("toggle_agent_map"));
        assert!(text.contains("Sign In"));
        assert!(text.contains("auth_login_claudeai"));
    }

    #[test]
    fn settings_view_renders_anthropic_auth_section() {
        let mut s = state();
        s.settings_open = true;
        s.auth_status = crate::claude::AuthStatus {
            logged_in: true,
            email: Some("reizha@example.com".into()),
            auth_method: "claudeai".into(),
            subscription_type: Some("team".into()),
            org_name: None,
        };
        s.settings_provider = "claude".into();
        s.settings_pane = "account".into();
        let text = root(&s, &[], 0).to_json().to_string();
        assert!(text.contains("Anthropic Account"));
        assert!(text.contains("reizha@example.com (TEAM)"));
        assert!(text.contains("auth_logout"));
        assert!(text.contains("refresh_auth"));
        assert!(text.contains("Plan & Usage") && text.contains("5-hour limit"));
        assert!(text.contains("toggle_usage"));
    }

    #[test]
    fn usage_view_renders_plan_rate_limits_and_per_model_usage() {
        let mut s = state();
        s.usage_open = true;
        s.model = "claude-opus-5-5".into();
        s.total_cost_usd = 0.0842;
        s.session_model_usage = vec![
            crate::events::ModelUsageStats {
                model: "claude-opus-5-5".into(),
                input_tokens: 14_200,
                output_tokens: 3_450,
                cache_read_tokens: 128_000,
                cache_creation_tokens: 18_500,
                thinking_tokens: 1_200,
                cost_usd: 0.0725,
                context_window: 1_000_000,
            },
            crate::events::ModelUsageStats {
                model: "claude-haiku-5-5".into(),
                input_tokens: 1_215,
                output_tokens: 827,
                cache_read_tokens: 134_043,
                cache_creation_tokens: 47_979,
                thinking_tokens: 200,
                cost_usd: 0.0117,
                context_window: 1_000_000,
            },
        ];
        s.workspace_model_usage = vec![
            crate::events::ModelUsageStats {
                model: "claude-opus-5-5".into(),
                input_tokens: 84_000,
                output_tokens: 21_500,
                cache_read_tokens: 640_000,
                cache_creation_tokens: 95_000,
                thinking_tokens: 6_400,
                cost_usd: 0.4120,
                context_window: 1_000_000,
            },
            crate::events::ModelUsageStats {
                model: "claude-sonnet-5-5".into(),
                input_tokens: 42_100,
                output_tokens: 12_800,
                cache_read_tokens: 310_000,
                cache_creation_tokens: 44_000,
                thinking_tokens: 2_100,
                cost_usd: 0.1480,
                context_window: 1_000_000,
            },
        ];
        let json = root(&s, &[], 0).to_json();
        let text = json.to_string();
        assert!(text.contains("Plan & Credits"));
        assert!(text.contains("Claude Rate Limits"));
        assert!(text.contains("Current Session (5-Hour Limit)"));
        assert!(text.contains("Weekly Limit (7-Day All Models)"));
        assert!(text.contains("Model Usage (This Conversation)"));
        assert!(text.contains("Workspace Model Usage (All Sessions)"));
        assert!(text.contains("Claude Opus 5.5"));
        assert!(text.contains("Claude Haiku 5.5"));
        assert!(text.contains("Claude Sonnet 5.5"));
        assert!(text.contains("refresh_usage"));

        if let Ok(dir) = std::env::var("KORUPSI_PANEL_JSON_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                std::path::Path::new(&dir).join("claude_usage.json"),
                serde_json::to_string_pretty(&json).unwrap(),
            );
        }
    }
}
