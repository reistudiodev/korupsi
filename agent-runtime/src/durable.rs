//! Durable workflow runs: a [`WorkflowSpec`] run whose
//! progress is a file, so it outlives the app.
//!
//! - **Checkpoints**: every finished step's output is saved in the run's
//!   record (`<data_dir>/workflows/runs/<id>.json`); a resumed run skips the
//!   steps it has, including a pipeline's finished stages.
//! - **`ask()`**: an [`WorkflowStep::Ask`] (and a `Gate`) parks the run as
//!   *Needs you* until a person answers; the answer is the step's output.
//! - **Retries**: a failed step is tried again after 5, 20 and 80 minutes,
//!   then the run fails. Finished steps are kept.
//! - **Versions**: a run keeps the spec (and its `version`) it started with.
//! - **Pool**: [`runnable`] picks what may start under a concurrency limit.
//!
//! Running a step is the caller's [`WorkflowStepExecutor`], as for
//! [`crate::workflow::run_workflow`].

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::workflow::{render_template, run_step, WorkflowSpec, WorkflowStep, WorkflowStepExecutor};

/// Minutes to wait before each retry of a failed step; after the last the
/// run fails.
pub const RETRY_MINUTES: [u64; 3] = [5, 20, 80];

/// A Gate's answer that lets the run go on.
pub const APPROVE: &str = "approve";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    NeedsYou,
    Retrying,
    Done,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::NeedsYou => "Needs you",
            Self::Retrying => "Retrying",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    pub fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// What a parked run asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAsk {
    pub step: String,
    pub title: String,
    pub question: String,
    /// A Gate: answered with Approve or Reject, not text.
    #[serde(default)]
    pub approval: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub id: String,
    /// The spec as it was when the run started.
    pub spec: WorkflowSpec,
    pub input: String,
    /// What started it: "manual", "webhook:<hook>", "schedule:<id>".
    #[serde(default)]
    pub trigger: String,
    /// The folder its steps run in.
    #[serde(default)]
    pub cwd: String,
    pub status: RunStatus,
    /// Step id → output, for every finished step (pipeline stages too).
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    /// Step id → a person's answer to its ask.
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    #[serde(default)]
    pub ask: Option<PendingAsk>,
    /// Failures of the step being tried, since its last success.
    #[serde(default)]
    pub attempts: u32,
    /// When a Retrying run may go again (seconds since 1970).
    #[serde(default)]
    pub retry_at: u64,
    #[serde(default)]
    pub error: Option<String>,
    /// The title of the step at work (or parked on).
    #[serde(default)]
    pub current: Option<String>,
    #[serde(default)]
    pub final_output: String,
    pub created_at: u64,
    pub updated_at: u64,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl RunRecord {
    pub fn new(spec: WorkflowSpec, input: &str, trigger: &str, cwd: &str) -> Self {
        let now = now_secs();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        RunRecord {
            id: format!("{}-{now}-{:04x}", spec.name, nanos & 0xffff),
            spec,
            input: input.to_string(),
            trigger: trigger.to_string(),
            cwd: cwd.to_string(),
            status: RunStatus::Queued,
            outputs: BTreeMap::new(),
            answers: BTreeMap::new(),
            ask: None,
            attempts: 0,
            retry_at: 0,
            error: None,
            current: None,
            final_output: String::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Top-level steps finished, of all.
    pub fn progress(&self) -> (usize, usize) {
        let done = self.spec.steps.iter().filter(|s| self.outputs.contains_key(s.id())).count();
        (done, self.spec.steps.len())
    }

    /// Answers the pending ask (for a Gate: [`APPROVE`] or anything else to
    /// reject) and queues the run again. False when nothing was asked.
    pub fn answer(&mut self, text: &str) -> bool {
        let Some(ask) = self.ask.take() else { return false };
        self.answers.insert(ask.step, text.to_string());
        self.status = RunStatus::Queued;
        self.updated_at = now_secs();
        true
    }

    /// Stops it for good (a finished run stays as it was).
    pub fn cancel(&mut self) {
        if !self.status.finished() {
            self.status = RunStatus::Cancelled;
            self.ask = None;
            self.updated_at = now_secs();
        }
    }

    /// Tries a failed or cancelled run again from its last checkpoint.
    pub fn retry_now(&mut self) {
        if matches!(self.status, RunStatus::Failed | RunStatus::Cancelled | RunStatus::Retrying) {
            self.status = RunStatus::Queued;
            self.attempts = 0;
            self.retry_at = 0;
            self.error = None;
            self.updated_at = now_secs();
        }
    }

    /// The spec now has another version than this run's.
    pub fn outdated(&self, current: &WorkflowSpec) -> bool {
        current.name == self.spec.name && current.version != self.spec.version
    }

    fn outputs_map(&self) -> HashMap<String, String> {
        self.outputs.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

/// The runs on disk, one file each.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(data_dir: &Path) -> Self {
        Store { dir: data_dir.join("workflows").join("runs") }
    }

    fn path(&self, id: &str) -> PathBuf {
        let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        self.dir.join(format!("{safe}.json"))
    }

    /// Writes `run` (to a temporary file first, so a crash mid-write keeps
    /// the last checkpoint).
    pub fn save(&self, run: &RunRecord) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let path = self.path(&run.id);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(run).map_err(|e| e.to_string())?;
        fs::write(&tmp, text).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    pub fn load(&self, id: &str) -> Option<RunRecord> {
        serde_json::from_str(&fs::read_to_string(self.path(id)).ok()?).ok()
    }

    /// Every run, newest first.
    pub fn list(&self) -> Vec<RunRecord> {
        let mut runs: Vec<RunRecord> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
            .filter_map(|p| serde_json::from_str(&fs::read_to_string(p).ok()?).ok())
            .collect();
        runs.sort_by(|a: &RunRecord, b: &RunRecord| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        runs
    }

    pub fn remove(&self, id: &str) {
        let _ = fs::remove_file(self.path(id));
    }

    /// After a restart: runs left Running were cut off; they queue again
    /// and go on from their last checkpoint. Returns how many.
    pub fn recover(&self) -> usize {
        let mut n = 0;
        for mut run in self.list() {
            if run.status == RunStatus::Running {
                run.status = RunStatus::Queued;
                run.current = None;
                if self.save(&run).is_ok() {
                    n += 1;
                }
            }
        }
        n
    }

    /// Deletes finished runs beyond the newest `keep`.
    pub fn prune(&self, keep: usize) {
        for run in self.list().into_iter().filter(|r| r.status.finished()).skip(keep) {
            self.remove(&run.id);
        }
    }
}

/// The ids of runs that may start now, oldest first: queued ones and
/// retries whose wait is over, as many as `max_concurrent` leaves room for
/// beside those already running.
/// Who runs a data folder's durable runs: the app while it's
/// open, `makelar-daemon` while it isn't. The holder renews the lease;
/// one not renewed for [`LEASE_FOR`] seconds is free.
pub const LEASE_FOR: u64 = 90;

fn lease_file(data_dir: &Path) -> PathBuf {
    data_dir.join("workflows").join("runner.lease")
}

/// Takes (or renews) the lease for `owner`; false while another holds it.
pub fn try_lease(data_dir: &Path, owner: &str) -> bool {
    let path = lease_file(data_dir);
    let now = now_secs();
    if let Some(v) = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) {
        let held = v["owner"].as_str().unwrap_or_default();
        let at = v["at"].as_u64().unwrap_or(0);
        if held != owner && now.saturating_sub(at) < LEASE_FOR {
            return false;
        }
    }
    let _ = fs::create_dir_all(path.parent().unwrap_or(data_dir));
    fs::write(&path, serde_json::json!({ "owner": owner, "at": now }).to_string()).is_ok()
}

/// Gives the lease up (the app closing).
pub fn release_lease(data_dir: &Path, owner: &str) {
    let path = lease_file(data_dir);
    let held = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| v["owner"].as_str().map(str::to_owned));
    if held.as_deref() == Some(owner) {
        let _ = fs::remove_file(path);
    }
}

pub fn runnable(runs: &[RunRecord], max_concurrent: usize, now: u64) -> Vec<String> {
    let running = runs.iter().filter(|r| r.status == RunStatus::Running).count();
    let free = max_concurrent.max(1).saturating_sub(running);
    let mut ready: Vec<&RunRecord> = runs
        .iter()
        .filter(|r| r.status == RunStatus::Queued || (r.status == RunStatus::Retrying && r.retry_at <= now))
        .collect();
    ready.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    ready.into_iter().take(free).map(|r| r.id.clone()).collect()
}

/// How many runs wait for a person.
pub fn needs_you(runs: &[RunRecord]) -> usize {
    runs.iter().filter(|r| r.status == RunStatus::NeedsYou).count()
}

enum Flow {
    Done(String),
    Ask(PendingAsk),
}

struct StepError {
    message: String,
    /// A step's own failure (tried again); a rejected gate isn't.
    retry: bool,
}

/// Runs `run` from its last checkpoint until it finishes, parks on an ask,
/// waits for a retry or is cancelled; `checkpoint` is called after every
/// change (save it there).
pub fn advance(run: &mut RunRecord, exec: &WorkflowStepExecutor, cancelled: &AtomicBool, checkpoint: &mut dyn FnMut(&RunRecord)) {
    run.status = RunStatus::Running;
    run.error = None;
    run.updated_at = now_secs();
    checkpoint(run);
    let steps = run.spec.steps.clone();
    let mut prev = String::new();
    for step in &steps {
        if let Some(out) = run.outputs.get(step.id()) {
            prev = out.clone();
            continue;
        }
        if cancelled.load(Ordering::Relaxed) {
            run.cancel();
            checkpoint(run);
            return;
        }
        run.current = Some(step.title().to_string());
        checkpoint(run);
        match run_durable_step(step, run, &prev, exec, cancelled, checkpoint) {
            Ok(Flow::Done(out)) => {
                run.outputs.insert(step.id().to_string(), out.clone());
                prev = out;
                run.attempts = 0;
                run.updated_at = now_secs();
                checkpoint(run);
            }
            Ok(Flow::Ask(ask)) => {
                run.status = RunStatus::NeedsYou;
                run.ask = Some(ask);
                run.updated_at = now_secs();
                checkpoint(run);
                return;
            }
            Err(e) => {
                if cancelled.load(Ordering::Relaxed) {
                    run.cancel();
                } else {
                    fail(run, e);
                }
                checkpoint(run);
                return;
            }
        }
    }
    run.status = RunStatus::Done;
    run.current = None;
    run.final_output = prev;
    run.updated_at = now_secs();
    checkpoint(run);
}

fn fail(run: &mut RunRecord, e: StepError) {
    run.error = Some(e.message);
    run.updated_at = now_secs();
    if !e.retry {
        run.status = RunStatus::Failed;
        return;
    }
    run.attempts += 1;
    match RETRY_MINUTES.get(run.attempts as usize - 1) {
        Some(minutes) => {
            run.status = RunStatus::Retrying;
            run.retry_at = now_secs() + minutes * 60;
        }
        None => run.status = RunStatus::Failed,
    }
}

fn run_durable_step(
    step: &WorkflowStep,
    run: &mut RunRecord,
    prev: &str,
    exec: &WorkflowStepExecutor,
    cancelled: &AtomicBool,
    checkpoint: &mut dyn FnMut(&RunRecord),
) -> Result<Flow, StepError> {
    match step {
        WorkflowStep::Phase { .. } | WorkflowStep::Parallel { .. } => run_step(step, &run.input, prev, &run.outputs_map(), exec, None, cancelled)
            .map(Flow::Done)
            .map_err(|message| StepError { message, retry: true }),
        WorkflowStep::Pipeline { stages, .. } => {
            let mut local = prev.to_string();
            for stage in stages {
                if let Some(out) = run.outputs.get(stage.id()) {
                    local = out.clone();
                    continue;
                }
                if cancelled.load(Ordering::Relaxed) {
                    return Err(StepError { message: "Workflow stopped.".into(), retry: false });
                }
                match run_durable_step(stage, run, &local, exec, cancelled, checkpoint)? {
                    Flow::Done(out) => {
                        run.outputs.insert(stage.id().to_string(), out.clone());
                        run.attempts = 0;
                        checkpoint(run);
                        local = out;
                    }
                    ask @ Flow::Ask(_) => return Ok(ask),
                }
            }
            Ok(Flow::Done(local))
        }
        WorkflowStep::Gate { id, title, message } => match run.answers.get(id) {
            Some(a) if a == APPROVE => Ok(Flow::Done(prev.to_string())),
            Some(_) => Err(StepError { message: format!("Rejected at “{title}”."), retry: false }),
            None => Ok(Flow::Ask(PendingAsk { step: id.clone(), title: title.clone(), question: message.clone(), approval: true })),
        },
        WorkflowStep::Ask { id, title, question } => match run.answers.get(id) {
            Some(a) => Ok(Flow::Done(a.clone())),
            None => Ok(Flow::Ask(PendingAsk {
                step: id.clone(),
                title: title.clone(),
                question: render_template(question, &run.input, prev, "", &run.outputs_map()),
                approval: false,
            })),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_runner_holds_the_lease() {
        let dir = std::env::temp_dir().join(format!("korupsi-lease-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(try_lease(&dir, "app"));
        assert!(!try_lease(&dir, "daemon"), "the app holds it");
        assert!(try_lease(&dir, "app"), "renewed");
        release_lease(&dir, "daemon");
        assert!(!try_lease(&dir, "daemon"), "only its holder gives it up");
        release_lease(&dir, "app");
        assert!(try_lease(&dir, "daemon"));
        let _ = fs::remove_dir_all(&dir);
    }
    use std::sync::{Arc, Mutex};

    fn spec() -> WorkflowSpec {
        serde_json::from_value(serde_json::json!({
            "name": "triage",
            "description": "test",
            "version": 2,
            "steps": [
                { "kind": "phase", "id": "look", "title": "Look", "prompt": "look at {{input}}" },
                { "kind": "ask", "id": "which", "title": "Which fix?", "question": "Found: {{prev}}. Which fix?" },
                { "kind": "pipeline", "id": "do", "title": "Do", "stages": [
                    { "kind": "phase", "id": "fix", "title": "Fix", "prompt": "apply {{prev}}" },
                    { "kind": "gate", "id": "ok", "title": "Ship?", "message": "Ship it?" },
                    { "kind": "phase", "id": "ship", "title": "Ship", "prompt": "ship {{step.fix}}" }
                ]}
            ]
        }))
        .unwrap()
    }

    fn echo(calls: Arc<Mutex<Vec<String>>>) -> WorkflowStepExecutor {
        Arc::new(move |prompt, _, _, _, _| {
            calls.lock().unwrap().push(prompt.to_string());
            Ok(format!("<{prompt}>"))
        })
    }

    #[test]
    fn asks_park_the_run_and_answers_resume_it_from_the_checkpoint() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let exec = echo(calls.clone());
        let stop = AtomicBool::new(false);
        let mut run = RunRecord::new(spec(), "bug 7", "manual", "/tmp");
        let mut saves = 0;
        advance(&mut run, &exec, &stop, &mut |_| saves += 1);
        assert_eq!(run.status, RunStatus::NeedsYou);
        let ask = run.ask.clone().unwrap();
        assert_eq!(ask.question, "Found: <look at bug 7>. Which fix?");
        assert!(!ask.approval && saves > 2);

        assert!(run.answer("the small one"));
        advance(&mut run, &exec, &stop, &mut |_| {});
        // The gate inside the pipeline asks next; "fix" is already saved.
        assert_eq!(run.status, RunStatus::NeedsYou);
        assert!(run.ask.as_ref().unwrap().approval);
        assert_eq!(run.outputs["fix"], "<apply the small one>");

        run.answer(APPROVE);
        advance(&mut run, &exec, &stop, &mut |_| {});
        assert_eq!(run.status, RunStatus::Done);
        assert_eq!(run.final_output, "<ship <apply the small one>>");
        // Each phase ran once, though the run was resumed twice.
        assert_eq!(calls.lock().unwrap().len(), 3);
        assert_eq!(run.progress(), (3, 3));
    }

    #[test]
    fn failures_retry_after_5_20_80_minutes_then_fail_and_rejection_does_not_retry() {
        let exec: WorkflowStepExecutor = Arc::new(|_, _, _, _, _| Err("boom".into()));
        let stop = AtomicBool::new(false);
        let mut run = RunRecord::new(spec(), "x", "manual", "/tmp");
        for (n, minutes) in RETRY_MINUTES.iter().enumerate() {
            let before = now_secs();
            advance(&mut run, &exec, &stop, &mut |_| {});
            assert_eq!((run.status, run.attempts as usize), (RunStatus::Retrying, n + 1));
            assert!(run.retry_at >= before + minutes * 60);
            assert!(runnable(std::slice::from_ref(&run), 2, before).is_empty());
            assert_eq!(runnable(std::slice::from_ref(&run), 2, run.retry_at), vec![run.id.clone()]);
        }
        advance(&mut run, &exec, &stop, &mut |_| {});
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.error.as_deref(), Some("boom"));

        let ok = echo(Arc::new(Mutex::new(Vec::new())));
        let mut run = RunRecord::new(spec(), "x", "manual", "/tmp");
        advance(&mut run, &ok, &stop, &mut |_| {});
        run.answer("a");
        advance(&mut run, &ok, &stop, &mut |_| {});
        run.answer("no");
        advance(&mut run, &ok, &stop, &mut |_| {});
        assert_eq!((run.status, run.attempts), (RunStatus::Failed, 0));
    }

    #[test]
    fn the_pool_limits_concurrency_and_the_store_recovers_cut_off_runs() {
        let dir = std::env::temp_dir().join(format!("makelar-durable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        let mut a = RunRecord::new(spec(), "a", "manual", "/tmp");
        a.status = RunStatus::Running;
        let mut b = RunRecord::new(spec(), "b", "webhook:wh_1", "/tmp");
        b.id = "b".into();
        let mut c = RunRecord::new(spec(), "c", "manual", "/tmp");
        c.id = "c".into();
        c.created_at += 1;
        for r in [&a, &b, &c] {
            store.save(r).unwrap();
        }
        let runs = store.list();
        assert_eq!(runnable(&runs, 2, now_secs()), vec!["b".to_string()]);
        assert_eq!(store.recover(), 1);
        assert_eq!(store.load(&a.id).unwrap().status, RunStatus::Queued);
        assert_eq!(runnable(&store.list(), 2, now_secs()).len(), 2);
        assert!(a.outdated(&WorkflowSpec { version: 3, ..spec() }));
        let _ = fs::remove_dir_all(&dir);
    }
}
