//! Issues: a project's open issues from GitHub (`gh`),
//! GitLab (`glab`), Linear or Jira (their HTTP APIs through `curl`), each
//! project bound to one tracker and team. API keys live in the vault
//! (scope `makelar-issues`), never in the binding file or a command line:
//! `curl` reads its headers from stdin (`-K -`).
//!
//! Runs commands: call it on a worker.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

pub const VAULT_SCOPE: &str = "makelar-issues";
pub const LINEAR_KEY: &str = "linear_api_key";
pub const JIRA_TOKEN: &str = "jira_api_token";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Provider {
    #[default]
    GitHub,
    GitLab,
    Linear,
    Jira,
}

impl Provider {
    pub const ALL: [Provider; 4] = [Self::GitHub, Self::GitLab, Self::Linear, Self::Jira];

    pub fn id(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Linear => "linear",
            Self::Jira => "jira",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::GitLab => "GitLab",
            Self::Linear => "Linear",
            Self::Jira => "Jira",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    /// What the team field means for this tracker.
    pub fn team_hint(self) -> &'static str {
        match self {
            Self::GitHub => "owner/repo (empty: this repository)",
            Self::GitLab => "group/project (empty: this repository)",
            Self::Linear => "Team key, e.g. ENG",
            Self::Jira => "Project key, e.g. PROJ",
        }
    }
}

/// Which tracker a project's issues come from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Binding {
    pub provider: Provider,
    pub team: String,
    /// Jira's site, `https://acme.atlassian.net`.
    pub site: String,
    /// Jira's account e-mail (its API token is in the vault).
    pub email: String,
}

fn binding_file(data_dir: &Path, workspace: &str) -> PathBuf {
    data_dir.join(format!("issues-{}.json", crate::state::bookmark_key(workspace)))
}

pub fn load_binding(data_dir: &Path, workspace: &str) -> Binding {
    let v: Value = std::fs::read_to_string(binding_file(data_dir, workspace)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    Binding {
        provider: v["provider"].as_str().and_then(Provider::from_id).unwrap_or_default(),
        team: v["team"].as_str().unwrap_or_default().into(),
        site: v["site"].as_str().unwrap_or_default().into(),
        email: v["email"].as_str().unwrap_or_default().into(),
    }
}

pub fn save_binding(data_dir: &Path, workspace: &str, b: &Binding) -> Result<(), String> {
    let _ = std::fs::create_dir_all(data_dir);
    let v = json!({ "provider": b.provider.id(), "team": b.team.trim(), "site": b.site.trim().trim_end_matches('/'), "email": b.email.trim() });
    std::fs::write(binding_file(data_dir, workspace), v.to_string()).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Issue {
    /// "#12", "ENG-4", "PROJ-9".
    pub key: String,
    pub title: String,
    pub state: String,
    pub url: String,
    pub assignee: String,
    pub labels: Vec<String>,
    pub updated: String,
}

impl Issue {
    /// What a new chat about this issue starts with.
    pub fn prompt(&self) -> String {
        let labels = if self.labels.is_empty() { String::new() } else { format!("\nLabels: {}", self.labels.join(", ")) };
        format!("Work on issue {} — {}\n{}{labels}\n\nRead the issue first, then propose a plan before changing code.", self.key, self.title, self.url)
    }
}

fn date(v: &Value) -> String {
    v.as_str().unwrap_or_default().chars().take(10).collect()
}

pub fn parse_github(v: &Value) -> Vec<Issue> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|i| Issue {
            key: format!("#{}", i["number"].as_u64().unwrap_or(0)),
            title: i["title"].as_str().unwrap_or_default().into(),
            state: i["state"].as_str().unwrap_or_default().into(),
            url: i["url"].as_str().unwrap_or_default().into(),
            assignee: i["assignees"][0]["login"].as_str().unwrap_or_default().into(),
            labels: i["labels"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(String::from)).collect(),
            updated: date(&i["updatedAt"]),
        })
        .collect()
}

pub fn parse_gitlab(v: &Value) -> Vec<Issue> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|i| Issue {
            key: format!("#{}", i["iid"].as_u64().unwrap_or(0)),
            title: i["title"].as_str().unwrap_or_default().into(),
            state: i["state"].as_str().unwrap_or_default().into(),
            url: i["web_url"].as_str().unwrap_or_default().into(),
            assignee: i["assignees"][0]["username"].as_str().unwrap_or_default().into(),
            labels: i["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect(),
            updated: date(&i["updated_at"]),
        })
        .collect()
}

pub fn parse_linear(v: &Value) -> Result<Vec<Issue>, String> {
    if let Some(err) = v["errors"][0]["message"].as_str() {
        return Err(format!("Linear: {err}"));
    }
    Ok(v["data"]["issues"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| Issue {
            key: i["identifier"].as_str().unwrap_or_default().into(),
            title: i["title"].as_str().unwrap_or_default().into(),
            state: i["state"]["name"].as_str().unwrap_or_default().into(),
            url: i["url"].as_str().unwrap_or_default().into(),
            assignee: i["assignee"]["name"].as_str().unwrap_or_default().into(),
            labels: i["labels"]["nodes"].as_array().into_iter().flatten().filter_map(|l| l["name"].as_str().map(String::from)).collect(),
            updated: date(&i["updatedAt"]),
        })
        .collect())
}

pub fn parse_jira(v: &Value, site: &str) -> Result<Vec<Issue>, String> {
    if let Some(err) = v["errorMessages"][0].as_str() {
        return Err(format!("Jira: {err}"));
    }
    Ok(v["issues"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| {
            let key = i["key"].as_str().unwrap_or_default().to_string();
            let f = &i["fields"];
            Issue {
                url: format!("{}/browse/{key}", site.trim_end_matches('/')),
                key,
                title: f["summary"].as_str().unwrap_or_default().into(),
                state: f["status"]["name"].as_str().unwrap_or_default().into(),
                assignee: f["assignee"]["displayName"].as_str().unwrap_or_default().into(),
                labels: f["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect(),
                updated: date(&f["updated"]),
            }
        })
        .collect())
}

fn run(program: &str, dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).current_dir(dir).output().map_err(|e| format!("Couldn't run `{program}`: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// A `curl` config line's quoted value.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], " "))
}

/// The `curl -K -` config for a request (secrets stay off the command line).
pub fn curl_config(url: &str, headers: &[(&str, &str)], user: Option<&str>, data: Option<&str>) -> String {
    let mut cfg = format!("url = {}\nsilent\nshow-error\nmax-time = 30\n", quoted(url));
    for (k, v) in headers {
        cfg.push_str(&format!("header = {}\n", quoted(&format!("{k}: {v}"))));
    }
    if let Some(u) = user {
        cfg.push_str(&format!("user = {}\n", quoted(u)));
    }
    if let Some(d) = data {
        cfg.push_str(&format!("data = {}\n", quoted(d)));
    }
    cfg
}

fn curl(config: &str) -> Result<Value, String> {
    let mut child = Command::new("curl")
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "The tracker answered with something that isn't JSON (check the site and key).".to_string())
}

/// Percent-encodes a query parameter.
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Escapes text for a JQL string literal.
fn jql_text(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The open issues `binding` points at, `search` narrowing them.
pub fn list(dir: &Path, binding: &Binding, vault_root: Option<&Path>, search: &str) -> Result<Vec<Issue>, String> {
    let search = search.trim();
    let secret = |name: &str| -> Result<String, String> {
        let root = vault_root.ok_or("No data folder for the vault.")?;
        korupsi_vault::Vault::open(root, VAULT_SCOPE).get(name)?.filter(|k| !k.is_empty()).ok_or_else(|| format!("Add the {} key under Issues → Connect first.", binding.provider.label()))
    };
    match binding.provider {
        Provider::GitHub => {
            let mut args = vec!["issue", "list", "--limit", "50", "--json", "number,title,state,url,assignees,labels,updatedAt"];
            if !binding.team.is_empty() {
                args.extend(["-R", binding.team.as_str()]);
            }
            if !search.is_empty() {
                args.extend(["--search", search]);
            }
            let v: Value = serde_json::from_str(&run("gh", dir, &args)?).map_err(|e| e.to_string())?;
            Ok(parse_github(&v))
        }
        Provider::GitLab => {
            let mut args = vec!["issue", "list", "--per-page", "50", "--output", "json"];
            if !binding.team.is_empty() {
                args.extend(["-R", binding.team.as_str()]);
            }
            if !search.is_empty() {
                args.extend(["--search", search]);
            }
            let v: Value = serde_json::from_str(&run("glab", dir, &args)?).map_err(|e| e.to_string())?;
            Ok(parse_gitlab(&v))
        }
        Provider::Linear => {
            let key = secret(LINEAR_KEY)?;
            let query = "query($team:String!,$q:String){issues(first:50,orderBy:updatedAt,filter:{team:{key:{eq:$team}},state:{type:{nin:[\"completed\",\"canceled\"]}},title:{containsIgnoreCase:$q}}){nodes{identifier title url updatedAt state{name} assignee{name} labels{nodes{name}}}}}";
            let body = json!({ "query": query, "variables": { "team": binding.team, "q": if search.is_empty() { Value::Null } else { json!(search) } } });
            let cfg = curl_config("https://api.linear.app/graphql", &[("Authorization", &key), ("Content-Type", "application/json")], None, Some(&body.to_string()));
            parse_linear(&curl(&cfg)?)
        }
        Provider::Jira => {
            if binding.site.is_empty() || binding.email.is_empty() {
                return Err("Set the Jira site and e-mail under Issues → Connect.".into());
            }
            let token = secret(JIRA_TOKEN)?;
            let mut jql = format!("project = \"{}\" AND statusCategory != Done", jql_text(&binding.team));
            if !search.is_empty() {
                jql.push_str(&format!(" AND text ~ \"{}\"", jql_text(search)));
            }
            jql.push_str(" ORDER BY updated DESC");
            let url = format!("{}/rest/api/3/search/jql?maxResults=50&fields=summary,status,assignee,labels,updated&jql={}", binding.site.trim_end_matches('/'), encode(&jql));
            let user = format!("{}:{token}", binding.email);
            let cfg = curl_config(&url, &[("Accept", "application/json")], Some(&user), None);
            parse_jira(&curl(&cfg)?, &binding.site)
        }
    }
}

/// Saves a tracker's API key (empty: forgets it).
pub fn set_key(vault_root: &Path, provider: Provider, key: &str) -> Result<(), String> {
    let name = match provider {
        Provider::Linear => LINEAR_KEY,
        Provider::Jira => JIRA_TOKEN,
        _ => return Err(format!("{} signs in through its CLI (`gh auth login` / `glab auth login`).", provider.label())),
    };
    let vault = korupsi_vault::Vault::open(vault_root, VAULT_SCOPE);
    if key.trim().is_empty() {
        vault.delete(name).map(|_| ()).map_err(String::from)
    } else {
        vault.set(name, key.trim()).map(|_| ()).map_err(String::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_tracker_reads_into_issues() {
        let gh = parse_github(&json!([{ "number": 3, "title": "Crash", "state": "OPEN", "url": "u", "assignees": [{ "login": "ana" }], "labels": [{ "name": "bug" }], "updatedAt": "2026-12-01T00:00:00Z" }]));
        assert_eq!((gh[0].key.as_str(), gh[0].assignee.as_str(), gh[0].updated.as_str()), ("#3", "ana", "2026-12-01"));
        assert_eq!(gh[0].labels, vec!["bug".to_string()]);
        let gl = parse_gitlab(&json!([{ "iid": 9, "title": "T", "state": "opened", "web_url": "w", "labels": ["x"] }]));
        assert_eq!((gl[0].key.as_str(), gl[0].url.as_str()), ("#9", "w"));
        let li = parse_linear(&json!({ "data": { "issues": { "nodes": [{ "identifier": "ENG-4", "title": "L", "url": "l", "state": { "name": "Todo" } }] } } })).unwrap();
        assert_eq!((li[0].key.as_str(), li[0].state.as_str()), ("ENG-4", "Todo"));
        assert!(parse_linear(&json!({ "errors": [{ "message": "bad key" }] })).unwrap_err().contains("bad key"));
        let ji = parse_jira(&json!({ "issues": [{ "key": "P-1", "fields": { "summary": "J", "status": { "name": "To Do" } } }] }), "https://a.atlassian.net/").unwrap();
        assert_eq!(ji[0].url, "https://a.atlassian.net/browse/P-1");
        assert!(ji[0].prompt().contains("P-1 — J"));
    }

    #[test]
    fn curl_configs_quote_values_and_queries_are_encoded() {
        let cfg = curl_config("https://x/y", &[("Authorization", "k\"ey")], Some("a@b:t"), Some("{\"q\":1}"));
        assert!(cfg.contains("header = \"Authorization: k\\\"ey\""), "{cfg}");
        assert!(cfg.contains("user = \"a@b:t\""));
        assert!(cfg.contains("data = \"{\\\"q\\\":1}\""));
        assert_eq!(encode("a b=\"c\""), "a%20b%3D%22c%22");
        assert_eq!(jql_text("say \"hi\""), "say \\\"hi\\\"");
    }

    #[test]
    fn a_binding_is_saved_per_project() {
        let dir = std::env::temp_dir().join(format!("makelar-issues-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load_binding(&dir, "/ws"), Binding::default());
        let b = Binding { provider: Provider::Jira, team: "PROJ".into(), site: "https://a.atlassian.net/".into(), email: "me@a".into() };
        save_binding(&dir, "/ws", &b).unwrap();
        let back = load_binding(&dir, "/ws");
        assert_eq!((back.provider, back.site.as_str()), (Provider::Jira, "https://a.atlassian.net"));
        assert_eq!(load_binding(&dir, "/other").provider, Provider::GitHub);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
