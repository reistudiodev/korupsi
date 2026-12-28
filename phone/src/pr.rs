//! Pull request review from the phone: the folder's open PRs,
//! one PR's checks and diff by file, and an approve / request changes /
//! comment review, all through the GitHub CLI (`gh`) signed in on this
//! computer.

use std::path::Path;
use std::process::Stdio;

use serde_json::{json, Value};

/// Largest diff sent to a phone; the rest is cut with a note.
const MAX_DIFF: usize = 400 * 1024;
/// Largest patch shown for one file.
const MAX_FILE_PATCH: usize = 60 * 1024;

/// `gh pr list` for the folder's open PRs.
pub fn list_args() -> Vec<String> {
    [
        "pr",
        "list",
        "--state",
        "open",
        "--limit",
        "30",
        "--json",
        "number,title,author,isDraft,headRefName,baseRefName,additions,deletions,reviewDecision,url,updatedAt",
    ]
    .map(String::from)
    .to_vec()
}

/// `gh pr view <n>` for what the review screen shows above the diff.
pub fn view_args(number: u64) -> Vec<String> {
    vec![
        "pr".into(),
        "view".into(),
        number.to_string(),
        "--json".into(),
        "number,title,body,author,isDraft,headRefName,baseRefName,additions,deletions,reviewDecision,url,statusCheckRollup,mergeable".into(),
    ]
}

pub fn diff_args(number: u64) -> Vec<String> {
    vec!["pr".into(), "diff".into(), number.to_string(), "--color".into(), "never".into()]
}

/// `gh pr review <n>` with the phone's choice; a change request needs words.
pub fn review_args(number: u64, action: &str, body: &str) -> Result<Vec<String>, String> {
    let flag = match action {
        "approve" => "--approve",
        "request_changes" => "--request-changes",
        "comment" => "--comment",
        other => return Err(format!("Unknown review action {other}")),
    };
    let body = body.trim();
    if body.is_empty() && action != "approve" {
        return Err("Write what should change (or a comment) first.".into());
    }
    let mut args = vec!["pr".into(), "review".into(), number.to_string(), flag.into()];
    if !body.is_empty() {
        args.extend(["--body".into(), body.to_owned()]);
    }
    Ok(args)
}

/// The PR rows the phone lists, from `gh pr list --json`.
pub fn parse_list(raw: &str) -> Result<Vec<Value>, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("Unexpected answer from gh: {e}"))?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|pr| {
            json!({
                "number": pr["number"],
                "title": pr["title"],
                "author": pr["author"]["login"],
                "draft": pr["isDraft"].as_bool().unwrap_or(false),
                "head": pr["headRefName"],
                "base": pr["baseRefName"],
                "added": pr["additions"].as_u64().unwrap_or(0),
                "removed": pr["deletions"].as_u64().unwrap_or(0),
                "decision": pr["reviewDecision"].as_str().unwrap_or(""),
                "url": pr["url"],
                "updatedAt": pr["updatedAt"],
            })
        })
        .collect())
}

/// Checks reduced to name + one of `pass`, `fail`, `pending`, `skip`.
pub fn checks(rollup: &Value) -> Vec<Value> {
    rollup
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let name = c["name"].as_str().or(c["context"].as_str()).unwrap_or("check");
            // CheckRun: status + conclusion; StatusContext: state.
            let conclusion = c["conclusion"].as_str().or(c["state"].as_str()).unwrap_or("").to_ascii_uppercase();
            let status = c["status"].as_str().unwrap_or("").to_ascii_uppercase();
            let state = match conclusion.as_str() {
                "SUCCESS" | "NEUTRAL" => "pass",
                "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => "fail",
                "SKIPPED" | "STALE" => "skip",
                _ if status == "COMPLETED" => "pass",
                _ => "pending",
            };
            json!({ "name": name, "state": state })
        })
        .collect()
}

/// A unified diff split into one patch per file (`diff --git a/… b/…`).
pub fn split_diff(diff: &str) -> Vec<Value> {
    let (diff, cut) = match diff.char_indices().nth(MAX_DIFF) {
        Some((at, _)) => (&diff[..at], true),
        None => (diff, false),
    };
    let mut files: Vec<Value> = Vec::new();
    let mut current: Option<(String, String)> = None;
    let flush = |files: &mut Vec<Value>, cur: Option<(String, String)>| {
        if let Some((path, patch)) = cur {
            let added = patch.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
            let removed = patch.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
            let (patch, long) = match patch.char_indices().nth(MAX_FILE_PATCH) {
                Some((at, _)) => (patch[..at].to_owned(), true),
                None => (patch, false),
            };
            files.push(json!({ "path": path, "added": added, "removed": removed, "patch": patch, "truncated": long }));
        }
    };
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush(&mut files, current.take());
            let path = rest.trim_end().rsplit_once(" b/").map_or(rest.trim_end(), |(_, b)| b).to_owned();
            current = Some((path, String::new()));
            continue;
        }
        if let Some((_, patch)) = current.as_mut() {
            // Keep the hunks; the index/mode/---/+++ header lines are noise on a phone.
            if patch.is_empty() && !line.starts_with("@@") && !line.starts_with("Binary") {
                continue;
            }
            patch.push_str(line);
        }
    }
    flush(&mut files, current.take());
    if cut {
        files.push(json!({ "path": "…", "added": 0, "removed": 0, "patch": "The diff is too long for the phone; the rest is on the computer.", "truncated": true }));
    }
    files
}

/// Runs `gh` in `cwd` through the login shell and returns its stdout.
pub fn gh(cwd: &Path, args: &[String]) -> Result<String, String> {
    let out = crate::session::login_shell(Path::new("gh"), args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run gh: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    Err(if err.contains("command not found") || err.contains("not found: gh") {
        "The GitHub CLI (gh) isn't installed on this computer. Install it and run gh auth login.".into()
    } else if err.contains("gh auth login") {
        "gh isn't signed in on this computer. Run gh auth login there.".into()
    } else if err.contains("not a git repository") || err.contains("no git remotes") {
        "This folder isn't a GitHub repository.".into()
    } else if err.is_empty() {
        format!("gh failed ({})", out.status)
    } else {
        err.lines().last().unwrap_or(err).to_owned()
    })
}

/// The review screen's PR: details, checks and files.
pub fn detail(cwd: &Path, number: u64) -> Result<Value, String> {
    let view: Value = serde_json::from_str(&gh(cwd, &view_args(number))?).map_err(|e| format!("Unexpected answer from gh: {e}"))?;
    let diff = gh(cwd, &diff_args(number))?;
    Ok(json!({
        "number": number,
        "title": view["title"],
        "body": view["body"].as_str().unwrap_or(""),
        "author": view["author"]["login"],
        "draft": view["isDraft"].as_bool().unwrap_or(false),
        "head": view["headRefName"],
        "base": view["baseRefName"],
        "added": view["additions"].as_u64().unwrap_or(0),
        "removed": view["deletions"].as_u64().unwrap_or(0),
        "decision": view["reviewDecision"].as_str().unwrap_or(""),
        "mergeable": view["mergeable"].as_str().unwrap_or(""),
        "url": view["url"],
        "checks": checks(&view["statusCheckRollup"]),
        "files": split_diff(&diff),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_args_need_words_except_to_approve() {
        assert_eq!(review_args(7, "approve", "").unwrap(), ["pr", "review", "7", "--approve"]);
        assert_eq!(review_args(7, "comment", " nice ").unwrap(), ["pr", "review", "7", "--comment", "--body", "nice"]);
        assert!(review_args(7, "request_changes", "  ").is_err());
        assert!(review_args(7, "merge", "x").is_err());
    }

    #[test]
    fn lists_prs_and_reduces_checks() {
        let rows = parse_list(r#"[{"number":3,"title":"Fix","author":{"login":"rei"},"isDraft":false,"headRefName":"fix","baseRefName":"main","additions":5,"deletions":2,"reviewDecision":"REVIEW_REQUIRED","url":"u"}]"#).unwrap();
        assert_eq!(rows[0]["author"], "rei");
        assert_eq!(rows[0]["decision"], "REVIEW_REQUIRED");
        let c = checks(&json!([
            {"name": "build", "status": "COMPLETED", "conclusion": "SUCCESS"},
            {"name": "lint", "status": "IN_PROGRESS", "conclusion": ""},
            {"context": "ci/legacy", "state": "FAILURE"},
            {"name": "docs", "status": "COMPLETED", "conclusion": "SKIPPED"},
        ]));
        let states: Vec<_> = c.iter().map(|x| x["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["pass", "pending", "fail", "skip"]);
        assert_eq!(c[2]["name"], "ci/legacy");
    }

    #[test]
    fn splits_a_diff_by_file() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n ctx\ndiff --git a/img.png b/img.png\nBinary files differ\n";
        let files = split_diff(diff);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["path"], "src/a.rs");
        assert_eq!((files[0]["added"].as_u64(), files[0]["removed"].as_u64()), (Some(1), Some(1)));
        assert!(files[0]["patch"].as_str().unwrap().starts_with("@@"));
        assert_eq!(files[1]["patch"], "Binary files differ\n");
    }
}
