//! File, search, shell, web, LSP, browser, and background task tools for
//! engines that have none of their own: the Direct API providers
//! (`openai_compat`: OpenRouter, Anthropic, OpenAI, DeepSeek, Ollama, LM Studio…).
//!
//! Every file path stays inside the working folder (symlinks are followed before
//! the check). Mutating / external calls are asked under the canonical names CLI
//! engines use ([`permission`]: `Write`, `Edit`, `Bash`, `Delete`, `WebFetch`,
//! `Browser`), so the same approval cards, trust levels and `local_rules` apply
//! to every engine.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{json, Value};

use crate::event::{ASK_TOOL, GROUP_TOOL, LINK_TOOL, SECRET_TOOL, TODO_TOOL};
use crate::ext::ExtensionBus;
use crate::sandbox::{self, AccessPolicy, SandboxPolicy};
use crate::skills::CustomizationIndex;

/// Callback returning active LSP diagnostics formatted as text (for `lsp_diagnostics`).
pub type LspDiagnosticsFn = Arc<dyn Fn(Option<&str>) -> Result<String, String> + Send + Sync>;

/// Callback receiving live stdout/stderr lines from `run_command`.
pub type OutputLineFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Callback reporting background task start/status changes (`task_id`, `description`,
/// `status`, `is_start`).
pub type TaskEventFn = Arc<dyn Fn(&str, &str, &str, bool) + Send + Sync>;

/// Optional per-session host capabilities injected into [`call_with_context`].
#[derive(Clone, Default)]
pub struct HostContext {
    pub lsp_diagnostics: Option<LspDiagnosticsFn>,
    pub tasks: Option<Arc<TaskRegistry>>,
    pub on_output_line: Option<OutputLineFn>,
    pub on_task_event: Option<TaskEventFn>,
    pub sandbox: Option<SandboxPolicy>,
    pub skills: Option<Arc<CustomizationIndex>>,
    pub extensions: Option<Arc<ExtensionBus>>,
    /// When set (Isolation Mode), ALL file, search, and shell tools
    /// execute strictly inside the isolated container — never touching the host.
    pub isolated: Option<Arc<korupsi_isolation::ContainerToolExecutor>>,
}

/// Output kept from a command or a read, so one call can't flood the model.
const MAX_OUTPUT: usize = 30_000;
const DEFAULT_READ_LINES: usize = 2_000;
const MAX_TASK_LOG_BYTES: usize = 64 * 1024;

/// Tracks background daemon / long-running shell tasks spawned by `run_command`
/// with `background: true`. Dropping the registry kills all remaining child trees.
#[derive(Default)]
pub struct TaskRegistry {
    next_id: AtomicU64,
    tasks: Mutex<HashMap<String, BgTask>>,
}

impl std::fmt::Debug for TaskRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.tasks.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("TaskRegistry").field("tasks", &count).finish()
    }
}

struct BgTask {
    command: String,
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    output: Arc<Mutex<String>>,
    status: Arc<Mutex<String>>,
    started: Instant,
}

impl TaskRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn spawn(
        &self,
        command: &str,
        cwd: &Path,
        on_task_event: Option<TaskEventFn>,
        sandbox_policy: Option<&SandboxPolicy>,
    ) -> Result<String, String> {
        let mut cmd = sandbox::build_shell_command(command, cwd, sandbox_policy);
        cmd.current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        korupsi_plugin_sdk::sys::no_console_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("Can't start background command: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let id = format!("bg-{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let output = Arc::new(Mutex::new(String::new()));
        let status = Arc::new(Mutex::new("running".to_string()));
        let child_arc = Arc::new(Mutex::new(child));

        let drain_pipe = |pipe: Option<Box<dyn Read + Send>>, out: Arc<Mutex<String>>| {
            std::thread::spawn(move || {
                let Some(p) = pipe else { return };
                let mut reader = BufReader::new(p);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line) {
                    if n == 0 {
                        break;
                    }
                    let mut buf = out.lock().unwrap_or_else(|e| e.into_inner());
                    buf.push_str(&line);
                    if buf.len() > MAX_TASK_LOG_BYTES {
                        let mut cut = buf.len() - MAX_TASK_LOG_BYTES;
                        while cut < buf.len() && !buf.is_char_boundary(cut) {
                            cut += 1;
                        }
                        buf.drain(..cut);
                    }
                    line.clear();
                }
            });
        };
        drain_pipe(stdout.map(|p| Box::new(p) as Box<dyn Read + Send>), Arc::clone(&output));
        drain_pipe(stderr.map(|p| Box::new(p) as Box<dyn Read + Send>), Arc::clone(&output));

        // Monitor exit asynchronously.
        let waiter = Arc::clone(&child_arc);
        let st_ref = Arc::clone(&status);
        let tid = id.clone();
        let desc = command.to_string();
        if let Some(cb) = &on_task_event {
            cb(&tid, &desc, "running", true);
        }
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(120));
            let done = {
                let mut guard = waiter.lock().unwrap_or_else(|e| e.into_inner());
                guard.try_wait().ok().flatten()
            };
            if let Some(exit) = done {
                let final_status = if exit.success() { "completed" } else { "failed" };
                {
                    let mut s = st_ref.lock().unwrap_or_else(|e| e.into_inner());
                    if *s == "running" {
                        *s = final_status.to_string();
                    }
                }
                if let Some(cb) = &on_task_event {
                    cb(&tid, &desc, final_status, false);
                }
                break;
            }
        });

        let task = BgTask {
            command: command.to_string(),
            child: child_arc,
            stdin: Arc::new(Mutex::new(stdin)),
            output,
            status,
            started: Instant::now(),
        };
        self.tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), task);
        Ok(id)
    }

    pub fn list(&self) -> String {
        let map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return "No background tasks.".into();
        }
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        keys.into_iter()
            .filter_map(|k| {
                let t = map.get(k)?;
                let st = t.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
                Some(format!("{k} [{st}, {}s]: {}", t.started.elapsed().as_secs(), t.command))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn status(&self, task_id: &str) -> Result<String, String> {
        let map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let task = map.get(task_id).ok_or_else(|| format!("No background task `{task_id}`."))?;
        let st = task.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let log = task.output.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok(cap(format!(
            "Task {task_id} ({st}, {}s) — {}\n{}",
            task.started.elapsed().as_secs(),
            task.command,
            if log.trim().is_empty() { "(no output yet)" } else { log.as_str() }
        )))
    }

    pub fn send_input(&self, task_id: &str, input: &str) -> Result<String, String> {
        let stdin_arc = {
            let map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let task = map.get(task_id).ok_or_else(|| format!("No background task `{task_id}`."))?;
            Arc::clone(&task.stdin)
        };
        let mut guard = stdin_arc.lock().unwrap_or_else(|e| e.into_inner());
        let stdin = guard.as_mut().ok_or_else(|| format!("Task `{task_id}` stdin is closed."))?;
        stdin.write_all(input.as_bytes()).map_err(|e| format!("Failed writing to `{task_id}`: {e}"))?;
        let _ = stdin.flush();
        Ok(format!("Sent {} bytes to {task_id}.", input.len()))
    }

    pub fn kill(&self, task_id: &str) -> Result<String, String> {
        let (child_arc, status_arc) = {
            let map = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            let task = map.get(task_id).ok_or_else(|| format!("No background task `{task_id}`."))?;
            (Arc::clone(&task.child), Arc::clone(&task.status))
        };
        {
            let mut ch = child_arc.lock().unwrap_or_else(|e| e.into_inner());
            korupsi_plugin_sdk::sys::kill_tree(ch.id());
            let _ = ch.kill();
            let _ = ch.wait();
        }
        *status_arc.lock().unwrap_or_else(|e| e.into_inner()) = "killed".into();
        Ok(format!("Stopped background task {task_id}."))
    }

    pub fn kill_all(&self) {
        let ids: Vec<String> = self.tasks.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
        for id in ids {
            let _ = self.kill(&id);
        }
    }
}

impl Drop for TaskRegistry {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// The host tools, each `{name, description, parameters}` (JSON Schema).
pub fn specs() -> Vec<Value> {
    let mut all = local_specs();
    all.extend(linked_specs());
    // Phone Home Screen widgets, once a phone was set up here.
    if crate::phone_widget::available() {
        all.push(crate::phone_widget::spec());
    }
    all
}

/// The linked-computer tools, offered once one is linked
/// (`/link`), naming them.
pub fn linked_specs() -> Vec<Value> {
    let computers = crate::linked::list();
    if computers.is_empty() {
        return Vec::new();
    }
    let names: Vec<String> = computers.iter().map(|c| c.name.clone()).collect();
    let computer = json!({ "type": "string", "enum": names, "description": "Which linked computer." });
    // linked_run may leave the choice to the least busy one.
    let mut run_on = names.clone();
    run_on.push("auto".into());
    let run_computer = json!({ "type": "string", "enum": run_on, "description": "Which linked computer; \"auto\": the least busy one that answers." });
    vec![
        json!({
            "name": "linked_computers",
            "description": "The other computers linked to this one, and the chats open on one of them (with `computer`, in `folder`).",
            "parameters": { "type": "object", "properties": { "computer": computer, "folder": { "type": "string" } }, "additionalProperties": false }
        }),
        json!({
            "name": "linked_run",
            "description": "Hand a task to Claude Code on a linked computer and get its final answer. It runs in its own session there, in `folder` (an absolute path on that computer; else its default folder). It may edit files there; commands and web access are declined, so ask for what to change. `read_only`: plan only. Give it the whole context: it doesn't see this conversation.",
            "parameters": {
                "type": "object",
                "properties": {
                    "computer": run_computer,
                    "prompt": { "type": "string" },
                    "folder": { "type": "string" },
                    "read_only": { "type": "boolean" },
                    "timeout_minutes": { "type": "integer", "minimum": 1, "maximum": 60 }
                },
                "required": ["computer", "prompt"],
                "additionalProperties": false
            }
        }),
    ]
}

fn local_specs() -> Vec<Value> {
    let path = json!({ "type": "string", "description": "A path relative to your working folder (or absolute inside it)." });
    vec![
        json!({
            "name": "list_files",
            "description": "List a folder in your working folder: each entry's name, and a trailing / for folders. Without path, the working folder itself.",
            "parameters": { "type": "object", "properties": { "path": path }, "additionalProperties": false }
        }),
        json!({
            "name": "read_file",
            "description": "Read a text file in your working folder, numbered from line 1. Long files come in parts: pass offset (first line) and limit (lines).",
            "parameters": {
                "type": "object",
                "properties": { "path": path, "offset": { "type": "integer", "minimum": 1 }, "limit": { "type": "integer", "minimum": 1 } },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "write_file",
            "description": "Create a file, or replace one, with content. Folders on the way are made. To change part of a file, use edit_file.",
            "parameters": {
                "type": "object",
                "properties": { "path": path, "content": { "type": "string" } },
                "required": ["path", "content"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "edit_file",
            "description": "Replace old_string with new_string in a file. old_string must appear exactly once (read the file first; include enough lines around it), unless replace_all is true.",
            "parameters": {
                "type": "object",
                "properties": { "path": path, "old_string": { "type": "string" }, "new_string": { "type": "string" }, "replace_all": { "type": "boolean" } },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "append_file",
            "description": "Add content to the end of a file (made when missing).",
            "parameters": {
                "type": "object",
                "properties": { "path": path, "content": { "type": "string" } },
                "required": ["path", "content"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_file",
            "description": "Delete one file (not a folder).",
            "parameters": { "type": "object", "properties": { "path": path }, "required": ["path"], "additionalProperties": false }
        }),
        json!({
            "name": "grep_search",
            "description": "Search for a regex or text pattern across files in the working folder (respects .gitignore). Returns matching file:line:text lines.",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Regex pattern to search for." },
                    "path": path,
                    "glob": { "type": "string", "description": "Optional filename glob filter (e.g. '*.rs', '*.ts')." },
                    "case_insensitive": { "type": "boolean" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "glob_files",
            "description": "Find files matching a glob pattern (e.g. '**/*.rs', 'src/**/*.ts') in the working folder (respects .gitignore).",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": path,
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "lsp_diagnostics",
            "description": "Read active compiler/LSP diagnostics (errors and warnings) from the editor for one file or the entire workspace.",
            "parameters": {
                "type": "object",
                "properties": { "path": path },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "web_fetch",
            "description": "Fetch an http:// or https:// URL and return its readable text/markdown content.",
            "parameters": {
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "browser_inspect",
            "description": "Open a URL (e.g. http://localhost:3000) in headless Chromium via CDP, capture a PNG screenshot, read DOM text, and list JS console errors.",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "viewport": { "type": "string", "enum": ["desktop", "mobile"] }
                },
                "required": ["url"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "run_command",
            "description": "Run a shell command in your working folder (sh on macOS and Linux, PowerShell on Windows). Set background=true for long-running servers/watchers and manage them with manage_task.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 600 },
                    "background": { "type": "boolean", "description": "Run detached in the background and return a task_id immediately." }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "manage_task",
            "description": "List, inspect output of, send stdin to, or kill background commands started with run_command(background=true).",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "status", "send_input", "kill"] },
                    "task_id": { "type": "string" },
                    "input": { "type": "string" }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "preview_server",
            "description": "Run the project's dev servers declared in .korupsi/launch.json (\"type\": \"preview\" configurations: runtimeExecutable, runtimeArgs, port, autoPort, cwd, env, url). start picks a free port when autoPort is set, waits for it to answer and returns the URL to open (e.g. with browser_inspect); list shows configurations and running servers; logs shows recent output; stop / stop_all end them. The editor's Dev servers menu sees the same servers. Without a launch.json, propose one (write_file) from package.json / Cargo.toml.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "start", "stop", "stop_all", "logs"] },
                    "name": { "type": "string", "description": "The configuration's name (start, stop, logs)." },
                    "lines": { "type": "integer", "minimum": 1, "maximum": 400, "description": "Log lines to show (logs; default 60)." }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "load_skill",
            "description": "Load the full SKILL.md instructions for an available workspace or global skill by name (progressive disclosure).",
            "parameters": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "memory_save",
            "description": "Persist a reusable note or convention to cross-engine project memory (.korupsi/memory/project.md) or user memory (~/.korupsi/memory/user.md).",
            "parameters": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["project", "user"] },
                    "section": { "type": "string", "description": "Optional heading for the note." },
                    "content": { "type": "string" }
                },
                "required": ["content"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "memory_search",
            "description": "Search project memory, user memory, and workspace guides (AGENTS.md / CLAUDE.md / GEMINI.md) for a keyword or phrase.",
            "parameters": {
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"],
                "additionalProperties": false
            }
        }),
    ]
}

/// Built-in agent UX tools handled directly inside [`crate::openai_compat::OpenAiCompatEngine`]
/// `set_chat_group`, for every engine.
pub fn group_tool_spec() -> Value {
    json!({
        "name": GROUP_TOOL,
        "description": "Put this conversation in a group in the user's sidebar (their chat groups, as Move to Group), or take it out with an empty name. Use it when the user asks, or to keep related work together; reuse an existing group's exact name when one fits.",
        "parameters": {
            "type": "object",
            "properties": {
                "group": { "type": "string", "description": "The group's name; empty to take the conversation out of its group." }
            },
            "required": ["group"]
        }
    })
}

/// The answer to `set_chat_group` (the host makes the change).
pub fn group_tool_answer(args: &Value) -> String {
    match args["group"].as_str().map(str::trim).filter(|g| !g.is_empty()) {
        Some(group) => format!("This conversation is now in the group “{group}”."),
        None => "This conversation is no longer in a group.".into(),
    }
}

/// so Direct API models share Claude Code's Tasks panel and interactive Question cards.
pub fn agent_ux_specs() -> Vec<Value> {
    vec![
        json!({
            "name": TODO_TOOL,
            "description": "Update the live task checklist shown to the user in the Tasks inspector.",
            "parameters": {
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "activeForm": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["todos"]
            }
        }),
        json!({
            "name": LINK_TOOL,
            "description": "Link this conversation to the issue or pull request it works on, so the user sees it with the chat. Call it once you know which (from the user, a branch name, or `gh`).",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The issue's or pull request's web address." },
                    "title": { "type": "string" },
                    "key": { "type": "string", "description": "#12, ENG-4…" },
                    "kind": { "type": "string", "enum": ["issue", "pr"] }
                },
                "required": ["url"]
            }
        }),
        group_tool_spec(),
        json!({
            "name": SECRET_TOOL,
            "description": "Ask the user for a secret (an API key, token or password) instead of having them paste it into the chat. They type it into a hidden field; you get a file path holding it (readable only by this user), never the value. Use it in commands as \"$(cat <path>)\" and never print it.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "What it is, e.g. \"Stripe API key\"." },
                    "reason": { "type": "string", "description": "Why it's needed, shown to the user." }
                },
                "required": ["name"]
            }
        }),
        json!({
            "name": ASK_TOOL,
            "description": "Ask the user one or more structured multiple-choice questions and wait for their selection.",
            "parameters": {
                "type": "object",
                "properties": {
                    "questions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "header": { "type": "string" },
                                "question": { "type": "string" },
                                "multiSelect": { "type": "boolean" },
                                "options": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": { "type": "string" },
                                            "description": { "type": "string" }
                                        },
                                        "required": ["label"]
                                    }
                                }
                            },
                            "required": ["question", "options"]
                        }
                    }
                },
                "required": ["questions"]
            }
        }),
    ]
}

/// Whether `name` is one of these host tools.
pub fn is_host_tool(name: &str) -> bool {
    matches!(
        name,
        "list_files"
            | "read_file"
            | "write_file"
            | "edit_file"
            | "append_file"
            | "delete_file"
            | "grep_search"
            | "glob_files"
            | "lsp_diagnostics"
            | "web_fetch"
            | "browser_inspect"
            | "run_command"
            | "manage_task"
            | "preview_server"
            | "load_skill"
            | "memory_save"
            | "memory_search"
            | "linked_computers"
            | "linked_run"
            | "phone_widget"
    )
}

/// Read-only tools that are safe to execute in parallel across a single model
/// response batch.
pub fn is_read_only_tool(name: &str) -> bool {
    matches!(name, "list_files" | "read_file" | "grep_search" | "glob_files" | "lsp_diagnostics" | "load_skill" | "memory_search")
}

/// What a call is asked as, `(tool name, input)` in the CLI engines' terms;
/// None for reads, which run unasked (as a CLI engine's `Read` does).
pub fn permission(name: &str, args: &Value, cwd: &Path) -> Option<(String, Value)> {
    let file = || resolve(cwd, args["path"].as_str().unwrap_or_default()).map(|p| p.display().to_string()).unwrap_or_default();
    match name {
        "write_file" => Some(("Write".into(), json!({ "file_path": file(), "content": args["content"] }))),
        "edit_file" => Some(("Edit".into(), json!({ "file_path": file(), "old_string": args["old_string"], "new_string": args["new_string"] }))),
        "append_file" => Some(("Edit".into(), json!({ "file_path": file(), "old_string": "", "new_string": args["content"] }))),
        "delete_file" => Some(("Delete".into(), json!({ "file_path": file() }))),
        "run_command" => Some(("Bash".into(), json!({ "command": args["command"] }))),
        // Work on another computer: asked as a command is.
        "linked_run" => Some((
            "Bash".into(),
            json!({ "command": format!("On {}: {}", args["computer"].as_str().unwrap_or("a linked computer"), args["prompt"].as_str().unwrap_or_default()) }),
        )),
        "web_fetch" => Some(("WebFetch".into(), json!({ "url": args["url"] }))),
        "browser_inspect" => Some(("Browser".into(), json!({ "url": args["url"] }))),
        // Starting a dev server runs a program: asked as a command is.
        "preview_server" if args["action"] == "start" => {
            Some(("Bash".into(), json!({ "command": format!("dev server `{}` from .korupsi/launch.json", args["name"].as_str().unwrap_or_default()) })))
        }
        _ => None,
    }
}

/// `preview_server`: the dev servers of `.korupsi/launch.json` in `cwd`
/// (korupsi_plugin_sdk::preview, shared with the editor's Dev servers menu).
fn preview_server(args: &Value, cwd: &Path) -> Result<String, String> {
    use korupsi_plugin_sdk::preview;
    let name = || args["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or("`name` is required: the configuration's name (see action list).");
    match args["action"].as_str().unwrap_or_default() {
        "list" => {
            let previews = preview::load(cwd)?;
            let running = preview::running(cwd);
            if previews.configs.is_empty() {
                return Ok("No preview configurations. Add one to .korupsi/launch.json, e.g. {\"configurations\": [{\"type\": \"preview\", \"name\": \"web\", \"runtimeExecutable\": \"npm\", \"runtimeArgs\": [\"run\", \"dev\"], \"port\": 3000, \"autoPort\": true}]}".into());
            }
            let mut out = String::new();
            for c in &previews.configs {
                let state = running.iter().find(|r| r.name == c.name).map_or("stopped".to_owned(), |r| format!("running (pid {}) at {}", r.pid, r.url.as_deref().unwrap_or("-")));
                out.push_str(&format!("- {}: {} {} — {state}\n", c.name, c.program, c.args.join(" ")));
            }
            if previews.auto_verify {
                out.push_str("autoVerify is on: after editing, check the page (browser_inspect) for console errors.\n");
            }
            Ok(out)
        }
        "start" => {
            let name = name()?;
            let server = preview::start(cwd, name, Duration::from_secs(45))?;
            let answering = server.port.is_none_or(|p| !preview::port_free(p));
            Ok(format!(
                "Started `{name}` (pid {}){}{}.\n{}\nRecent output:\n{}",
                server.pid,
                server.port.map(|p| format!(" on port {p}")).unwrap_or_default(),
                server.url.as_deref().map(|u| format!(" at {u}")).unwrap_or_default(),
                if answering { "It answers: open the URL to check the page." } else { "Its port isn't answering yet: check the logs again in a moment." },
                preview::tail(&server.log, 15)
            ))
        }
        "stop" => {
            let name = name()?;
            Ok(if preview::stop(cwd, name)? { format!("Stopped `{name}`.") } else { format!("`{name}` wasn't running.") })
        }
        "stop_all" => Ok(format!("Stopped {} dev server(s).", preview::stop_all(cwd))),
        "logs" => {
            let lines = args["lines"].as_u64().unwrap_or(60).clamp(1, 400) as usize;
            Ok(cap(preview::logs(cwd, name()?, lines)?))
        }
        other => Err(format!("Unknown action `{other}`: use list, start, stop, stop_all or logs.")),
    }
}

/// Runs tool `name` in `cwd` without extra host context.
pub fn call(name: &str, args: &Value, cwd: &Path, cancelled: &AtomicBool) -> Result<String, String> {
    call_with_context(name, args, cwd, cancelled, None)
}

/// Routes Direct API engine tool calls strictly into an isolated container.
/// Zero host filesystem or host shell execution occurs.
fn call_in_container(
    iso: &korupsi_isolation::ContainerToolExecutor,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    let str_arg = |k: &str| args[k].as_str().unwrap_or_default();
    let req_arg = |k: &str| args[k].as_str().ok_or_else(|| format!("`{k}` is missing."));
    match name {
        "list_files" => {
            let entries = iso.list_dir(str_arg("path")).map_err(|e| e.to_string())?;
            Ok(if entries.is_empty() { "(empty folder)".into() } else { entries.join("\n") })
        }
        "read_file" => {
            let rel = req_arg("path")?;
            let body = iso.read_file(rel).map_err(|e| e.to_string())?;
            let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
            let limit = args["limit"].as_u64().map_or(DEFAULT_READ_LINES, |n| n as usize).max(1);
            let total = body.lines().count();
            let mut out: String = body
                .lines()
                .enumerate()
                .skip(offset - 1)
                .take(limit)
                .map(|(i, l)| format!("{:>6}\t{l}\n", i + 1))
                .collect();
            if offset - 1 + limit < total {
                out.push_str(&format!("… {total} lines in all; read on with offset {}.\n", offset + limit));
            }
            Ok(cap(if out.is_empty() { "(no lines there)".into() } else { out }))
        }
        "write_file" => {
            let rel = req_arg("path")?;
            let content = req_arg("content")?;
            iso.write_file(rel, content).map_err(|e| e.to_string())?;
            Ok(format!("Wrote /workspace/{rel} ({} bytes).", content.len()))
        }
        "edit_file" => {
            let rel = req_arg("path")?;
            let old = req_arg("old_string")?;
            let new = req_arg("new_string")?;
            iso.edit_file(rel, old, new).map_err(|e| e.to_string())?;
            Ok(format!("Edited /workspace/{rel}."))
        }
        "delete_file" => {
            let rel = req_arg("path")?;
            iso.delete_file(rel).map_err(|e| e.to_string())?;
            Ok(format!("Deleted /workspace/{rel}."))
        }
        "grep" | "search" | "search_files" => {
            let query = args["pattern"].as_str().or_else(|| args["query"].as_str()).unwrap_or_default();
            let hits = iso.search(query, 200).map_err(|e| e.to_string())?;
            Ok(if hits.is_empty() { "No matches.".into() } else { cap(hits.join("\n")) })
        }
        "run_command" | "bash" | "shell" => {
            let cmd = args["command"].as_str().or_else(|| args["cmd"].as_str()).ok_or("`command` is missing.")?;
            let out = iso.run_command(cmd).map_err(|e| e.to_string())?;
            let mut text = out.stdout_lossy();
            let err = out.stderr_lossy();
            if !err.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&err);
            }
            if !out.success() {
                return Err(cap(format!("Command exited with code {}:\n{text}", out.exit_code)));
            }
            Ok(cap(if text.is_empty() { "(no output)".into() } else { text }))
        }
        other => Err(format!(
            "Tool `{other}` is blocked in Isolation Mode (no direct host execution)."
        )),
    }
}

/// Runs tool `name` in `cwd` with optional [`HostContext`] (LSP diagnostics,
/// background task registry, and streaming command output callback).
pub fn call_with_context(
    name: &str,
    args: &Value,
    cwd: &Path,
    cancelled: &AtomicBool,
    ctx: Option<&HostContext>,
) -> Result<String, String> {
    // Only the phone's widget list changes, never the project: fine from a container too.
    if name == crate::phone_widget::TOOL {
        return crate::phone_widget::call(args, cwd);
    }
    if let Some(iso) = ctx.and_then(|c| c.isolated.as_deref()) {
        return call_in_container(iso, name, args);
    }
    let path = || resolve(cwd, args["path"].as_str().unwrap_or_default());
    let text = |key: &str| args[key].as_str().map(str::to_string).ok_or_else(|| format!("`{key}` is missing."));
    match name {
        "list_files" => {
            let dir = resolve(cwd, args["path"].as_str().unwrap_or("."))?;
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .map_err(|e| format!("Can't list {}: {e}", dir.display()))?
                .flatten()
                .map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    if e.file_type().is_ok_and(|t| t.is_dir()) { format!("{n}/") } else { n }
                })
                .collect();
            names.sort();
            Ok(if names.is_empty() { "(empty folder)".into() } else { names.join("\n") })
        }
        "read_file" => {
            let p = path()?;
            let raw = std::fs::read(&p).map_err(|e| format!("Can't read {}: {e}", p.display()))?;
            let body = String::from_utf8(raw).map_err(|_| format!("{} isn't a text file.", p.display()))?;
            let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
            let limit = args["limit"].as_u64().map_or(DEFAULT_READ_LINES, |n| n as usize).max(1);
            let total = body.lines().count();
            let mut out: String = body.lines().enumerate().skip(offset - 1).take(limit).map(|(i, l)| format!("{:>6}\t{l}\n", i + 1)).collect();
            if offset - 1 + limit < total {
                out.push_str(&format!("… {total} lines in all; read on with offset {}.\n", offset + limit));
            }
            Ok(cap(if out.is_empty() { "(no lines there)".into() } else { out }))
        }
        "write_file" => {
            let p = path()?;
            let content = text("content")?;
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&p, &content).map_err(|e| format!("Can't write {}: {e}", p.display()))?;
            Ok(format!("Wrote {} ({} bytes).", p.display(), content.len()))
        }
        "edit_file" => {
            let p = path()?;
            let (old, new) = (text("old_string")?, text("new_string")?);
            if old.is_empty() {
                return Err("old_string is empty: use write_file or append_file.".into());
            }
            let body = std::fs::read_to_string(&p).map_err(|e| format!("Can't read {}: {e}", p.display()))?;
            let count = body.matches(&old).count();
            let all = args["replace_all"].as_bool().unwrap_or(false);
            match (count, all) {
                (0, _) => return Err("old_string isn't in the file (read it again: it may have changed).".into()),
                (n, false) if n > 1 => return Err(format!("old_string appears {n} times: add lines around it, or set replace_all.")),
                _ => {}
            }
            let updated = if all { body.replace(&old, &new) } else { body.replacen(&old, &new, 1) };
            std::fs::write(&p, updated).map_err(|e| format!("Can't write {}: {e}", p.display()))?;
            Ok(format!("Edited {} ({} replacement{}).", p.display(), if all { count } else { 1 }, if all && count != 1 { "s" } else { "" }))
        }
        "append_file" => {
            let p = path()?;
            let content = text("content")?;
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p).map_err(|e| format!("Can't open {}: {e}", p.display()))?;
            f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
            Ok(format!("Added {} bytes to {}.", content.len(), p.display()))
        }
        "delete_file" => {
            let p = path()?;
            if p.is_dir() {
                return Err(format!("{} is a folder; delete_file deletes files only.", p.display()));
            }
            std::fs::remove_file(&p).map_err(|e| format!("Can't delete {}: {e}", p.display()))?;
            Ok(format!("Deleted {}.", p.display()))
        }
        "grep_search" => grep_search(args, cwd, cancelled),
        "glob_files" => glob_files(args, cwd, cancelled),
        "lsp_diagnostics" => {
            let target = args["path"].as_str().map(str::trim).filter(|s| !s.is_empty());
            if let Some(cb) = ctx.and_then(|c| c.lsp_diagnostics.as_ref()) {
                cb(target).map(cap)
            } else {
                Ok("LSP diagnostics are not connected in this session.".into())
            }
        }
        "web_fetch" => {
            if ctx.and_then(|c| c.sandbox.as_ref()).is_some_and(|p| p.allow_network == AccessPolicy::Deny) {
                return Err("Network access is denied by the active SandboxPolicy.".into());
            }
            let url = text("url")?;
            web_fetch(&url)
        }
        "browser_inspect" => {
            let url = text("url")?;
            if let Some(pol) = ctx.and_then(|c| c.sandbox.as_ref()) {
                if pol.allow_network == AccessPolicy::Deny && !url.starts_with("http://localhost") && !url.starts_with("http://127.0.0.1") && !url.starts_with("file://") {
                    return Err("External network access is denied by the active SandboxPolicy.".into());
                }
                if !pol.browser_url_allowed(&url) {
                    return Err(format!("URL `{url}` is not permitted by browserAllowlist."));
                }
            }
            let preset = if args["viewport"].as_str() == Some("mobile") {
                korupsi_browser::ViewportPreset::Mobile
            } else {
                korupsi_browser::ViewportPreset::Desktop
            };
            let captured = korupsi_browser::capture_page(&url, preset)?;
            let shot = std::env::temp_dir().join(format!(
                "korupsi-agent-browser-{}-{}.png",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
            ));
            let _ = std::fs::write(&shot, &captured.png_bytes);
            let mut out = format!("URL: {}\nTitle: {}\nScreenshot: {}\n", captured.url, captured.title, shot.display());
            if captured.console_errors.is_empty() {
                out.push_str("Console errors: none\n");
            } else {
                out.push_str("Console errors:\n");
                for err in &captured.console_errors {
                    out.push_str(&format!("- {err}\n"));
                }
            }
            if !captured.dom_summary.is_empty() {
                out.push_str("\nDOM text excerpt:\n");
                out.push_str(&captured.dom_summary);
            }
            Ok(cap(out))
        }
        "preview_server" => preview_server(args, cwd),
        "run_command" => {
            let command = text("command")?;
            let sb = ctx.and_then(|c| c.sandbox.as_ref());
            if args["background"].as_bool() == Some(true) {
                let Some(tasks) = ctx.and_then(|c| c.tasks.as_ref()) else {
                    return Err("Background tasks are not enabled in this session.".into());
                };
                let cb = ctx.and_then(|c| c.on_task_event.clone());
                let tid = tasks.spawn(&command, cwd, cb, sb)?;
                return Ok(format!("Started background task `{tid}`: {command}\nUse manage_task(action='status', task_id='{tid}') to read output or action='kill' to stop it."));
            }
            let secs = args["timeout_secs"].as_u64().unwrap_or(120).clamp(1, 600);
            if let Some(ext_res) = ctx.and_then(|c| c.extensions.as_ref()).and_then(|b| b.try_sandbox_exec(&command, cwd, secs)) {
                return ext_res.map(cap);
            }
            let on_line = ctx.and_then(|c| c.on_output_line.clone());
            run_command(&command, cwd, Duration::from_secs(secs), cancelled, on_line, sb)
        }
        "load_skill" => {
            let name = text("name")?;
            if let Some(idx) = ctx.and_then(|c| c.skills.as_ref()) {
                idx.load_skill(&name).map(cap)
            } else {
                let idx = CustomizationIndex::discover(Some(cwd), &std::collections::HashSet::new(), &std::collections::HashSet::new());
                idx.load_skill(&name).map(cap)
            }
        }
        "memory_save" => {
            let content = text("content")?;
            let scope = args["scope"].as_str().unwrap_or("project");
            let section = args["section"].as_str().map(str::trim).filter(|s| !s.is_empty());
            let target = if scope == "user" {
                korupsi_plugin_sdk::home_dir()
                    .map(|h| h.join(".korupsi/memory/user.md"))
                    .ok_or("No home directory for user memory.")?
            } else {
                cwd.join(".korupsi/memory/project.md")
            };
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&target)
                .map_err(|e| format!("Can't open memory file {}: {e}", target.display()))?;
            if let Some(sec) = section {
                writeln!(f, "\n## {sec}\n{content}").map_err(|e| e.to_string())?;
            } else {
                writeln!(f, "\n- {content}").map_err(|e| e.to_string())?;
            }
            Ok(format!("Saved note to {} memory ({}).", scope, target.display()))
        }
        "memory_search" => {
            let q = text("query")?.to_ascii_lowercase();
            let mut paths = vec![
                ("project.md", cwd.join(".korupsi/memory/project.md")),
                ("AGENTS.md", cwd.join("AGENTS.md")),
                ("CLAUDE.md", cwd.join("CLAUDE.md")),
                ("GEMINI.md", cwd.join("GEMINI.md")),
            ];
            if let Some(home) = korupsi_plugin_sdk::home_dir() {
                paths.push(("user.md", home.join(".korupsi/memory/user.md")));
            }
            let mut hits = Vec::new();
            for (label, path) in paths {
                let Ok(body) = std::fs::read_to_string(&path) else { continue };
                for (i, line) in body.lines().enumerate() {
                    if line.to_ascii_lowercase().contains(&q) {
                        hits.push(format!("{label}:{}: {}", i + 1, line.trim()));
                        if hits.len() >= 50 {
                            break;
                        }
                    }
                }
            }
            if hits.is_empty() {
                Ok(format!("No memory matches for `{q}`."))
            } else {
                Ok(cap(hits.join("\n")))
            }
        }
        "manage_task" => {
            let Some(tasks) = ctx.and_then(|c| c.tasks.as_ref()) else {
                return Err("Background tasks are not enabled in this session.".into());
            };
            match args["action"].as_str().unwrap_or_default() {
                "list" => Ok(tasks.list()),
                "status" => tasks.status(&text("task_id")?),
                "send_input" => tasks.send_input(&text("task_id")?, &text("input")?),
                "kill" => tasks.kill(&text("task_id")?),
                other => Err(format!("Unknown manage_task action `{other}`.")),
            }
        }
        "linked_computers" => match args["computer"].as_str() {
            Some(name) => crate::linked::chats(&crate::linked::find(name).ok_or_else(|| format!("No linked computer called {name}."))?, args["folder"].as_str()),
            None => {
                let list = crate::linked::list();
                Ok(if list.is_empty() { "No computers are linked (link one with /link <address> <code>).".into() } else { list.iter().map(|c| format!("- {} ({})", c.name, c.address)).collect::<Vec<_>>().join("\n") })
            }
        },
        "linked_run" => {
            let name = text("computer")?;
            let c = if name == "auto" { crate::linked::pick_auto()? } else { crate::linked::find(&name).ok_or_else(|| format!("No linked computer called {name}."))? };
            let minutes = args["timeout_minutes"].as_u64().unwrap_or(20).clamp(1, 60);
            let done = crate::linked::run(&c, args["folder"].as_str(), &text("prompt")?, args["read_only"] == true, Duration::from_secs(minutes * 60), cancelled).map(cap);
            // Say where "auto" sent it.
            if name == "auto" { done.map(|t| format!("(Ran on {}, the least busy.)\n{t}", c.name)) } else { done }
        }
        other => Err(format!("No tool `{other}`.")),
    }
}

fn grep_search(args: &Value, cwd: &Path, cancelled: &AtomicBool) -> Result<String, String> {
    let pattern = args["pattern"].as_str().filter(|s| !s.is_empty()).ok_or("`pattern` is missing.")?;
    let root = match args["path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => resolve(cwd, p)?,
        None => korupsi_plugin_sdk::dirs::canonicalize(cwd).map_err(|e| e.to_string())?,
    };
    let case_insensitive = args["case_insensitive"].as_bool().unwrap_or(false);
    let max_results = args["max_results"].as_u64().unwrap_or(50).clamp(1, 200) as usize;
    let glob_filter = args["glob"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let re = RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|e| format!("Invalid regex `{pattern}`: {e}"))?;

    let mut matches = Vec::new();
    let mut truncated = false;
    let walker = WalkBuilder::new(&root).hidden(true).git_ignore(true).build();
    for entry in walker.flatten() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let rel = path.strip_prefix(&root).unwrap_or(path).to_string_lossy();
        if let Some(g) = glob_filter {
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if !simple_glob(g, &rel) && !simple_glob(g, fname) {
                continue;
            }
        }
        let Ok(meta) = path.metadata() else { continue };
        if meta.len() > 2 * 1024 * 1024 {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path) else { continue };
        for (idx, line) in content.lines().enumerate() {
            if re.is_match(line) {
                let preview: String = line.chars().take(240).collect();
                matches.push(format!("{rel}:{}:{preview}", idx + 1));
                if matches.len() >= max_results {
                    truncated = true;
                    break;
                }
            }
        }
        if truncated {
            break;
        }
    }
    if matches.is_empty() {
        Ok(format!("No matches for `{pattern}`."))
    } else {
        let mut out = matches.join("\n");
        if truncated {
            out.push_str(&format!("\n… capped at {max_results} matches; narrow `path` or `glob`."));
        }
        Ok(cap(out))
    }
}

fn glob_files(args: &Value, cwd: &Path, cancelled: &AtomicBool) -> Result<String, String> {
    let pattern = args["pattern"].as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("`pattern` is missing.")?;
    let root = match args["path"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => resolve(cwd, p)?,
        None => korupsi_plugin_sdk::dirs::canonicalize(cwd).map_err(|e| e.to_string())?,
    };
    let max_results = args["max_results"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
    let mut found = Vec::new();
    let mut truncated = false;
    let walker = WalkBuilder::new(&root).hidden(true).git_ignore(true).build();
    for entry in walker.flatten() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let rel = path.strip_prefix(&root).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if simple_glob(pattern, &rel) || (!pattern.contains('/') && simple_glob(pattern, fname)) {
            found.push(rel);
            if found.len() >= max_results {
                truncated = true;
                break;
            }
        }
    }
    found.sort();
    if found.is_empty() {
        Ok(format!("No files matching `{pattern}`."))
    } else {
        let mut out = found.join("\n");
        if truncated {
            out.push_str(&format!("\n… capped at {max_results} files."));
        }
        Ok(cap(out))
    }
}

fn simple_glob(pattern: &str, text: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) if p.get(1) == Some(&b'*') => {
                let rest = p[2..].strip_prefix(b"/").unwrap_or(&p[2..]);
                (0..=s.len()).any(|i| go(rest, &s[i..]))
            }
            (Some(b'*'), _) => (0..=s.len()).take_while(|&i| i == 0 || s[i - 1] != b'/').any(|i| go(&p[1..], &s[i..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), text.as_bytes())
}

fn web_fetch(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("web_fetch only supports http:// and https:// URLs.".into());
    }
    let raw = if let Some(rest) = url.strip_prefix("http://") {
        let (host_port, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
        let addr = if host_port.contains(':') { host_port.to_string() } else { format!("{host_port}:80") };
        let mut stream = TcpStream::connect(&addr).map_err(|e| format!("web_fetch connect failed: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUser-Agent: KorupsiAgent/1.0\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        let _ = stream.take(512 * 1024).read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf).into_owned();
        text.split_once("\r\n\r\n").map_or(text.clone(), |(_, b)| b.to_string())
    } else {
        let out = Command::new("curl")
            .args(["-fsSL", "--max-time", "15", "--max-filesize", "524288", "-A", "KorupsiAgent/1.0", url])
            .output()
            .map_err(|e| format!("web_fetch curl failed: {e}"))?;
        if !out.status.success() {
            return Err(format!("web_fetch failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    Ok(cap(html_to_readable_text(&raw)))
}

fn html_to_readable_text(input: &str) -> String {
    if !input.contains('<') {
        return input.trim().to_string();
    }
    // Strip <script>, <style>, <head> blocks crudely and safely.
    let mut cleaned = input.to_string();
    for tag in ["script", "style", "noscript"] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        while let Some(start) = cleaned.to_ascii_lowercase().find(&open) {
            let lower = cleaned.to_ascii_lowercase();
            if let Some(rel_end) = lower[start..].find(&close) {
                cleaned.replace_range(start..start + rel_end + close.len(), " ");
            } else {
                break;
            }
        }
    }
    let mut out = String::with_capacity(cleaned.len() / 2);
    let mut in_tag = false;
    let mut tag_name = String::new();
    for ch in cleaned.chars() {
        if ch == '<' {
            in_tag = true;
            tag_name.clear();
        } else if ch == '>' && in_tag {
            in_tag = false;
            let t = tag_name.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
            if matches!(t.as_str(), "p" | "/p" | "br" | "div" | "/div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "/h1" | "/h2" | "/h3")
                && !out.ends_with('\n')
            {
                out.push('\n');
            }
        } else if in_tag {
            if tag_name.len() < 16 {
                tag_name.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", " ")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `p` inside `cwd`, else an error. The deepest part that exists is
/// resolved (symlinks followed), so a link can't lead outside either.
pub fn resolve(cwd: &Path, p: &str) -> Result<PathBuf, String> {
    let p = p.trim();
    if p.is_empty() {
        return Err("`path` is missing.".into());
    }
    let root = korupsi_plugin_sdk::dirs::canonicalize(cwd).map_err(|e| format!("The working folder {} is gone: {e}", cwd.display()))?;
    let joined = if Path::new(p).is_absolute() { PathBuf::from(p) } else { root.join(p) };
    // `..` and `.` taken out by hand: the path may not exist yet.
    let mut lexical = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                lexical.pop();
            }
            Component::CurDir => {}
            other => lexical.push(other),
        }
    }
    let mut existing = lexical.as_path();
    let mut rest = Vec::new();
    while !existing.exists() {
        let Some(parent) = existing.parent() else { break };
        rest.push(existing.file_name().map(PathBuf::from).unwrap_or_default());
        existing = parent;
    }
    let mut real = korupsi_plugin_sdk::dirs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf());
    for part in rest.into_iter().rev() {
        real.push(part);
    }
    if !real.starts_with(&root) {
        return Err(format!("{p} is outside your working folder ({}).", root.display()));
    }
    Ok(real)
}

fn cap(mut s: String) -> String {
    if s.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let total = s.len();
        s.truncate(end);
        s.push_str(&format!("\n… cut at {MAX_OUTPUT} of {total} bytes."));
    }
    s
}

fn run_command(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
    on_line: Option<OutputLineFn>,
    sandbox_policy: Option<&SandboxPolicy>,
) -> Result<String, String> {
    let mut cmd = sandbox::build_shell_command(command, cwd, sandbox_policy);
    cmd.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    korupsi_plugin_sdk::sys::no_console_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("Can't start the shell: {e}"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>, cb: Option<OutputLineFn>| {
        std::thread::spawn(move || {
            let mut out = String::new();
            let Some(p) = pipe else { return out };
            let mut reader = BufReader::new(p);
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                if let Some(f) = &cb {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if !trimmed.is_empty() {
                        f(trimmed);
                    }
                }
                out.push_str(&line);
                line.clear();
            }
            out
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), on_line.clone());
    let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>), on_line);
    let started = Instant::now();
    let (status, stopped) = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break (Some(status), None);
        }
        let why = if cancelled.load(Ordering::Relaxed) {
            Some("stopped")
        } else if started.elapsed() >= timeout {
            Some("timed out")
        } else {
            None
        };
        if let Some(why) = why {
            korupsi_plugin_sdk::sys::kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            break (None, Some(why));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut text = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    if !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    let head = match (status, stopped) {
        (_, Some(why)) => format!("Command {why} after {}s.", started.elapsed().as_secs()),
        (Some(s), None) => match s.code() {
            Some(code) => format!("Exit code {code}."),
            None => "Ended by a signal.".into(),
        },
        (None, None) => String::new(),
    };
    Ok(cap(if text.trim().is_empty() { format!("{head} (no output)") } else { format!("{head}\n{text}") }))
}

#[cfg(test)]
mod tests {
    /// Every tool offered to a model is one the engines will run, and
    /// the other way round (a tool missing from `is_host_tool` is refused).
    #[test]
    fn every_spec_is_a_host_tool() {
        let names: Vec<String> = super::specs().iter().filter_map(|s| s["name"].as_str().map(str::to_owned)).collect();
        for n in &names {
            assert!(super::is_host_tool(n), "{n} is offered but not run");
        }
        assert!(names.iter().any(|n| n == "preview_server"));
    }

    use super::*;

    fn folder(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("host-tools-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        korupsi_plugin_sdk::dirs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn files_are_written_edited_read_listed_and_deleted_in_the_folder() {
        let dir = folder("files");
        let no = AtomicBool::new(false);
        let run = |name: &str, args: Value| call(name, &args, &dir, &no);
        run("write_file", json!({ "path": "src/a.txt", "content": "one\ntwo\ntwo\n" })).unwrap();
        assert!(run("edit_file", json!({ "path": "src/a.txt", "old_string": "two", "new_string": "2" })).unwrap_err().contains("2 times"));
        run("edit_file", json!({ "path": "src/a.txt", "old_string": "one", "new_string": "1" })).unwrap();
        run("append_file", json!({ "path": "src/a.txt", "content": "three\n" })).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("src/a.txt")).unwrap(), "1\ntwo\ntwo\nthree\n");
        let read = run("read_file", json!({ "path": "src/a.txt", "offset": 2, "limit": 2 })).unwrap();
        assert!(read.contains("     2\ttwo") && read.contains("offset 4"), "{read}");
        assert_eq!(run("list_files", json!({})).unwrap(), "src/");
        run("delete_file", json!({ "path": "src/a.txt" })).unwrap();
        assert!(!dir.join("src/a.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn grep_search_and_glob_files_find_workspace_matches() {
        let dir = folder("search");
        let no = AtomicBool::new(false);
        call("write_file", &json!({ "path": "src/lib.rs", "content": "pub fn greet() -> &'static str { \"hello\" }\n" }), &dir, &no).unwrap();
        call("write_file", &json!({ "path": "notes.md", "content": "Hello docs\n" }), &dir, &no).unwrap();

        let g = call("grep_search", &json!({ "pattern": "hello", "case_insensitive": true, "glob": "*.rs" }), &dir, &no).unwrap();
        assert!(g.contains("src/lib.rs:1:") && !g.contains("notes.md"), "{g}");

        let f = call("glob_files", &json!({ "pattern": "**/*.rs" }), &dir, &no).unwrap();
        assert_eq!(f, "src/lib.rs");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn paths_outside_the_folder_are_refused() {
        let dir = folder("outside");
        let no = AtomicBool::new(false);
        for p in ["../escape.txt", "/etc/hosts", "a/../../escape.txt"] {
            let err = call("write_file", &json!({ "path": p, "content": "x" }), &dir, &no).unwrap_err();
            assert!(err.contains("outside your working folder"), "{p}: {err}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/tmp", dir.join("link")).unwrap();
            assert!(call("write_file", &json!({ "path": "link/x.txt", "content": "x" }), &dir, &no).is_err(), "a symlink leads no further");
        }
        assert!(resolve(&dir, "new/deep/file.txt").unwrap().starts_with(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_runs_in_the_folder_and_stops_at_its_timeout() {
        let dir = folder("cmd");
        let no = AtomicBool::new(false);
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let lines_ref = Arc::clone(&lines);
        let ctx = HostContext {
            on_output_line: Some(Arc::new(move |l| lines_ref.lock().unwrap().push(l.to_string()))),
            ..HostContext::default()
        };
        let out = call_with_context("run_command", &json!({ "command": "pwd; echo oops >&2; exit 3" }), &dir, &no, Some(&ctx)).unwrap();
        assert!(out.starts_with("Exit code 3.") && out.contains(dir.to_str().unwrap()) && out.contains("oops"), "{out}");
        assert!(lines.lock().unwrap().iter().any(|l| l.contains("oops")));

        let slow = call("run_command", &json!({ "command": "sleep 5", "timeout_secs": 1 }), &dir, &no).unwrap();
        assert!(slow.starts_with("Command timed out"), "{slow}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn background_tasks_can_be_listed_inspected_and_killed() {
        let dir = folder("bg");
        let no = AtomicBool::new(false);
        let tasks = TaskRegistry::new();
        let ctx = HostContext { tasks: Some(Arc::clone(&tasks)), ..HostContext::default() };
        let start = call_with_context("run_command", &json!({ "command": "echo ready; sleep 10", "background": true }), &dir, &no, Some(&ctx)).unwrap();
        assert!(start.contains("bg-1"), "{start}");
        std::thread::sleep(Duration::from_millis(120));
        let listed = call_with_context("manage_task", &json!({ "action": "list" }), &dir, &no, Some(&ctx)).unwrap();
        assert!(listed.contains("bg-1"), "{listed}");
        let status = call_with_context("manage_task", &json!({ "action": "status", "task_id": "bg-1" }), &dir, &no, Some(&ctx)).unwrap();
        assert!(status.contains("ready"), "{status}");
        let killed = call_with_context("manage_task", &json!({ "action": "kill", "task_id": "bg-1" }), &dir, &no, Some(&ctx)).unwrap();
        assert!(killed.contains("Stopped"), "{killed}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn writes_and_commands_are_asked_reads_are_not() {
        let dir = folder("ask");
        assert!(permission("read_file", &json!({ "path": "a" }), &dir).is_none());
        assert!(permission("list_files", &json!({}), &dir).is_none());
        assert!(permission("grep_search", &json!({ "pattern": "foo" }), &dir).is_none());
        assert!(permission("glob_files", &json!({ "pattern": "*.rs" }), &dir).is_none());
        assert!(permission("lsp_diagnostics", &json!({}), &dir).is_none());
        assert!(is_read_only_tool("grep_search") && !is_read_only_tool("edit_file"));
        let (name, input) = permission("run_command", &json!({ "command": "ls" }), &dir).unwrap();
        assert_eq!((name.as_str(), input["command"].as_str()), ("Bash", Some("ls")));
        let (name, input) = permission("web_fetch", &json!({ "url": "https://docs.rs" }), &dir).unwrap();
        assert_eq!((name.as_str(), input["url"].as_str()), ("WebFetch", Some("https://docs.rs")));
        let (name, input) = permission("write_file", &json!({ "path": "a.txt", "content": "x" }), &dir).unwrap();
        assert_eq!(name, "Write");
        assert_eq!(input["file_path"].as_str(), Some(dir.join("a.txt").to_str().unwrap()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
