//! Everything a conversation has going on in the background, in one list:
//! the engine's subagents and background commands, swarm
//! workers, a `/workflow` run, the folder's dev servers, the side chat and
//! an active `/goal`. Each running one can be stopped from the Tasks pane.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agent_runtime::swarm::WorkerStatus;

use crate::state::State;

/// A `/workflow` run: its name and the flag that stops it.
#[derive(Debug, Clone)]
pub struct WorkflowRun {
    pub name: String,
    pub cancel: Arc<AtomicBool>,
}

impl WorkflowRun {
    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// "Subagent", "Background command", "Swarm worker", "Workflow",
    /// "Dev server", "Side chat", "Goal".
    pub kind: &'static str,
    pub title: String,
    pub status: String,
    pub running: bool,
    /// The engine's task id, when the engine runs it (Output, Steps).
    pub task_id: Option<String>,
    /// What Stop sends (None: can't be stopped from here).
    pub stop: Option<String>,
}

/// The conversation's background work, running first. `servers`: the
/// folder's dev servers (name, url).
pub fn entries(s: &State, servers: &[(String, Option<String>)]) -> Vec<Entry> {
    let mut out = Vec::new();
    for t in s.tasks.iter().rev() {
        let kind = if t.kind == "local_agent" { "Subagent" } else if t.backgrounded { "Background command" } else { "Command" };
        out.push(Entry {
            kind,
            title: if t.description.is_empty() { t.task_id.clone() } else { t.description.clone() },
            status: t.status.clone(),
            running: t.running(),
            task_id: Some(t.task_id.clone()),
            stop: t.running().then(|| format!("stop_task:{}", t.task_id)),
        });
    }
    if let Some(board) = &s.swarm_board {
        for m in board.snapshot().members {
            let running = matches!(m.status, WorkerStatus::Working | WorkerStatus::Waiting);
            out.push(Entry {
                kind: "Swarm worker",
                title: format!("@{} · {}", m.name, m.engine),
                status: m.status.as_str().to_owned(),
                running,
                task_id: None,
                stop: running.then(|| format!("swarm_kill:{}", m.name)),
            });
        }
    }
    if let Some(w) = &s.workflow {
        out.push(Entry {
            kind: "Workflow",
            title: format!("/workflow {}", w.name),
            status: if w.stopping() { "stopping".into() } else { "running".into() },
            running: true,
            task_id: None,
            stop: (!w.stopping()).then(|| "workflow_stop".to_owned()),
        });
    }
    for (name, url) in servers {
        out.push(Entry {
            kind: "Dev server",
            title: name.clone(),
            status: url.clone().unwrap_or_else(|| "running".into()),
            running: true,
            task_id: None,
            stop: Some(format!("preview_stop:{name}")),
        });
    }
    if s.side.busy() {
        let q = s.side.turns.last().map(|t| t.question.clone()).unwrap_or_default();
        out.push(Entry { kind: "Side chat", title: q, status: "answering".into(), running: true, task_id: None, stop: None });
    }
    if let Some(g) = &s.goal {
        let status = if g.paused { "paused".to_owned() } else { format!("turn {} of {}", g.turns + 1, g.max) };
        out.push(Entry { kind: "Goal", title: g.objective.clone(), status, running: !g.paused, task_id: None, stop: (!g.paused).then(|| "goal_pause".to_owned()) });
    }
    // Running first, each group in the order above.
    out.sort_by_key(|e| !e.running);
    out
}

/// How many are running: the header's "▶ N tasks" chip.
pub fn running(s: &State) -> usize {
    entries(s, &[]).iter().filter(|e| e.running).count()
}

/// What a queued message waits for, when it's background work rather than
/// the turn: "waits for: 2 subagents" (the queue card says it).
pub fn blocking(s: &State) -> Option<String> {
    let running: Vec<Entry> = entries(s, &[]).into_iter().filter(|e| e.running && e.kind != "Side chat" && e.kind != "Goal").collect();
    match running.as_slice() {
        [] => None,
        [one] => Some(format!("{}: {}", one.kind.to_lowercase(), one.title)),
        many => Some(format!("{} background tasks", many.len())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::BgTask;

    fn task(id: &str, kind: &str, status: &str) -> BgTask {
        BgTask { task_id: id.into(), tool_use_id: id.into(), description: format!("do {id}"), kind: kind.into(), status: status.into(), backgrounded: true, output_file: None }
    }

    #[test]
    fn every_kind_of_background_work_is_listed_running_first() {
        let mut s = State::default();
        s.tasks = vec![task("a", "local_agent", "completed"), task("b", "shell", "running")];
        s.workflow = Some(WorkflowRun { name: "pr-review".into(), cancel: Arc::new(AtomicBool::new(false)) });
        s.side.ask("why?");
        let list = entries(&s, &[("web".into(), Some("http://localhost:3000".into()))]);
        let kinds: Vec<&str> = list.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["Background command", "Workflow", "Dev server", "Side chat", "Subagent"]);
        assert_eq!(list[0].stop.as_deref(), Some("stop_task:b"));
        assert_eq!(list[1].stop.as_deref(), Some("workflow_stop"));
        assert_eq!(list[2].stop.as_deref(), Some("preview_stop:web"));
        assert!(list[4].stop.is_none() && !list[4].running);
        assert_eq!(running(&s), 3, "dev servers are counted in the pane only");
        assert_eq!(blocking(&s).as_deref(), Some("2 background tasks"));
    }

    #[test]
    fn a_stopping_workflow_has_no_stop_button() {
        let mut s = State::default();
        let cancel = Arc::new(AtomicBool::new(true));
        s.workflow = Some(WorkflowRun { name: "x".into(), cancel });
        let e = &entries(&s, &[])[0];
        assert_eq!((e.status.as_str(), e.stop.is_none()), ("stopping", true));
        assert_eq!(blocking(&s).as_deref(), Some("workflow: /workflow x"));
    }
}
