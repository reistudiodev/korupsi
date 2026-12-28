//! Programmatic Workflow DAG Runner.
//!
//! Executes declarative multi-stage agent workflows (`Phase`, `Parallel`
//! fan-out, `Pipeline`, and user approval `Gate`) discovered from
//! `<workspace>/.korupsi/workflows/*.json` plus built-in templates (`pr-review`,
//! `batch-refactor`, `bug-triage`).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::event::{Event, Todo, TodoStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WorkflowStep {
    Phase {
        id: String,
        title: String,
        prompt: String,
        #[serde(default)]
        engine: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        read_only: bool,
        /// The result this step must give: a JSON Schema
        /// (`{"type": "object", "required": ["url"]}`, `{"type": "string"}`).
        /// Without it, the agent's last message is the output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        returns: Option<serde_json::Value>,
        /// With `returns`: how long to let delegated work go on before
        /// asking again for a result that's missing ("20m", "90s", "1h").
        /// Without it, it is asked for as soon as the turn ends.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quiet: Option<String>,
    },
    Parallel {
        id: String,
        title: String,
        items: Vec<String>,
        prompt_template: String,
        #[serde(default)]
        engine: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        read_only: bool,
    },
    Pipeline {
        id: String,
        title: String,
        stages: Vec<WorkflowStep>,
    },
    Gate {
        id: String,
        title: String,
        message: String,
    },
    /// Asks a person and waits for the answer, which becomes this step's
    /// output (`{{step.<id>}}`, `{{prev}}`). Only a durable run
    /// ([`crate::durable`]) can wait; an in-memory one stops here.
    Ask {
        id: String,
        title: String,
        question: String,
    },
}

impl WorkflowStep {
    pub fn id(&self) -> &str {
        match self {
            Self::Phase { id, .. } | Self::Parallel { id, .. } | Self::Pipeline { id, .. } | Self::Gate { id, .. } | Self::Ask { id, .. } => id,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Phase { title, .. } | Self::Parallel { title, .. } | Self::Pipeline { title, .. } | Self::Gate { title, .. } | Self::Ask { title, .. } => title,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSpec {
    pub name: String,
    pub description: String,
    pub steps: Vec<WorkflowStep>,
    /// Bumped when the file changes how it runs; a durable run keeps the
    /// version (and steps) it started with.
    #[serde(default = "first_version")]
    pub version: u32,
}

fn first_version() -> u32 {
    1
}

/// Executes a single rendered prompt on optional `(engine, model, read_only)`.
pub type WorkflowStepExecutor = Arc<
    dyn Fn(&str, Option<&str>, Option<&str>, bool, &AtomicBool) -> Result<String, String> + Send + Sync,
>;

/// Optional user approval gate callback (`title`, `message`) -> `true` to continue.
pub type GateApprover = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

#[derive(Debug, Clone)]
pub struct WorkflowReport {
    pub run_id: String,
    pub workflow_name: String,
    pub outputs: HashMap<String, String>,
    pub final_output: String,
    pub scratch_dir: Option<PathBuf>,
}

/// Built-in workflow templates available in every workspace.
pub fn builtin_workflows() -> Vec<WorkflowSpec> {
    vec![
        WorkflowSpec {
            name: "pr-review".into(),
            description: "Multi-angle PR review (security, correctness, tests) then synthesized report".into(),
            steps: vec![
                WorkflowStep::Parallel {
                    id: "angles".into(),
                    title: "Parallel Review Angles".into(),
                    items: vec![
                        "Security & input validation".into(),
                        "Correctness & edge cases".into(),
                        "Performance & test coverage".into(),
                    ],
                    prompt_template: "Review the current changes focusing strictly on: {{item}}.\nContext:\n{{input}}".into(),
                    engine: None,
                    model: None,
                    read_only: true,
                },
                WorkflowStep::Phase {
                    id: "synthesize".into(),
                    title: "Synthesize Review Report".into(),
                    prompt: "Merge the findings below into one prioritized PR review (P0/P1/P2) with concrete fixes:\n\n{{prev}}".into(),
                    engine: None,
                    model: None,
                    read_only: true,
                    returns: None,
                    quiet: None,
                },
            ],
            version: 1,
        },
        WorkflowSpec {
            name: "batch-refactor".into(),
            description: "Plan refactor, gate approval, apply edits, and run verification tests".into(),
            steps: vec![
                WorkflowStep::Phase {
                    id: "plan".into(),
                    title: "Analyze & Plan Refactor".into(),
                    prompt: "Analyze the codebase and propose a concise step-by-step refactor plan for:\n{{input}}".into(),
                    engine: None,
                    model: None,
                    read_only: true,
                    returns: None,
                    quiet: None,
                },
                WorkflowStep::Gate {
                    id: "approve-plan".into(),
                    title: "Approve Refactor Plan".into(),
                    message: "Review the refactor plan above before modifying files.".into(),
                },
                WorkflowStep::Phase {
                    id: "apply".into(),
                    title: "Apply Refactor & Verify Tests".into(),
                    prompt: "Implement the approved refactor plan cleanly and run tests to verify:\n{{prev}}".into(),
                    engine: None,
                    model: None,
                    read_only: false,
                    returns: None,
                    quiet: None,
                },
            ],
            version: 1,
        },
        WorkflowSpec {
            name: "bug-triage".into(),
            description: "Reproduce root cause, propose minimal fix, and verify regression test".into(),
            steps: vec![
                WorkflowStep::Phase {
                    id: "diagnose".into(),
                    title: "Locate Root Cause".into(),
                    prompt: "Investigate and identify the exact root cause (file & lines) for:\n{{input}}".into(),
                    engine: None,
                    model: None,
                    read_only: true,
                    returns: None,
                    quiet: None,
                },
                WorkflowStep::Phase {
                    id: "fix".into(),
                    title: "Fix & Add Regression Test".into(),
                    prompt: "Apply the minimal fix and add a regression test based on this diagnosis:\n{{prev}}".into(),
                    engine: None,
                    model: None,
                    read_only: false,
                    returns: None,
                    quiet: None,
                },
            ],
            version: 1,
        },
    ]
}

/// Discovers project workflows from `<workspace>/.korupsi/workflows/*.json`
/// merged with built-in templates (workspace overrides built-in by name).
pub fn discover_workflows(workspace: Option<&Path>) -> Vec<WorkflowSpec> {
    let mut out: Vec<WorkflowSpec> = Vec::new();
    if let Some(ws) = workspace {
        let dir = ws.join(".korupsi").join("workflows");
        if let Ok(entries) = fs::read_dir(dir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("json"))
                .collect();
            files.sort();
            for path in files {
                if let Ok(raw) = fs::read_to_string(&path) {
                    if let Ok(spec) = serde_json::from_str::<WorkflowSpec>(&raw) {
                        out.push(spec);
                    }
                }
            }
        }
    }
    for built in builtin_workflows() {
        if !out.iter().any(|w| w.name == built.name) {
            out.push(built);
        }
    }
    out
}

/// Runs `spec` end-to-end, emitting live `Event::Todos` progress updates and
/// saving each step's output to `<data_dir>/scratch/workflows/<run-id>/`.
pub fn run_workflow(
    spec: &WorkflowSpec,
    input: &str,
    data_dir: Option<&Path>,
    executor: WorkflowStepExecutor,
    gate: Option<GateApprover>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    cancelled: &AtomicBool,
) -> Result<WorkflowReport, String> {
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let run_id = format!("{}-{ts}", spec.name);
    let scratch_dir = data_dir.map(|d| d.join("scratch").join("workflows").join(&run_id));
    if let Some(dir) = &scratch_dir {
        let _ = fs::create_dir_all(dir);
    }

    let todos_state: Arc<Mutex<Vec<(String, Todo)>>> = Arc::new(Mutex::new(
        spec.steps
            .iter()
            .map(|s| {
                (
                    s.id().to_string(),
                    Todo {
                        content: s.title().to_string(),
                        active_form: format!("Running {}", s.title()),
                        status: TodoStatus::Pending,
                    },
                )
            })
            .collect(),
    ));
    let emit_todos = |state: &Mutex<Vec<(String, Todo)>>| {
        let list: Vec<Todo> = state.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(_, t)| t.clone()).collect();
        on_event(Event::Todos(list));
    };
    emit_todos(&todos_state);

    let mut outputs: HashMap<String, String> = HashMap::new();
    let mut prev = String::new();

    for step in &spec.steps {
        if cancelled.load(Ordering::Relaxed) {
            return Err("Workflow stopped.".into());
        }
        set_todo(&todos_state, step.id(), TodoStatus::InProgress);
        emit_todos(&todos_state);

        let result = run_step(step, input, &prev, &outputs, &executor, gate.as_ref(), cancelled)?;
        if let Some(dir) = &scratch_dir {
            let _ = fs::write(dir.join(format!("{}.md", step.id())), &result);
        }
        outputs.insert(step.id().to_string(), result.clone());
        prev = result;

        set_todo(&todos_state, step.id(), TodoStatus::Completed);
        emit_todos(&todos_state);
    }

    Ok(WorkflowReport {
        run_id,
        workflow_name: spec.name.clone(),
        outputs,
        final_output: prev,
        scratch_dir,
    })
}

/// Times a step with `returns` asks again for its result.
pub const RETURNS_RETRIES: usize = 2;

/// What the agent is told about the result a step `returns`.
pub fn returns_instruction(schema: &serde_json::Value) -> String {
    format!(
        "When you have the result, end your answer with it as JSON matching this schema, in a ```json block:\n{}\nIf you are waiting on delegated work, say so and end your turn; you'll be asked again.",
        serde_json::to_string_pretty(schema).unwrap_or_default()
    )
}

/// `20m`, `90s`, `1h`, `2 minutes`, `45 minutes`.
pub fn parse_duration(text: &str) -> Option<std::time::Duration> {
    let t = text.trim().to_ascii_lowercase();
    let split = t.find(|c: char| !c.is_ascii_digit())?;
    let n: u64 = t[..split].parse().ok()?;
    let secs = match t[split..].trim() {
        "s" | "sec" | "secs" | "second" | "seconds" => n,
        "m" | "min" | "mins" | "minute" | "minutes" => n * 60,
        "h" | "hr" | "hour" | "hours" => n * 3600,
        _ => return None,
    };
    Some(std::time::Duration::from_secs(secs))
}

/// The result in `said` (its last ```json block, else all of it) when it
/// matches `schema` (type, and an object's `required` keys), as text a
/// later step reads (`{{prev}}`): a string as itself, anything else as
/// JSON. Else what's wrong.
pub fn extract_result(said: &str, schema: &serde_json::Value) -> Result<String, String> {
    use serde_json::Value;
    let block = said.rsplit("```json").next().filter(|_| said.contains("```json")).and_then(|rest| rest.split("```").next()).map(str::trim);
    let want = schema["type"].as_str().unwrap_or("object");
    let value: Value = match block.map(serde_json::from_str::<Value>) {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Err(format!("its JSON doesn't parse: {e}")),
        None if want == "string" && !said.trim().is_empty() => Value::String(said.trim().to_string()),
        None => serde_json::from_str(said.trim()).map_err(|_| "no ```json block with the result".to_string())?,
    };
    let ok = match want {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" | "integer" => value.is_number(),
        "boolean" => value.is_boolean(),
        _ => true,
    };
    if !ok {
        return Err(format!("the result isn't a {want}"));
    }
    let missing: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|k| value.get(*k).is_none()).collect();
    if !missing.is_empty() {
        return Err(format!("the result has no {}", missing.join(", ")));
    }
    Ok(match value {
        Value::String(s) => s,
        other => other.to_string(),
    })
}

pub(crate) fn run_step(
    step: &WorkflowStep,
    input: &str,
    prev: &str,
    outputs: &HashMap<String, String>,
    executor: &WorkflowStepExecutor,
    gate: Option<&GateApprover>,
    cancelled: &AtomicBool,
) -> Result<String, String> {
    match step {
        WorkflowStep::Phase { prompt, engine, model, read_only, returns, quiet, .. } => {
            let rendered = render_template(prompt, input, prev, "", outputs);
            let Some(schema) = returns else { return executor(&rendered, engine.as_deref(), model.as_deref(), *read_only, cancelled) };
            // S23: the result is asked for until it comes, a few times at most.
            let mut asked = format!("{rendered}\n\n{}", returns_instruction(schema));
            let quiet = quiet.as_deref().and_then(parse_duration);
            for attempt in 0..=RETURNS_RETRIES {
                let said = executor(&asked, engine.as_deref(), model.as_deref(), *read_only, cancelled)?;
                match extract_result(&said, schema) {
                    Ok(result) => return Ok(result),
                    Err(why) if attempt < RETURNS_RETRIES => {
                        // Delegated work may still be going: give it its quiet time.
                        if let Some(wait) = quiet {
                            let until = std::time::Instant::now() + wait;
                            while std::time::Instant::now() < until {
                                if cancelled.load(Ordering::Relaxed) {
                                    return Err("Workflow stopped.".into());
                                }
                                std::thread::sleep(std::time::Duration::from_millis(250).min(wait));
                            }
                        }
                        asked = format!("The step's result is still missing ({why}). If delegated work is done, give the result now.\n\n{}", returns_instruction(schema));
                    }
                    Err(why) => return Err(format!("No result after {} tries: {why}", RETURNS_RETRIES + 1)),
                }
            }
            unreachable!()
        }
        WorkflowStep::Parallel { items, prompt_template, engine, model, read_only, .. } => {
            if items.is_empty() {
                return Ok(String::new());
            }
            let results: Vec<Result<(String, String), String>> = std::thread::scope(|scope| {
                let handles: Vec<_> = items
                    .iter()
                    .map(|item| {
                        let rendered = render_template(prompt_template, input, prev, item, outputs);
                        let item_label = item.clone();
                        let eng = engine.as_deref();
                        let mdl = model.as_deref();
                        let ro = *read_only;
                        scope.spawn(move || {
                            if cancelled.load(Ordering::Relaxed) {
                                return Err("Workflow stopped.".into());
                            }
                            executor(&rendered, eng, mdl, ro, cancelled).map(|out| (item_label, out))
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| Err("Parallel workflow branch panicked.".into())))
                    .collect()
            });
            let mut combined = String::new();
            for res in results {
                let (item, out) = res?;
                combined.push_str(&format!("### {item}\n{out}\n\n"));
            }
            Ok(combined.trim().to_string())
        }
        WorkflowStep::Pipeline { stages, .. } => {
            let mut local_prev = prev.to_string();
            let mut local_out = outputs.clone();
            for st in stages {
                if cancelled.load(Ordering::Relaxed) {
                    return Err("Workflow stopped.".into());
                }
                let out = run_step(st, input, &local_prev, &local_out, executor, gate, cancelled)?;
                local_out.insert(st.id().to_string(), out.clone());
                local_prev = out;
            }
            Ok(local_prev)
        }
        WorkflowStep::Gate { title, message, .. } => {
            let approved = gate.map_or(true, |g| g(title, message));
            if approved {
                Ok(prev.to_string())
            } else {
                Err(format!("Workflow stopped at gate “{title}”."))
            }
        }
        WorkflowStep::Ask { title, .. } => Err(format!("“{title}” asks a person: start this workflow as a durable run to answer it.")),
    }
}

pub(crate) fn render_template(tpl: &str, input: &str, prev: &str, item: &str, outputs: &HashMap<String, String>) -> String {
    let mut out = tpl
        .replace("{{input}}", input)
        .replace("{{prev}}", prev)
        .replace("{{item}}", item);
    for (k, v) in outputs {
        out = out.replace(&format!("{{{{step.{k}}}}}"), v);
    }
    out
}

fn set_todo(state: &Mutex<Vec<(String, Todo)>>, id: &str, status: TodoStatus) {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, t)) = guard.iter_mut().find(|(k, _)| k == id) {
        t.status = status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_that_returns_asks_until_the_result_comes() {
        let step: WorkflowStep = serde_json::from_value(serde_json::json!({
            "kind": "phase", "id": "ship", "title": "Ship", "prompt": "Open the PR",
            "returns": { "type": "object", "required": ["url"] }, "quiet": "1s",
        }))
        .unwrap();
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = calls.clone();
        let exec: WorkflowStepExecutor = Arc::new(move |prompt, _, _, _, _| {
            let mut c = seen.lock().unwrap();
            c.push(prompt.to_string());
            Ok(if c.len() == 1 { "Waiting on CI…".into() } else { "Done.\n```json\n{\"url\": \"https://x/pr/1\"}\n```".into() })
        });
        let started = std::time::Instant::now();
        let out = run_step(&step, "", "", &HashMap::new(), &exec, None, &AtomicBool::new(false)).unwrap();
        assert_eq!(out, r#"{"url":"https://x/pr/1"}"#);
        assert!(started.elapsed() >= std::time::Duration::from_secs(1), "waited its quiet time");
        let calls = calls.lock().unwrap();
        assert!(calls[0].contains("schema") && calls[1].contains("still missing"));
    }

    #[test]
    fn results_are_checked_against_their_schema() {
        let obj = serde_json::json!({ "type": "object", "required": ["a"] });
        assert!(extract_result("```json\n{\"b\": 1}\n```", &obj).unwrap_err().contains("no a"));
        assert_eq!(extract_result("{\"a\": 1}", &obj).unwrap(), r#"{"a":1}"#);
        assert_eq!(extract_result("plain words", &serde_json::json!({ "type": "string" })).unwrap(), "plain words");
        assert!(extract_result("```json\n[1]\n```", &serde_json::json!({ "type": "object" })).is_err());
        assert_eq!(parse_duration("20m"), Some(std::time::Duration::from_secs(1200)));
        assert_eq!(parse_duration("45 minutes"), Some(std::time::Duration::from_secs(2700)));
        assert_eq!(parse_duration("soon"), None);
    }

    #[test]
    fn runs_parallel_fanout_and_pipeline_synthesis_with_scratch_outputs() {
        let dir = std::env::temp_dir().join(format!("makelar-wf-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let spec = builtin_workflows().into_iter().find(|w| w.name == "pr-review").unwrap();
        let seen_todos = Arc::new(Mutex::new(Vec::<Vec<Todo>>::new()));
        let todo_ref = Arc::clone(&seen_todos);
        let exec: WorkflowStepExecutor = Arc::new(|prompt, _eng, _mdl, _ro, _| Ok(format!("OK({})", prompt.lines().next().unwrap_or(""))));
        let cancel = AtomicBool::new(false);

        let report = run_workflow(
            &spec,
            "diff here",
            Some(&dir),
            exec,
            None,
            Arc::new(move |e| {
                if let Event::Todos(t) = e {
                    todo_ref.lock().unwrap().push(t);
                }
            }),
            &cancel,
        )
        .unwrap();

        assert!(report.outputs["angles"].contains("Security & input validation"));
        assert!(report.outputs["angles"].contains("Performance & test coverage"));
        assert!(report.final_output.contains("OK("));
        assert!(report.scratch_dir.as_ref().unwrap().join("synthesize.md").is_file());
        assert!(seen_todos.lock().unwrap().last().unwrap().iter().all(|t| t.status == TodoStatus::Completed));
        let _ = fs::remove_dir_all(&dir);
    }
}
