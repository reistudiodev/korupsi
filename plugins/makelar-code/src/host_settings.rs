//! Settings and Customize for a host that draws them natively (Vibe's
//! Settings page): the data the Settings and Customize screens show, as two
//! values (`_settings`, `_customize`). The host sends back the actions those
//! screens already use. Published only while the page shows them
//! (`settings_open` / `customize_load` … `settings_close`), and, as every
//! host value, only when they change.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

use crate::agent::kind::EngineKind;
use crate::customize::{self, HOOK_SOURCES, PLUGIN_SCOPES, SKILL_STATES};
use crate::state::{State, CONTEXT_FULL};
use crate::view::{capitalized, claude_unavailable, engine_options, first_sentence, mode_description, AGY_WINDOWS, CONTEXT_TIP_AT};

/// Input values carrying `settings_value` and `customize_value`.
pub const SETTINGS_VALUE: &str = "_settings";
pub const CUSTOMIZE_VALUE: &str = "_customize";

/// Plugins a search lists, at most (as the Customize screen).
const PLUGIN_RESULTS: usize = 20;

/// The page is open (one per panel, whichever tab is shown under it).
static SETTINGS_SHOWN: AtomicBool = AtomicBool::new(false);
/// A Customize category has been shown since the page opened.
static CUSTOMIZE_SHOWN: AtomicBool = AtomicBool::new(false);

pub fn set_shown(settings: bool, customize: bool) {
    SETTINGS_SHOWN.store(settings, Ordering::Relaxed);
    CUSTOMIZE_SHOWN.store(customize, Ordering::Relaxed);
}

pub fn show_customize() {
    CUSTOMIZE_SHOWN.store(true, Ordering::Relaxed);
}

pub fn is_shown() -> bool {
    SETTINGS_SHOWN.load(Ordering::Relaxed)
}

pub fn is_customize_shown() -> bool {
    SETTINGS_SHOWN.load(Ordering::Relaxed) && CUSTOMIZE_SHOWN.load(Ordering::Relaxed)
}

/// Actions from the Settings page that configure Claude Code via files/CLI/OAuth
/// without touching an active non-Claude chat session.
pub fn allows_from_other_engine(action: &str) -> bool {
    let name = action.split(':').next().unwrap_or(action);
    matches!(
        name,
        "model"
            | "effort"
            | "mcp_transport"
            | "mcp_refresh"
            | "mcp_import_agents"
            | "refresh_auth"
            | "auth_logout"
            | "auth_login_claudeai"
            | "auth_login_console"
            | "refresh_usage"
            | "design_sign_in"
            | "design_code"
            | "customize_load"
            | "customize_refresh"
            | "plugin_query"
            | "plugin_install"
            | "plugin_act"
    ) || name.starts_with("market_")
}

/// The values to publish now: none while the page is closed.
pub fn values(s: &State) -> Vec<(&'static str, Value)> {
    let mut values = Vec::new();
    if SETTINGS_SHOWN.load(Ordering::Relaxed) {
        values.push((SETTINGS_VALUE, settings_value(s)));
        if CUSTOMIZE_SHOWN.load(Ordering::Relaxed) {
            values.push((CUSTOMIZE_VALUE, customize_value(s)));
        }
    }
    values
}

/// Settings ▸ General ▸ Worktrees: where they go. Any other path set in
/// settings.json shows too.
const WORKTREE_LOCATIONS: &[(&str, &str)] = &[
    (crate::worktree::DEFAULT_LOCATION, ".claude/worktrees (as Claude Code)"),
    (".korupsi/worktrees", ".korupsi/worktrees"),
    ("../worktrees", "Next to the repository (../worktrees/<repo>)"),
    ("~/.korupsi/worktrees", "~/.korupsi/worktrees/<repo>"),
];

/// Settings ▸ General ▸ Worktrees: what their branches start with.
const WORKTREE_PREFIXES: &[(&str, &str)] = &[
    (crate::worktree::DEFAULT_PREFIX, "worktree- (as Claude Code)"),
    ("makelar/", "makelar/"),
    ("wt/", "wt/"),
    ("", "No prefix"),
];

/// `[[value, label], …]`, the options of a picker.
fn options(list: &[(&str, &str)]) -> Value {
    list.iter().map(|(v, l)| json!([v, l])).collect()
}

/// `{ "text", "error" }` for how the last change went.
fn outcome(message: &Option<(String, bool)>) -> Value {
    message.as_ref().map_or(Value::Null, |(text, error)| json!({ "text": text, "error": error }))
}

// ── Settings ─────────────────────────────────────────────────────────────

/// Everything Settings shows, one object per category. Every engine's
/// settings stay visible regardless of which engine the active chat runs on.
pub fn settings_value(s: &State) -> Value {
    json!({
        "engine": s.engine.id(),
        "engineLabel": s.engine.label(),
        "running": s.running,
        "message": outcome(&s.settings_message),
        "general": general(s),
        "model": model(s),
        "permissions": permissions(s),
        "mcp": mcp(s),
        "account": account(s),
        "antigravity": antigravity(s),
        "makelar": makelar(s),
        "engineConfigs": engine_configs(s),
    })
}

/// Codex, API Model, Pi, Custom CLI and every ACP CLI: what Settings ▸
/// <engine> shows and saves (`makelarCode.<engine>.*`, `engine::config`).
fn engine_configs(s: &State) -> Value {
    use crate::engine::config::{join_args, join_env, EngineConfig};
    use crate::engine::runtime::{acp_model_presets, CODEX_MODELS};
    let connections: Vec<Value> = s.makelar_settings.as_ref().map_or_else(Vec::new, |m| m.connections.iter().map(|c| json!([c.name, c.name])).collect());
    let in_use = s.makelar_settings.as_ref().and_then(|m| m.active_connection.clone()).unwrap_or_default();
    EngineConfig::load_all(s.workspace.as_deref())
        .into_iter()
        .map(|(kind, c)| {
            let (models, model): (&[(&str, &str)], String) = match kind {
                EngineKind::Codex => (CODEX_MODELS, if s.codex_model.is_empty() { "default".into() } else { s.codex_model.clone() }),
                EngineKind::Acp(_) => {
                    let id = kind.acp_preset().map_or("", |p| p.id);
                    (acp_model_presets(id), s.acp_models.get(id).cloned().unwrap_or_else(|| "default".into()))
                }
                _ => (&[], String::new()),
            };
            let preset = kind.acp_preset();
            let pages = if kind == EngineKind::Claude { Value::Null } else { crate::engine_pages::pages(s, kind, &c) };
            json!({
                "pages": pages,
                "ready": s.engine_status(kind).ready,
                "id": kind.id(),
                "label": kind.label(),
                "summary": kind.summary(),
                "status": engine_row(s, kind),
                "enabled": c.enabled,
                "path": c.path,
                "binary": match kind {
                    EngineKind::Codex => "codex",
                    EngineKind::Pi => "pi",
                    EngineKind::Custom => "",
                    _ => preset.map_or("", |p| p.binary),
                },
                "defaultArgs": preset.map(|p| p.default_args.join(" ")),
                "installHint": preset.map(|p| p.install_hint),
                "args": join_args(&c.args),
                "env": join_env(&c.env),
                "home": c.home,
                "homeVar": crate::engine::config::home_var(kind),
                "protocol": c.protocol.clone().unwrap_or_else(|| "plain".into()),
                "protocols": options(&[("plain", "Plain text (one run per message)"), ("stream-json", "Stream JSON (Claude Code's wire)")]),
                "connection": c.connection.clone().unwrap_or_default(),
                "connections": std::iter::once(json!(["", format!("The one Makelar uses ({})", if in_use.is_empty() { "none" } else { &in_use })])).chain(connections.iter().cloned()).collect::<Vec<_>>(),
                "apiModel": c.model,
                "model": model,
                "models": options(models),
            })
        })
        .collect()
}

fn engine_row(s: &State, kind: EngineKind) -> Value {
    let status = s.engine_status(kind);
    json!({
        "id": kind.id(),
        "label": kind.label(),
        "icon": kind.icon(),
        "ready": status.ready,
        "detail": status.detail,
        "fix": status.fix.as_ref().map(|(title, action)| json!({ "title": title, "action": action })),
        "asks": status.asks,
    })
}

fn general(s: &State) -> Value {
    let tip = match s.context_tip_at {
        Some(p) => p.to_string(),
        None => format!("{:.0}", CONTEXT_FULL * 100.0),
    };
    let files = s.settings_check.as_ref().map(|report| {
        report.iter().map(|(label, path, problems)| json!({ "label": label, "path": path, "problems": problems })).collect::<Vec<_>>()
    });
    let budget_val = if s.ui.session_budget_usd <= 0.0 {
        "0".to_string()
    } else {
        format!("{}", s.ui.session_budget_usd.round() as u64)
    };
    let usage_periods: Vec<Value> = s
        .data_dir
        .as_deref()
        .map(|d| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|t| t.as_secs())
                .unwrap_or(0);
            crate::meter::summarize(std::path::Path::new(d), s.workspace.as_deref(), now)
                .into_iter()
                .map(|p| json!({ "label": p.label, "turns": p.turns, "tokens": p.tokens, "costUsd": p.cost_usd }))
                .collect()
        })
        .unwrap_or_default();
    let (audit_total, audit_recent, audit_path, vault_secrets) = s
        .data_dir
        .as_deref()
        .map(|d| {
            let dir = std::path::Path::new(d);
            let (total, entries) = crate::audit::recent(dir, s.workspace.as_deref(), 8);
            let recent_json: Vec<Value> = entries
                .into_iter()
                .map(|e| {
                    json!({
                        "at": e.at,
                        "engine": e.engine,
                        "tool": e.tool,
                        "target": e.target,
                        "decision": e.decision,
                        "isError": e.is_error,
                    })
                })
                .collect();
            let log_p = crate::audit::log_path(dir, s.workspace.as_deref()).to_string_lossy().to_string();
            let secrets = korupsi_vault::Vault::open(dir, "makelar-mcp").list_names().map(|n| n.len()).unwrap_or(0);
            (total, recent_json, log_p, secrets)
        })
        .unwrap_or_else(|| (0, Vec::new(), String::new(), 0));
    let schedules = s
        .data_dir
        .as_deref()
        .map(|d| crate::scheduler::to_json(&crate::scheduler::load(std::path::Path::new(d))))
        .unwrap_or_else(|| json!([]));
    let mission_hits: Vec<Value> = s
        .mission_hits
        .iter()
        .take(10)
        .map(|h| {
            json!({
                "id": h.id,
                "project": h.project,
                "title": h.title,
                "engine": h.engine,
                "path": h.path,
                "snippet": h.snippet,
            })
        })
        .collect();
    let worktree = crate::settings::worktree_config(s.workspace.as_deref());
    let textgen = crate::settings::textgen_config(s.workspace.as_deref());
    let user_mem_path = crate::memory::user_memory_path().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let user_mem_len = crate::memory::load_user_memory().len();
    let proj_mem_path = s
        .workspace
        .as_deref()
        .map(|w| crate::memory::project_memory_path(std::path::Path::new(w)).to_string_lossy().to_string())
        .unwrap_or_default();
    let proj_mem_len = s
        .workspace
        .as_deref()
        .map(|w| crate::memory::load_project_memory(std::path::Path::new(w)).len())
        .unwrap_or(0);
    json!({
        // Where each setting comes from.
        "origins": crate::settings::origins(s.workspace.as_deref()).into_iter().map(|(k, o)| json!([k, o])).collect::<Vec<_>>(),
        "projectFile": s.workspace.as_deref().and_then(crate::settings::project_file).map(|p| p.to_string_lossy().into_owned()),
        "default": s.default_engine.id(),
        "engines": s.offered_engines().into_iter().map(|k| engine_row(s, k)).collect::<Vec<_>>(),
        "engineOptions": options(&crate::view::option_refs(&engine_options(s))),
        "failover": s.failover_engine.map_or_else(|| "off".to_string(), |e| e.id()),
        "failoverOptions": std::iter::once(json!(["off", "Stop and tell me"]))
            .chain(engine_options(s).into_iter().map(|(id, label)| json!([id, format!("Go on with {label}")])))
            .collect::<Vec<_>>(),
        "contextTipAt": tip,
        "contextTips": options(CONTEXT_TIP_AT),
        "worktreeLocation": worktree.location.clone().unwrap_or_else(|| crate::worktree::DEFAULT_LOCATION.to_string()),
        "worktreeLocations": options(WORKTREE_LOCATIONS),
        "worktreePrefix": worktree.branch_prefix.clone().unwrap_or_else(|| crate::worktree::DEFAULT_PREFIX.to_string()),
        "worktreePrefixes": options(WORKTREE_PREFIXES),
        "textGen": {
            "provider": textgen.provider.id(),
            "providers": crate::textgen::Provider::ALL.iter().map(|p| json!([p.id(), p.label()])).collect::<Vec<_>>(),
            "model": textgen.model,
            "defaultModel": textgen.provider.default_model(),
            "titleStyle": textgen.title_style,
            "commitStyle": textgen.commit_style,
            "prStyle": textgen.pr_style,
            "branchStyle": textgen.branch_style,
            "autoTitles": textgen.auto_titles,
            "testing": s.textgen_testing,
            "test": outcome(&s.textgen_test),
        },
        "voice": voice_value(s),
        "notifications": s.ui.notifications,
        "notificationSound": s.ui.notification_sound,
        "suggestNextPrompt": s.ui.suggest_next_prompt,
        "idleCompaction": s.ui.idle_compaction,
        "threadRows": crate::settings::THREAD_ROWS.iter().map(|(id, title)| json!({ "id": id, "title": title, "shown": !s.ui.thread_rows_hidden.iter().any(|h| h == id) })).collect::<Vec<_>>(),
        "sessionBudgetUsd": budget_val,
        "budgetOptions": options(crate::meter::BUDGET_OPTIONS),
        "usageSummary": usage_periods,
        "auditTotal": audit_total,
        "auditPath": audit_path,
        "auditRecent": audit_recent,
        "vaultSecrets": vault_secrets,
        "missionQuery": s.mission_query,
        "missionHits": mission_hits,
        "schedules": schedules,
        // The schedule form's engines and their models.
        "scheduleEngine": s.default_engine.id(),
        "scheduleEngines": s.offered_engines().into_iter().map(|k| json!({
            "id": k.id(),
            "label": k.label(),
            "model": s.model_for(k),
            "models": s.model_choices_for(k).into_iter().map(|(id, label)| json!([id, label])).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "memory": {
            "userPath": user_mem_path,
            "userBytes": user_mem_len,
            "projectPath": proj_mem_path,
            "projectBytes": proj_mem_len,
        },
        "files": files,
    })
}

fn model(s: &State) -> Value {
    let mut models: Vec<Value> = Vec::new();
    if let Some(custom) = &s.custom_model {
        models.push(json!([custom, format!("Custom ({custom})")]));
    }
    models.extend(s.model_options().into_iter().map(|(id, label)| json!([id, label])));
    let efforts: Vec<Value> = if s.effort_levels.is_empty() {
        Vec::new()
    } else {
        std::iter::once("default".to_string())
            .chain(s.effort_levels.iter().cloned())
            .map(|level| {
                let label = if level == "default" { "Default".to_string() } else { capitalized(&level) };
                json!([level, label])
            })
            .collect()
    };
    let fast = s.fast_mode.as_ref().filter(|_| s.caps.allows("fast_mode")).map(|(state, reason)| {
        let why = match reason.as_deref() {
            Some("extra_usage_disabled") => Some("Needs extra usage turned on for your account."),
            Some(_) => Some("Not available for this account or model."),
            None => None,
        };
        json!({ "on": state == "on", "unavailable": why })
    });
    json!({
        "model": s.chosen_model,
        "models": models,
        "effort": s.chosen_effort,
        "efforts": efforts,
        "fast": fast,
        "graph": {
            "available": s.graph_available,
            "status": s.graph_status,
            "building": s.graph_building,
            "workspace": s.workspace.is_some(),
        },
    })
}

fn permissions(s: &State) -> Value {
    use crate::permissions::{BEHAVIORS, DESTINATIONS};
    let modes: Vec<Value> = s
        .offered_modes()
        .into_iter()
        .map(|(id, label)| json!({ "id": id, "label": label, "detail": mode_description(id, EngineKind::Claude.agent_name()) }))
        .collect();
    let rules = s.rules.as_ref().map(|rules| {
        rules
            .iter()
            .enumerate()
            .map(|(n, r)| {
                json!({
                    "n": n,
                    "rule": r.rule,
                    "behavior": r.behavior,
                    "description": r.description,
                    "source": r.source_label(),
                    "editable": r.editable,
                })
            })
            .collect::<Vec<_>>()
    });
    let sandbox = s.sandbox.as_ref().map(|sb| {
        json!({
            "supported": sb.supported,
            "locked": sb.locked,
            "mode": sb.mode,
            "modes": options(crate::extras::SANDBOX_MODES),
            "fallback": sb.unsandboxed_fallback,
            "excluded": sb.excluded,
            "problems": sb.problems,
        })
    });
    json!({
        "inChat": s.engine == EngineKind::Claude,
        "mode": s.starting_mode(&s.permission_mode).unwrap_or(s.ask_mode()),
        "modes": modes,
        // Unset, or "default"/"manual": this version's "Ask before edits".
        "initial": s.initial_mode.as_deref().and_then(|m| s.starting_mode(m)).unwrap_or(s.ask_mode()),
        "allowBypass": s.allow_bypass,
        "rules": rules,
        "rulesLoading": s.rules_loading,
        "rulesMessage": outcome(&s.rules_message),
        "behaviors": options(BEHAVIORS),
        "destinations": options(DESTINATIONS),
        "sandbox": sandbox,
        "unavailable": claude_unavailable(s),
    })
}

fn mcp(s: &State) -> Value {
    let servers: Vec<Value> = s
        .mcp_servers
        .iter()
        .map(|srv| {
            json!({
                "name": srv.name,
                "scope": srv.scope,
                "transport": srv.transport,
                "target": srv.target(),
                "status": srv.status,
                "tools": srv.tools,
                "error": srv.error,
                "remote": srv.remote(),
                "removable": srv.removable(),
            })
        })
        .collect();
    json!({
        "live": s.mcp_live,
        "loading": s.mcp_loading,
        "message": outcome(&s.mcp_message),
        "transport": s.mcp_transport,
        "servers": servers,
        "unavailable": claude_unavailable(s),
    })
}

fn account(s: &State) -> Value {
    let q = &s.quota;
    let window = |used: Option<u8>, left: Option<u8>| match (used, left) {
        (Some(u), Some(r)) => format!("{u}% used, {r}% left"),
        (_, Some(r)) => format!("{r}% left"),
        _ => "—".to_string(),
    };
    let footer: Vec<&str> = [q.extra_usage_disclaimer.as_str(), q.last_refreshed.as_str()].into_iter().filter(|t| !t.is_empty()).collect();
    let chrome = s.chrome.as_ref().map(|c| {
        json!({
            "allowed": c.allowed,
            "installed": c.installed,
            "connected": c.connected,
            "byDefault": c.enabled_by_default,
            "installUrl": c.install_url,
            "reconnectUrl": c.reconnect_url.starts_with("https://").then_some(&c.reconnect_url),
        })
    });
    let status: Option<Vec<Value>> = s.status_rows.as_ref().map(|sections| {
        sections.iter().map(|(title, rows)| json!({ "title": title, "rows": rows.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>() })).collect()
    });
    json!({
        "signedIn": s.auth_status.logged_in,
        "identity": s.auth_status.display_identity(),
        "plan": {
            "name": q.plan_name,
            "fiveHour": window(q.five_hour.used_pct, q.five_hour.remaining_pct),
            "weekly": window(q.weekly.used_pct, q.weekly.remaining_pct),
            "footer": footer.join(" · "),
            "refreshing": s.refreshing_usage,
        },
        "remote": { "url": s.remote_url, "available": s.remote_available },
        "chrome": chrome,
        "design": { "signedIn": s.design_signed_in, "url": s.design_url },
        "status": status,
        "offers": {
            "login": true,
            "usage": s.caps.allows("toggle_usage"),
            "remote": s.caps.allows("remote_toggle"),
        },
    })
}

fn antigravity(s: &State) -> Value {
    use antigravity::settings::{AGENT_MODES, ARTIFACT_REVIEW, QUEUED_MESSAGES, TOOL_PERMISSIONS};
    let agy = s.agy_settings.as_ref().map(|agy| {
        json!({
            "agentMode": agy.agent_mode,
            "agentModes": options(AGENT_MODES),
            "toolPermission": agy.tool_permission,
            "toolPermissions": options(TOOL_PERMISSIONS),
            "artifactReview": agy.artifact_review,
            "artifactReviews": options(ARTIFACT_REVIEW),
            "queuedMessages": agy.queued_messages,
            "queuedMessagesModes": options(QUEUED_MESSAGES),
            "nonWorkspaceAccess": agy.non_workspace_access,
            "terminalSandbox": agy.terminal_sandbox,
            "showThinking": agy.show_thinking,
            "creditOverages": agy.enable_credit_overages,
            "gcp": agy.gcp_project_id,
            "planner": agy.orchestrator_planner,
            "executor": agy.orchestrator_executor,
            "roles": s.agy_orchestrator_roles().iter().map(|(v, l)| json!([v, l])).collect::<Value>(),
        })
    });
    // `[{ name, description, scope, scopeTitle, plugin, path }]`, the workspace's first.
    let skills: Vec<Value> = s
        .agy_skills
        .iter()
        .map(|k| {
            json!({
                "name": k.name,
                "description": k.description,
                "scope": k.scope.id(),
                "scopeTitle": k.scope.title(),
                "plugin": k.plugin,
                "path": k.path.to_string_lossy(),
            })
        })
        .collect();
    let now = antigravity::usage::now();
    // `{ loading, error, groups: [{ name, limits: [{ title, percent, detail }] }], credits, upgradeUrl }`.
    let usage = (!s.agy_api_key).then(|| {
        let mut value = json!({ "loading": s.agy_usage_loading || s.agy_usage.is_none() });
        match &s.agy_usage {
            Some(Ok(usage)) => {
                let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
                for l in &usage.limits {
                    let limit = json!({ "title": l.title, "percent": l.remaining_pct, "detail": l.description(now) });
                    match groups.iter_mut().find(|(name, _)| *name == l.group) {
                        Some((_, limits)) => limits.push(limit),
                        None => groups.push((l.group.clone(), vec![limit])),
                    }
                }
                value["groups"] = groups.into_iter().map(|(name, limits)| json!({ "name": name, "limits": limits })).collect();
                value["credits"] = json!(usage.credits);
                value["upgradeUrl"] = json!(usage.upgrade_url);
            }
            Some(Err(e)) => value["error"] = json!(e),
            None => {}
        }
        value
    });
    let status = s.engine_status(EngineKind::Antigravity);
    // "who · agy 1.5.20" when signed in.
    let (account, version) = match status.detail.split_once(" · ") {
        Some((who, version)) if status.ready => (who.to_string(), version.to_string()),
        _ => (String::new(), String::new()),
    };
    json!({
        "status": engine_row(s, EngineKind::Antigravity),
        "signedIn": status.ready,
        "installed": status.detail != "Not installed",
        "account": account,
        "version": version,
        "apiKey": s.agy_api_key,
        "loginUrl": s.agy_sign_in_url,
        // The sign-in code goes to the running agy: only its tab has one.
        "inChat": s.engine == EngineKind::Antigravity,
        "model": s.antigravity_model,
        "models": s.agy_model_options().iter().map(|(v, l)| json!([v, l])).collect::<Value>(),
        "window": s.antigravity_window.unwrap_or(0).to_string(),
        "windows": options(AGY_WINDOWS),
        "usage": usage,
        "settings": agy,
        "skills": skills,
        "hasWorkspace": s.workspace.is_some(),
    })
}

fn makelar(s: &State) -> Value {
    use crate::engine::makelar_setup::{form_for, summary, API_TYPES};
    use agent_backends::settings::{APPROVAL, THINKING};
    let Some(settings) = s.makelar_settings.as_ref() else { return Value::Null };
    let active = settings.active_connection.as_deref().unwrap_or_default();
    let connections: Vec<Value> = settings
        .connections
        .iter()
        .map(|c| json!({ "name": c.name, "summary": summary(c), "inUse": c.name.trim().eq_ignore_ascii_case(active.trim()) }))
        .collect();
    let f = form_for(settings);
    json!({
        "connections": connections,
        "form": { "name": f.name, "apiType": f.api_type, "baseUrl": f.base_url, "model": f.model },
        "apiTypes": options(API_TYPES),
        "keySaved": s.engine_status(EngineKind::Makelar).ready,
        "approval": settings.approval,
        "approvals": options(APPROVAL),
        "thinking": settings.thinking,
        "thinkings": THINKING,
        "askUser": settings.ask_user,
    })
}

// ── Customize ────────────────────────────────────────────────────────────

/// Everything Customize shows; null lists are still being read (or require
/// an active Claude Code chat when `inChat` is false).
pub fn customize_value(s: &State) -> Value {
    json!({
        "inChat": s.engine == EngineKind::Claude,
        "loading": s.customize_pending > 0 || s.plugins_loading,
        "message": outcome(&s.customize_message),
        "plugins": plugins(s),
        "pluginsLoading": s.plugins_loading,
        "pluginQuery": s.plugin_query,
        "pluginScopes": options(PLUGIN_SCOPES),
        "skills": s.skills.as_ref().map(|list| list.iter().map(|k| json!({
            "name": k.name,
            "title": k.display_name,
            "description": first_sentence(&k.description),
            "source": k.source,
            "state": k.state,
            "tokens": k.tokens,
            "locked": k.lock_reason(),
        })).collect::<Vec<_>>()),
        "skillStates": SKILL_STATES.iter().map(|(st, label, help)| json!([st, label, help])).collect::<Vec<_>>(),
        "hooks": s.hooks.as_ref().map(|h| json!({
            "hooks": h.hooks.iter().enumerate().map(|(n, k)| json!({
                "n": n,
                "event": k.event,
                "matcher": k.matcher,
                "command": k.text,
                "source": k.source_label,
                "removable": k.editable.is_some() && h.locked.is_none(),
            })).collect::<Vec<_>>(),
            "events": h.events.iter().map(|(name, summary, matcher)| json!({ "name": name, "summary": summary, "matcher": matcher })).collect::<Vec<_>>(),
            "locked": h.locked,
        })),
        "hookSources": options(HOOK_SOURCES),
        "memory": s.memory.as_ref().map(|m| {
            let files = |kind: &str, list: &[customize::MemoryFile]| -> Vec<Value> {
                list.iter().enumerate().map(|(n, f)| json!({
                    "id": format!("{kind}:{n}"),
                    "label": f.label,
                    "detail": if f.description.is_empty() { &f.path } else { &f.description },
                    "path": f.path,
                    "exists": f.exists,
                })).collect()
            };
            json!({
                "auto": m.auto_memory.map(|(on, switchable)| json!({ "on": on, "switchable": switchable })),
                "files": files("files", &m.files),
                "memories": files("memories", &m.memories),
                "folders": files("folders", &m.folders),
            })
        }),
        "agents": s.agents.as_ref().map(|list| list.iter().enumerate().map(|(n, a)| json!({
            "n": n,
            "name": a.name,
            "description": first_sentence(&a.description),
            "custom": a.path.is_some(),
        })).collect::<Vec<_>>()),
        "styles": s.styles.as_ref().map(|st| json!({ "current": st.current, "available": st.available })),
    })
}

fn plugins(s: &State) -> Value {
    let Some(plugins) = &s.plugins else { return Value::Null };
    let installed: Vec<Value> = plugins
        .installed
        .iter()
        .enumerate()
        .map(|(n, p)| {
            let scope = PLUGIN_SCOPES.iter().find(|(v, _)| *v == p.scope).map_or(p.scope.as_str(), |(_, l)| l);
            json!({ "n": n, "id": p.id, "version": p.version, "scope": scope, "enabled": p.enabled })
        })
        .collect();
    let found: Vec<Value> = customize::search_plugins(plugins, &s.plugin_query, PLUGIN_RESULTS)
        .into_iter()
        .map(|p| json!({ "id": p.id, "name": p.name, "marketplace": p.marketplace, "description": first_sentence(&p.description) }))
        .collect();
    json!({
        "installed": installed,
        "found": found,
        "available": plugins.available.len(),
        "marketplaces": plugins.marketplaces.iter().map(|m| json!({ "name": m.name, "source": m.source })).collect::<Vec<_>>(),
    })
}

/// The actions the host's Settings page sends (`VibeSettingsPanes.swift`),
/// by name (before any `:`). A test checks the Settings and Customize
/// screens offer nothing the page lacks.
#[cfg(test)]
const PAGE_ACTIONS: &[&str] = &[
    "settings_open", "settings_close", "customize_load",
    // General
    "engine_default", "engine_refresh", "engine", "engine_setup", "engine_sign_in", "context_tip_at", "toggle_suggest_next", "failover_engine", "worktree_location", "worktree_prefix", "check_settings",
    "open_settings_json", "open_user_settings_json", "open_any",
    // Model & Reasoning
    "model", "effort", "fast_mode", "build_graph", "update_graph", "register_graph_mcp",
    // Permissions
    "mode", "initial_mode", "allow_bypass", "rules_refresh", "rule_add", "rule_remove", "sandbox_set", "sandbox_fallback", "sandbox_exclude",
    // MCP Servers
    "mcp_refresh", "mcp_import_agents", "mcp_toggle", "mcp_reconnect", "mcp_auth", "mcp_clear_auth", "remove_mcp", "add_mcp", "mcp_transport",
    // Account & Plan
    "refresh_auth", "auth_logout", "auth_login_claudeai", "auth_login_console", "toggle_usage", "refresh_usage",
    "remote_toggle", "chrome_default", "design_sign_in", "design_code", "open_url",
    // Antigravity, Makelar
    "agy_code", "agy_model", "agy_window", "agy_gcp", "agy_agent_mode", "agy_tool_permission", "agy_artifact_review", "agy_queued",
    "agy_planner", "agy_executor", "agy_skills_refresh",
    "agy_non_workspace", "agy_sandbox", "agy_show_thinking", "agy_credits", "agy_usage_refresh", "agy_key_save", "agy_key_remove",
    "mk_conn_use", "mk_conn_remove", "mk_conn_new", "mk_conn_save", "mk_approval", "mk_thinking", "mk_ask_user",
    // Customize
    "customize_refresh", "plugin_act", "plugin_query", "plugin_install", "market_add", "market_remove", "market_update",
    "skill_state", "hook_add", "hook_remove", "memory_auto", "memory_open", "memory_draft", "agent_open", "agent_add", "style", "style_add",
];

/// The plugin screens' own navigation and inputs the page keeps itself.
#[cfg(test)]
const SCREEN_ONLY: &[&str] = &[
    "toggle_settings", "settings_provider", "settings_pane", "toggle_customize", "customize_section", "hook_event", "skill_query",
];


/// Settings ▸ General ▸ Voice: the engine and its options,
/// and whether what it needs is there.
fn voice_value(s: &State) -> Value {
    use crate::voice;
    let c = crate::settings::voice_config(s.workspace.as_deref());
    json!({
        "engine": c.engine.id(),
        "engines": voice::Engine::ALL.iter().map(|e| json!([e.id(), e.label()])).collect::<Vec<_>>(),
        "model": c.model,
        "models": voice::MODELS.iter().map(|(id, label)| json!([id, label])).collect::<Vec<_>>(),
        "modelReady": voice::model_path(&c.model).is_file(),
        "whisper": voice::whisper_cli().map(|p| p.to_string_lossy().into_owned()),
        "language": c.language,
        "translate": c.translate,
        "dictionary": c.dictionary,
        "cleanup": c.cleanup,
        "cloudUrl": c.cloud_url,
        "cloudModel": c.cloud_model,
        "cloudKey": c.engine == voice::Engine::Cloud && voice::key_saved(),
        "busy": s.voice_busy,
        "outcome": outcome(&s.voice_outcome),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state with something in every list the screens show.
    fn sample_state() -> State {
        let mut s = State::default();
        s.rules = Some(vec![
            crate::permissions::Rule { rule: "Bash(npm test:*)".into(), behavior: "allow".into(), source: "localSettings".into(), description: "Any npm test command".into(), editable: true },
            crate::permissions::Rule { rule: "WebFetch(domain:docs.rs)".into(), behavior: "allow".into(), source: "userSettings".into(), description: String::new(), editable: true },
            crate::permissions::Rule { rule: "Bash(rm -rf:*)".into(), behavior: "deny".into(), source: "policySettings".into(), description: String::new(), editable: false },
        ]);
        s.sandbox = Some(crate::extras::Sandbox { supported: true, mode: "regular".into(), excluded: vec!["docker".into()], ..Default::default() });
        let mut a = crate::mcp::McpServer::new("memory", "npx", vec!["-y".into(), "@modelcontextprotocol/server-memory".into()], "local");
        a.status = "connected".into();
        a.tools = 9;
        let mut b = crate::mcp::McpServer::new("sentry", "", vec![], "user");
        b.url = "https://mcp.sentry.dev/mcp".into();
        b.transport = "http".into();
        b.status = "needs-auth".into();
        s.mcp_servers = vec![a, b];
        s.mcp_live = true;
        s.effort_levels = vec!["low".into(), "medium".into(), "high".into()];
        s.chosen_effort = "high".into();
        s.chosen_model = "claude-opus-5-5".into();
        s.fast_mode = Some(("off".into(), None));
        s.graph_available = true;
        s.graph_status = Some("Built · 1,284 functions, 3,910 links".into());
        s.workspace = Some("/ws".into());
        s.settings_check = Some(vec![("Workspace".into(), ".korupsi/settings.json".into(), vec![]), ("User".into(), "~/.claude/settings.json".into(), vec!["unknown key \"permisions\"".into()])]);
        s.auth_status.logged_in = true;
        s.auth_status.email = Some("you@example.com".into());
        s.plugins = Some(customize::Plugins {
            installed: vec![customize::InstalledPlugin { id: "superpowers@claude-plugins".into(), version: "4.1.0".into(), scope: "user".into(), enabled: true }],
            available: vec![customize::AvailablePlugin { id: "frontend-design@claude-plugins".into(), name: "frontend-design".into(), description: "Builds distinctive interfaces. More here.".into(), marketplace: "claude-plugins".into(), version: "1.0".into() }],
            marketplaces: vec![customize::Marketplace { name: "claude-plugins".into(), source: "anthropics/claude-plugins".into() }],
        });
        s.skills = Some(vec![customize::Skill { name: "pdf".into(), display_name: "pdf".into(), description: "Reads and writes PDFs.".into(), source: "plugin".into(), state: "on".into(), tokens: 120, locked_by: None, handles: Value::Null }]);
        s.hooks = Some(customize::Hooks {
            hooks: vec![customize::Hook { event: "PostToolUse".into(), matcher: "Edit|Write".into(), source: "localSettings".into(), source_label: "This project, only me".into(), kind: "command".into(), text: "cargo fmt".into(), editable: Some(Value::Null) }],
            events: vec![("PostToolUse".into(), "After a tool runs".into(), true), ("Stop".into(), "When Claude stops".into(), false)],
            locked: None,
        });
        s.agents = Some(vec![customize::Agent { name: "Explore".into(), description: "Searches the code.".into(), path: None }, customize::Agent { name: "reviewer".into(), description: "Reviews diffs.".into(), path: Some("/ws/.claude/agents/reviewer.md".into()) }]);
        s.styles = Some(customize::Styles { current: "default".into(), available: vec!["default".into(), "Explanatory".into(), "Learning".into()], user_dir: None });
        s.memory = Some(customize::Memory { files: vec![customize::MemoryFile { label: "Project".into(), description: String::new(), path: "/ws/CLAUDE.md".into(), exists: true }], auto_memory: Some((true, true)), ..Default::default() });
        s
    }

    /// Every action name in a node tree (buttons, menus, on_change, on_submit).
    fn actions(node: &Value, into: &mut std::collections::BTreeSet<String>) {
        match node {
            Value::Object(map) => {
                for (key, value) in map {
                    if matches!(key.as_str(), "action" | "onChange" | "onSubmit") {
                        if let Some(name) = value.as_str() {
                            into.insert(name.split(':').next().unwrap_or(name).to_string());
                        }
                    }
                    actions(value, into);
                }
            }
            Value::Array(list) => list.iter().for_each(|v| actions(v, into)),
            _ => {}
        }
    }

    #[test]
    fn the_page_offers_every_action_of_the_settings_and_customize_screens() {
        let mut found = std::collections::BTreeSet::new();
        let mut s = sample_state();
        s.design_url = Some("https://claude.ai/design".into());
        s.remote_url = Some("https://claude.ai/code/x".into());
        s.makelar_settings = Some(agent_backends::settings::Settings::default());
        s.agy_settings = Some(antigravity::settings::AntigravitySettings::default());
        s.chrome = Some(crate::extras::Chrome { allowed: true, installed: true, reconnect_url: "https://x".into(), ..Default::default() });
        for engine in [EngineKind::Claude, EngineKind::Antigravity] {
            s.engine = engine;
            for provider in ["general", "claude", "antigravity", "makelar"] {
                for pane in ["general", "permissions", "mcp", "account"] {
                    s.settings_provider = provider.into();
                    s.settings_pane = pane.into();
                    actions(&crate::view::settings_view(&s).to_json(), &mut found);
                }
            }
        }
        s.engine = EngineKind::Claude;
        for (section, _) in customize::SECTIONS {
            s.customize_section = section.to_string();
            actions(&crate::customize_view::customize_view(&s).to_json(), &mut found);
        }
        let missing: Vec<&String> = found.iter().filter(|a| !PAGE_ACTIONS.contains(&a.as_str()) && !SCREEN_ONLY.contains(&a.as_str())).collect();
        assert!(missing.is_empty(), "the Settings page has no control for {missing:?}");
        assert!(found.len() > 40, "the screens were drawn: {found:?}");
    }

    #[test]
    fn claude_categories_stay_visible_on_another_engine() {
        let mut s = State::default();
        let value = settings_value(&s);
        assert_eq!(value["engine"], "claude");
        assert!(value["model"]["models"].as_array().is_some_and(|m| m.len() == crate::view::MODELS.len()));
        assert_eq!(value["permissions"]["initial"], s.ask_mode(), "unset: Ask before edits");
        assert_eq!(value["permissions"]["inChat"], true);
        assert!(value["general"]["engines"].as_array().is_some_and(|e| e.len() >= EngineKind::CORE.len()));

        s.engine = EngineKind::Antigravity;
        let value = settings_value(&s);
        assert!(value["model"].is_object() && value["permissions"].is_object() && value["mcp"].is_object() && value["account"].is_object());
        assert_eq!(value["permissions"]["inChat"], false);
        assert_eq!(value["antigravity"]["inChat"], true);
        assert_eq!(customize_value(&s)["inChat"], false);
    }

    #[test]
    fn the_permissions_carry_what_the_screen_lists() {
        let mut s = State::default();
        s.rules = Some(vec![crate::permissions::Rule {
            rule: "Bash(npm test:*)".into(),
            behavior: "allow".into(),
            source: "localSettings".into(),
            description: String::new(),
            editable: true,
        }]);
        s.initial_mode = Some("plan".into());
        let value = settings_value(&s);
        let rule = &value["permissions"]["rules"][0];
        assert_eq!(rule["rule"], "Bash(npm test:*)");
        assert_eq!(rule["n"], 0, "rule_remove:<n>");
        assert_eq!(rule["editable"], true);
        assert_eq!(value["permissions"]["initial"], "plan");
        assert!(value["permissions"]["modes"].as_array().is_some_and(|m| m.iter().all(|m| m["detail"].is_string())));
    }

    #[test]
    fn mcp_servers_say_what_can_be_done_with_them() {
        let mut s = State::default();
        let mut server = crate::mcp::McpServer::new("memory", "npx", vec!["-y".into()], "local");
        server.status = "needs-auth".into();
        s.mcp_servers = vec![server];
        let value = settings_value(&s);
        let srv = &value["mcp"]["servers"][0];
        assert_eq!(srv["target"], "npx -y");
        assert_eq!(srv["removable"], true);
        assert_eq!(srv["remote"], false);
    }

    #[test]
    fn customize_lists_are_null_until_read() {
        let mut s = State::default();
        let value = customize_value(&s);
        assert!(value["plugins"].is_null() && value["skills"].is_null() && value["hooks"].is_null());
        s.styles = Some(customize::Styles { current: "default".into(), available: vec!["default".into(), "Explanatory".into()], user_dir: None });
        s.memory = Some(customize::Memory {
            files: vec![customize::MemoryFile { label: "Project".into(), description: String::new(), path: "/ws/CLAUDE.md".into(), exists: false }],
            ..Default::default()
        });
        let value = customize_value(&s);
        assert_eq!(value["styles"]["available"][1], "Explanatory");
        assert_eq!(value["memory"]["files"][0]["id"], "files:0", "memory_open:<id>");
        assert_eq!(value["memory"]["files"][0]["detail"], "/ws/CLAUDE.md");
    }

    #[test]
    fn nothing_is_published_while_the_page_is_closed() {
        let s = State::default();
        set_shown(false, false);
        assert!(!is_shown() && !is_customize_shown());
        assert!(values(&s).is_empty());
        set_shown(true, false);
        assert!(is_shown() && !is_customize_shown());
        assert_eq!(values(&s).iter().map(|(k, _)| *k).collect::<Vec<_>>(), [SETTINGS_VALUE]);
        show_customize();
        assert!(is_shown() && is_customize_shown());
        assert_eq!(values(&s).len(), 2);
        set_shown(false, false);
        assert!(!is_shown() && !is_customize_shown());
    }
}
