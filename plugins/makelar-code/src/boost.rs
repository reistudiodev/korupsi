//! `/boost`: a hard task run adversarially. A *worker*
//! implements it in its own worktree, a *challenger* on another engine
//! looks for the holes and writes tests that break it (without fixing the
//! code), and a *verifier* decides: the `--check` command when there is
//! one, else a read-only judge. Not passed: the next round starts from
//! what they found, up to `--rounds`. The chat gets a summary card with
//! the verdict and the worktree's diff.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Rounds when `--rounds` isn't given, and the most allowed.
pub const DEFAULT_ROUNDS: u32 = 2;
pub const MAX_ROUNDS: u32 = 5;

/// The engines a stage can run on.
pub const ENGINES: &[&str] = &["claude", "codex", "api"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    pub task: String,
    pub check: Option<String>,
    pub rounds: u32,
    pub worker: Option<String>,
    pub challenger: Option<String>,
}

/// What follows `/boost`; None when it isn't one.
pub fn parse(text: &str) -> Option<Result<Args, String>> {
    let rest = text.trim().strip_prefix("/boost")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(args(rest.trim()))
}

fn args(rest: &str) -> Result<Args, String> {
    let mut rest = rest.to_owned();
    let check = take_flag(&mut rest, "--check")?;
    let rounds = match take_flag(&mut rest, "--rounds")? {
        Some(n) => n.parse::<u32>().map_err(|_| "`--rounds` takes a number, e.g. --rounds 3".to_owned())?,
        None => DEFAULT_ROUNDS,
    };
    let engine = |flag: &str, rest: &mut String| -> Result<Option<String>, String> {
        match take_flag(rest, flag)? {
            Some(e) if ENGINES.contains(&e.to_lowercase().as_str()) => Ok(Some(e.to_lowercase())),
            Some(e) => Err(format!("`{flag}` is one of {}, not “{e}”", ENGINES.join(", "))),
            None => Ok(None),
        }
    };
    let worker = engine("--worker", &mut rest)?;
    let challenger = engine("--challenger", &mut rest)?;
    let task = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    if task.is_empty() {
        return Err("Say what to do: /boost fix the race in the cache --check \"cargo test\"".into());
    }
    Ok(Args { task, check, rounds: rounds.clamp(1, MAX_ROUNDS), worker, challenger })
}

/// Takes `flag <value>` (the value quoted when it has spaces) out of `text`.
fn take_flag(text: &mut String, flag: &str) -> Result<Option<String>, String> {
    let Some(at) = text.find(flag) else { return Ok(None) };
    let tail = text[at + flag.len()..].trim_start().to_owned();
    let (value, after) = match tail.chars().next() {
        Some(q @ ('"' | '\'')) => match tail[1..].find(q) {
            Some(end) => (tail[1..end + 1].to_owned(), tail[end + 2..].to_owned()),
            None => return Err(format!("`{flag}` is missing its closing quote")),
        },
        _ => {
            let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
            (tail[..end].to_owned(), tail[end..].to_owned())
        }
    };
    if value.trim().is_empty() {
        return Err(format!("`{flag}` needs a value"));
    }
    *text = format!("{} {}", &text[..at], after);
    Ok(Some(value.trim().to_owned()))
}

/// Who does what: the worker on `worker` (else the chat's engine when it
/// can, else the first available), the challenger on another available
/// engine (the same one when it's the only one).
pub fn pick_engines(args: &Args, chat: &str, available: &[&str]) -> Result<(String, String), String> {
    let first = available.first().ok_or("/boost needs Claude Code, Codex, or an API connection.")?;
    let worker = match &args.worker {
        Some(w) if available.contains(&w.as_str()) => w.clone(),
        Some(w) => return Err(format!("{w} isn't available here.")),
        None if available.contains(&chat) => chat.to_owned(),
        None => (*first).to_owned(),
    };
    let challenger = match &args.challenger {
        Some(c) if available.contains(&c.as_str()) => c.clone(),
        Some(c) => return Err(format!("{c} isn't available here.")),
        None => available.iter().find(|e| **e != worker).map_or_else(|| worker.clone(), |e| (*e).to_owned()),
    };
    Ok((worker, challenger))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Worker,
    Challenger,
    Judge,
}

impl Role {
    pub fn title(self) -> &'static str {
        match self {
            Role::Worker => "Implement",
            Role::Challenger => "Challenge",
            Role::Judge => "Verify",
        }
    }

    /// May it change files? The judge only reads.
    pub fn writes(self) -> bool {
        self != Role::Judge
    }
}

pub fn worker_prompt(task: &str, round: u32, feedback: &str) -> String {
    if round == 1 {
        format!(
            "Implement this task in the current folder (a git worktree made for it):\n\n{task}\n\n\
             Make the change complete and minimal, add or update tests, and run them if you can. \
             End with a short summary of what you changed."
        )
    } else {
        format!(
            "Round {round}. Your implementation of this task didn't pass review:\n\n{task}\n\n\
             What the challenger and the verifier found:\n\n{feedback}\n\n\
             Fix the code so their tests pass and the problems are gone. Don't delete or weaken their tests. \
             End with a short summary of what you changed."
        )
    }
}

pub fn challenger_prompt(task: &str) -> String {
    format!(
        "You are the challenger. Another agent just implemented this task in the current folder (a git worktree):\n\n{task}\n\n\
         Look at its changes (`git diff` and the new files) and find what's wrong or missing: edge cases, \
         wrong behavior, broken callers, missing tests. Write tests that expose each real problem: they should \
         fail against the current code. Do NOT fix the implementation. \
         End with a list of the problems you found (or say there are none worth a test)."
    )
}

pub fn judge_prompt(task: &str, check: Option<(&str, bool, &str)>, challenge: &str) -> String {
    let check = match check {
        Some((cmd, ok, out)) => format!("The check `{cmd}` {}. Its output (end):\n```\n{}\n```\n\n", if ok { "PASSED" } else { "FAILED" }, tail(out, 3000)),
        None => String::new(),
    };
    format!(
        "You are the verifier. Decide whether this task is done correctly in the current folder (a git worktree):\n\n{task}\n\n\
         {check}The challenger's findings:\n\n{}\n\n\
         Read the code and the tests (don't change anything). The first line of your answer must be exactly \
         `VERDICT: PASS` or `VERDICT: FAIL`, then the reasons in a few lines.",
        tail(challenge, 4000)
    )
}

/// The judge's verdict: PASS only when it says so on its first line.
pub fn passed(judgement: &str) -> bool {
    judgement.lines().map(str::trim).find(|l| !l.is_empty()).is_some_and(|l| l.trim_matches(['*', '`']).eq_ignore_ascii_case("VERDICT: PASS"))
}

fn tail(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(max);
    let cut: String = chars[start..].iter().collect();
    if start > 0 { format!("…{cut}") } else { cut }
}

/// One stage's run: (role, engine, prompt) → its answer.
pub type Stage<'a> = dyn Fn(Role, &str, &str) -> Result<String, String> + 'a;

/// A check command: (passed, output).
pub type Check<'a> = dyn Fn(&str) -> (bool, String) + 'a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub passed: bool,
    pub rounds: u32,
    pub last_judgement: String,
    pub summary: String,
}

/// Runs the rounds. `progress(round, role)` is told each stage as it starts.
pub fn run(
    args: &Args,
    engines: (&str, &str),
    stage: &Stage,
    check: &Check,
    progress: &dyn Fn(u32, Role),
    cancelled: &AtomicBool,
) -> Result<Outcome, String> {
    let (worker, challenger) = engines;
    let mut feedback = String::new();
    let mut summary = String::new();
    let mut judgement = String::new();
    for round in 1..=args.rounds {
        let stopped = || if cancelled.load(Ordering::Relaxed) { Err("Boost stopped.".to_owned()) } else { Ok(()) };
        stopped()?;
        progress(round, Role::Worker);
        summary = stage(Role::Worker, worker, &worker_prompt(&args.task, round, &feedback))?;
        stopped()?;
        progress(round, Role::Challenger);
        let challenge = stage(Role::Challenger, challenger, &challenger_prompt(&args.task))?;
        stopped()?;
        progress(round, Role::Judge);
        let checked = args.check.as_deref().map(|cmd| {
            let (ok, out) = check(cmd);
            (cmd, ok, out)
        });
        judgement = stage(Role::Judge, worker, &judge_prompt(&args.task, checked.as_ref().map(|(c, ok, o)| (*c, *ok, o.as_str())), &challenge))?;
        // A check that fails can't pass, whatever the judge says.
        let ok = passed(&judgement) && checked.as_ref().is_none_or(|(_, ok, _)| *ok);
        if ok {
            return Ok(Outcome { passed: true, rounds: round, last_judgement: judgement, summary });
        }
        feedback = format!("Challenger:\n{}\n\nVerifier:\n{}", tail(&challenge, 4000), tail(&judgement, 2000));
        if let Some((cmd, _, out)) = &checked {
            feedback.push_str(&format!("\n\n`{cmd}` failed:\n```\n{}\n```", tail(out, 2000)));
        }
    }
    Ok(Outcome { passed: false, rounds: args.rounds, last_judgement: judgement, summary })
}

/// The card the chat gets.
pub fn report(args: &Args, engines: (&str, &str), outcome: &Outcome, worktree: &Path, branch: Option<&str>, diffstat: &str) -> String {
    let verdict = if outcome.passed { format!("✅ **Passed** in round {} of {}", outcome.rounds, args.rounds) } else { format!("❌ **Not passed** after {} rounds", outcome.rounds) };
    let mut out = format!("## /boost: {}\n\n{verdict} · worker **{}**, challenger **{}**", args.task, engines.0, engines.1);
    if let Some(cmd) = &args.check {
        out.push_str(&format!(" · check `{cmd}`"));
    }
    out.push_str(&format!("\n\n**Worktree:** `{}`", worktree.display()));
    if let Some(b) = branch {
        out.push_str(&format!(" (branch `{b}`)"));
    }
    out.push_str("\n\n### Verifier\n\n");
    out.push_str(outcome.last_judgement.trim());
    if !outcome.summary.trim().is_empty() {
        out.push_str("\n\n### What the worker changed\n\n");
        out.push_str(&tail(outcome.summary.trim(), 3000));
    }
    out.push_str("\n\n### Diff\n\n```\n");
    out.push_str(if diffstat.trim().is_empty() { "(no changes)" } else { diffstat.trim_end() });
    out.push_str("\n```\n\nBring it over with the worktree chip's **Bring Changes Into**, or open the worktree in a new tab.");
    out
}

/// How long a stage may take.
pub const STAGE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn boost_commands_parse() {
        assert_eq!(parse("/boosted"), None);
        assert!(parse("/boost").unwrap().is_err());
        let a = parse("/boost fix the cache race --check \"cargo test -p cache\" --rounds 3 --challenger codex").unwrap().unwrap();
        assert_eq!(a, Args { task: "fix the cache race".into(), check: Some("cargo test -p cache".into()), rounds: 3, worker: None, challenger: Some("codex".into()) });
        assert_eq!(parse("/boost x --rounds 99").unwrap().unwrap().rounds, MAX_ROUNDS);
        assert!(parse("/boost x --worker gemini").unwrap().unwrap_err().contains("one of"));
        assert!(parse("/boost x --check \"oops").unwrap().is_err());
    }

    #[test]
    fn the_challenger_gets_another_engine_when_there_is_one() {
        let a = parse("/boost x").unwrap().unwrap();
        assert_eq!(pick_engines(&a, "claude", &["claude", "codex"]).unwrap(), ("claude".into(), "codex".into()));
        assert_eq!(pick_engines(&a, "acp", &["codex", "api"]).unwrap(), ("codex".into(), "api".into()));
        assert_eq!(pick_engines(&a, "claude", &["claude"]).unwrap(), ("claude".into(), "claude".into()));
        assert!(pick_engines(&a, "claude", &[]).is_err());
        let w = parse("/boost x --worker codex").unwrap().unwrap();
        assert!(pick_engines(&w, "claude", &["claude"]).unwrap_err().contains("codex"));
    }

    #[test]
    fn verdicts_need_the_first_line() {
        assert!(passed("VERDICT: PASS\nall good"));
        assert!(passed("\n**VERDICT: PASS**"));
        assert!(!passed("VERDICT: FAIL\n"));
        assert!(!passed("I think VERDICT: PASS"));
    }

    #[test]
    fn rounds_go_on_until_the_verifier_and_the_check_agree() {
        let a = parse("/boost add parse --check \"make test\" --rounds 3").unwrap().unwrap();
        let calls = RefCell::new(Vec::new());
        let checks = RefCell::new(0);
        let stage = |role: Role, engine: &str, prompt: &str| -> Result<String, String> {
            calls.borrow_mut().push((role, engine.to_owned(), prompt.contains("Round 2")));
            Ok(match role {
                Role::Judge => "VERDICT: PASS".into(),
                Role::Challenger => "empty input breaks it".into(),
                Role::Worker => "changed parse".into(),
            })
        };
        // The check fails once, then passes: the judge's PASS alone isn't enough.
        let check = |_: &str| {
            *checks.borrow_mut() += 1;
            (*checks.borrow() > 1, "1 failed".to_owned())
        };
        let out = run(&a, ("claude", "codex"), &stage, &check, &|_, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!((out.passed, out.rounds), (true, 2));
        let calls = calls.into_inner();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[1].1, "codex", "the challenger runs on the other engine");
        assert!(calls[3].2, "round 2 tells the worker what was found");
        let card = report(&a, ("claude", "codex"), &out, Path::new("/wt/boost-1"), Some("wt/boost-1"), " src/a.rs | 3 ++-");
        assert!(card.contains("Passed** in round 2 of 3") && card.contains("src/a.rs") && card.contains("`make test`"));
    }

    #[test]
    fn a_stop_ends_the_rounds() {
        let a = parse("/boost x").unwrap().unwrap();
        let stop = AtomicBool::new(true);
        let err = run(&a, ("claude", "claude"), &|_, _, _| Ok(String::new()), &|_| (true, String::new()), &|_, _| {}, &stop).unwrap_err();
        assert_eq!(err, "Boost stopped.");
    }
}
