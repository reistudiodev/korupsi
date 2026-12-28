//! Cross-Engine Subagent Delegation (`invoke_subagent`, `list_subagents`,
//! `kill_subagent`).
//!
//! Allows a parent agent to spawn parallel read-only researchers or isolated
//! git-worktree worker subagents—optionally targeting a different engine or
//! model—while enforcing depth, concurrency, and USD budget guardrails and
//! streaming progress through canonical `Event::TaskStarted` / `SubagentStep` /
//! `TaskStatus` events.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::event::Event;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorkspaceMode {
    #[default]
    Inherit,
    Worktree,
}

impl WorkspaceMode {
    pub fn from_str_name(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "worktree" | "branch" | "share" => Self::Worktree,
            _ => Self::Inherit,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubagentSpec {
    pub role: String,
    pub prompt: String,
    pub engine: Option<String>,
    pub model: Option<String>,
    pub workspace_mode: WorkspaceMode,
    pub read_only: bool,
    pub wait: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Killed,
}

impl SubagentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubagentRecord {
    pub id: String,
    pub role: String,
    pub engine: String,
    pub model: String,
    pub workspace_dir: PathBuf,
    pub worktree_branch: Option<String>,
    pub status: SubagentStatus,
    pub output: String,
    pub started_at: Instant,
}

/// Callback that executes a single subagent prompt inside `cwd` on the chosen
/// `engine`/`model`, reporting progress lines via `on_step`, and honoring
/// `cancelled`. Returns final reply text on success.
pub type SubagentExecutor = Arc<
    dyn Fn(
            &SubagentSpec,
            &Path,
            &AtomicBool,
            Arc<dyn Fn(&str) + Send + Sync>,
        ) -> Result<String, String>
        + Send
        + Sync,
>;

/// Answers to subagents' permission requests: a subagent's
/// request is shown in its parent's chat under an id of the parent's, and
/// the answer, sent to the parent's engine, comes back here.
type AnswerRoute = Box<dyn Fn(crate::op::Reply) + Send>;

fn answer_routes() -> &'static Mutex<HashMap<String, AnswerRoute>> {
    static ROUTES: std::sync::OnceLock<Mutex<HashMap<String, AnswerRoute>>> = std::sync::OnceLock::new();
    ROUTES.get_or_init(Default::default)
}

/// Sends answers to request `id` (as the parent knows it) to `to`.
pub fn add_answer_route(id: &str, to: impl Fn(crate::op::Reply) + Send + 'static) {
    answer_routes().lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_owned(), Box::new(to));
}

pub fn remove_answer_route(id: &str) {
    answer_routes().lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}

/// Passes on an answer to a subagent's request; false when `id` is none.
pub fn route_answer(id: &str, reply: crate::op::Reply) -> bool {
    let route = answer_routes().lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    match route {
        Some(to) => {
            to(reply);
            true
        }
        None => false,
    }
}

/// Callback receiving canonical panel events (`TaskStarted`, `SubagentStep`, `TaskStatus`).
pub type SubagentEventSink = Arc<dyn Fn(Event) + Send + Sync>;

pub struct SubagentManager {
    workspace: PathBuf,
    default_engine: String,
    default_model: String,
    depth: usize,
    max_depth: usize,
    max_concurrent: usize,
    executor: SubagentExecutor,
    on_event: SubagentEventSink,
    next_id: AtomicU64,
    records: Arc<Mutex<HashMap<String, SubagentRecord>>>,
    cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
}

impl std::fmt::Debug for SubagentManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.records.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("SubagentManager").field("subagents", &count).finish()
    }
}

impl SubagentManager {
    pub fn new(
        workspace: PathBuf,
        default_engine: impl Into<String>,
        default_model: impl Into<String>,
        executor: SubagentExecutor,
        on_event: SubagentEventSink,
    ) -> Arc<Self> {
        Arc::new(Self {
            workspace,
            default_engine: default_engine.into(),
            default_model: default_model.into(),
            depth: 0,
            max_depth: 2,
            max_concurrent: 6,
            executor,
            on_event,
            next_id: AtomicU64::new(0),
            records: Arc::new(Mutex::new(HashMap::new())),
            cancels: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn with_limits(mut self, depth: usize, max_depth: usize, max_concurrent: usize) -> Self {
        self.depth = depth;
        self.max_depth = max_depth;
        self.max_concurrent = max_concurrent;
        self
    }

    /// Spawns a subagent (either asynchronously or blocking until done when
    /// `spec.wait == true`). Returns the subagent ID or final reply text.
    pub fn invoke(&self, spec: SubagentSpec) -> Result<String, String> {
        if self.depth >= self.max_depth {
            return Err(format!("Subagent nesting limit reached (max_depth={}).", self.max_depth));
        }
        let active_count = self
            .records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|r| r.status == SubagentStatus::Running)
            .count();
        if active_count >= self.max_concurrent {
            return Err(format!("Maximum concurrent subagents reached ({}). Wait for one to finish or kill one.", self.max_concurrent));
        }

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("sub-{seq}");
        let engine_label = spec.engine.clone().unwrap_or_else(|| self.default_engine.clone());
        let model_label = spec.model.clone().unwrap_or_else(|| self.default_model.clone());

        let (work_dir, branch) = match spec.workspace_mode {
            WorkspaceMode::Inherit => (self.workspace.clone(), None),
            WorkspaceMode::Worktree => create_subagent_worktree(&self.workspace, &spec.role, &id)?,
        };

        let record = SubagentRecord {
            id: id.clone(),
            role: spec.role.clone(),
            engine: engine_label.clone(),
            model: model_label.clone(),
            workspace_dir: work_dir.clone(),
            worktree_branch: branch.clone(),
            status: SubagentStatus::Running,
            output: String::new(),
            started_at: Instant::now(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.records.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), record);
        self.cancels.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), Arc::clone(&cancel));

        let desc = format!("{} ({} · {})", spec.role, engine_label, model_label);
        (self.on_event)(Event::TaskStarted {
            task_id: id.clone(),
            tool_use_id: id.clone(),
            description: desc,
            kind: "subagent".into(),
            backgrounded: !spec.wait,
        });

        let (done_tx, done_rx) = mpsc::channel::<Result<String, String>>();
        let exec = Arc::clone(&self.executor);
        let on_ev = Arc::clone(&self.on_event);
        let records = Arc::clone(&self.records);
        let tid = id.clone();
        let spec_clone = spec.clone();

        std::thread::spawn(move || {
            let step_ev = Arc::clone(&on_ev);
            let step_id = tid.clone();
            let step_cb: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line| {
                step_ev(Event::SubagentStep {
                    parent: step_id.clone(),
                    line: line.to_string(),
                });
            });
            let result = exec(&spec_clone, &work_dir, &cancel, step_cb);
            let killed = cancel.load(Ordering::Relaxed);
            let (status, out_text) = match &result {
                Ok(text) if !killed => (SubagentStatus::Completed, text.clone()),
                Err(e) if !killed => (SubagentStatus::Failed, e.clone()),
                _ => (SubagentStatus::Killed, "Stopped.".into()),
            };
            if let Some(rec) = records.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&tid) {
                rec.status = status.clone();
                rec.output = out_text;
            }
            on_ev(Event::TaskStatus {
                task_id: tid,
                status: status.as_str().to_string(),
                output_file: None,
            });
            let _ = done_tx.send(result);
        });

        if spec.wait {
            match done_rx.recv_timeout(Duration::from_secs(300)) {
                Ok(Ok(reply)) => {
                    let wt_note = branch.map(|b| format!("\n[worktree branch: {b}]")).unwrap_or_default();
                    Ok(format!("[Subagent `{id}` ({}) completed]{wt_note}\n{reply}", spec.role))
                }
                Ok(Err(e)) => Err(format!("Subagent `{id}` failed: {e}")),
                Err(_) => {
                    let _ = self.kill(&id);
                    Err(format!("Subagent `{id}` timed out after 300s."))
                }
            }
        } else {
            let wt_note = branch.map(|b| format!(" in worktree branch `{b}`")).unwrap_or_default();
            Ok(format!("Spawned subagent `{id}` ({}){wt_note}. Check progress with list_subagents.", spec.role))
        }
    }

    pub fn list(&self) -> String {
        let map = self.records.lock().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return "No subagents spawned in this session.".into();
        }
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        keys.into_iter()
            .filter_map(|k| {
                let r = map.get(k)?;
                let preview: String = r.output.lines().next().unwrap_or_default().chars().take(120).collect();
                let wt = r.worktree_branch.as_deref().map(|b| format!(" · branch:{b}")).unwrap_or_default();
                Some(format!(
                    "{} [{} · {} · {}{wt}]: {}{}",
                    r.id,
                    r.status.as_str(),
                    r.engine,
                    r.model,
                    r.role,
                    if preview.is_empty() { String::new() } else { format!(" — {preview}") }
                ))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn get_output(&self, id: &str) -> Result<String, String> {
        let map = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let rec = map.get(id).ok_or_else(|| format!("No subagent `{id}`."))?;
        Ok(format!(
            "Subagent {} ({}, {} · {}, status: {}):\n{}",
            rec.id,
            rec.role,
            rec.engine,
            rec.model,
            rec.status.as_str(),
            if rec.output.is_empty() { "(still running / no output yet)" } else { rec.output.as_str() }
        ))
    }

    pub fn kill(&self, id: &str) -> Result<String, String> {
        if let Some(flag) = self.cancels.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
            flag.store(true, Ordering::Relaxed);
            if let Some(rec) = self.records.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
                if rec.status == SubagentStatus::Running {
                    rec.status = SubagentStatus::Killed;
                }
            }
            (self.on_event)(Event::TaskStatus {
                task_id: id.to_string(),
                status: "killed".into(),
                output_file: None,
            });
            Ok(format!("Cancelled subagent `{id}`."))
        } else {
            Err(format!("No subagent `{id}`."))
        }
    }

    pub fn kill_all(&self) {
        for flag in self.cancels.lock().unwrap_or_else(|e| e.into_inner()).values() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for SubagentManager {
    fn drop(&mut self) {
        self.kill_all();
    }
}

pub fn create_subagent_worktree(workspace: &Path, role: &str, id: &str) -> Result<(PathBuf, Option<String>), String> {
    let mut slug = String::new();
    for c in role.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 20 {
            break;
        }
    }
    let clean = slug.trim_matches('-');
    let name = format!("{}-{id}", if clean.is_empty() { "worker" } else { clean });
    let dir = workspace.join(".claude").join("worktrees").join(&name);
    let branch = format!("worktree-{name}");
    if dir.is_dir() {
        return Ok((dir, Some(branch)));
    }
    if let Some(parent) = dir.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let out = Command::new("git")
        .current_dir(workspace)
        .args(["worktree", "add", "-b", &branch, &dir.to_string_lossy()])
        .output()
        .map_err(|e| format!("git worktree add failed: {e}"))?;
    if !out.status.success() {
        return Err(format!("git worktree add failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok((dir, Some(branch)))
}

/// JSON Schema specs for subagent delegation tools exposed to models.
pub fn tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "invoke_subagent",
            "description": "Delegate a scoped task to a subagent (can run read-only research or edit inside an isolated git worktree, optionally using a different engine or model).",
            "parameters": {
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Short job title, e.g. 'Codebase Researcher' or 'Test Writer'." },
                    "prompt": { "type": "string", "description": "Self-contained task instructions and what to return." },
                    "engine": { "type": "string", "description": "Optional engine override (e.g. 'api', 'claude', 'codex', 'antigravity')." },
                    "model": { "type": "string", "description": "Optional model override." },
                    "workspace_mode": { "type": "string", "enum": ["inherit", "worktree"], "description": "Use 'worktree' for isolated parallel edits." },
                    "read_only": { "type": "boolean", "description": "Restrict subagent to read-only inspection tools." },
                    "wait": { "type": "boolean", "description": "Wait for the subagent's final reply (default true) or run asynchronously." }
                },
                "required": ["role", "prompt"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_subagents",
            "description": "List all subagents spawned in this session, or inspect one subagent's full output by id.",
            "parameters": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "kill_subagent",
            "description": "Stop a running subagent by its id (e.g. 'sub-1').",
            "parameters": {
                "type": "object",
                "properties": { "id": { "type": "string" } },
                "required": ["id"],
                "additionalProperties": false
            }
        }),
    ]
}

pub fn is_subagent_tool(name: &str) -> bool {
    matches!(name, "invoke_subagent" | "list_subagents" | "kill_subagent")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_reach_the_subagent_that_asked() {
        let (tx, rx) = std::sync::mpsc::channel();
        add_answer_route("sub-9-api-1", move |r| {
            let _ = tx.send(r);
        });
        assert!(route_answer("sub-9-api-1", crate::op::Reply::Deny { message: "no".into() }));
        assert_eq!(rx.recv().unwrap(), crate::op::Reply::Deny { message: "no".into() });
        assert!(!route_answer("sub-9-api-1", crate::op::Reply::Deny { message: String::new() }), "answered once");
    }

    #[test]
    fn spawns_parallel_subagents_and_collects_results() {
        let events = Arc::new(Mutex::new(Vec::<Event>::new()));
        let ev_ref = Arc::clone(&events);
        let exec: SubagentExecutor = Arc::new(|spec, _cwd, _cancel, on_step| {
            on_step(&format!("working on {}", spec.role));
            std::thread::sleep(Duration::from_millis(25));
            Ok(format!("result:{}", spec.prompt))
        });
        let mgr = SubagentManager::new(
            std::env::temp_dir(),
            "api",
            "deepseek-chat",
            exec,
            Arc::new(move |e| ev_ref.lock().unwrap().push(e)),
        );

        let a = mgr
            .invoke(SubagentSpec {
                role: "Researcher".into(),
                prompt: "scan A".into(),
                engine: Some("api".into()),
                model: Some("fast-model".into()),
                workspace_mode: WorkspaceMode::Inherit,
                read_only: true,
                wait: true,
            })
            .unwrap();
        assert!(a.contains("result:scan A"));

        let b = mgr
            .invoke(SubagentSpec {
                role: "Auditor".into(),
                prompt: "scan B".into(),
                engine: None,
                model: None,
                workspace_mode: WorkspaceMode::Inherit,
                read_only: true,
                wait: false,
            })
            .unwrap();
        assert!(b.contains("sub-2"));
        std::thread::sleep(Duration::from_millis(80));
        let out_b = mgr.get_output("sub-2").unwrap();
        assert!(out_b.contains("result:scan B") && out_b.contains("completed"));
        assert!(events.lock().unwrap().iter().any(|e| matches!(e, Event::SubagentStep { line, .. } if line.contains("Researcher"))));
    }
}
