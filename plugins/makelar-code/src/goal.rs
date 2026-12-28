//! `/goal`: the conversation keeps going, turn after turn,
//! until its goal is met, whichever engine runs it (Codex, Claude and
//! OpenCode have their own; this one is the panel's).
//!
//! - `/goal <what> [--check "<command>"] [--max N]` sets it and starts.
//! - `/goal` shows it, `/goal pause` / `resume` / `clear` do what they say;
//!   Stop pauses it.
//!
//! When a turn ends with the goal active: with `--check`, the command runs
//! in the workspace; passing meets the goal, failing sends a turn with its
//! output. Without one, the agent ends its reply with `GOAL_MET: <proof>`
//! once it's done; otherwise it's told to go on. At `max` turns (10 by
//! default) it stops and says so.

use std::path::Path;
use std::time::Duration;

/// What ends a reply that meets the goal (without a check command).
pub const MET_MARK: &str = "GOAL_MET";
pub const DEFAULT_MAX: u32 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub objective: String,
    /// A command that passes once the goal is met (tests, a build).
    pub check: Option<String>,
    /// Turns the goal has sent after the first.
    pub turns: u32,
    pub max: u32,
    pub paused: bool,
    /// What the last check said ("check failed (exit 1): …").
    pub last: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Set(Goal),
    Show,
    Pause,
    Resume,
    Clear,
}

/// What follows `/goal`; None when it isn't a goal command.
pub fn parse(text: &str) -> Option<Result<Command, String>> {
    let rest = text.trim().strip_prefix("/goal")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim();
    Some(match rest {
        "" => Ok(Command::Show),
        "pause" => Ok(Command::Pause),
        "resume" => Ok(Command::Resume),
        "clear" | "stop" => Ok(Command::Clear),
        _ => set(rest),
    })
}

/// `<what> [--check "<command>"] [--max N]`.
fn set(rest: &str) -> Result<Command, String> {
    let mut objective = rest.to_owned();
    let mut check = None;
    let mut max = DEFAULT_MAX;
    if let Some(at) = objective.find("--max") {
        let tail = objective[at + 5..].trim_start().to_owned();
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        max = digits.parse().map_err(|_| "`--max` takes a number of turns, e.g. --max 20".to_owned())?;
        objective = format!("{}{}", &objective[..at], &tail[digits.len()..]);
    }
    if let Some(at) = objective.find("--check") {
        let tail = objective[at + 7..].trim_start().to_owned();
        let (cmd, after) = match tail.chars().next() {
            Some(q @ ('"' | '\'')) => match tail[1..].find(q) {
                Some(end) => (tail[1..end + 1].to_owned(), tail[end + 2..].to_owned()),
                None => return Err("`--check` is missing its closing quote".into()),
            },
            _ => (tail.clone(), String::new()),
        };
        if cmd.trim().is_empty() {
            return Err("`--check` needs a command, e.g. --check \"cargo test\"".into());
        }
        check = Some(cmd.trim().to_owned());
        objective = format!("{}{}", &objective[..at], after);
    }
    let objective = objective.split_whitespace().collect::<Vec<_>>().join(" ");
    if objective.is_empty() {
        return Err("Say what the goal is: /goal all tests pass --check \"cargo test\"".into());
    }
    Ok(Command::Set(Goal { objective, check, turns: 0, max: max.clamp(1, 100), paused: false, last: String::new() }))
}

impl Goal {
    /// The first message: the goal and how it's judged.
    pub fn opening(&self) -> String {
        match &self.check {
            Some(cmd) => format!(
                "Goal: {}\n\nKeep working until it is met. It is met when `{cmd}` passes (run from the workspace); after each of your turns it is run for you, and you'll be told if it fails.",
                self.objective
            ),
            None => format!(
                "Goal: {}\n\nKeep working until it is fully met. When it is, end your reply with a line `{MET_MARK}: <the proof>` (what you ran or checked). Don't write that line before it's true.",
                self.objective
            ),
        }
    }

    /// The turn after one that didn't meet it.
    pub fn follow_up(&self, why: &str) -> String {
        format!(
            "The goal isn't met yet ({why}). Goal: {}\nKeep going: fix what's left, then check again. (Turn {} of {}.)",
            self.objective,
            self.turns + 1,
            self.max
        )
    }

    /// The bar above the composer: "Goal · turn 3 of 10 · check failed".
    pub fn status(&self) -> String {
        let mut parts = vec![if self.paused { "Goal paused".to_owned() } else { "Goal".to_owned() }];
        parts.push(format!("turn {} of {}", self.turns + 1, self.max));
        if !self.last.is_empty() {
            parts.push(self.last.lines().next().unwrap_or_default().chars().take(80).collect());
        }
        parts.join(" · ")
    }
}

/// The proof after `GOAL_MET:` on a line of `reply`, when it claims the goal.
pub fn claimed(reply: &str) -> Option<String> {
    reply.lines().rev().find_map(|l| {
        let l = l.trim().trim_start_matches(['*', '`', '>', ' ']);
        l.strip_prefix(MET_MARK).map(|rest| rest.trim_start_matches([':', ' ', '*', '`']).trim().to_owned())
    })
}

/// What judging a finished turn decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Met(String),
    Continue(String),
    OutOfTurns,
}

/// Judges the turn that just ended: `check` result (passed, its output) or
/// the reply's claim.
pub fn judge(goal: &Goal, check: Option<(bool, String)>, reply: &str) -> Verdict {
    let verdict = match check {
        Some((true, out)) => return Verdict::Met(format!("`{}` passed{}", goal.check.as_deref().unwrap_or_default(), tail_note(&out))),
        Some((false, out)) => format!("`{}` failed{}", goal.check.as_deref().unwrap_or_default(), tail_note(&out)),
        None => match claimed(reply) {
            Some(proof) => return Verdict::Met(if proof.is_empty() { "the agent says it's met".into() } else { proof }),
            None => "no `GOAL_MET` line in the reply".into(),
        },
    };
    if goal.turns + 1 >= goal.max {
        Verdict::OutOfTurns
    } else {
        Verdict::Continue(verdict)
    }
}

fn tail_note(out: &str) -> String {
    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return String::new();
    }
    let tail = lines[lines.len().saturating_sub(25)..].join("\n");
    format!(":\n```\n{tail}\n```")
}

/// Runs `cmd` in `cwd` (the shell, at most `timeout`): passed, and its
/// output (stdout then stderr).
pub fn run_check(cmd: &str, cwd: &Path, timeout: Duration) -> (bool, String) {
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("powershell");
        c.args(["-NoProfile", "-Command", cmd]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", cmd]);
        c
    };
    command.current_dir(cwd).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    korupsi_plugin_sdk::sys::no_console_window(&mut command);
    let Ok(mut child) = command.spawn() else { return (false, format!("couldn't run `{cmd}`")) };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                return (false, format!("`{cmd}` took over {}s and was stopped", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return (false, e.to_string()),
        }
    }
    match child.wait_with_output() {
        Ok(out) => (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))),
        Err(e) => (false, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(check: Option<&str>) -> Goal {
        Goal { objective: "tests pass".into(), check: check.map(str::to_owned), turns: 0, max: 3, paused: false, last: String::new() }
    }

    #[test]
    fn goal_commands_parse() {
        assert_eq!(parse("/goals"), None);
        assert_eq!(parse("hello"), None);
        assert_eq!(parse("/goal"), Some(Ok(Command::Show)));
        assert_eq!(parse("/goal pause"), Some(Ok(Command::Pause)));
        assert_eq!(parse("/goal clear"), Some(Ok(Command::Clear)));
        let Some(Ok(Command::Set(g))) = parse(r#"/goal all tests in api pass --check "cargo test -p api" --max 5"#) else { panic!() };
        assert_eq!((g.objective.as_str(), g.check.as_deref(), g.max), ("all tests in api pass", Some("cargo test -p api"), 5));
        let Some(Ok(Command::Set(g))) = parse("/goal ship it --check make check") else { panic!() };
        assert_eq!((g.objective.as_str(), g.check.as_deref(), g.max), ("ship it", Some("make check"), DEFAULT_MAX));
        assert!(parse("/goal --check \"x\"").unwrap().is_err(), "no objective");
        assert!(parse("/goal x --max lots").unwrap().is_err());
    }

    #[test]
    fn a_check_or_a_claim_meets_the_goal() {
        assert!(matches!(judge(&goal(Some("cargo test")), Some((true, "ok".into())), ""), Verdict::Met(_)));
        let Verdict::Continue(why) = judge(&goal(Some("cargo test")), Some((false, "1 failed".into())), "") else { panic!() };
        assert!(why.contains("failed") && why.contains("1 failed"));
        assert_eq!(judge(&goal(None), None, "Done.\n\n**GOAL_MET**: cargo test → 42 passed"), Verdict::Met("cargo test → 42 passed".into()));
        assert!(matches!(judge(&goal(None), None, "Still working."), Verdict::Continue(_)));
        let last_turn = Goal { turns: 2, ..goal(None) };
        assert_eq!(judge(&last_turn, None, "Still working."), Verdict::OutOfTurns);
    }

    #[cfg(unix)]
    #[test]
    fn checks_run_in_the_workspace() {
        let dir = std::env::temp_dir();
        assert!(run_check("true", &dir, Duration::from_secs(5)).0);
        let (ok, out) = run_check("echo nope; exit 3", &dir, Duration::from_secs(5));
        assert!(!ok && out.contains("nope"));
        assert!(!run_check("sleep 5", &dir, Duration::from_millis(300)).0, "a slow check stops");
    }
}
