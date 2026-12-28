//! Headless CLI  for scripts and CI:
//!
//! - `korupsi-bot run <bot> <prompt> [--export <dir>] [--json]` runs one task in a
//!   fresh thread and prints the bot's final reply;
//! - `korupsi-bot team apply <team.md> [--engine <id>] [--cwd <dir>] [--json]`
//!   creates the bots a playbook describes.
//!
//! Exit codes: 0 done, 1 the run failed, 2 bad usage, 3 bot or file not found.

use std::path::PathBuf;

use agent_runtime::RuntimeKind;
use serde_json::{json, Value};

use crate::harness::{lock, Harness};
use crate::state::AppState;
use crate::store::{playbook, threads, transcript, Store};

pub const USAGE: &str = "usage:\n  korupsi-bot run <bot> <prompt> [--export <dir>] [--json]\n  korupsi-bot team apply <team.md> [--engine <id>] [--cwd <dir>] [--json]";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run { bot: String, prompt: String, export: Option<PathBuf>, json: bool },
    TeamApply { file: PathBuf, engine: Option<String>, cwd: Option<String>, json: bool },
}

/// Parses `args` (without the program name); `None` when they aren't a CLI command.
pub fn parse(args: &[String]) -> Option<Result<Command, String>> {
    let (head, rest) = args.split_first()?;
    let mut positional = Vec::new();
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => flags.push(("json".into(), None)),
            "--export" | "--engine" | "--cwd" => {
                let Some(v) = it.next() else {
                    return Some(Err(format!("{a} needs a value.")));
                };
                flags.push((a.trim_start_matches('-').to_string(), Some(v.clone())));
            }
            other if other.starts_with("--") => return Some(Err(format!("Unknown option {other}."))),
            other => positional.push(other.to_string()),
        }
    }
    let flag = |name: &str| flags.iter().find(|(k, _)| k == name).and_then(|(_, v)| v.clone());
    let json = flags.iter().any(|(k, _)| k == "json");
    match head.as_str() {
        "run" => Some(match positional.as_slice() {
            [bot, prompt] => Ok(Command::Run {
                bot: bot.clone(),
                prompt: prompt.clone(),
                export: flag("export").map(PathBuf::from),
                json,
            }),
            _ => Err("run takes exactly <bot> and <prompt>.".into()),
        }),
        "team" => Some(match positional.as_slice() {
            [verb, file] if verb == "apply" => Ok(Command::TeamApply {
                file: PathBuf::from(file),
                engine: flag("engine"),
                cwd: flag("cwd"),
                json,
            }),
            _ => Err("team takes `apply <team.md>`.".into()),
        }),
        _ => None,
    }
}

/// Runs `cmd` against `store`, printing to stdout/stderr; returns the exit code.
pub fn execute(store: Store, cmd: Command) -> i32 {
    match cmd {
        Command::Run { bot, prompt, export, json } => run(store, &bot, &prompt, export, json),
        Command::TeamApply { file, engine, cwd, json } => team_apply(&store, &file, engine.as_deref(), cwd, json),
    }
}

fn report(json_out: bool, code: i32, body: Value, human: &str) -> i32 {
    if json_out {
        println!("{body}");
    } else if code == 0 {
        println!("{human}");
    } else {
        eprintln!("{human}");
    }
    code
}

fn run(store: Store, bot_query: &str, prompt: &str, export: Option<PathBuf>, json_out: bool) -> i32 {
    let harness = Harness::new(AppState::new(store.clone()));
    let bot = {
        let s = lock(&harness.state);
        let q = bot_query.trim();
        s.bots
            .iter()
            .filter(|b| !b.archived)
            .find(|b| b.id == q || b.name.eq_ignore_ascii_case(q))
            .cloned()
    };
    let Some(bot) = bot else {
        let msg = format!("No active bot named `{bot_query}`.");
        return report(json_out, 3, json!({ "ok": false, "error": msg }), &msg);
    };
    match harness.run_parallel_thread(&bot.id, "You (CLI)", prompt, None, None) {
        Ok((thread_id, reply)) => {
            let mut exported = None;
            if let Some(dir) = export {
                let entries = transcript::load_from(&threads::parked_path(&store, &bot.id, &thread_id));
                let md = transcript::export_transcript_markdown(&bot.name, &crate::state::preview_line(prompt), &entries);
                let path = dir.join(format!("{}-{thread_id}.md", bot.id));
                if let Err(e) = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|()| crate::store::atomic_write(&path, md.as_bytes())) {
                    let msg = format!("The run finished but the export failed: {e}");
                    return report(json_out, 1, json!({ "ok": false, "error": msg, "reply": reply }), &msg);
                }
                exported = Some(path.display().to_string());
            }
            report(
                json_out,
                0,
                json!({ "ok": true, "botId": bot.id, "threadId": thread_id, "reply": reply, "export": exported }),
                &reply,
            )
        }
        Err(e) => report(json_out, 1, json!({ "ok": false, "botId": bot.id, "error": e }), &e),
    }
}

fn team_apply(store: &Store, file: &std::path::Path, engine: Option<&str>, cwd: Option<String>, json_out: bool) -> i32 {
    let raw = match std::fs::read_to_string(file) {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("Can't read {}: {e}", file.display());
            return report(json_out, 3, json!({ "ok": false, "error": msg }), &msg);
        }
    };
    let engine = match engine {
        None => store.load_config().default_engine,
        Some(id) => match RuntimeKind::from_id(id) {
            Some(k) => k,
            None => {
                let msg = format!("Unknown engine `{id}`.");
                return report(json_out, 2, json!({ "ok": false, "error": msg }), &msg);
            }
        },
    };
    let applied = playbook::parse_team_md(&raw).and_then(|pb| playbook::apply_playbook(store, &pb, engine, cwd).map(|bots| (pb, bots)));
    match applied {
        Ok((pb, bots)) => {
            let ids: Vec<&str> = bots.iter().map(|b| b.id.as_str()).collect();
            report(
                json_out,
                0,
                json!({ "ok": true, "team": pb.name, "created": ids }),
                &format!("Applied '{}': created {} bot(s) ({}). Routines start paused.", pb.name, ids.len(), ids.join(", ")),
            )
        }
        Err(e) => report(json_out, 1, json!({ "ok": false, "error": e }), &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_run_and_team_apply_and_rejects_bad_usage() {
        assert_eq!(
            parse(&args(&["run", "Nib", "write a haiku", "--export", "/tmp/out", "--json"])),
            Some(Ok(Command::Run {
                bot: "Nib".into(),
                prompt: "write a haiku".into(),
                export: Some(PathBuf::from("/tmp/out")),
                json: true,
            }))
        );
        assert_eq!(
            parse(&args(&["team", "apply", "team.md", "--engine", "codex"])),
            Some(Ok(Command::TeamApply {
                file: PathBuf::from("team.md"),
                engine: Some("codex".into()),
                cwd: None,
                json: false,
            }))
        );
        assert!(parse(&args(&["--harness-mcp"])).is_none());
        assert!(parse(&args(&["run", "Nib"])).unwrap().is_err());
        assert!(parse(&args(&["run", "Nib", "x", "--export"])).unwrap().is_err());
        assert!(parse(&args(&["team", "apply", "f.md", "--bogus"])).unwrap().is_err());
    }

    #[test]
    fn run_reports_missing_bot_and_team_apply_creates_bots() {
        let dir = std::env::temp_dir().join(format!("kbot-cli-{}-{}", std::process::id(), crate::store::now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        assert_eq!(execute(store.clone(), Command::Run { bot: "Nobody".into(), prompt: "hi".into(), export: None, json: true }), 3);

        let md = dir.join("team.md");
        std::fs::write(
            &md,
            "---\nversion: 2\nkind: team\nname: CLI Crew\n---\n\n## Bot: Scout\n- title: Researcher\n- department: Research\n\nFind sources.\n",
        )
        .unwrap();
        let code = execute(store.clone(), Command::TeamApply { file: md, engine: None, cwd: None, json: true });
        assert_eq!(code, 0);
        assert!(crate::store::roster::load_bots(&store).iter().any(|b| b.name == "Scout"));

        assert_eq!(
            execute(store, Command::TeamApply { file: dir.join("missing.md"), engine: None, cwd: None, json: true }),
            3
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
