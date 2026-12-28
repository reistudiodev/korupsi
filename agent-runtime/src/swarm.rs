//! Cross-Engine Swarm Mode (`/swarm`).
//!
//! Coordinates a team of named workers (each optionally running a different
//! engine/model and isolated in its own git worktree) around a shared durable
//! message board (`<data_dir>/swarms/<id>/board.jsonl` + `roster.json`).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::subagent::{create_subagent_worktree, SubagentExecutor, SubagentSpec, WorkspaceMode};

const MAX_SWARM_WORKERS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkerStatus {
    Waiting,
    Working,
    Done,
    Failed,
    Killed,
}

impl WorkerStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmMember {
    pub name: String,
    pub engine: String,
    pub model: String,
    pub brief: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub status: WorkerStatus,
    pub last_reply: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmMessage {
    pub seq: u64,
    pub at: u64,
    pub from: String,
    pub to: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmState {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub members: Vec<SwarmMember>,
    pub messages: Vec<SwarmMessage>,
}

pub struct SwarmBoard {
    dir: PathBuf,
    workspace: PathBuf,
    state: Mutex<SwarmState>,
    cancels: Mutex<std::collections::HashMap<String, Arc<AtomicBool>>>,
    executor: Option<SubagentExecutor>,
}

impl std::fmt::Debug for SwarmBoard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let id = self.state.lock().map(|s| s.id.clone()).unwrap_or_default();
        f.debug_struct("SwarmBoard").field("id", &id).finish()
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl SwarmBoard {
    pub fn create(
        data_dir: &Path,
        title: impl Into<String>,
        workspace: PathBuf,
        executor: Option<SubagentExecutor>,
    ) -> Result<Arc<Self>, String> {
        let id = format!("swarm-{}", now_secs());
        let dir = data_dir.join("swarms").join(&id);
        fs::create_dir_all(&dir).map_err(|e| format!("create swarm dir: {e}"))?;
        let state = SwarmState {
            id,
            title: title.into(),
            workspace: workspace.to_string_lossy().into_owned(),
            members: Vec::new(),
            messages: Vec::new(),
        };
        let board = Arc::new(Self {
            dir,
            workspace,
            state: Mutex::new(state),
            cancels: Mutex::new(std::collections::HashMap::new()),
            executor,
        });
        board.persist_roster();
        Ok(board)
    }

    pub fn snapshot(&self) -> SwarmState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Adds a named worker, optionally creates an isolated git worktree,
    /// posts the public `@name` brief on `board.jsonl`, and launches execution
    /// when an executor is attached.
    pub fn add_worker(
        self: &Arc<Self>,
        name: &str,
        engine: &str,
        model: &str,
        brief: &str,
        workspace_mode: WorkspaceMode,
    ) -> Result<SwarmMember, String> {
        let clean_name = sanitize_worker_name(name)?;
        {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.members.iter().any(|m| m.name == clean_name && m.status != WorkerStatus::Killed) {
                return Err(format!("Worker `{clean_name}` already exists in this swarm."));
            }
            let alive = st.members.iter().filter(|m| m.status != WorkerStatus::Killed).count();
            if alive >= MAX_SWARM_WORKERS {
                return Err(format!("Swarm worker limit reached (max {MAX_SWARM_WORKERS})."));
            }
        }

        let (work_dir, branch) = match workspace_mode {
            WorkspaceMode::Inherit => (self.workspace.clone(), None),
            WorkspaceMode::Worktree => create_subagent_worktree(&self.workspace, &clean_name, "swarm")?,
        };
        let member = SwarmMember {
            name: clean_name.clone(),
            engine: engine.to_string(),
            model: model.to_string(),
            brief: brief.to_string(),
            worktree_path: (workspace_mode == WorkspaceMode::Worktree).then(|| work_dir.to_string_lossy().into_owned()),
            branch,
            status: if self.executor.is_some() { WorkerStatus::Working } else { WorkerStatus::Waiting },
            last_reply: String::new(),
        };
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.members.push(member.clone());
        }
        self.persist_roster();
        self.post("coordinator", Some(&clean_name), &format!("@{clean_name} {brief}"));

        if let Some(exec) = &self.executor {
            let cancel = Arc::new(AtomicBool::new(false));
            self.cancels.lock().unwrap_or_else(|e| e.into_inner()).insert(clean_name.clone(), Arc::clone(&cancel));
            let board_ref = Arc::clone(self);
            let exec_ref = Arc::clone(exec);
            let wname = clean_name.clone();
            let spec = SubagentSpec {
                role: format!("Swarm Worker @{clean_name}"),
                prompt: format!(
                    "You are swarm worker `{clean_name}` on a shared team board.\nAssignment:\n{brief}\n\nReport concise results and files modified when done."
                ),
                engine: (!engine.is_empty()).then(|| engine.to_string()),
                model: (!model.is_empty()).then(|| model.to_string()),
                workspace_mode: WorkspaceMode::Inherit, // worktree already created above
                read_only: false,
                wait: true,
            };
            std::thread::spawn(move || {
                let res = exec_ref(&spec, &work_dir, &cancel, Arc::new(|_| {}));
                let killed = cancel.load(Ordering::Relaxed);
                let (status, reply) = match res {
                    Ok(txt) if !killed => (WorkerStatus::Done, txt),
                    Err(e) if !killed => (WorkerStatus::Failed, e),
                    _ => (WorkerStatus::Killed, "Worker killed.".into()),
                };
                {
                    let mut st = board_ref.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(m) = st.members.iter_mut().find(|m| m.name == wname) {
                        m.status = status.clone();
                        m.last_reply = reply.clone();
                    }
                }
                board_ref.persist_roster();
                let preview: String = reply.chars().take(600).collect();
                board_ref.post(&wname, Some("coordinator"), &format!("[{}] {preview}", status.as_str()));
            });
        }
        Ok(member)
    }

    pub fn post(&self, from: &str, to: Option<&str>, body: &str) -> SwarmMessage {
        let msg = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let seq = st.messages.len() as u64 + 1;
            let msg = SwarmMessage {
                seq,
                at: now_secs(),
                from: from.to_string(),
                to: to.map(str::to_string),
                body: body.to_string(),
            };
            st.messages.push(msg.clone());
            msg
        };
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(self.dir.join("board.jsonl")) {
            let _ = writeln!(f, "{}", serde_json::to_string(&msg).unwrap_or_default());
        }
        msg
    }

    pub fn switch_model(&self, name: &str, new_model: &str) -> Result<String, String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let m = st.members.iter_mut().find(|m| m.name == name).ok_or_else(|| format!("No worker `{name}`."))?;
        if m.status == WorkerStatus::Killed {
            return Err(format!("Worker `{name}` is killed."));
        }
        m.model = new_model.to_string();
        drop(st);
        self.persist_roster();
        self.post("coordinator", Some(name), &format!("Switched @{name} model to `{new_model}`."));
        Ok(format!("Switched `{name}` to model `{new_model}`."))
    }

    pub fn kill_worker(&self, name: &str) -> Result<String, String> {
        if let Some(flag) = self.cancels.lock().unwrap_or_else(|e| e.into_inner()).get(name) {
            flag.store(true, Ordering::Relaxed);
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let m = st.members.iter_mut().find(|m| m.name == name).ok_or_else(|| format!("No worker `{name}`."))?;
        m.status = WorkerStatus::Killed;
        drop(st);
        self.persist_roster();
        self.post("coordinator", Some(name), &format!("Worker @{name} stopped."));
        Ok(format!("Killed swarm worker `{name}`."))
    }

    /// Merges a finished worker's isolated worktree branch back into the main
    /// workspace branch via `git merge --no-ff`.
    pub fn merge_worker_branch(&self, name: &str) -> Result<String, String> {
        let branch = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let m = st.members.iter().find(|m| m.name == name).ok_or_else(|| format!("No worker `{name}`."))?;
            m.branch.clone().ok_or_else(|| format!("Worker `{name}` did not run in a separate worktree branch."))?
        };
        let out = Command::new("git")
            .current_dir(&self.workspace)
            .args(["merge", "--no-ff", &branch, "-m", &format!("Merge swarm worker @{name} ({branch})")])
            .output()
            .map_err(|e| format!("git merge failed: {e}"))?;
        if !out.status.success() {
            return Err(format!("Merge of `{branch}` had conflicts or failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        self.post("coordinator", None, &format!("Merged branch `{branch}` from @{name}."));
        Ok(format!("Merged `{branch}` into workspace."))
    }

    pub fn status_summary(&self) -> String {
        let st = self.snapshot();
        let mut out = format!("Swarm “{}” ({})\nRoster ({}):\n", st.title, st.id, st.members.len());
        for m in &st.members {
            let br = m.branch.as_deref().map(|b| format!(" · branch:{b}")).unwrap_or_default();
            out.push_str(&format!("- @{} [{} · {} · {}{br}]\n", m.name, m.status.as_str(), m.engine, m.model));
        }
        if !st.messages.is_empty() {
            out.push_str("\nRecent board messages:\n");
            for msg in st.messages.iter().rev().take(12).rev() {
                let target = msg.to.as_deref().map(|t| format!(" -> @{t}")).unwrap_or_default();
                let body: String = msg.body.chars().take(200).collect();
                out.push_str(&format!("#{} {}{target}: {body}\n", msg.seq, msg.from));
            }
        }
        out
    }

    fn persist_roster(&self) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let _ = fs::write(
            self.dir.join("roster.json"),
            serde_json::to_string_pretty(&*st).unwrap_or_default(),
        );
    }
}

fn sanitize_worker_name(raw: &str) -> Result<String, String> {
    let name: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        .take(24)
        .collect();
    if name.is_empty() || name == "all" || name == "coordinator" || name.starts_with("coordinator-") {
        return Err(format!("Invalid worker name `{raw}`."));
    }
    Ok(name)
}

/// JSON Schema specs for Swarm tools exposed to models.
pub fn tool_specs() -> Vec<Value> {
    vec![
        json!({
            "name": "swarm_add",
            "description": "Add a named worker to the shared swarm board (optionally on a different engine/model and in an isolated git worktree) and post its brief.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Lowercase worker roster name (e.g. 'backend', 'tests')." },
                    "brief": { "type": "string", "description": "Clear assignment: what the worker owns and what done looks like." },
                    "engine": { "type": "string", "description": "Optional engine override (e.g. 'api', 'claude', 'codex', 'antigravity')." },
                    "model": { "type": "string", "description": "Optional model override." },
                    "workspace": { "type": "string", "enum": ["inherit", "worktree"] }
                },
                "required": ["name", "brief"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "swarm_post",
            "description": "Post a message on the shared swarm board (optionally addressing a specific worker via `to`).",
            "parameters": {
                "type": "object",
                "properties": {
                    "to": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["message"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "swarm_status",
            "description": "Read the swarm roster, worker states, branches, and recent board messages.",
            "parameters": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "swarm_switch_model",
            "description": "Switch a swarm worker to another model without killing it.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "model": { "type": "string" }
                },
                "required": ["name", "model"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "swarm_kill",
            "description": "Stop and mark a swarm worker as killed.",
            "parameters": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
                "additionalProperties": false
            }
        }),
    ]
}

pub fn is_swarm_tool(name: &str) -> bool {
    matches!(name, "swarm_add" | "swarm_post" | "swarm_status" | "swarm_switch_model" | "swarm_kill")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swarm_board_adds_parallel_workers_posts_and_switches_models() {
        let dir = std::env::temp_dir().join(format!("makelar-swarm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let exec: SubagentExecutor = Arc::new(|spec, _cwd, _cancel, _| Ok(format!("done {}", spec.role)));
        let board = SwarmBoard::create(&dir, "Refactor Auth", dir.clone(), Some(exec)).unwrap();

        board.add_worker("backend", "api", "deepseek-chat", "Update auth middleware", WorkspaceMode::Inherit).unwrap();
        board.add_worker("tests", "codex", "gpt-5.3-codex", "Add integration tests", WorkspaceMode::Inherit).unwrap();
        std::thread::sleep(Duration::from_millis(80));

        board.switch_model("tests", "o3").unwrap();
        let snap = board.snapshot();
        assert_eq!(snap.members.len(), 2);
        assert!(snap.members.iter().all(|m| m.status == WorkerStatus::Done));
        assert_eq!(snap.members[1].model, "o3");
        assert!(snap.messages.len() >= 4);
        assert!(board.status_summary().contains("@backend"));

        let _ = fs::remove_dir_all(&dir);
    }

    use std::time::Duration;
}
