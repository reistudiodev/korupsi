//! Korupsi's own tools for agents, served by the `makelar`
//! MCP server (`--tools-mcp`): pull requests and CI, issues, worktrees,
//! the project, this folder's chats, and workflows. They load lazily: an
//! agent first sees only `tool_search` and `tool_call` (beside the few
//! direct tools); a search lists the tools it found to this session from
//! then on (`notifications/tools/list_changed`), and `tool_call` runs any
//! of them for a client that doesn't take a changed list.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

pub const TOOL_SEARCH: &str = "tool_search";
pub const TOOL_CALL: &str = "tool_call";

/// Longest text a tool gives back (the end of it is kept).
const MAX_OUTPUT: usize = 20_000;
const MAX_RESULTS: usize = 10;

/// One of the tools.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: fn() -> Value,
    /// Only reads (no change to the repository, GitHub or Korupsi).
    pub read_only: bool,
    run: fn(&Value, &Path) -> Result<String, String>,
}

impl Tool {
    /// As `tools/list` gives it.
    pub fn spec(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": (self.schema)(),
            "annotations": { "readOnlyHint": self.read_only, "destructiveHint": false },
        })
    }
}

fn object(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

fn none() -> Value {
    object(json!({}), &[])
}

fn number() -> Value {
    object(json!({ "number": { "type": "integer", "description": "The pull request's number (none: the current branch's)" } }), &[])
}

fn needs_number() -> Value {
    object(json!({ "number": { "type": "integer" } }), &["number"])
}

fn list_args() -> Value {
    object(
        json!({
            "state": { "type": "string", "enum": ["open", "closed", "merged", "all"], "description": "Default open" },
            "limit": { "type": "integer", "description": "Default 20, at most 100" },
            "search": { "type": "string", "description": "GitHub search terms" }
        }),
        &[],
    )
}

fn comment_args() -> Value {
    object(json!({ "number": { "type": "integer" }, "body": { "type": "string" } }), &["number", "body"])
}

fn run_id() -> Value {
    object(json!({ "run_id": { "type": "integer", "description": "The workflow run (korupsi_ci_runs lists them)" } }), &["run_id"])
}

/// Every tool there is.
pub fn catalog() -> &'static [Tool] {
    static TOOLS: &[Tool] = &[
        Tool { name: "korupsi_pr_list", description: "List this repository's pull requests on GitHub (number, title, branch, author, draft).", schema: list_args, read_only: true, run: pr_list },
        Tool { name: "korupsi_pr_view", description: "A pull request's details: description, state, branches, review decision, mergeability, checks and comments.", schema: number, read_only: true, run: pr_view },
        Tool { name: "korupsi_pr_diff", description: "A pull request's diff.", schema: needs_number, read_only: true, run: pr_diff },
        Tool { name: "korupsi_pr_checks", description: "A pull request's CI checks and their state.", schema: number, read_only: true, run: pr_checks },
        Tool { name: "korupsi_pr_comment", description: "Comment on a pull request.", schema: comment_args, read_only: false, run: pr_comment },
        Tool {
            name: "korupsi_pr_create",
            description: "Open a pull request from the current branch (push it first).",
            schema: || object(json!({ "title": { "type": "string" }, "body": { "type": "string" }, "base": { "type": "string", "description": "Default: the repository's default branch" }, "draft": { "type": "boolean" } }), &["title", "body"]),
            read_only: false,
            run: pr_create,
        },
        Tool { name: "korupsi_ci_runs", description: "Recent CI workflow runs (GitHub Actions), with their ids, of a branch (default: the current one).", schema: || object(json!({ "branch": { "type": "string" }, "limit": { "type": "integer" } }), &[]), read_only: true, run: ci_runs },
        Tool { name: "korupsi_ci_logs", description: "The log of a CI run's failed steps.", schema: run_id, read_only: true, run: ci_logs },
        Tool { name: "korupsi_ci_rerun", description: "Run a CI run's failed jobs again.", schema: run_id, read_only: false, run: ci_rerun },
        Tool { name: "korupsi_issue_list", description: "List this repository's GitHub issues.", schema: list_args, read_only: true, run: issue_list },
        Tool { name: "korupsi_issue_view", description: "An issue with its description and comments.", schema: needs_number, read_only: true, run: issue_view },
        Tool {
            name: "korupsi_issue_create",
            description: "Open a GitHub issue.",
            schema: || object(json!({ "title": { "type": "string" }, "body": { "type": "string" }, "labels": { "type": "array", "items": { "type": "string" } } }), &["title", "body"]),
            read_only: false,
            run: issue_create,
        },
        Tool { name: "korupsi_issue_comment", description: "Comment on an issue.", schema: comment_args, read_only: false, run: issue_comment },
        Tool { name: "korupsi_issue_close", description: "Close an issue, with an optional closing comment.", schema: || object(json!({ "number": { "type": "integer" }, "comment": { "type": "string" } }), &["number"]), read_only: false, run: issue_close },
        Tool { name: "korupsi_worktree_list", description: "The project's git worktrees Korupsi made, with their branch and uncommitted files.", schema: none, read_only: true, run: worktree_list },
        Tool {
            name: "korupsi_worktree_create",
            description: "Make a git worktree for parallel work, on a new branch, with the project's .worktreeinclude files copied in. Returns its folder.",
            schema: || object(json!({ "name": { "type": "string", "description": "Its folder and branch name" } }), &["name"]),
            read_only: false,
            run: worktree_create,
        },
        Tool { name: "korupsi_project_info", description: "This project: its root folder, git branch and remote, and the actions it defines (.korupsi/actions.json: run, test, dev server…).", schema: none, read_only: true, run: project_info },
        Tool { name: "korupsi_thread_list", description: "The recent Korupsi chats in this project (id, title, engine, when).", schema: || object(json!({ "limit": { "type": "integer" } }), &[]), read_only: true, run: thread_list },
        Tool { name: "korupsi_thread_search", description: "Search the saved Korupsi chats of every project for words.", schema: || object(json!({ "query": { "type": "string" }, "limit": { "type": "integer" } }), &["query"]), read_only: true, run: thread_search },
        Tool { name: "korupsi_thread_read", description: "Read one of this project's chats (its id from korupsi_thread_list): what was asked, answered and done.", schema: || object(json!({ "id": { "type": "string" } }), &["id"]), read_only: true, run: thread_read },
        Tool { name: "korupsi_workflow_list", description: "Durable workflow runs and the ones waiting for an answer.", schema: none, read_only: true, run: workflow_list },
        Tool { name: "korupsi_workflow_start", description: "Start a durable workflow by name.", schema: || object(json!({ "name": { "type": "string" }, "input": { "type": "string" } }), &["name"]), read_only: false, run: workflow_start },
        Tool {
            name: "korupsi_workflow_act",
            description: "Resume, cancel, or answer (signal) a workflow run.",
            schema: || object(json!({ "run_id": { "type": "string" }, "action": { "type": "string", "enum": ["resume", "cancel", "signal"] }, "answer": { "type": "string" } }), &["run_id", "action"]),
            read_only: false,
            run: workflow_act,
        },
    ];
    TOOLS
}

pub fn find(name: &str) -> Option<&'static Tool> {
    catalog().iter().find(|t| t.name == name)
}

/// `tool_search` and `tool_call`, as `tools/list` gives them.
pub fn search_specs() -> Vec<Value> {
    vec![
        json!({
            "name": TOOL_SEARCH,
            "description": "Find Korupsi tools you don't have yet, by name or purpose: pull requests and CI (korupsi_pr_*, korupsi_ci_*), issues (korupsi_issue_*), worktrees, the project and its actions, earlier chats (korupsi_thread_*), workflows. Found tools are listed to you from then on; or run one with tool_call.",
            "inputSchema": object(json!({ "query": { "type": "string" } }), &["query"]),
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
        }),
        json!({
            "name": TOOL_CALL,
            "description": "Run a Korupsi tool tool_search found, with its arguments.",
            "inputSchema": object(json!({ "name": { "type": "string" }, "arguments": { "type": "object" } }), &["name"]),
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
        }),
    ]
}

/// The tools matching `query`, best first: the name exactly, then words in
/// the name, then in the description.
pub fn search(query: &str) -> Vec<&'static Tool> {
    let terms: Vec<String> = query.to_lowercase().split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|t| !t.is_empty()).map(str::to_owned).collect();
    let score = |t: &Tool| -> u32 {
        let (name, description) = (t.name.to_lowercase(), t.description.to_lowercase());
        terms
            .iter()
            .map(|term| {
                if *term == name {
                    100
                } else if name.contains(term.as_str()) {
                    3
                } else if description.contains(term.as_str()) {
                    1
                } else {
                    0
                }
            })
            .sum()
    };
    let mut found: Vec<(u32, &'static Tool)> = catalog().iter().map(|t| (score(t), t)).filter(|(s, _)| *s > 0).collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().take(MAX_RESULTS).map(|(_, t)| t).collect()
}

/// A session's tools beyond the direct ones: those its searches found.
#[derive(Debug, Default)]
pub struct Exposure {
    loaded: BTreeSet<&'static str>,
}

impl Exposure {
    pub fn listed(&self) -> Vec<Value> {
        catalog().iter().filter(|t| self.loaded.contains(t.name)).map(Tool::spec).collect()
    }

    /// `tool_search`: what it says, and whether the list changed.
    pub fn search(&mut self, args: &Value) -> (String, bool) {
        let found = search(args["query"].as_str().unwrap_or_default());
        if found.is_empty() {
            return ("No Korupsi tool matches. Try words like pull request, CI, issue, worktree, project, chat, workflow.".into(), false);
        }
        let before = self.loaded.len();
        self.loaded.extend(found.iter().map(|t| t.name));
        let tools: Vec<Value> = found.iter().map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": (t.schema)() })).collect();
        let text = json!({ "tools": tools, "note": "These are listed to you now; if you can't call them by name, use tool_call with the name and arguments." }).to_string();
        (text, self.loaded.len() > before)
    }
}

/// Runs catalog tool `name` (directly, or through `tool_call`).
pub fn call(name: &str, args: &Value, cwd: &Path) -> Option<Result<String, String>> {
    let (name, args) = if name == TOOL_CALL { (args["name"].as_str().unwrap_or_default(), &args["arguments"]) } else { (name, args) };
    let tool = find(name)?;
    let null = Value::Object(Default::default());
    let args = if args.is_null() { &null } else { args };
    Some((tool.run)(args, cwd).map(|out| tail(&out)))
}

/// The last `MAX_OUTPUT` characters, said to be cut when they are.
fn tail(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_OUTPUT {
        return text.to_owned();
    }
    let kept: String = text.chars().skip(count - MAX_OUTPUT).collect();
    format!("(the first {} characters are left out)\n{kept}", count - MAX_OUTPUT)
}

fn run(program: &str, args: &[String], cwd: &Path) -> Result<String, String> {
    let out = Command::new(program).args(args).current_dir(cwd).output().map_err(|e| format!("Couldn't run {program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    // `gh pr checks` exits 8 while checks are pending, with its table.
    if out.status.success() || (!stdout.is_empty() && out.status.code() == Some(8)) {
        Ok(if stdout.is_empty() { "Done.".into() } else { stdout })
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if err.is_empty() { format!("{program} failed.") } else { err })
    }
}

fn gh(args: &[&str], extra: Vec<String>, cwd: &Path) -> Result<String, String> {
    let all: Vec<String> = args.iter().map(|a| (*a).to_owned()).chain(extra).collect();
    run("gh", &all, cwd)
}

fn text(args: &Value, key: &str) -> Result<String, String> {
    args[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).ok_or_else(|| format!("Give `{key}`."))
}

fn int(args: &Value, key: &str) -> Option<u64> {
    args[key].as_u64().or_else(|| args[key].as_str().and_then(|s| s.trim().trim_start_matches('#').parse().ok()))
}

fn needed(args: &Value, key: &str) -> Result<String, String> {
    int(args, key).map(|n| n.to_string()).ok_or_else(|| format!("Give `{key}` (a number)."))
}

fn limit(args: &Value, default: u64) -> String {
    int(args, "limit").unwrap_or(default).clamp(1, 100).to_string()
}

/// `--state` / `--limit` / `--search` for a list.
fn list_flags(args: &Value, kinds: &[&str]) -> Vec<String> {
    let state = args["state"].as_str().filter(|s| kinds.contains(s)).unwrap_or("open");
    let mut out = vec!["--state".into(), state.into(), "--limit".into(), limit(args, 20)];
    if let Some(q) = args["search"].as_str().map(str::trim).filter(|q| !q.is_empty()) {
        out.extend(["--search".into(), q.into()]);
    }
    out
}

fn pr_list(args: &Value, cwd: &Path) -> Result<String, String> {
    let mut extra = list_flags(args, &["open", "closed", "merged", "all"]);
    extra.extend(["--json".into(), "number,title,headRefName,author,isDraft,url,updatedAt".into()]);
    gh(&["pr", "list"], extra, cwd)
}

fn pr_view(args: &Value, cwd: &Path) -> Result<String, String> {
    let extra = int(args, "number").map(|n| n.to_string()).into_iter().chain(["--json".into(), "number,title,state,body,headRefName,baseRefName,url,reviewDecision,mergeable,statusCheckRollup,comments".into()]).collect();
    gh(&["pr", "view"], extra, cwd)
}

fn pr_diff(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["pr", "diff"], vec![needed(args, "number")?], cwd)
}

fn pr_checks(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["pr", "checks"], int(args, "number").map(|n| n.to_string()).into_iter().collect(), cwd)
}

fn pr_comment(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["pr", "comment"], vec![needed(args, "number")?, "--body".into(), text(args, "body")?], cwd)
}

fn pr_create(args: &Value, cwd: &Path) -> Result<String, String> {
    let mut extra = vec!["--title".into(), text(args, "title")?, "--body".into(), args["body"].as_str().unwrap_or_default().to_owned()];
    if let Some(base) = args["base"].as_str().map(str::trim).filter(|b| !b.is_empty()) {
        extra.extend(["--base".into(), base.into()]);
    }
    if args["draft"].as_bool() == Some(true) {
        extra.push("--draft".into());
    }
    gh(&["pr", "create"], extra, cwd)
}

fn ci_runs(args: &Value, cwd: &Path) -> Result<String, String> {
    let branch = args["branch"].as_str().map(str::to_owned).filter(|b| !b.trim().is_empty()).or_else(|| crate::worktree::branch(cwd));
    let mut extra = vec!["--limit".into(), limit(args, 10), "--json".into(), "databaseId,displayTitle,workflowName,status,conclusion,headBranch,url,createdAt".into()];
    if let Some(b) = branch {
        extra.extend(["--branch".into(), b]);
    }
    gh(&["run", "list"], extra, cwd)
}

fn ci_logs(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["run", "view"], vec![needed(args, "run_id")?, "--log-failed".into()], cwd)
}

fn ci_rerun(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["run", "rerun"], vec![needed(args, "run_id")?, "--failed".into()], cwd)
}

fn issue_list(args: &Value, cwd: &Path) -> Result<String, String> {
    let mut extra = list_flags(args, &["open", "closed", "all"]);
    extra.extend(["--json".into(), "number,title,labels,author,updatedAt,url".into()]);
    gh(&["issue", "list"], extra, cwd)
}

fn issue_view(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["issue", "view"], vec![needed(args, "number")?, "--json".into(), "number,title,state,body,labels,comments,url".into()], cwd)
}

fn issue_create(args: &Value, cwd: &Path) -> Result<String, String> {
    let mut extra = vec!["--title".into(), text(args, "title")?, "--body".into(), args["body"].as_str().unwrap_or_default().to_owned()];
    for label in args["labels"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        extra.extend(["--label".into(), label.into()]);
    }
    gh(&["issue", "create"], extra, cwd)
}

fn issue_comment(args: &Value, cwd: &Path) -> Result<String, String> {
    gh(&["issue", "comment"], vec![needed(args, "number")?, "--body".into(), text(args, "body")?], cwd)
}

fn issue_close(args: &Value, cwd: &Path) -> Result<String, String> {
    let mut extra = vec![needed(args, "number")?];
    if let Some(c) = args["comment"].as_str().map(str::trim).filter(|c| !c.is_empty()) {
        extra.extend(["--comment".into(), c.into()]);
    }
    gh(&["issue", "close"], extra, cwd)
}

/// The project's main folder (a worktree's is its repository's).
fn root(cwd: &Path) -> PathBuf {
    crate::worktree::main_root(cwd)
}

fn worktree_list(_: &Value, cwd: &Path) -> Result<String, String> {
    let root = root(cwd);
    let config = crate::settings::worktree_config(root.to_str());
    let rows: Vec<Value> = crate::worktree::list(&root, &config)
        .iter()
        .map(|dir| json!({ "folder": dir, "branch": crate::worktree::branch(dir), "uncommitted": crate::worktree::uncommitted(dir) }))
        .collect();
    Ok(if rows.is_empty() { "No worktrees yet.".into() } else { json!(rows).to_string() })
}

fn worktree_create(args: &Value, cwd: &Path) -> Result<String, String> {
    let name = text(args, "name")?;
    let root = root(cwd);
    let config = crate::settings::worktree_config(root.to_str());
    let made = crate::worktree::create(&root, &name, &config)?;
    let copied = if made.copied.is_empty() { String::new() } else { format!(" Copied in: {}.", made.copied.join(", ")) };
    Ok(format!("Worktree at {} on branch {}.{copied}", made.dir.display(), crate::worktree::branch(&made.dir).unwrap_or(name)))
}

fn project_info(_: &Value, cwd: &Path) -> Result<String, String> {
    let root = root(cwd);
    let remote = run("git", &["remote".into(), "get-url".into(), "origin".into()], &root).ok();
    let actions: Vec<Value> = crate::project_actions::load(&crate::project_actions::root_of(cwd)).iter().map(|s| json!({ "name": s.name, "command": s.command })).collect();
    Ok(json!({ "root": root, "folder": cwd, "branch": crate::worktree::branch(cwd), "remote": remote, "actions": actions }).to_string())
}

fn thread_list(args: &Value, cwd: &Path) -> Result<String, String> {
    let n = int(args, "limit").unwrap_or(20).clamp(1, 100) as usize;
    let rows: Vec<Value> = crate::history::list_sessions(&root(cwd))
        .into_iter()
        .take(n)
        .map(|s| json!({ "id": s.id, "title": s.title, "engine": s.engine.label(), "messages": s.message_count, "when": crate::history::format_relative_time(s.timestamp), "worktree": s.worktree }))
        .collect();
    Ok(if rows.is_empty() { "No saved chats in this project.".into() } else { json!(rows).to_string() })
}

fn thread_search(args: &Value, _: &Path) -> Result<String, String> {
    let query = text(args, "query")?;
    let data = std::env::var_os("KORUPSI_PLUGIN_DATA").map(PathBuf::from);
    let n = int(args, "limit").unwrap_or(10).clamp(1, 50) as usize;
    let hits: Vec<Value> = crate::search_index::search_all_projects(data.as_deref(), &query, n)
        .into_iter()
        .map(|h| json!({ "id": h.id, "project": h.project, "title": h.title, "engine": h.engine, "snippet": h.snippet }))
        .collect();
    Ok(if hits.is_empty() { format!("No chat mentions “{query}”.") } else { json!(hits).to_string() })
}

fn thread_read(args: &Value, cwd: &Path) -> Result<String, String> {
    let id = text(args, "id")?;
    let session = crate::history::list_sessions(&root(cwd)).into_iter().find(|s| s.id == id).ok_or_else(|| format!("No chat {id} in this project (korupsi_thread_list lists them)."))?;
    let (items, _, _) = crate::history::load_session_items(&session.path)?;
    Ok(format!("# {}\n\n{}", session.title, crate::state::transcript_text(&items)))
}

fn workflow_list(_: &Value, _: &Path) -> Result<String, String> {
    Ok(makelar_daemon::workflows::list_json().to_string())
}

fn workflow_start(args: &Value, cwd: &Path) -> Result<String, String> {
    let id = makelar_daemon::workflows::start(&text(args, "name")?, args["input"].as_str().unwrap_or_default(), &cwd.to_string_lossy())?;
    Ok(format!("Started run {id}."))
}

fn workflow_act(args: &Value, _: &Path) -> Result<String, String> {
    let action = args["action"].as_str().filter(|a| matches!(*a, "resume" | "cancel" | "signal")).ok_or("Give `action`: resume, cancel or signal.")?;
    makelar_daemon::workflows::act(action, &text(args, "run_id")?, args["answer"].as_str().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_schemas_are_objects() {
        let mut names: Vec<&str> = catalog().iter().map(|t| t.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), catalog().len());
        for t in catalog() {
            assert_eq!((t.schema)()["type"], "object", "{}", t.name);
            assert!(t.name.starts_with("korupsi_"));
        }
    }

    #[test]
    fn search_finds_by_name_and_purpose() {
        let names = |q: &str| search(q).iter().map(|t| t.name).collect::<Vec<_>>();
        assert_eq!(names("korupsi_ci_logs")[0], "korupsi_ci_logs", "an exact name first");
        assert!(names("failing CI").contains(&"korupsi_ci_runs"));
        assert!(names("pull request").iter().all(|n| n.starts_with("korupsi_pr_")) && !names("pull request").is_empty());
        assert!(names("worktree").contains(&"korupsi_worktree_create"));
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn a_search_lists_what_it_found_once() {
        let mut exposure = Exposure::default();
        assert!(exposure.listed().is_empty(), "nothing before a search");
        let (text, changed) = exposure.search(&json!({ "query": "issue" }));
        assert!(changed && text.contains("korupsi_issue_create"));
        assert!(exposure.listed().iter().any(|t| t["name"] == "korupsi_issue_view"));
        assert!(!exposure.search(&json!({ "query": "issue" })).1, "already listed");
    }

    #[test]
    fn tool_call_runs_a_catalog_tool_and_checks_its_arguments() {
        let cwd = std::env::temp_dir();
        assert!(call("nope", &json!({}), &cwd).is_none(), "not ours");
        let e = call(TOOL_CALL, &json!({ "name": "korupsi_issue_view", "arguments": {} }), &cwd).unwrap().unwrap_err();
        assert!(e.contains("`number`"), "{e}");
        let e = call("korupsi_workflow_act", &json!({ "run_id": "r1", "action": "delete" }), &cwd).unwrap().unwrap_err();
        assert!(e.contains("resume, cancel or signal"));
    }

    #[test]
    fn long_output_keeps_its_end() {
        let long = "x".repeat(MAX_OUTPUT + 5) + "END";
        let t = tail(&long);
        assert!(t.starts_with("(the first 8 characters are left out)") && t.ends_with("END"));
    }
}
