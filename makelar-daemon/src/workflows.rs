//! Durable workflow runs while the app is closed: Makelar
//! Code queues and runs them while it's open; once it has been gone for
//! `durable::LEASE_FOR` seconds, the daemon takes its runner lease and
//! goes on with them on the same API connection, and gives them back when
//! the app returns. `makelar-daemon workflows` lists them.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use agent_runtime::durable::{self, RunStatus};
use agent_runtime::workflow::WorkflowStepExecutor;
use serde_json::Value;

use crate::daemon::{LiveExecutor, TurnExecutor};
use crate::protocol::CreateSessionParams;

const OWNER: &str = "daemon";

/// Makelar Code's data folders (one per install).
pub fn data_dirs() -> Vec<PathBuf> {
    let Some(root) = korupsi_plugin_sdk::dirs::plugin_data_root() else { return Vec::new() };
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("makelar-code")
        })
        .map(|e| e.path())
        .filter(|p| p.join("workflows").join("runs").is_dir())
        .collect()
}

/// The API connection Makelar Code uses for `workspace`, as the daemon's
/// session parameters.
fn connection(data_dir: &Path, workspace: &str) -> Result<CreateSessionParams, String> {
    let makelar = agent_runtime::grok::data_dir_for(data_dir, "makelar-code");
    let settings = agent_backends::settings::Settings::load(Some(&makelar), Some(workspace));
    let base_url = settings.base_url.clone().filter(|u| !u.trim().is_empty()).ok_or("No API connection in Makelar's settings")?;
    if settings.model.trim().is_empty() {
        return Err("The API connection has no model".into());
    }
    Ok(CreateSessionParams {
        workspace: workspace.to_owned(),
        engine: if settings.api_type.as_deref() == Some("anthropic") { "anthropic".into() } else { settings.provider.clone() },
        model: settings.model.clone(),
        base_url: Some(base_url),
        api_key: agent_backends::keychain::resolve_key(&settings),
        prompt: None,
        title: None,
        client_request_id: None,
    })
}

/// A workflow step run unattended, as the app runs them; a read-only step
/// is refused anything that would ask (edits, commands).
fn executor(params: CreateSessionParams, turns: Arc<dyn TurnExecutor>) -> WorkflowStepExecutor {
    Arc::new(move |prompt, _engine, model, read_only, _cancel| {
        let mut p = params.clone();
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            p.model = m.to_owned();
        }
        let approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync> =
            Arc::new(move |_tool, _input| if read_only { (false, Some("This step only reads.".into())) } else { (true, None) });
        turns.execute_turn("workflow", &p, prompt, Arc::new(|_, _| {}), approve)
    })
}

/// One pass over one data folder: its runs that may go, run in turn
/// (the lease renewed between steps). How many it advanced.
pub fn pump(data_dir: &Path, turns: Arc<dyn TurnExecutor>) -> usize {
    if !durable::try_lease(data_dir, OWNER) {
        return 0;
    }
    let store = durable::Store::new(data_dir);
    // Runs the app left mid-step go on from their checkpoint.
    store.recover();
    let runs = store.list();
    let mut advanced = 0;
    for id in durable::runnable(&runs, 1, durable::now_secs()) {
        let Some(mut run) = store.load(&id) else { continue };
        let exec = match connection(data_dir, &run.cwd) {
            Ok(params) => executor(params, turns.clone()),
            Err(e) => {
                run.status = RunStatus::Failed;
                run.error = Some(format!("{e} (run by makelar-daemon while the app was closed)"));
                let _ = store.save(&run);
                continue;
            }
        };
        let cancelled = AtomicBool::new(false);
        durable::advance(&mut run, &exec, &cancelled, &mut |r| {
            let _ = store.save(r);
            durable::try_lease(data_dir, OWNER);
        });
        advanced += 1;
    }
    advanced
}

/// Runs every data folder's runs every half minute, for good.
pub fn spawn_runner() {
    std::thread::spawn(|| loop {
        for dir in data_dirs() {
            pump(&dir, Arc::new(LiveExecutor::new()));
        }
        std::thread::sleep(Duration::from_secs(30));
    });
}

/// `makelar-daemon workflows`: every folder's runs, newest first.
pub fn list_text() -> String {
    let mut out = String::new();
    for dir in data_dirs() {
        for run in durable::Store::new(&dir).list().into_iter().take(20) {
            let (done, all) = run.progress();
            out.push_str(&format!("{}\t{}\t{}/{}\t{}\t{}\n", run.id, run.status.label(), done, all, run.spec.name, run.cwd));
        }
    }
    if out.is_empty() {
        out.push_str("No workflow runs.\n");
    }
    out
}

/// `workflow/list` over the daemon's RPC: the same runs as [`list_text`].
pub fn list_json() -> Value {
    let mut runs = Vec::new();
    for dir in data_dirs() {
        for run in durable::Store::new(&dir).list().into_iter().take(20) {
            let (done, all) = run.progress();
            runs.push(serde_json::json!({
                "id": run.id, "status": run.status.label(), "done": done, "steps": all,
                "name": run.spec.name, "cwd": run.cwd, "ask": run.ask,
            }));
        }
    }
    serde_json::json!({ "runs": runs })
}

/// `makelar-daemon workflow start <name> [input]`: queues a
/// run of the workflow `name` from `cwd`'s `.korupsi/workflows` (or a
/// built-in one) in Makelar Code's data folder. Whoever holds the runner
/// lease runs it: the app while it's open, else `makelar-daemon start`.
pub fn start(name: &str, input: &str, cwd: &str) -> Result<String, String> {
    let dir = data_dirs()
        .into_iter()
        .next()
        .or_else(|| korupsi_plugin_sdk::dirs::plugin_data_root().map(|r| r.join("makelar-code")))
        .ok_or("Makelar Code's data folder wasn't found.")?;
    start_in(&dir, name, input, cwd)
}

fn start_in(data_dir: &Path, name: &str, input: &str, cwd: &str) -> Result<String, String> {
    let ws = (!cwd.is_empty()).then(|| Path::new(cwd));
    let spec = agent_runtime::workflow::discover_workflows(ws)
        .into_iter()
        .find(|w| w.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("No workflow “{name}” in {cwd}/.korupsi/workflows or the built-in ones."))?;
    let run = durable::RunRecord::new(spec, input, "cli", cwd);
    durable::Store::new(data_dir).save(&run)?;
    Ok(run.id)
}

/// `resume`, `cancel` or `signal` (answer the question a run waits on) for
/// the run `id`, in whichever data folder has it.
pub fn act(action: &str, id: &str, payload: &str) -> Result<String, String> {
    for dir in data_dirs() {
        if let Some(msg) = act_in(&dir, action, id, payload)? {
            return Ok(msg);
        }
    }
    Err(format!("No workflow run {id}. `makelar-daemon workflow list` shows them."))
}

fn act_in(data_dir: &Path, action: &str, id: &str, payload: &str) -> Result<Option<String>, String> {
    let store = durable::Store::new(data_dir);
    let Some(mut run) = store.load(id) else { return Ok(None) };
    let msg = match action {
        "cancel" => {
            run.cancel();
            format!("Run {id} is {}.", run.status.label())
        }
        "resume" => {
            if run.ask.is_some() {
                return Err(format!("Run {id} waits for an answer: `workflow signal {id} <answer>`."));
            }
            run.retry_now();
            format!("Run {id} is {}.", run.status.label())
        }
        "signal" => {
            if payload.trim().is_empty() {
                return Err("workflow signal <id> <answer>".into());
            }
            if !run.answer(payload) {
                return Err(format!("Run {id} isn't waiting for an answer (it's {}).", run.status.label()));
            }
            format!("Answered run {id}; it goes on.")
        }
        other => return Err(format!("workflow {other}?")),
    };
    store.save(&run)?;
    Ok(Some(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_runtime::durable::RunRecord;

    struct Done;
    impl TurnExecutor for Done {
        fn execute_turn(
            &self,
            _session_id: &str,
            _params: &CreateSessionParams,
            prompt: &str,
            _emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
            _request_approval: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>,
        ) -> Result<String, String> {
            Ok(format!("did: {}", prompt.lines().next().unwrap_or_default()))
        }
    }

    #[test]
    fn the_daemon_runs_only_without_the_app() {
        let dir = std::env::temp_dir().join(format!("makelar-daemon-wf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec: agent_runtime::workflow::WorkflowSpec = serde_json::from_value(serde_json::json!({
            "name": "t", "description": "", "steps": [{ "kind": "phase", "id": "one", "title": "One", "prompt": "step one" }]
        }))
        .unwrap();
        let run = RunRecord::new(spec, "", "test", "/tmp");
        durable::Store::new(&dir).save(&run).unwrap();
        assert!(durable::try_lease(&dir, "app"));
        assert_eq!(pump(&dir, Arc::new(Done)), 0, "the app holds the lease");
        durable::release_lease(&dir, "app");
        // Without the app it goes: done on a connection, else failed saying why.
        pump(&dir, Arc::new(Done));
        let after = durable::Store::new(&dir).load(&run.id).unwrap();
        assert!(after.status == RunStatus::Done || after.error.is_some_and(|e| e.contains("while the app was closed")), "{:?}", after.status);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_actions_change_the_stored_run() {
        let dir = std::env::temp_dir().join(format!("makelar-daemon-wfcli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = dir.join("ws");
        std::fs::create_dir_all(ws.join(".korupsi/workflows")).unwrap();
        std::fs::write(
            ws.join(".korupsi/workflows/t.json"),
            r#"{ "name": "Tiny", "description": "", "steps": [{ "kind": "phase", "id": "one", "title": "One", "prompt": "x" }] }"#,
        )
        .unwrap();
        let id = start_in(&dir, "tiny", "in", &ws.to_string_lossy()).expect("start");
        let store = durable::Store::new(&dir);
        assert_eq!(store.load(&id).unwrap().status, RunStatus::Queued);
        assert!(start_in(&dir, "nope", "", &ws.to_string_lossy()).is_err());
        assert!(act_in(&dir, "signal", &id, "yes").is_err(), "nothing asked");
        act_in(&dir, "cancel", &id, "").unwrap().expect("found");
        assert_eq!(store.load(&id).unwrap().status, RunStatus::Cancelled);
        act_in(&dir, "resume", &id, "").unwrap().expect("found");
        assert_eq!(store.load(&id).unwrap().status, RunStatus::Queued);
        assert!(act_in(&dir, "cancel", "missing", "").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
