//! The source-control hub's data: what a diff is
//! measured against (uncommitted work, the branch against its base, one
//! commit) and a repository's pull requests through `gh`: the list with
//! saved views, one PR's files, checks, commits and comments, marking files
//! viewed, requesting reviewers, and a review with draft line comments.
//!
//! Everything here runs git or `gh`: call it on a worker, never on the
//! render thread.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn run(program: &str, dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).current_dir(dir).output().map_err(|e| format!("Couldn't run `{program}`: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if err.is_empty() { format!("`{program} {}` failed.", args.first().unwrap_or(&"")) } else { err })
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run("git", dir, args)
}

fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    run("gh", dir, args)
}

/// Whether the repository at `dir` lives on GitLab (its `origin`): its
/// merge requests go through `glab`.
pub fn on_gitlab(dir: &Path) -> bool {
    git(dir, &["remote", "get-url", "origin"]).is_ok_and(|url| url.to_lowercase().contains("gitlab"))
}

/// The Bitbucket token Settings keeps in the vault: a
/// repository/workspace access token, or `email:API token`.
static BITBUCKET_TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_bitbucket_token(token: Option<String>) {
    *BITBUCKET_TOKEN.lock().unwrap_or_else(|e| e.into_inner()) = token.filter(|t| !t.trim().is_empty());
}

pub fn has_bitbucket_token() -> bool {
    BITBUCKET_TOKEN.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Whether the repository at `dir` lives on Bitbucket Cloud (its `origin`).
pub fn on_bitbucket(dir: &Path) -> bool {
    git(dir, &["remote", "get-url", "origin"]).is_ok_and(|url| detect_host(&url) == GitHost::Bitbucket)
}

/// `(workspace, repo)` of a Bitbucket remote (`https://bitbucket.org/ws/repo.git`,
/// `git@bitbucket.org:ws/repo.git`).
pub fn bitbucket_repo(remote: &str) -> Option<(String, String)> {
    let rest = remote.trim().split_once("bitbucket.org")?.1.trim_start_matches([':', '/']);
    let mut parts = rest.trim_end_matches('/').split('/');
    let (ws, repo) = (parts.next()?, parts.next()?);
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    (!ws.is_empty() && !repo.is_empty()).then(|| (ws.to_owned(), repo.to_owned()))
}

/// A curl config for Bitbucket's REST API: Bearer for an access token,
/// Basic for `email:API token`. Read from stdin, so the token isn't in `ps`.
pub fn bitbucket_curl_config(token: &str, url: &str) -> String {
    let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let auth = match token.split_once(':') {
        Some(_) => format!("user = \"{}\"\n", q(token)),
        None => format!("header = \"Authorization: Bearer {}\"\n", q(token)),
    };
    format!("{auth}url = \"{}\"\nlocation\nsilent\nshow-error\nfail-with-body\n", q(url))
}

fn bitbucket(dir: &Path, path: &str) -> Result<String, String> {
    let token = BITBUCKET_TOKEN.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or("Bitbucket needs a token: paste an access token (or email:API token) under Pull Requests.")?;
    let remote = git(dir, &["remote", "get-url", "origin"])?;
    let (ws, repo) = bitbucket_repo(&remote).ok_or("This repository's origin isn't a Bitbucket Cloud address.")?;
    let url = format!("https://api.bitbucket.org/2.0/repositories/{ws}/{repo}/{path}");
    let mut child = std::process::Command::new("curl")
        .args(["-K", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(bitbucket_curl_config(&token, &url).as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let body = String::from_utf8_lossy(&out.stdout);
        let msg = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["error"]["message"].as_str().map(String::from));
        Err(format!("Bitbucket: {}", msg.unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string())))
    }
}

pub fn parse_bitbucket_pr_detail(v: &Value, diff: &str) -> PrDetail {
    let files = diff_files(diff);
    let state = v["state"].as_str().unwrap_or("OPEN").to_uppercase();
    PrDetail {
        number: v["id"].as_u64().unwrap_or(0),
        node_id: String::new(),
        title: v["title"].as_str().unwrap_or_default().into(),
        body: v["description"].as_str().unwrap_or_default().into(),
        author: v["author"]["nickname"].as_str().or_else(|| v["author"]["display_name"].as_str()).unwrap_or_default().into(),
        state: if state == "FULFILLED" { "MERGED".into() } else { state },
        draft: v["draft"].as_bool().unwrap_or(false),
        url: v["links"]["html"]["href"].as_str().unwrap_or_default().into(),
        base: v["destination"]["branch"]["name"].as_str().unwrap_or_default().into(),
        head: v["source"]["branch"]["name"].as_str().unwrap_or_default().into(),
        head_sha: v["source"]["commit"]["hash"].as_str().unwrap_or_default().into(),
        added: files.iter().map(|f| f.added).sum(),
        removed: files.iter().map(|f| f.removed).sum(),
        review: String::new(),
        mergeable: String::new(),
        checks: Vec::new(),
        commits: Vec::new(),
        files,
        comments: Vec::new(),
        reviewers: v["reviewers"].as_array().into_iter().flatten().filter_map(|r| r["display_name"].as_str().map(String::from)).collect(),
        artifacts: Vec::new(),
    }
}

fn glab(dir: &Path, args: &[&str]) -> Result<String, String> {
    run("glab", dir, args).map_err(|e| if e.contains("No such file") || e.contains("not found") { "GitLab's merge requests need glab: brew install glab, then glab auth login.".into() } else { e })
}

/// GitLab's states, as GitHub's words the page knows.
fn gitlab_state(state: &str) -> String {
    match state {
        "opened" => "OPEN",
        "merged" => "MERGED",
        "closed" => "CLOSED",
        other => other,
    }
    .to_uppercase()
}

/// `glab mr list --output json`.
pub fn parse_mr_list(v: &Value) -> Vec<PrRow> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|m| PrRow {
            number: m["iid"].as_u64().unwrap_or(0),
            title: m["title"].as_str().unwrap_or_default().into(),
            author: m["author"]["username"].as_str().unwrap_or_default().into(),
            state: gitlab_state(m["state"].as_str().unwrap_or_default()),
            draft: m["draft"].as_bool().or_else(|| m["work_in_progress"].as_bool()).unwrap_or(false),
            head: m["source_branch"].as_str().unwrap_or_default().into(),
            base: m["target_branch"].as_str().unwrap_or_default().into(),
            updated: m["updated_at"].as_str().unwrap_or_default().chars().take(10).collect(),
            url: m["web_url"].as_str().unwrap_or_default().into(),
            review: if m["approved"].as_bool() == Some(true) { "APPROVED".into() } else { String::new() },
        })
        .collect()
}

/// `glab mr view <n> --output json`, and the MR's `diff` for its files.
pub fn parse_mr_detail(v: &Value, diff: &str) -> PrDetail {
    let s = |key: &str| v[key].as_str().unwrap_or_default().to_string();
    let pipeline = &v["head_pipeline"];
    let checks = if pipeline.is_object() {
        let state = match pipeline["status"].as_str().unwrap_or_default() {
            "success" | "skipped" => "pass",
            "failed" | "canceled" => "fail",
            _ => "pending",
        };
        vec![Check { name: format!("Pipeline #{}", pipeline["id"].as_u64().unwrap_or(0)), state: state.into(), url: pipeline["web_url"].as_str().unwrap_or_default().into() }]
    } else {
        Vec::new()
    };
    let files = diff_files(diff);
    PrDetail {
        number: v["iid"].as_u64().unwrap_or(0),
        node_id: String::new(),
        title: s("title"),
        body: s("description"),
        author: v["author"]["username"].as_str().unwrap_or_default().into(),
        state: gitlab_state(v["state"].as_str().unwrap_or_default()),
        draft: v["draft"].as_bool().unwrap_or(false),
        url: s("web_url"),
        base: s("target_branch"),
        head: s("source_branch"),
        head_sha: s("sha"),
        added: files.iter().map(|f| f.added).sum(),
        removed: files.iter().map(|f| f.removed).sum(),
        review: String::new(),
        mergeable: v["merge_status"].as_str().map(|m| if m == "can_be_merged" { "MERGEABLE".to_string() } else { m.to_uppercase() }).unwrap_or_default(),
        checks,
        commits: Vec::new(),
        files,
        comments: Vec::new(),
        reviewers: v["reviewers"].as_array().into_iter().flatten().filter_map(|r| r["username"].as_str().map(String::from)).collect(),
        artifacts: Vec::new(),
    }
}

/// The files of a unified diff with their line counts.
pub fn diff_files(diff: &str) -> Vec<PrFile> {
    let mut files: Vec<PrFile> = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map_or(rest, |(_, b)| b).to_owned();
            files.push(PrFile { path, ..Default::default() });
        } else if let Some(f) = files.last_mut() {
            if line.starts_with('+') && !line.starts_with("+++") {
                f.added += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                f.removed += 1;
            }
        }
    }
    files
}

/// `gh` with `input` on stdin (`gh api … --input -`).
fn gh_with_input(dir: &Path, args: &[&str], input: &str) -> Result<String, String> {
    use std::io::Write;
    let mut child = Command::new("gh")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't run `gh`: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

// ── C2: what a diff is measured against ─────────────────────────────────

/// A diff's other side. A turn's own edits are the Changes list's
/// (`review_turn`), not git's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DiffSource {
    /// The working tree (staged, unstaged and untracked) against HEAD.
    #[default]
    Uncommitted,
    /// HEAD against where it left `base` (`base...HEAD`).
    Branch(String),
    /// One commit against its parent.
    Commit(String),
}

impl DiffSource {
    /// From [`Self::id`]: "uncommitted", "branch:<base>", "commit:<sha>".
    pub fn parse(id: &str) -> Option<Self> {
        if id == "uncommitted" {
            return Some(Self::Uncommitted);
        }
        if let Some(base) = id.strip_prefix("branch:").filter(|b| !b.is_empty()) {
            return Some(Self::Branch(base.to_string()));
        }
        id.strip_prefix("commit:").filter(|c| c.chars().all(|ch| ch.is_ascii_hexdigit()) && !c.is_empty()).map(|c| Self::Commit(c.to_string()))
    }

    #[cfg(test)]
    pub fn id(&self) -> String {
        match self {
            Self::Uncommitted => "uncommitted".into(),
            Self::Branch(base) => format!("branch:{base}"),
            Self::Commit(sha) => format!("commit:{sha}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Uncommitted => "Uncommitted".into(),
            Self::Branch(base) => format!("Branch vs {base}"),
            Self::Commit(sha) => format!("Commit {}", &sha[..sha.len().min(7)]),
        }
    }

    /// git's arguments for this source, before the paths.
    fn diff_args(&self) -> Vec<String> {
        match self {
            Self::Uncommitted => vec!["diff".into(), "HEAD".into()],
            Self::Branch(base) => vec!["diff".into(), format!("{base}...HEAD")],
            Self::Commit(sha) => vec!["show".into(), "--format=".into(), sha.clone()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileDiff {
    pub path: String,
    /// git's letter: A, M, D (and ? for untracked).
    pub status: String,
    pub added: usize,
    pub removed: usize,
}

/// `git diff --numstat` and `--name-status` together.
pub fn parse_numstat(numstat: &str, name_status: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = numstat
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let added = parts.next()?;
            let removed = parts.next()?;
            let path = parts.next()?.to_string();
            Some(FileDiff { path, status: "M".into(), added: added.parse().unwrap_or(0), removed: removed.parse().unwrap_or(0) })
        })
        .collect();
    for line in name_status.lines() {
        if let Some((status, path)) = line.split_once('\t') {
            if let Some(f) = files.iter_mut().find(|f| f.path == path) {
                f.status = status.chars().next().map(String::from).unwrap_or_default();
            }
        }
    }
    files
}

/// The files `source` changed in the repository at `dir`, with line counts.
pub fn files(dir: &Path, source: &DiffSource) -> Result<Vec<FileDiff>, String> {
    let base = source.diff_args();
    let with = |extra: &str| -> Result<String, String> {
        let mut args: Vec<&str> = base.iter().map(String::as_str).collect();
        args.extend(["--no-renames", extra]);
        git(dir, &args)
    };
    let mut list = parse_numstat(&with("--numstat")?, &with("--name-status")?);
    if *source == DiffSource::Uncommitted {
        for path in git(dir, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default().lines().filter(|l| !l.is_empty()) {
            let added = std::fs::read_to_string(dir.join(path)).map(|t| t.lines().count()).unwrap_or(0);
            list.push(FileDiff { path: path.to_string(), status: "?".into(), added, removed: 0 });
        }
    }
    Ok(list)
}

/// One file's unified diff under `source`; `ignore_space` is `git diff -w`.
pub fn patch(dir: &Path, source: &DiffSource, path: &str, ignore_space: bool) -> Result<String, String> {
    let untracked = *source == DiffSource::Uncommitted && git(dir, &["ls-files", "--error-unmatch", path]).is_err();
    if untracked {
        // Not in git yet: all of it is new.
        let text = std::fs::read_to_string(dir.join(path)).map_err(|e| e.to_string())?;
        let mut out = format!("--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", text.lines().count());
        for line in text.lines() {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        return Ok(out);
    }
    let mut args: Vec<String> = source.diff_args();
    if ignore_space {
        args.push("-w".into());
    }
    args.extend(["--no-renames".into(), "--".into(), path.into()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    git(dir, &args)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommitRow {
    pub sha: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub when: String,
}

pub fn parse_log(text: &str) -> Vec<CommitRow> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\u{1f}').collect();
            (f.len() >= 5).then(|| CommitRow { sha: f[0].into(), short: f[1].into(), subject: f[2].into(), author: f[3].into(), when: f[4].into() })
        })
        .collect()
}

/// HEAD's newest `n` commits; only those not in `base` when given.
pub fn commits(dir: &Path, base: Option<&str>, n: usize) -> Vec<CommitRow> {
    let limit = format!("-n{n}");
    let range = base.map(|b| format!("{b}..HEAD"));
    let mut args = vec!["log", limit.as_str(), "--format=%H%x1f%h%x1f%s%x1f%an%x1f%ar"];
    if let Some(r) = range.as_deref() {
        args.push(r);
    }
    git(dir, &args).map(|t| parse_log(&t)).unwrap_or_default()
}

/// The branch work is measured against: the remote's default branch,
/// else a local main or master.
pub fn default_base(dir: &Path) -> Option<String> {
    if let Ok(head) = git(dir, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        let head = head.trim();
        if !head.is_empty() {
            return Some(head.to_string());
        }
    }
    ["main", "master"].into_iter().find(|b| git(dir, &["rev-parse", "--verify", "--quiet", b]).is_ok()).map(String::from)
}

// ── C4: pull requests ───────────────────────────────────────────────────

/// A saved list of pull requests: a name and `gh pr list --search` terms.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedView {
    pub name: String,
    pub search: String,
}

pub fn builtin_views() -> Vec<SavedView> {
    [("Open", ""), ("Needs My Review", "review-requested:@me"), ("Mine", "author:@me"), ("Drafts", "draft:true")]
        .into_iter()
        .map(|(name, search)| SavedView { name: name.into(), search: search.into() })
        .collect()
}

fn views_file(data_dir: &Path) -> PathBuf {
    data_dir.join("pr-views.json")
}

/// The built-in views, then the saved ones.
pub fn load_views(data_dir: &Path) -> Vec<SavedView> {
    let mut views = builtin_views();
    let saved: Value = std::fs::read_to_string(views_file(data_dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    for v in saved.as_array().into_iter().flatten() {
        if let (Some(name), Some(search)) = (v["name"].as_str(), v["search"].as_str()) {
            if !views.iter().any(|x| x.name == name) {
                views.push(SavedView { name: name.into(), search: search.into() });
            }
        }
    }
    views
}

/// Saves a view (replacing one of that name); built-in names stay theirs.
pub fn save_view(data_dir: &Path, view: SavedView) -> Result<(), String> {
    if view.name.trim().is_empty() || builtin_views().iter().any(|b| b.name == view.name) {
        return Err("Give the view a name of its own.".into());
    }
    let mut own: Vec<SavedView> = load_views(data_dir).into_iter().filter(|v| !builtin_views().contains(v) && v.name != view.name).collect();
    own.push(view);
    let arr: Vec<Value> = own.iter().map(|v| json!({ "name": v.name, "search": v.search })).collect();
    let _ = std::fs::create_dir_all(data_dir);
    std::fs::write(views_file(data_dir), Value::Array(arr).to_string()).map_err(|e| e.to_string())
}

pub fn delete_view(data_dir: &Path, name: &str) {
    let own: Vec<Value> = load_views(data_dir)
        .into_iter()
        .filter(|v| !builtin_views().contains(v) && v.name != name)
        .map(|v| json!({ "name": v.name, "search": v.search }))
        .collect();
    let _ = std::fs::write(views_file(data_dir), Value::Array(own).to_string());
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrRow {
    pub number: u64,
    pub title: String,
    pub author: String,
    pub state: String,
    pub draft: bool,
    pub head: String,
    pub base: String,
    pub updated: String,
    pub url: String,
    pub review: String,
}

pub fn parse_pr_list(v: &Value) -> Vec<PrRow> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|p| PrRow {
            number: p["number"].as_u64().unwrap_or(0),
            title: p["title"].as_str().unwrap_or_default().into(),
            author: p["author"]["login"].as_str().unwrap_or_default().into(),
            state: p["state"].as_str().unwrap_or_default().into(),
            draft: p["isDraft"].as_bool().unwrap_or(false),
            head: p["headRefName"].as_str().unwrap_or_default().into(),
            base: p["baseRefName"].as_str().unwrap_or_default().into(),
            updated: p["updatedAt"].as_str().unwrap_or_default().chars().take(10).collect(),
            url: p["url"].as_str().unwrap_or_default().into(),
            review: p["reviewDecision"].as_str().unwrap_or_default().into(),
        })
        .collect()
}

pub fn list_prs(dir: &Path, search: &str) -> Result<Vec<PrRow>, String> {
    if let Some(remote) = crate::forge::of(dir) {
        return crate::forge::list_prs(&remote, search);
    }
    if on_bitbucket(dir) {
        let v: Value = serde_json::from_str(&bitbucket(dir, "pullrequests?pagelen=50&state=OPEN")?).map_err(|e| e.to_string())?;
        let needle = search.trim().to_lowercase();
        return Ok(parse_bitbucket_pr_list(&v).into_iter().filter(|p| needle.is_empty() || p.title.to_lowercase().contains(&needle) || p.head.to_lowercase().contains(&needle)).collect());
    }
    if on_gitlab(dir) {
        let mut args = vec!["mr", "list", "--output", "json", "--per-page", "50"];
        if !search.trim().is_empty() {
            args.extend(["--search", search.trim()]);
        }
        let v: Value = serde_json::from_str(&glab(dir, &args)?).map_err(|e| e.to_string())?;
        return Ok(parse_mr_list(&v));
    }
    let mut args = vec!["pr", "list", "--limit", "50", "--json", "number,title,author,state,isDraft,headRefName,baseRefName,updatedAt,url,reviewDecision"];
    if !search.trim().is_empty() {
        args.extend(["--search", search.trim()]);
    }
    let out = gh(dir, &args)?;
    let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    Ok(parse_pr_list(&v))
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Check {
    pub name: String,
    /// "pass", "fail" or "pending".
    pub state: String,
    pub url: String,
}

/// A file a GitHub Actions run of the PR's head kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Artifact {
    pub run_id: u64,
    /// The workflow run's name ("CI").
    pub run: String,
    pub name: String,
    pub size: u64,
    pub expired: bool,
}

/// `gh api repos/{owner}/{repo}/actions/runs?head_sha=…`: (run id, name).
pub fn parse_runs(v: &Value) -> Vec<(u64, String)> {
    v["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["id"].as_u64()?, r["name"].as_str().unwrap_or("run").to_string())))
        .collect()
}

/// `gh api …/actions/runs/<id>/artifacts`, for run `run_id` named `run`.
pub fn parse_artifacts(run_id: u64, run: &str, v: &Value) -> Vec<Artifact> {
    v["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| Artifact {
            run_id,
            run: run.to_string(),
            name: a["name"].as_str().unwrap_or_default().into(),
            size: a["size_in_bytes"].as_u64().unwrap_or(0),
            expired: a["expired"].as_bool().unwrap_or(false),
        })
        .filter(|a| !a.name.is_empty())
        .collect()
}

/// The artifacts of the Actions runs on commit `sha` (GitHub only), at
/// most 10 runs looked at.
pub fn pr_artifacts(dir: &Path, sha: &str) -> Result<Vec<Artifact>, String> {
    if sha.is_empty() {
        return Ok(Vec::new());
    }
    let runs: Value = serde_json::from_str(&gh(dir, &["api", &format!("repos/{{owner}}/{{repo}}/actions/runs?head_sha={sha}&per_page=10")])?).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for (id, name) in parse_runs(&runs) {
        let v: Value = serde_json::from_str(&gh(dir, &["api", &format!("repos/{{owner}}/{{repo}}/actions/runs/{id}/artifacts")])?).map_err(|e| e.to_string())?;
        found.extend(parse_artifacts(id, &name, &v));
    }
    Ok(found)
}

/// Downloads artifact `name` of run `run_id` into `dest` (made if missing),
/// unzipped by `gh run download`.
pub fn download_artifact(dir: &Path, run_id: u64, name: &str, dest: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let dest_str = dest.to_string_lossy().into_owned();
    gh(dir, &["run", "download", &run_id.to_string(), "-n", name, "-D", &dest_str])?;
    Ok(dest.to_path_buf())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrFile {
    pub path: String,
    pub added: u64,
    pub removed: u64,
    pub viewed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrComment {
    pub author: String,
    pub body: String,
    /// "COMMENTED", "APPROVED", "CHANGES_REQUESTED" for a review.
    pub state: String,
    pub when: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrDetail {
    pub number: u64,
    /// The GraphQL node id (marking files viewed needs it).
    pub node_id: String,
    pub title: String,
    pub body: String,
    pub author: String,
    pub state: String,
    pub draft: bool,
    pub url: String,
    pub base: String,
    pub head: String,
    pub head_sha: String,
    pub added: u64,
    pub removed: u64,
    pub review: String,
    pub mergeable: String,
    pub checks: Vec<Check>,
    pub commits: Vec<CommitRow>,
    pub files: Vec<PrFile>,
    pub comments: Vec<PrComment>,
    pub reviewers: Vec<String>,
    /// Its Actions runs' artifacts, read after the rest.
    pub artifacts: Vec<Artifact>,
}

impl PrDetail {
    /// (passed, failed, pending) checks.
    pub fn check_counts(&self) -> (usize, usize, usize) {
        let n = |s: &str| self.checks.iter().filter(|c| c.state == s).count();
        (n("pass"), n("fail"), n("pending"))
    }
}

fn check_state(c: &Value) -> &'static str {
    let conclusion = c["conclusion"].as_str().or_else(|| c["state"].as_str()).unwrap_or_default();
    match conclusion {
        "SUCCESS" | "NEUTRAL" | "SKIPPED" => "pass",
        "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "ERROR" | "STARTUP_FAILURE" => "fail",
        _ => "pending",
    }
}

/// `gh pr view --json …` (see [`pr_detail`]).
pub fn parse_pr_detail(v: &Value) -> PrDetail {
    let s = |key: &str| v[key].as_str().unwrap_or_default().to_string();
    let checks = v["statusCheckRollup"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Check {
            name: c["name"].as_str().or_else(|| c["context"].as_str()).unwrap_or("check").into(),
            state: check_state(c).into(),
            url: c["detailsUrl"].as_str().or_else(|| c["targetUrl"].as_str()).unwrap_or_default().into(),
        })
        .collect();
    let commits = v["commits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let sha = c["oid"].as_str().unwrap_or_default().to_string();
            CommitRow {
                short: sha.chars().take(7).collect(),
                sha,
                subject: c["messageHeadline"].as_str().unwrap_or_default().into(),
                author: c["authors"][0]["login"].as_str().or_else(|| c["authors"][0]["name"].as_str()).unwrap_or_default().into(),
                when: c["committedDate"].as_str().unwrap_or_default().chars().take(10).collect(),
            }
        })
        .collect();
    let files = v["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| PrFile {
            path: f["path"].as_str().unwrap_or_default().into(),
            added: f["additions"].as_u64().unwrap_or(0),
            removed: f["deletions"].as_u64().unwrap_or(0),
            viewed: false,
        })
        .collect();
    let mut comments: Vec<PrComment> = v["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| PrComment {
            author: c["author"]["login"].as_str().unwrap_or("someone").into(),
            body: c["body"].as_str().unwrap_or_default().trim().into(),
            state: String::new(),
            when: c["createdAt"].as_str().unwrap_or_default().into(),
        })
        .collect();
    comments.extend(v["reviews"].as_array().into_iter().flatten().map(|r| PrComment {
        author: r["author"]["login"].as_str().unwrap_or("someone").into(),
        body: r["body"].as_str().unwrap_or_default().trim().into(),
        state: r["state"].as_str().unwrap_or_default().into(),
        when: r["submittedAt"].as_str().unwrap_or_default().into(),
    }));
    comments.retain(|c| !c.body.is_empty() || !c.state.is_empty());
    comments.sort_by(|a, b| a.when.cmp(&b.when));
    let reviewers = v["reviewRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["login"].as_str().or_else(|| r["name"].as_str()).map(String::from))
        .collect();
    PrDetail {
        number: v["number"].as_u64().unwrap_or(0),
        node_id: s("id"),
        title: s("title"),
        body: s("body"),
        author: v["author"]["login"].as_str().unwrap_or_default().into(),
        state: s("state"),
        draft: v["isDraft"].as_bool().unwrap_or(false),
        url: s("url"),
        base: s("baseRefName"),
        head: s("headRefName"),
        head_sha: s("headRefOid"),
        added: v["additions"].as_u64().unwrap_or(0),
        removed: v["deletions"].as_u64().unwrap_or(0),
        review: s("reviewDecision"),
        mergeable: s("mergeable"),
        checks,
        commits,
        files,
        comments,
        reviewers,
        artifacts: Vec::new(),
    }
}

const DETAIL_FIELDS: &str = "id,number,title,body,author,state,isDraft,url,baseRefName,headRefName,headRefOid,additions,deletions,reviewDecision,mergeable,statusCheckRollup,commits,files,comments,reviews,reviewRequests";

/// PR `number` (None: the one of the checked-out branch), with which of
/// its files you have marked viewed.
pub fn pr_detail(dir: &Path, number: Option<u64>) -> Result<PrDetail, String> {
    let n = number.map(|n| n.to_string());
    if let Some(remote) = crate::forge::of(dir) {
        let id = match number {
            Some(n) => n,
            None => crate::forge::pr_of_branch(&remote, dir)?,
        };
        return crate::forge::pr_detail(&remote, id);
    }
    if on_bitbucket(dir) {
        let id = match number {
            Some(n) => n,
            None => {
                let branch = git(dir, &["branch", "--show-current"])?.trim().to_string();
                list_prs(dir, "")?.into_iter().find(|p| p.head == branch).map(|p| p.number).ok_or_else(|| format!("No open pull request for `{branch}`."))?
            }
        };
        let v: Value = serde_json::from_str(&bitbucket(dir, &format!("pullrequests/{id}"))?).map_err(|e| e.to_string())?;
        let diff = bitbucket(dir, &format!("pullrequests/{id}/diff")).unwrap_or_default();
        return Ok(parse_bitbucket_pr_detail(&v, &diff));
    }
    if on_gitlab(dir) {
        let mut args = vec!["mr", "view"];
        if let Some(n) = n.as_deref() {
            args.push(n);
        }
        args.extend(["--output", "json"]);
        let v: Value = serde_json::from_str(&glab(dir, &args)?).map_err(|e| e.to_string())?;
        let iid = v["iid"].as_u64().unwrap_or(0).to_string();
        let diff = glab(dir, &["mr", "diff", &iid]).unwrap_or_default();
        return Ok(parse_mr_detail(&v, &diff));
    }
    let mut args = vec!["pr", "view"];
    if let Some(n) = n.as_deref() {
        args.push(n);
    }
    args.extend(["--json", DETAIL_FIELDS]);
    let out = gh(dir, &args)?;
    let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let mut detail = parse_pr_detail(&v);
    if let Ok(viewed) = viewed_files(dir, detail.number) {
        for f in &mut detail.files {
            f.viewed = viewed.contains(&f.path);
        }
    }
    Ok(detail)
}

/// The paths of PR `number` you marked viewed on GitHub.
fn viewed_files(dir: &Path, number: u64) -> Result<Vec<String>, String> {
    let query = "query($owner:String!,$repo:String!,$n:Int!){repository(owner:$owner,name:$repo){pullRequest(number:$n){files(first:100){nodes{path viewerViewedState}}}}}";
    let n = format!("n={number}");
    let q = format!("query={query}");
    let out = gh(dir, &["api", "graphql", "-F", "owner={owner}", "-F", "repo={repo}", "-F", &n, "-f", &q])?;
    let v: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    Ok(v["data"]["repository"]["pullRequest"]["files"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["viewerViewedState"] == "VIEWED")
        .filter_map(|f| f["path"].as_str().map(String::from))
        .collect())
}

/// Marks (or unmarks) `path` viewed in the PR whose node id is `node_id`.
pub fn set_viewed(dir: &Path, node_id: &str, path: &str, viewed: bool) -> Result<(), String> {
    let mutation = if viewed { "markFileAsViewed" } else { "unmarkFileAsViewed" };
    let q = format!("query=mutation($id:ID!,$path:String!){{{mutation}(input:{{pullRequestId:$id,path:$path}}){{clientMutationId}}}}");
    let id = format!("id={node_id}");
    let p = format!("path={path}");
    gh(dir, &["api", "graphql", "-f", &q, "-f", &id, "-f", &p]).map(|_| ())
}

/// The whole PR's unified diff.
pub fn pr_diff(dir: &Path, number: u64) -> Result<String, String> {
    if let Some(remote) = crate::forge::of(dir) {
        return crate::forge::pr_diff(&remote, number);
    }
    if on_bitbucket(dir) {
        return bitbucket(dir, &format!("pullrequests/{number}/diff"));
    }
    if on_gitlab(dir) {
        return glab(dir, &["mr", "diff", &number.to_string()]);
    }
    gh(dir, &["pr", "diff", &number.to_string()])
}

/// The part of a unified `diff` about `path`.
pub fn file_patch(diff: &str, path: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            inside = line.ends_with(&format!(" b/{path}"));
        }
        if inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub fn request_reviewer(dir: &Path, number: u64, who: &str) -> Result<String, String> {
    let who: Vec<&str> = who.split([',', ' ']).map(|w| w.trim().trim_start_matches('@')).filter(|w| !w.is_empty()).collect();
    if who.is_empty() {
        return Err("Type a GitHub login (or several, separated by commas).".into());
    }
    let list = who.join(",");
    gh(dir, &["pr", "edit", &number.to_string(), "--add-reviewer", &list])?;
    Ok(format!("Asked {list} to review #{number}."))
}

/// A line comment written before the review is sent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DraftComment {
    pub path: String,
    /// In the PR's new version of the file.
    pub line: u32,
    pub body: String,
}

fn drafts_file(data_dir: &Path, repo: &str, number: u64) -> PathBuf {
    data_dir.join("pr-drafts").join(format!("{}-{number}.json", crate::state::bookmark_key(repo)))
}

pub fn load_drafts(data_dir: &Path, repo: &str, number: u64) -> Vec<DraftComment> {
    let v: Value = std::fs::read_to_string(drafts_file(data_dir, repo, number)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    v.as_array()
        .into_iter()
        .flatten()
        .map(|d| DraftComment {
            path: d["path"].as_str().unwrap_or_default().into(),
            line: d["line"].as_u64().unwrap_or(1) as u32,
            body: d["body"].as_str().unwrap_or_default().into(),
        })
        .collect()
}

pub fn save_drafts(data_dir: &Path, repo: &str, number: u64, drafts: &[DraftComment]) {
    let path = drafts_file(data_dir, repo, number);
    if drafts.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let arr: Vec<Value> = drafts.iter().map(|d| json!({ "path": d.path, "line": d.line, "body": d.body })).collect();
    let _ = std::fs::write(path, Value::Array(arr).to_string());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewEvent {
    Approve,
    RequestChanges,
    Comment,
}

impl ReviewEvent {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "approve" => Some(Self::Approve),
            "request_changes" => Some(Self::RequestChanges),
            "comment" => Some(Self::Comment),
            _ => None,
        }
    }

    fn api(self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
            Self::Comment => "COMMENT",
        }
    }
}

/// The body of `POST /repos/{owner}/{repo}/pulls/{n}/reviews`.
pub fn review_payload(event: ReviewEvent, body: &str, commit: &str, drafts: &[DraftComment]) -> Value {
    let comments: Vec<Value> = drafts.iter().map(|d| json!({ "path": d.path, "line": d.line, "side": "RIGHT", "body": d.body })).collect();
    let mut v = json!({ "event": event.api(), "body": body, "comments": comments });
    if !commit.is_empty() {
        v["commit_id"] = json!(commit);
    }
    v
}

/// Sends a review of PR `number` with the draft comments in it.
pub fn submit_review(dir: &Path, detail: &PrDetail, event: ReviewEvent, body: &str, drafts: &[DraftComment]) -> Result<String, String> {
    if event != ReviewEvent::Approve && body.trim().is_empty() && drafts.is_empty() {
        return Err("Write what the review says first.".into());
    }
    let endpoint = format!("repos/{{owner}}/{{repo}}/pulls/{}/reviews", detail.number);
    let payload = review_payload(event, body.trim(), &detail.head_sha, drafts);
    gh_with_input(dir, &["api", "--method", "POST", &endpoint, "--input", "-"], &payload.to_string())?;
    let what = match event {
        ReviewEvent::Approve => "Approved",
        ReviewEvent::RequestChanges => "Requested changes on",
        ReviewEvent::Comment => "Commented on",
    };
    let n = drafts.len();
    Ok(if n == 0 { format!("{what} #{}.", detail.number) } else { format!("{what} #{} with {n} line comment{}.", detail.number, if n == 1 { "" } else { "s" }) })
}

/// Checks PR `number` out in a worktree of its own (`pr-<n>`), detached
/// at its head, so work there never touches yours.
pub fn checkout_worktree(workspace: &Path, config: &crate::worktree::Config, number: u64) -> Result<PathBuf, String> {
    let root = PathBuf::from(git(workspace, &["rev-parse", "--show-toplevel"])?.trim());
    let dir = config.base(&root).join(format!("pr-{number}"));
    if dir.join(".git").exists() {
        return Ok(dir);
    }
    let target = dir.to_string_lossy().into_owned();
    git(&root, &["worktree", "add", "-q", "--detach", &target]).map_err(|e| format!("Couldn't make the worktree: {e}"))?;
    if let Err(e) = gh(&dir, &["pr", "checkout", &number.to_string(), "--detach"]) {
        let _ = git(&root, &["worktree", "remove", "--force", &target]);
        return Err(format!("Couldn't check out #{number}: {e}"));
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stack_merges_bottom_up_each_retargeted_to_the_trunk() {
        let b = |number, head: &str, base: &str| StackBranch { number, title: String::new(), head: head.into(), base: base.into(), state: "OPEN".into() };
        let chain = [b(1, "a", "main"), b(2, "b", "a"), b(3, "c", "b")];
        assert_eq!(stack_merge_plan(&chain), [(1, None), (2, Some("main".into())), (3, Some("main".into()))]);
        assert!(stack_merge_plan(&[]).is_empty());
    }

    #[test]
    fn a_prs_actions_artifacts_come_from_its_head_runs() {
        let runs = serde_json::json!({ "workflow_runs": [{ "id": 7, "name": "CI" }, { "name": "no id" }] });
        assert_eq!(parse_runs(&runs), [(7, "CI".to_string())]);
        let v = serde_json::json!({ "artifacts": [
            { "name": "coverage", "size_in_bytes": 2048, "expired": false },
            { "name": "", "size_in_bytes": 1 },
            { "name": "old-logs", "size_in_bytes": 10, "expired": true },
        ]});
        let found = parse_artifacts(7, "CI", &v);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], Artifact { run_id: 7, run: "CI".into(), name: "coverage".into(), size: 2048, expired: false });
        assert!(found[1].expired);
    }

    #[test]
    fn gitlab_merge_requests_read_as_pull_requests() {
        let list = serde_json::json!([{ "iid": 7, "title": "Add login", "author": { "username": "ana" }, "state": "opened", "draft": true,
            "source_branch": "login", "target_branch": "main", "updated_at": "2026-12-01T10:00:00Z", "web_url": "https://gitlab.com/a/b/-/merge_requests/7" }]);
        let rows = parse_mr_list(&list);
        assert_eq!((rows[0].number, rows[0].state.as_str(), rows[0].draft, rows[0].head.as_str()), (7, "OPEN", true, "login"));
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more\n";
        let v = serde_json::json!({ "iid": 7, "title": "Add login", "description": "Why", "state": "merged", "target_branch": "main", "source_branch": "login",
            "sha": "abc", "merge_status": "can_be_merged", "head_pipeline": { "id": 99, "status": "failed", "web_url": "https://x" }, "reviewers": [{ "username": "bo" }] });
        let d = parse_mr_detail(&v, diff);
        assert_eq!((d.state.as_str(), d.added, d.removed, d.mergeable.as_str()), ("MERGED", 2, 1, "MERGEABLE"));
        assert_eq!(d.files[0].path, "src/a.rs");
        assert_eq!(d.check_counts(), (0, 1, 0));
        assert_eq!(d.reviewers, ["bo"]);
    }

    #[test]
    fn diff_sources_round_trip_through_their_ids() {
        for s in [DiffSource::Uncommitted, DiffSource::Branch("origin/main".into()), DiffSource::Commit("abc123".into())] {
            assert_eq!(DiffSource::parse(&s.id()), Some(s));
        }
        assert_eq!(DiffSource::parse("commit:; rm -rf"), None);
        assert_eq!(DiffSource::parse("branch:"), None);
        assert_eq!(DiffSource::Commit("0123456789".into()).label(), "Commit 0123456");
    }

    #[test]
    fn numstat_and_name_status_merge_into_files() {
        let files = parse_numstat("3\t1\tsrc/a.rs\n-\t-\tlogo.png\n10\t0\tnew.rs\n", "M\tsrc/a.rs\nM\tlogo.png\nA\tnew.rs\n");
        assert_eq!(files.len(), 3);
        assert_eq!((files[0].added, files[0].removed, files[0].status.as_str()), (3, 1, "M"));
        assert_eq!((files[1].added, files[2].status.as_str()), (0, "A"));
    }

    #[test]
    fn a_pull_request_reads_from_gh_json() {
        let v = json!({
            "id": "PR_kw", "number": 42, "title": "Fix parser", "author": { "login": "ana" }, "state": "OPEN", "isDraft": false,
            "headRefOid": "deadbeef", "additions": 12, "deletions": 3, "reviewDecision": "REVIEW_REQUIRED",
            "statusCheckRollup": [
                { "name": "ci", "conclusion": "SUCCESS", "detailsUrl": "https://ci/1" },
                { "name": "lint", "conclusion": "FAILURE" },
                { "context": "deploy", "state": "PENDING" }
            ],
            "commits": [{ "oid": "0123456789", "messageHeadline": "Fix it", "authors": [{ "login": "ana" }], "committedDate": "2026-12-01T10:00:00Z" }],
            "files": [{ "path": "src/p.rs", "additions": 12, "deletions": 3 }],
            "comments": [{ "author": { "login": "bo" }, "body": "LGTM?", "createdAt": "2026-12-02" }],
            "reviews": [{ "author": { "login": "cy" }, "body": "", "state": "APPROVED", "submittedAt": "2026-12-03" }],
            "reviewRequests": [{ "login": "dee" }]
        });
        let d = parse_pr_detail(&v);
        assert_eq!((d.number, d.node_id.as_str(), d.head_sha.as_str()), (42, "PR_kw", "deadbeef"));
        assert_eq!(d.check_counts(), (1, 1, 1));
        assert_eq!(d.commits[0].short, "0123456");
        assert_eq!(d.comments.len(), 2);
        assert_eq!(d.comments[1].state, "APPROVED");
        assert_eq!(d.reviewers, vec!["dee".to_string()]);
    }

    #[test]
    fn a_file_patch_is_cut_from_the_whole_diff() {
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/b.rs b/b.rs\n+z\n";
        let p = file_patch(diff, "a.rs");
        assert!(p.contains("+y") && !p.contains("+z"));
        assert!(file_patch(diff, "b.rs").contains("+z"));
    }

    #[test]
    fn reviews_carry_draft_comments_and_saved_views_keep_builtins() {
        let p = review_payload(ReviewEvent::RequestChanges, "see notes", "abc", &[DraftComment { path: "a.rs".into(), line: 4, body: "why?".into() }]);
        assert_eq!(p["event"], "REQUEST_CHANGES");
        assert_eq!(p["commit_id"], "abc");
        assert_eq!(p["comments"][0]["line"], 4);
        assert_eq!(p["comments"][0]["side"], "RIGHT");

        let dir = std::env::temp_dir().join(format!("makelar-scm-views-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(save_view(&dir, SavedView { name: "Open".into(), search: "x".into() }).is_err());
        save_view(&dir, SavedView { name: "Bugs".into(), search: "label:bug".into() }).unwrap();
        let views = load_views(&dir);
        assert_eq!(views.len(), builtin_views().len() + 1);
        assert_eq!(views.last().unwrap().search, "label:bug");
        delete_view(&dir, "Bugs");
        assert_eq!(load_views(&dir).len(), builtin_views().len());

        save_drafts(&dir, "/repo", 7, &[DraftComment { path: "a.rs".into(), line: 2, body: "hm".into() }]);
        assert_eq!(load_drafts(&dir, "/repo", 7)[0].line, 2);
        save_drafts(&dir, "/repo", 7, &[]);
        assert!(load_drafts(&dir, "/repo", 7).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bitbucket_remotes_and_curl_config() {
        assert_eq!(bitbucket_repo("git@bitbucket.org:team/app.git"), Some(("team".into(), "app".into())));
        assert_eq!(bitbucket_repo("https://me@bitbucket.org/team/app"), Some(("team".into(), "app".into())));
        assert_eq!(bitbucket_repo("https://github.com/team/app"), None);
        let bearer = bitbucket_curl_config("tok\"en", "https://api.bitbucket.org/2.0/x");
        assert!(bearer.contains("header = \"Authorization: Bearer tok\\\"en\""), "{bearer}");
        let basic = bitbucket_curl_config("me@x.io:ATATT", "https://api.bitbucket.org/2.0/x");
        assert!(basic.contains("user = \"me@x.io:ATATT\"") && !basic.contains("Bearer"));
        let v = serde_json::json!({ "id": 7, "title": "Add login", "state": "FULFILLED", "source": { "branch": { "name": "login" }, "commit": { "hash": "abc" } },
            "destination": { "branch": { "name": "main" } }, "links": { "html": { "href": "https://bitbucket.org/team/app/pull-requests/7" } } });
        let d = parse_bitbucket_pr_detail(&v, "");
        assert_eq!((d.number, d.state.as_str(), d.head.as_str(), d.base.as_str()), (7, "MERGED", "login", "main"));
    }

    #[test]
    fn clone_destination_is_the_repository_name() {
        let parent = Path::new("/src");
        assert_eq!(clone_destination("https://github.com/org/app.git", parent), Some(PathBuf::from("/src/app")));
        assert_eq!(clone_destination("git@github.com:org/tool", parent), Some(PathBuf::from("/src/tool")));
        assert_eq!(clone_destination("https://gitlab.com/g/sub/proj/", parent), Some(PathBuf::from("/src/proj")));
        assert_eq!(clone_destination("not a url", parent), None);
        assert_eq!(clone_destination("", parent), None);
    }

    #[test]
    fn wave8_pr_url_coauthor_host_and_stacks() {
        assert_eq!(parse_pr_url("https://github.com/org/repo/pull/42"), Some(42));
        assert_eq!(parse_pr_url("https://github.com/org/repo/pull/42/files"), Some(42));
        assert_eq!(parse_pr_url("https://gitlab.com/org/repo/-/merge_requests/19"), Some(19));
        assert_eq!(parse_pr_url("https://bitbucket.org/org/repo/pull-requests/7"), Some(7));
        assert_eq!(parse_pr_url("#123"), Some(123));
        assert_eq!(parse_pr_url("label:bug author:@me"), None);

        let cleaned = strip_agent_coauthors("Fix bug\n\nCo-Authored-By: Claude Opus <noreply@anthropic.com>\nCo-Authored-By: Alice <alice@example.com>\n");
        assert!(cleaned.contains("Alice") && !cleaned.contains("Claude"));

        assert_eq!(detect_host("git@bitbucket.org:org/repo.git"), GitHost::Bitbucket);
        assert_eq!(detect_host("https://codeberg.org/org/repo.git"), GitHost::Forgejo);
        assert_eq!(detect_host("https://gitlab.com/org/repo.git"), GitHost::GitLab);
        assert_eq!(detect_host("https://github.com/org/repo.git"), GitHost::GitHub);

        let stacks = order_github_stacks(vec![
            StackBranch { number: 2, title: "Part 2".into(), head: "feat-2".into(), base: "feat-1".into(), state: "OPEN".into() },
            StackBranch { number: 1, title: "Part 1".into(), head: "feat-1".into(), base: "main".into(), state: "OPEN".into() },
            StackBranch { number: 3, title: "Part 3".into(), head: "feat-3".into(), base: "feat-2".into(), state: "OPEN".into() },
        ]);
        assert_eq!(stacks.len(), 1);
        assert_eq!(stacks[0].iter().map(|s| s.number).collect::<Vec<_>>(), vec![1, 2, 3]);
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// Extracts a PR/MR number from a pasted URL or `#123`.
pub fn parse_pr_url(input: &str) -> Option<u64> {
    let s = input.trim();
    if let Some(rest) = s.strip_prefix('#') {
        return rest.parse::<u64>().ok();
    }
    for marker in ["/pull/", "/merge_requests/", "/pull-requests/", "/pulls/"] {
        if let Some((_, tail)) = s.split_once(marker) {
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u64>() {
                return Some(n);
            }
        }
    }
    None
}

/// Auto-pulls the default branch (`main`/`master`) with `--ff-only` when the
/// working tree is clean.
pub fn auto_pull_default_branch(dir: &Path) -> Result<String, String> {
    let status = git(dir, &["status", "--porcelain"])?;
    if !status.trim().is_empty() {
        return Err("Working tree has uncommitted changes; skipped auto-pull.".into());
    }
    let branch = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_string();
    if branch != "main" && branch != "master" {
        return Err(format!("On branch `{branch}`, not default branch; skipped auto-pull."));
    }
    let out = git(dir, &["pull", "--ff-only"])?;
    Ok(if out.trim().is_empty() { format!("Updated `{branch}`.") } else { out.trim().to_string() })
}

/// Strips AI-agent `Co-Authored-By:` trailers from a merge/commit message
/// while preserving human co-authors.
pub fn strip_agent_coauthors(message: &str) -> String {
    const AGENTS: [&str; 10] = ["claude", "anthropic", "codex", "openai", "copilot", "gemini", "antigravity", "grok", "makelar", "cursor"];
    let kept: Vec<&str> = message
        .lines()
        .filter(|line| {
            let low = line.trim().to_ascii_lowercase();
            if !low.starts_with("co-authored-by:") {
                return true;
            }
            !AGENTS.iter().any(|a| low.contains(a))
        })
        .collect();
    kept.join("\n").trim_end().to_string()
}

/// Returns the path of an active `pre-push` hook if present, so
/// push actions can prompt before running repository hooks.
pub fn has_pre_push_hook(dir: &Path) -> Option<PathBuf> {
    let hooks_dir = git(dir, &["rev-parse", "--git-path", "hooks"]).ok()?;
    let p = dir.join(hooks_dir.trim()).join("pre-push");
    p.is_file().then_some(p)
}

/// Supported git hosting platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHost {
    GitHub,
    GitLab,
    Bitbucket,
    Forgejo,
}

pub fn detect_host(remote_url: &str) -> GitHost {
    let low = remote_url.to_ascii_lowercase();
    if low.contains("gitlab") {
        GitHost::GitLab
    } else if low.contains("bitbucket") {
        GitHost::Bitbucket
    } else if low.contains("codeberg") || low.contains("gitea") || low.contains("forgejo") {
        GitHost::Forgejo
    } else {
        GitHost::GitHub
    }
}

/// Parses Bitbucket REST API `/pullrequests` JSON into `PrRow`s.
pub fn parse_bitbucket_pr_list(v: &Value) -> Vec<PrRow> {
    v["values"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| PrRow {
            number: m["id"].as_u64().unwrap_or(0),
            title: m["title"].as_str().unwrap_or_default().into(),
            author: m["author"]["nickname"].as_str().or_else(|| m["author"]["display_name"].as_str()).unwrap_or_default().into(),
            state: m["state"].as_str().unwrap_or("OPEN").to_uppercase(),
            draft: m["draft"].as_bool().unwrap_or(false),
            head: m["source"]["branch"]["name"].as_str().unwrap_or_default().into(),
            base: m["destination"]["branch"]["name"].as_str().unwrap_or_default().into(),
            updated: m["updated_on"].as_str().unwrap_or_default().chars().take(10).collect(),
            url: m["links"]["html"]["href"].as_str().unwrap_or_default().into(),
            review: String::new(),
        })
        .collect()
}

/// One PR in a stacked-PR chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackBranch {
    pub number: u64,
    pub title: String,
    pub head: String,
    pub base: String,
    pub state: String,
}

/// Orders stacked PRs into parent → child chains.
pub fn order_github_stacks(prs: Vec<StackBranch>) -> Vec<Vec<StackBranch>> {
    let heads: std::collections::HashSet<&str> = prs.iter().map(|p| p.head.as_str()).collect();
    let roots: Vec<&StackBranch> = prs.iter().filter(|p| !heads.contains(p.base.as_str())).collect();
    let mut stacks = Vec::new();
    for root in roots {
        let mut chain = vec![root.clone()];
        while let Some(next) = prs.iter().find(|p| chain.last().is_some_and(|c| p.base == c.head) && !chain.iter().any(|c| c.number == p.number)) {
            chain.push(next.clone());
        }
        if chain.len() >= 2 {
            stacks.push(chain);
        }
    }
    stacks
}

/// Discovers stacked GitHub PRs in `dir` via `gh pr list`.
pub fn list_github_stacks(dir: &Path) -> Result<Vec<Vec<StackBranch>>, String> {
    let raw = gh(dir, &["pr", "list", "--state", "open", "--json", "number,title,headRefName,baseRefName,state"])?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let prs: Vec<StackBranch> = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| StackBranch {
            number: p["number"].as_u64().unwrap_or(0),
            title: p["title"].as_str().unwrap_or_default().into(),
            head: p["headRefName"].as_str().unwrap_or_default().into(),
            base: p["baseRefName"].as_str().unwrap_or_default().into(),
            state: p["state"].as_str().unwrap_or("OPEN").into(),
        })
        .collect();
    Ok(order_github_stacks(prs))
}

/// How a stack merges in one go: bottom first, each PR
/// retargeted to the trunk (the bottom's base) before it merges, so no
/// merge lands in a branch that was just merged. (PR, new base if any).
pub fn stack_merge_plan(chain: &[StackBranch]) -> Vec<(u64, Option<String>)> {
    let Some(trunk) = chain.first().map(|b| b.base.clone()) else { return Vec::new() };
    chain.iter().map(|b| (b.number, (b.base != trunk).then(|| trunk.clone()))).collect()
}

/// Merges `chain` per [`stack_merge_plan`] with merge commits (a child's
/// branch still holds its parent's commits, so squashing would conflict).
/// Stops at the first PR that won't merge, saying which went in.
pub fn merge_stack(dir: &Path, chain: &[StackBranch]) -> Result<String, String> {
    let mut merged = Vec::new();
    for (n, retarget) in stack_merge_plan(chain) {
        let num = n.to_string();
        let step = retarget
            .as_deref()
            .map_or(Ok(String::new()), |base| gh(dir, &["pr", "edit", &num, "--base", base]))
            .and_then(|_| gh(dir, &["pr", "merge", &num, "--merge"]));
        if let Err(e) = step {
            let done = if merged.is_empty() { "Nothing was merged.".to_string() } else { format!("Merged {}.", merged.join(", ")) };
            return Err(format!("#{n} didn't merge: {e} {done}"));
        }
        merged.push(format!("#{n}"));
    }
    Ok(format!("Merged the stack: {}.", merged.join(" → ")))
}

/// Clones `url` into `dest`.
/// Where `url` clones to under `parent`: its last path segment without
/// `.git` (`git@host:org/app.git` → `parent/app`); `None` when it has none.
pub fn clone_destination(url: &str, parent: &Path) -> Option<PathBuf> {
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() || url.contains(char::is_whitespace) {
        return None;
    }
    let last = url.rsplit(['/', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty() && name != "." && name != "..").then(|| parent.join(name))
}

pub fn clone_repo(url: &str, dest: &Path) -> Result<String, String> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    run("git", parent, &["clone", url, &dest.to_string_lossy()])
}

/// Publishes the local git repo at `dir` to GitHub via `gh repo create`.
pub fn publish_repo(dir: &Path, name: &str, private: bool) -> Result<String, String> {
    let vis = if private { "--private" } else { "--public" };
    gh(dir, &["repo", "create", name, vis, "--source=.", "--push"])
}
