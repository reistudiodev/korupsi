//! Pull requests on Forgejo/Gitea (Codeberg and self-hosted) and Azure
//! DevOps: their REST APIs through curl, with a token kept in
//! the vault. Read-only: the list, one PR with its files and comments,
//! and its diff (Forgejo). A self-hosted server whose address doesn't say
//! what it is: `git config korupsi.host forgejo` (or `azure`).

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use serde_json::Value;

use crate::scm::{diff_files, PrComment, PrDetail, PrRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Forgejo,
    Azure,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Forgejo => "Forgejo/Gitea",
            Kind::Azure => "Azure DevOps",
        }
    }

    /// Its token's name in the vault.
    pub fn secret(self) -> &'static str {
        match self {
            Kind::Forgejo => "forgejo_token",
            Kind::Azure => "azure_devops_token",
        }
    }

    pub fn token_hint(self) -> &'static str {
        match self {
            Kind::Forgejo => "Forgejo/Gitea access token (read:repository)",
            Kind::Azure => "Azure DevOps personal access token (Code: Read)",
        }
    }

    fn slot(self) -> &'static Mutex<Option<String>> {
        static FORGEJO: Mutex<Option<String>> = Mutex::new(None);
        static AZURE: Mutex<Option<String>> = Mutex::new(None);
        match self {
            Kind::Forgejo => &FORGEJO,
            Kind::Azure => &AZURE,
        }
    }
}

pub fn set_token(kind: Kind, token: Option<String>) {
    *kind.slot().lock().unwrap_or_else(|e| e.into_inner()) = token.filter(|t| !t.trim().is_empty());
}

pub fn has_token(kind: Kind) -> bool {
    kind.slot().lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Where a repository's API lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Remote {
    /// `https://<host>/api/v1/repos/<owner>/<repo>`.
    Forgejo { base: String, owner: String, repo: String },
    /// `https://dev.azure.com/<org>/<project>/_apis/git/repositories/<repo>`.
    Azure { org: String, project: String, repo: String },
}

impl Remote {
    pub fn kind(&self) -> Kind {
        match self {
            Remote::Forgejo { .. } => Kind::Forgejo,
            Remote::Azure { .. } => Kind::Azure,
        }
    }

    fn api(&self, path: &str) -> String {
        match self {
            Remote::Forgejo { base, owner, repo } => format!("{base}/api/v1/repos/{owner}/{repo}/{path}"),
            Remote::Azure { org, project, repo } => {
                let sep = if path.contains('?') { '&' } else { '?' };
                format!("https://dev.azure.com/{org}/{project}/_apis/git/repositories/{repo}/{path}{sep}api-version=7.1")
            }
        }
    }
}

/// Azure DevOps addresses: `https://[user@]dev.azure.com/org/project/_git/repo`,
/// `git@ssh.dev.azure.com:v3/org/project/repo`, `https://org.visualstudio.com/project/_git/repo`.
fn azure(url: &str) -> Option<Remote> {
    let url = url.trim().trim_end_matches('/');
    let done = |org: &str, project: &str, repo: &str| {
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        (![org, project, repo].iter().any(|p| p.is_empty())).then(|| Remote::Azure { org: org.into(), project: project.into(), repo: repo.into() })
    };
    if let Some(rest) = url.split_once("ssh.dev.azure.com:v3/").map(|(_, r)| r) {
        let p: Vec<&str> = rest.split('/').collect();
        return (p.len() == 3).then(|| done(p[0], p[1], p[2])).flatten();
    }
    if let Some(rest) = url.split_once("dev.azure.com/").map(|(_, r)| r) {
        let p: Vec<&str> = rest.split('/').collect();
        return (p.len() == 4 && p[2] == "_git").then(|| done(p[0], p[1], p[3])).flatten();
    }
    let (host, rest) = url.split_once("://").map(|(_, r)| r)?.split_once('/')?;
    let org = host.rsplit('@').next()?.strip_suffix(".visualstudio.com")?;
    let p: Vec<&str> = rest.split('/').collect();
    (p.len() == 3 && p[1] == "_git").then(|| done(org, p[0], p[2])).flatten()
}

/// `https://host/owner/repo(.git)`, `git@host:owner/repo.git`, `ssh://git@host[:port]/owner/repo.git`.
fn forgejo(url: &str) -> Option<Remote> {
    let url = url.trim().trim_end_matches('/');
    let (host, path) = if let Some(rest) = url.split_once("://").map(|(_, r)| r) {
        let (host, path) = rest.split_once('/')?;
        let host = host.rsplit('@').next()?;
        // An ssh port isn't the web's.
        let host = if url.starts_with("ssh://") { host.split(':').next()? } else { host };
        (host, path)
    } else {
        let (user_host, path) = url.split_once(':')?;
        (user_host.rsplit('@').next()?, path)
    };
    let mut p = path.split('/');
    let (owner, repo) = (p.next()?, p.next()?);
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    (!host.is_empty() && !owner.is_empty() && !repo.is_empty() && p.next().is_none())
        .then(|| Remote::Forgejo { base: format!("https://{host}"), owner: owner.into(), repo: repo.into() })
}

/// What `remote_url` is, `hint` being `git config korupsi.host` ("" none).
pub fn parse_remote(remote_url: &str, hint: &str) -> Option<Remote> {
    let low = remote_url.to_ascii_lowercase();
    match hint.trim() {
        "forgejo" | "gitea" | "codeberg" => return forgejo(remote_url),
        "azure" | "azure-devops" => return azure(remote_url),
        "" => {}
        _ => return None,
    }
    if low.contains("dev.azure.com") || low.contains("visualstudio.com") {
        azure(remote_url)
    } else if crate::scm::detect_host(remote_url) == crate::scm::GitHost::Forgejo {
        forgejo(remote_url)
    } else {
        None
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(dir).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The repository at `dir`, when it is on Forgejo/Gitea or Azure DevOps.
pub fn of(dir: &Path) -> Option<Remote> {
    let url = git(dir, &["remote", "get-url", "origin"])?;
    parse_remote(&url, &git(dir, &["config", "--get", "korupsi.host"]).unwrap_or_default())
}

/// A curl config (read from stdin, so the token isn't in `ps`).
pub fn curl_config(kind: Kind, token: &str, url: &str) -> String {
    let q = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let auth = match kind {
        Kind::Forgejo => format!("header = \"Authorization: token {}\"\n", q(token)),
        // A PAT goes as the password, any user name.
        Kind::Azure => format!("user = \":{}\"\n", q(token)),
    };
    format!("{auth}url = \"{}\"\nlocation\nsilent\nshow-error\nfail-with-body\n", q(url))
}

fn get(remote: &Remote, path: &str) -> Result<String, String> {
    let kind = remote.kind();
    let token = kind.slot().lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| format!("{} needs a token: paste one under Pull Requests.", kind.label()))?;
    let mut child = Command::new("curl")
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(curl_config(kind, &token, &remote.api(path)).as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let msg = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["message"].as_str().map(String::from));
    Err(format!("{}: {}", kind.label(), msg.unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_string())))
}

fn json(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| e.to_string())
}

/// Forgejo/Gitea `GET /pulls`.
pub fn parse_forgejo_list(v: &Value) -> Vec<PrRow> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|p| PrRow {
            number: p["number"].as_u64().unwrap_or(0),
            title: p["title"].as_str().unwrap_or_default().into(),
            author: p["user"]["login"].as_str().unwrap_or_default().into(),
            state: if p["merged"].as_bool().unwrap_or(false) { "MERGED".into() } else { p["state"].as_str().unwrap_or("open").to_uppercase() },
            draft: p["draft"].as_bool().unwrap_or(false) || p["title"].as_str().is_some_and(|t| t.starts_with("WIP:")),
            head: p["head"]["ref"].as_str().unwrap_or_default().into(),
            base: p["base"]["ref"].as_str().unwrap_or_default().into(),
            updated: p["updated_at"].as_str().unwrap_or_default().chars().take(10).collect(),
            url: p["html_url"].as_str().unwrap_or_default().into(),
            review: String::new(),
        })
        .collect()
}

/// `refs/heads/feature` → `feature`.
fn branch(r: &str) -> String {
    r.strip_prefix("refs/heads/").unwrap_or(r).to_string()
}

fn azure_state(p: &Value) -> String {
    match p["status"].as_str().unwrap_or("active") {
        "completed" => "MERGED".into(),
        "abandoned" => "CLOSED".into(),
        _ => "OPEN".into(),
    }
}

fn azure_url(remote: &Remote, id: u64) -> String {
    match remote {
        Remote::Azure { org, project, repo } => format!("https://dev.azure.com/{org}/{project}/_git/{repo}/pullrequest/{id}"),
        Remote::Forgejo { .. } => String::new(),
    }
}

/// Azure DevOps `GET pullrequests` (`value`).
pub fn parse_azure_list(remote: &Remote, v: &Value) -> Vec<PrRow> {
    v["value"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let id = p["pullRequestId"].as_u64().unwrap_or(0);
            let approved = p["reviewers"].as_array().into_iter().flatten().any(|r| r["vote"].as_i64().unwrap_or(0) >= 10);
            PrRow {
                number: id,
                title: p["title"].as_str().unwrap_or_default().into(),
                author: p["createdBy"]["displayName"].as_str().unwrap_or_default().into(),
                state: azure_state(p),
                draft: p["isDraft"].as_bool().unwrap_or(false),
                head: branch(p["sourceRefName"].as_str().unwrap_or_default()),
                base: branch(p["targetRefName"].as_str().unwrap_or_default()),
                updated: p["creationDate"].as_str().unwrap_or_default().chars().take(10).collect(),
                url: azure_url(remote, id),
                review: if approved { "APPROVED".into() } else { String::new() },
            }
        })
        .collect()
}

pub fn list_prs(remote: &Remote, search: &str) -> Result<Vec<PrRow>, String> {
    let rows = match remote {
        Remote::Forgejo { .. } => parse_forgejo_list(&json(&get(remote, "pulls?state=open&limit=50")?)?),
        Remote::Azure { .. } => parse_azure_list(remote, &json(&get(remote, "pullrequests?searchCriteria.status=active&$top=50")?)?),
    };
    let needle = search.trim().to_lowercase();
    Ok(rows.into_iter().filter(|p| needle.is_empty() || p.title.to_lowercase().contains(&needle) || p.head.to_lowercase().contains(&needle)).collect())
}

/// Forgejo/Gitea `GET /pulls/<n>`, its comments (`/issues/<n>/comments`) and diff.
pub fn parse_forgejo_detail(p: &Value, comments: &Value, diff: &str) -> PrDetail {
    let row = parse_forgejo_list(&Value::Array(vec![p.clone()])).pop().unwrap_or_default();
    let files = diff_files(diff);
    PrDetail {
        number: row.number,
        title: row.title,
        body: p["body"].as_str().unwrap_or_default().into(),
        author: row.author,
        state: row.state,
        draft: row.draft,
        url: row.url,
        base: row.base,
        head: row.head,
        head_sha: p["head"]["sha"].as_str().unwrap_or_default().into(),
        added: files.iter().map(|f| f.added).sum(),
        removed: files.iter().map(|f| f.removed).sum(),
        mergeable: if p["mergeable"].as_bool().unwrap_or(false) { "MERGEABLE".into() } else { String::new() },
        files,
        comments: comments
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| PrComment {
                author: c["user"]["login"].as_str().unwrap_or("someone").into(),
                body: c["body"].as_str().unwrap_or_default().trim().into(),
                state: String::new(),
                when: c["created_at"].as_str().unwrap_or_default().into(),
            })
            .filter(|c| !c.body.is_empty())
            .collect(),
        reviewers: p["requested_reviewers"].as_array().into_iter().flatten().filter_map(|r| r["login"].as_str().map(String::from)).collect(),
        ..PrDetail::default()
    }
}

/// Azure DevOps `GET pullrequests/<id>` and its `threads`.
pub fn parse_azure_detail(remote: &Remote, p: &Value, threads: &Value) -> PrDetail {
    let row = parse_azure_list(remote, &serde_json::json!({ "value": [p] })).pop().unwrap_or_default();
    let comments = threads["value"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|t| t["comments"].as_array().cloned().unwrap_or_default())
        .filter(|c| c["commentType"].as_str() != Some("system"))
        .map(|c| PrComment {
            author: c["author"]["displayName"].as_str().unwrap_or("someone").into(),
            body: c["content"].as_str().unwrap_or_default().trim().into(),
            state: String::new(),
            when: c["publishedDate"].as_str().unwrap_or_default().into(),
        })
        .filter(|c| !c.body.is_empty())
        .collect();
    PrDetail {
        number: row.number,
        title: row.title,
        body: p["description"].as_str().unwrap_or_default().into(),
        author: row.author,
        state: row.state,
        draft: row.draft,
        url: row.url,
        base: row.base,
        head: row.head,
        head_sha: p["lastMergeSourceCommit"]["commitId"].as_str().unwrap_or_default().into(),
        review: row.review,
        mergeable: if p["mergeStatus"].as_str() == Some("succeeded") { "MERGEABLE".into() } else { String::new() },
        comments,
        reviewers: p["reviewers"].as_array().into_iter().flatten().filter_map(|r| r["displayName"].as_str().map(String::from)).collect(),
        ..PrDetail::default()
    }
}

pub fn pr_detail(remote: &Remote, number: u64) -> Result<PrDetail, String> {
    match remote {
        Remote::Forgejo { .. } => {
            let p = json(&get(remote, &format!("pulls/{number}"))?)?;
            let comments = get(remote, &format!("issues/{number}/comments")).ok().and_then(|t| json(&t).ok()).unwrap_or_default();
            let diff = pr_diff(remote, number).unwrap_or_default();
            Ok(parse_forgejo_detail(&p, &comments, &diff))
        }
        Remote::Azure { .. } => {
            let p = json(&get(remote, &format!("pullrequests/{number}"))?)?;
            let threads = get(remote, &format!("pullrequests/{number}/threads")).ok().and_then(|t| json(&t).ok()).unwrap_or_default();
            Ok(parse_azure_detail(remote, &p, &threads))
        }
    }
}

/// The unified diff (Forgejo/Gitea; Azure DevOps has no such endpoint).
pub fn pr_diff(remote: &Remote, number: u64) -> Result<String, String> {
    match remote {
        Remote::Forgejo { .. } => get(remote, &format!("pulls/{number}.diff")),
        Remote::Azure { .. } => Err("Azure DevOps doesn't give a pull request's diff here: open it on the web.".into()),
    }
}

/// The branch checked out in `dir`'s PR, when it has one open.
pub fn pr_of_branch(remote: &Remote, dir: &Path) -> Result<u64, String> {
    let head = git(dir, &["branch", "--show-current"]).unwrap_or_default();
    list_prs(remote, "")?.into_iter().find(|p| p.head == head).map(|p| p.number).ok_or_else(|| format!("No open pull request for `{head}`."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn forgejo_and_azure_remotes_are_recognised() {
        let fj = |base: &str, owner: &str, repo: &str| Some(Remote::Forgejo { base: base.into(), owner: owner.into(), repo: repo.into() });
        assert_eq!(parse_remote("https://codeberg.org/me/app.git", ""), fj("https://codeberg.org", "me", "app"));
        assert_eq!(parse_remote("git@codeberg.org:me/app.git", ""), fj("https://codeberg.org", "me", "app"));
        assert_eq!(parse_remote("ssh://git@git.example.com:2222/team/svc.git", "forgejo"), fj("https://git.example.com", "team", "svc"));
        assert_eq!(parse_remote("https://git.example.com/team/svc", ""), None, "unknown host without the hint: GitHub's path");
        let az = |org: &str, project: &str, repo: &str| Some(Remote::Azure { org: org.into(), project: project.into(), repo: repo.into() });
        assert_eq!(parse_remote("https://me@dev.azure.com/acme/Web/_git/site", ""), az("acme", "Web", "site"));
        assert_eq!(parse_remote("git@ssh.dev.azure.com:v3/acme/Web/site", ""), az("acme", "Web", "site"));
        assert_eq!(parse_remote("https://acme.visualstudio.com/Web/_git/site", ""), az("acme", "Web", "site"));
        assert_eq!(parse_remote("https://github.com/me/app.git", ""), None);
        assert_eq!(parse_remote("https://github.com/me/app.git", "github"), None);
    }

    #[test]
    fn the_api_addresses_and_auth() {
        let az = Remote::Azure { org: "acme".into(), project: "Web".into(), repo: "site".into() };
        assert_eq!(az.api("pullrequests/3"), "https://dev.azure.com/acme/Web/_apis/git/repositories/site/pullrequests/3?api-version=7.1");
        assert!(az.api("pullrequests?searchCriteria.status=active").ends_with("status=active&api-version=7.1"));
        let fj = Remote::Forgejo { base: "https://codeberg.org".into(), owner: "me".into(), repo: "app".into() };
        assert_eq!(fj.api("pulls/2.diff"), "https://codeberg.org/api/v1/repos/me/app/pulls/2.diff");
        assert!(curl_config(Kind::Forgejo, "t0k", "u").starts_with("header = \"Authorization: token t0k\""));
        assert!(curl_config(Kind::Azure, "p\"at", "u").starts_with("user = \":p\\\"at\""));
    }

    #[test]
    fn forgejo_pull_requests_read() {
        let p = json!({ "number": 2, "title": "Fix", "user": { "login": "me" }, "state": "open", "merged": false,
            "head": { "ref": "fix", "sha": "abc" }, "base": { "ref": "main" }, "updated_at": "2026-12-01T10:00:00Z",
            "html_url": "https://codeberg.org/me/app/pulls/2", "body": "Body", "mergeable": true, "requested_reviewers": [{ "login": "lead" }] });
        let rows = parse_forgejo_list(&json!([p.clone()]));
        assert_eq!((rows[0].number, rows[0].head.as_str(), rows[0].state.as_str(), rows[0].updated.as_str()), (2, "fix", "OPEN", "2026-12-01"));
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,2 @@\n x\n+y\n";
        let d = parse_forgejo_detail(&p, &json!([{ "user": { "login": "lead" }, "body": "ok", "created_at": "t" }]), diff);
        assert_eq!((d.head_sha.as_str(), d.added, d.files.len(), d.comments.len()), ("abc", 1, 1, 1));
        assert_eq!(d.reviewers, ["lead"]);
    }

    #[test]
    fn azure_pull_requests_read() {
        let remote = Remote::Azure { org: "acme".into(), project: "Web".into(), repo: "site".into() };
        let p = json!({ "pullRequestId": 9, "title": "Add", "createdBy": { "displayName": "Me" }, "status": "completed",
            "sourceRefName": "refs/heads/add", "targetRefName": "refs/heads/main", "creationDate": "2026-11-30T00:00:00Z",
            "reviewers": [{ "displayName": "Lead", "vote": 10 }], "lastMergeSourceCommit": { "commitId": "def" } });
        let rows = parse_azure_list(&remote, &json!({ "value": [p.clone()] }));
        assert_eq!((rows[0].head.as_str(), rows[0].base.as_str(), rows[0].state.as_str(), rows[0].review.as_str()), ("add", "main", "MERGED", "APPROVED"));
        assert_eq!(rows[0].url, "https://dev.azure.com/acme/Web/_git/site/pullrequest/9");
        let threads = json!({ "value": [{ "comments": [{ "author": { "displayName": "Lead" }, "content": "nit", "commentType": "text" }, { "content": "voted", "commentType": "system" }] }] });
        let d = parse_azure_detail(&remote, &p, &threads);
        assert_eq!((d.head_sha.as_str(), d.comments.len(), d.reviewers.len()), ("def", 1, 1));
    }
}
