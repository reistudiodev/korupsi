//! Each engine's plan limits, asked of the service it signs in to, as
//! Claude Code's and Antigravity's are shown (Plan & Usage): Codex from
//! ChatGPT, Copilot from GitHub, Gemini CLI from Code Assist, and the
//! balance of API keys on OpenRouter, DeepSeek and Moonshot. Only the
//! engines set up on this machine are asked, all at once; a sign-in that
//! has expired is left for its own CLI to refresh.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

/// One engine's plan and what's left of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineLimits {
    pub engine: String,
    pub plan: Option<String>,
    pub lines: Vec<Line>,
    /// Why there's nothing to show, or where the numbers come from.
    pub note: Option<String>,
}

/// A limit (`used` = percent used, drawn as a meter) or a balance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    pub title: String,
    pub used: Option<u8>,
    pub badge: String,
    pub detail: String,
}

impl Line {
    fn meter(title: &str, used: f64, detail: String) -> Line {
        let used = used.round().clamp(0.0, 100.0) as u8;
        Line { title: title.into(), used: Some(used), badge: format!("{used}% used"), detail }
    }
}

impl EngineLimits {
    fn new(engine: &str) -> EngineLimits {
        EngineLimits { engine: engine.into(), ..Default::default() }
    }

    fn failed(engine: &str, note: impl Into<String>) -> EngineLimits {
        EngineLimits { note: Some(note.into()), ..EngineLimits::new(engine) }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "engine": self.engine,
            "plan": self.plan,
            "note": self.note,
            "lines": self.lines.iter().map(|l| json!({ "title": l.title, "used": l.used, "badge": l.badge, "detail": l.detail })).collect::<Vec<_>>(),
        })
    }
}

/// Asks every engine set up here, each on its own thread, then pools them
/// with any sibling account/machine snapshots in `~/.korupsi/quota-pool.json`.
pub fn fetch_all(makelar_data: Option<PathBuf>, workspace: Option<String>) -> Vec<EngineLimits> {
    let jobs: Vec<Box<dyn FnOnce() -> Vec<EngineLimits> + Send>> = vec![
        Box::new(|| codex().into_iter().collect()),
        Box::new(|| copilot().into_iter().collect()),
        Box::new(|| gemini().into_iter().collect()),
        Box::new(|| grok().into_iter().collect()),
        Box::new(move || api_balances(makelar_data.as_deref(), workspace.as_deref())),
    ];
    let handles: Vec<_> = jobs.into_iter().map(std::thread::spawn).collect();
    let local: Vec<EngineLimits> = handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect();
    pool_limits(&local, &pool_path(), &local_machine_name(), now())
}

fn pool_path() -> PathBuf {
    home().join(".korupsi").join("quota-pool.json")
}

fn local_machine_name() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "this-machine".into())
}

/// Records this machine's limits into `pool_file` and pools any fresh (< 24h)
/// entries from other accounts/machines per engine.
pub fn pool_limits(local: &[EngineLimits], pool_file: &Path, machine: &str, now_secs: u64) -> Vec<EngineLimits> {
    let mut store: Value = read_json(pool_file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    if let Some(map) = store.as_object_mut() {
        let snap: Vec<Value> = local.iter().map(|e| e.to_json()).collect();
        map.insert(machine.to_string(), json!({ "updatedAt": now_secs, "engines": snap }));
        if let Some(parent) = pool_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(pool_file, serde_json::to_string_pretty(&store).unwrap_or_default());
    }
    // Collect fresh remote entries from other machines/accounts (< 24h old).
    let mut remote_by_engine: std::collections::BTreeMap<String, Vec<(String, EngineLimits)>> = Default::default();
    if let Some(map) = store.as_object() {
        for (peer, entry) in map {
            if peer == machine {
                continue;
            }
            let updated = entry["updatedAt"].as_u64().unwrap_or(0);
            if now_secs.saturating_sub(updated) > 86_400 {
                continue;
            }
            for ev in entry["engines"].as_array().into_iter().flatten() {
                if let Some(el) = EngineLimits::from_json(ev) {
                    remote_by_engine.entry(el.engine.clone()).or_default().push((peer.clone(), el));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for e in local {
        seen.insert(e.engine.clone());
        if let Some(peers) = remote_by_engine.remove(&e.engine) {
            out.push(merge_pooled(e, &peers));
        } else {
            out.push(e.clone());
        }
    }
    // Engines only present on another linked machine/account still appear.
    for (engine, peers) in remote_by_engine {
        if !seen.contains(&engine) {
            if let Some((peer, first)) = peers.first() {
                let mut e = first.clone();
                e.note = Some(format!("From {peer} (pooled)"));
                out.push(e);
            }
        }
    }
    out
}

fn merge_pooled(local: &EngineLimits, peers: &[(String, EngineLimits)]) -> EngineLimits {
    let mut merged = local.clone();
    let count = 1 + peers.len();
    for line in &mut merged.lines {
        if let Some(local_used) = line.used {
            let mut sum = u32::from(local_used);
            let mut n = 1u32;
            for (_, pe) in peers {
                if let Some(pl) = pe.lines.iter().find(|l| l.title == line.title).and_then(|l| l.used) {
                    sum += u32::from(pl);
                    n += 1;
                }
            }
            if n > 1 {
                let avg = (sum / n).min(100) as u8;
                line.used = Some(avg);
                line.badge = format!("{avg}% pooled ({n})");
            }
        }
    }
    let peer_names: Vec<&str> = peers.iter().map(|(p, _)| p.as_str()).collect();
    let extra = format!("Pooled across {count} machines/accounts (+{})", peer_names.join(", "));
    merged.note = Some(match merged.note.take() {
        Some(n) => format!("{n} · {extra}"),
        None => extra,
    });
    merged
}

impl EngineLimits {
    pub fn from_json(v: &Value) -> Option<EngineLimits> {
        let engine = v["engine"].as_str()?.to_string();
        let plan = v["plan"].as_str().map(str::to_string);
        let note = v["note"].as_str().map(str::to_string);
        let lines = v["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| {
                Some(Line {
                    title: l["title"].as_str()?.to_string(),
                    used: l["used"].as_u64().map(|u| u.min(100) as u8),
                    badge: l["badge"].as_str().unwrap_or("").to_string(),
                    detail: l["detail"].as_str().unwrap_or("").to_string(),
                })
            })
            .collect();
        Some(EngineLimits { engine, plan, lines, note })
    }
}

// ── Grok (xAI) ───────────────────────────────────────────────────────────

/// xAI API key status / quota for Grok CLI (`XAI_API_KEY` or `~/.grok/user-settings.json`).
fn grok() -> Option<EngineLimits> {
    let key = std::env::var("XAI_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .or_else(|| {
            read_json(&home().join(".grok/user-settings.json"))
                .and_then(|v| v["apiKey"].as_str().map(str::to_string))
                .filter(|k| !k.trim().is_empty())
        })?;
    let auth = format!("Bearer {}", key.trim());
    Some(match request("https://api.x.ai/v1/api-key", &[("Authorization", &auth), ("Accept", "application/json")], None) {
        Ok((200, v)) => parse_grok(&v),
        Ok((401 | 403, _)) => EngineLimits::failed("Grok", "xAI refused the API key."),
        Ok((code, _)) => EngineLimits::failed("Grok", format!("xAI answered {code}.")),
        Err(e) => EngineLimits::failed("Grok", e),
    })
}

pub fn parse_grok(v: &Value) -> EngineLimits {
    let mut e = EngineLimits::new("Grok");
    e.plan = v["name"].as_str().filter(|s| !s.is_empty()).map(|n| format!("xAI · {n}"));
    let blocked = v["api_key_blocked"].as_bool() == Some(true)
        || v["team_blocked"].as_bool() == Some(true)
        || v["api_key_disabled"].as_bool() == Some(true);
    let status = if blocked { "Blocked / Disabled" } else { "Active" };
    e.lines.push(Line {
        title: "API Key".into(),
        used: None,
        badge: status.into(),
        detail: if let Some(acls) = v["acls"].as_array() {
            format!("{} permissions", acls.len())
        } else {
            String::new()
        },
    });
    if blocked {
        e.note = Some("This xAI key or team is blocked; check console.x.ai.".into());
    }
    e
}

fn home() -> PathBuf {
    korupsi_plugin_sdk::home_dir().unwrap_or_default()
}

fn now() -> u64 {
    crate::session_meta::now()
}

fn resets(epoch: Option<u64>, iso: Option<&str>) -> String {
    crate::claude::format_reset_time(iso, epoch)
}

/// A GET (or a POST of `body`) through curl, secrets on its stdin: the
/// status and the JSON answer.
fn request(url: &str, headers: &[(&str, &str)], body: Option<&str>) -> Result<(u16, Value), String> {
    let mut cfg = crate::issues::curl_config(url, headers, None, body);
    cfg.push_str("max-time = 12\nwrite-out = \"\\n%{http_code}\"\n");
    let mut child = Command::new("curl")
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cfg.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", &text));
    let code: u16 = code.trim().parse().unwrap_or(0);
    if code == 0 {
        return Err("Couldn't reach the service.".into());
    }
    Ok((code, serde_json::from_str(body).unwrap_or(Value::Null)))
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ── Codex ────────────────────────────────────────────────────────────────

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"))
}

/// ChatGPT's usage for the Codex sign-in (what Codex's `/status` shows);
/// what its last turn reported when that can't be had.
fn codex() -> Option<EngineLimits> {
    let auth = read_json(&codex_home().join("auth.json"))?;
    let tokens = &auth["tokens"];
    let Some(token) = tokens["access_token"].as_str().filter(|t| !t.is_empty()) else {
        // An API key: billed per token, no plan limits.
        return None;
    };
    let mut headers = vec![("Authorization", format!("Bearer {token}")), ("User-Agent", "codex_cli_rs".to_string())];
    if let Some(account) = tokens["account_id"].as_str() {
        headers.push(("ChatGPT-Account-Id", account.to_string()));
    }
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    match request("https://chatgpt.com/backend-api/wham/usage", &headers, None) {
        Ok((200, v)) => Some(parse_codex(&v, now())),
        Ok((401 | 403, _)) => Some(codex_last_seen("Codex's sign-in has expired: open Codex once to renew it.")),
        Ok((code, _)) => Some(codex_last_seen(&format!("ChatGPT answered {code}."))),
        Err(e) => Some(codex_last_seen(&e)),
    }
}

fn codex_last_seen(why: &str) -> EngineLimits {
    let limits = crate::meter::codex_limits();
    if limits.is_empty() {
        return EngineLimits::failed("Codex", why);
    }
    let mut e = EngineLimits::new("Codex");
    for l in limits {
        let detail = if l.resets_at > 0 { resets(Some(l.resets_at), None) } else { String::new() };
        e.lines.push(Line::meter(&window_title(&l.name), 100.0 - f64::from(l.left), detail));
    }
    e.note = Some(format!("As Codex last saw it ({})", why.trim_end_matches('.')));
    e
}

fn window_title(name: &str) -> String {
    match name {
        "5 hours" => "5-Hour Limit".into(),
        "week" => "Weekly Limit".into(),
        other => format!("{} Limit", title_case(other)),
    }
}

/// `{plan_type, rate_limit: {primary_window, secondary_window}, credits}`.
pub fn parse_codex(v: &Value, now: u64) -> EngineLimits {
    let mut e = EngineLimits::new("Codex");
    e.plan = v["plan_type"].as_str().filter(|p| !p.is_empty()).map(|p| format!("ChatGPT {}", title_case(p)));
    for key in ["primary_window", "secondary_window"] {
        let w = &v["rate_limit"][key];
        let Some(used) = w["used_percent"].as_f64() else { continue };
        let secs = w["limit_window_seconds"].as_u64().unwrap_or(0);
        let at = w["reset_at"].as_u64().or_else(|| w["reset_after_seconds"].as_u64().map(|s| now + s));
        let name = match secs / 60 {
            300 => "5 hours".to_string(),
            10_080 => "week".to_string(),
            m if m >= 60 * 24 && m % (60 * 24) == 0 => format!("{} days", m / (60 * 24)),
            m if m >= 60 => format!("{} hours", m / 60),
            m => format!("{m} minutes"),
        };
        let used = if at.is_some_and(|at| at <= now) { 0.0 } else { used };
        e.lines.push(Line::meter(&window_title(&name), used, resets(at, None)));
    }
    let credits = &v["credits"];
    if credits["unlimited"].as_bool() == Some(true) {
        e.lines.push(Line { title: "Credits".into(), badge: "Unlimited".into(), ..Default::default() });
    } else if credits["has_credits"].as_bool() == Some(true) {
        let balance = credits["balance"].as_str().map(str::to_string).or_else(|| credits["balance"].as_f64().map(|b| format!("{b}")));
        if let Some(b) = balance {
            e.lines.push(Line { title: "Credits".into(), badge: b, ..Default::default() });
        }
    }
    if e.lines.is_empty() {
        e.note = Some("ChatGPT reported no limits for this plan.".into());
    }
    e
}

// ── GitHub Copilot ───────────────────────────────────────────────────────

/// GitHub's Copilot quota for the account Copilot CLI signed in with.
fn copilot() -> Option<EngineLimits> {
    let config = home().join(".copilot/config.json");
    let token = copilot_token(&config)?;
    let headers = [("Authorization", format!("token {token}")), ("Accept", "application/json".into()), ("User-Agent", "Korupsi".into())];
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    Some(match request("https://api.github.com/copilot_internal/user", &headers, None) {
        Ok((200, v)) => parse_copilot(&v),
        Ok((401, _)) => EngineLimits::failed("Copilot", "Copilot's sign-in has expired: run `copilot` and /login."),
        Ok((code, _)) => EngineLimits::failed("Copilot", format!("GitHub answered {code}.")),
        Err(e) => EngineLimits::failed("Copilot", e),
    })
}

/// The token Copilot CLI uses: the environment's, then the keychain item
/// it saved at sign-in, then `gh`'s.
fn copilot_token(config: &Path) -> Option<String> {
    for var in ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"] {
        if let Some(t) = std::env::var(var).ok().filter(|t| !t.trim().is_empty()) {
            return Some(t.trim().to_string());
        }
    }
    // config.json starts with `//` comments.
    let text = std::fs::read_to_string(config).ok()?;
    let json: String = text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let v: Value = serde_json::from_str(&json).ok()?;
    let user = &v["lastLoggedInUser"];
    let (host, login) = (user["host"].as_str()?, user["login"].as_str()?);
    let run = |cmd: &mut Command| -> Option<String> {
        let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !t.is_empty()).then_some(t)
    };
    if cfg!(target_os = "macos") {
        if let Some(t) = run(Command::new("security").args(["find-generic-password", "-s", "copilot-cli", "-a", &format!("{host}:{login}"), "-w"])) {
            return Some(t);
        }
    }
    korupsi_plugin_sdk::exe::find_in_path("gh", None).and_then(|gh| run(Command::new(gh).args(["auth", "token", "--hostname", host.trim_start_matches("https://")])))
}

/// `{copilot_plan, quota_reset_date, quota_snapshots: {premium_interactions, chat, completions}}`.
pub fn parse_copilot(v: &Value) -> EngineLimits {
    let mut e = EngineLimits::new("Copilot");
    e.plan = v["copilot_plan"].as_str().map(|p| format!("Copilot {}", title_case(p)));
    let reset = v["quota_reset_date"].as_str().map(|d| format!("resets {d}")).unwrap_or_default();
    for (key, title) in [("premium_interactions", "Premium Requests"), ("chat", "Chat"), ("completions", "Completions")] {
        let q = &v["quota_snapshots"][key];
        if !q.is_object() {
            continue;
        }
        if q["unlimited"].as_bool() == Some(true) {
            if key == "premium_interactions" {
                e.lines.push(Line { title: title.into(), badge: "Unlimited".into(), ..Default::default() });
            }
            continue;
        }
        let Some(left) = q["percent_remaining"].as_f64() else { continue };
        let detail = match (q["remaining"].as_f64(), q["entitlement"].as_f64()) {
            (Some(r), Some(t)) if t > 0.0 => format!("{r:.0} of {t:.0} left · {reset}"),
            _ => reset.clone(),
        };
        e.lines.push(Line::meter(title, 100.0 - left, detail));
    }
    if e.lines.is_empty() {
        e.note = Some("GitHub reported no Copilot limits for this account.".into());
    }
    e
}

// ── Gemini CLI ───────────────────────────────────────────────────────────

const CODE_ASSIST: &str = "https://cloudcode-pa.googleapis.com/v1internal";

/// Code Assist's quota for the Google account Gemini CLI signed in with.
fn gemini() -> Option<EngineLimits> {
    let creds = read_json(&home().join(".gemini/oauth_creds.json"))?;
    let token = creds["access_token"].as_str().filter(|t| !t.is_empty())?;
    if creds["expiry_date"].as_u64().is_some_and(|ms| ms / 1000 <= now()) {
        return Some(EngineLimits::failed("Gemini CLI", "Gemini CLI's sign-in has expired: open Gemini CLI once to renew it."));
    }
    let auth = format!("Bearer {token}");
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let meta = json!({ "metadata": { "ideType": "IDE_UNSPECIFIED", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" } });
    let (code, assist) = match request(&format!("{CODE_ASSIST}:loadCodeAssist"), &headers, Some(&meta.to_string())) {
        Ok(r) => r,
        Err(e) => return Some(EngineLimits::failed("Gemini CLI", e)),
    };
    if code != 200 {
        return Some(EngineLimits::failed("Gemini CLI", format!("Google answered {code}.")));
    }
    let project = std::env::var("GOOGLE_CLOUD_PROJECT").ok().or_else(|| assist["cloudaicompanionProject"].as_str().map(str::to_string));
    let body = json!({ "project": project }).to_string();
    let mut e = match request(&format!("{CODE_ASSIST}:retrieveUserQuota"), &headers, Some(&body)) {
        Ok((200, v)) => parse_gemini(&v),
        Ok((code, _)) => EngineLimits::failed("Gemini CLI", format!("Google answered {code}.")),
        Err(err) => EngineLimits::failed("Gemini CLI", err),
    };
    e.plan = assist["currentTier"]["name"].as_str().map(str::to_string);
    Some(e)
}

/// `{buckets: [{modelId, tokenType, remainingFraction, resetTime}]}`.
pub fn parse_gemini(v: &Value) -> EngineLimits {
    let mut e = EngineLimits::new("Gemini CLI");
    for b in v["buckets"].as_array().into_iter().flatten() {
        let Some(left) = b["remainingFraction"].as_f64() else { continue };
        let model = b["modelId"].as_str().unwrap_or("All models");
        let title = match b["tokenType"].as_str() {
            Some(t) if t != "REQUESTS" => format!("{model} ({})", t.to_lowercase()),
            _ => model.to_string(),
        };
        e.lines.push(Line::meter(&title, (1.0 - left) * 100.0, resets(None, b["resetTime"].as_str())));
    }
    if e.lines.is_empty() {
        e.note = Some("Google reported no quota for this account.".into());
    }
    e
}

// ── API keys ─────────────────────────────────────────────────────────────

/// The balance or spending limit of each saved connection whose provider
/// reports one.
fn api_balances(makelar_data: Option<&Path>, workspace: Option<&str>) -> Vec<EngineLimits> {
    let Some(dir) = makelar_data else { return Vec::new() };
    let settings = agent_backends::settings::Settings::load(Some(dir), workspace);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for conn in &settings.connections {
        let Some(provider) = balance_provider(&conn.base_url) else { continue };
        let key = conn.api_key.clone().filter(|k| !k.trim().is_empty()).or_else(|| agent_backends::keychain::get(&format!("conn:{}", conn.name.trim())));
        let Some(key) = key else { continue };
        if !seen.insert(key.clone()) {
            continue;
        }
        let name = format!("API · {}", conn.name);
        out.push(match balance(provider, &key) {
            Ok(v) => parse_balance(provider, &name, &v),
            Err(e) => EngineLimits::failed(&name, e),
        });
    }
    out
}

fn balance_provider(base_url: &str) -> Option<&'static str> {
    let host = base_url.split("://").nth(1).unwrap_or(base_url).split('/').next().unwrap_or("");
    match host {
        "openrouter.ai" => Some("openrouter"),
        "api.deepseek.com" => Some("deepseek"),
        "api.moonshot.ai" | "api.moonshot.cn" => Some(if host.ends_with(".cn") { "moonshot.cn" } else { "moonshot" }),
        _ => None,
    }
}

fn balance(provider: &str, key: &str) -> Result<Value, String> {
    let url = match provider {
        "openrouter" => "https://openrouter.ai/api/v1/key",
        "deepseek" => "https://api.deepseek.com/user/balance",
        "moonshot.cn" => "https://api.moonshot.cn/v1/users/me/balance",
        _ => "https://api.moonshot.ai/v1/users/me/balance",
    };
    let auth = format!("Bearer {key}");
    match request(url, &[("Authorization", &auth), ("Accept", "application/json")], None)? {
        (200, v) => Ok(v),
        (401 | 403, _) => Err("The key was refused.".into()),
        (code, _) => Err(format!("The provider answered {code}.")),
    }
}

pub fn parse_balance(provider: &str, name: &str, v: &Value) -> EngineLimits {
    let mut e = EngineLimits::new(name);
    match provider {
        "openrouter" => {
            let d = &v["data"];
            let usage = d["usage"].as_f64().unwrap_or(0.0);
            match d["limit"].as_f64().filter(|l| *l > 0.0) {
                Some(limit) => e.lines.push(Line::meter("Key Limit", usage / limit * 100.0, format!("${usage:.2} of ${limit:.2}"))),
                None => e.lines.push(Line { title: "Spent".into(), badge: format!("${usage:.2}"), detail: "No limit on this key".into(), ..Default::default() }),
            }
            if d["is_free_tier"].as_bool() == Some(true) {
                e.plan = Some("Free tier".into());
            }
        }
        "deepseek" => {
            for b in v["balance_infos"].as_array().into_iter().flatten() {
                let cur = b["currency"].as_str().unwrap_or("");
                let total = b["total_balance"].as_str().unwrap_or("0");
                e.lines.push(Line { title: "Balance".into(), badge: format!("{total} {cur}"), ..Default::default() });
            }
            if v["is_available"].as_bool() == Some(false) {
                e.note = Some("Out of balance: top up to keep using this key.".into());
            }
        }
        _ => {
            if let Some(b) = v["data"]["available_balance"].as_f64() {
                let cur = if provider == "moonshot.cn" { "CNY" } else { "USD" };
                e.lines.push(Line { title: "Balance".into(), badge: format!("{b:.2} {cur}"), ..Default::default() });
            }
        }
    }
    if e.lines.is_empty() && e.note.is_none() {
        e.note = Some("The provider reported no balance.".into());
    }
    e
}

/// Antigravity's quota as `agy` reported it (Settings ▸ Antigravity).
pub fn from_agy(usage: &Result<antigravity::usage::Usage, String>) -> EngineLimits {
    match usage {
        Err(e) => EngineLimits::failed("Antigravity", e.clone()),
        Ok(u) => {
            let mut e = EngineLimits::new("Antigravity");
            let now = antigravity::usage::now();
            for l in &u.limits {
                e.lines.push(Line::meter(&format!("{} · {}", l.group, l.title), 100.0 - f64::from(l.remaining_pct), l.description(now)));
            }
            if let Some(c) = &u.credits {
                e.lines.push(Line { title: "AI Credits".into(), badge: c.clone(), ..Default::default() });
            }
            e
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_chatgpts_codex_usage() {
        let now = now();
        let v = json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": { "used_percent": 21, "limit_window_seconds": 18000, "reset_after_seconds": 600 },
                "secondary_window": { "used_percent": 40, "limit_window_seconds": 604800, "reset_at": now - 1 }
            },
            "credits": { "has_credits": true, "unlimited": false, "balance": "12.5" }
        });
        let e = parse_codex(&v, now);
        assert_eq!(e.plan.as_deref(), Some("ChatGPT Plus"));
        let got: Vec<(&str, Option<u8>)> = e.lines.iter().map(|l| (l.title.as_str(), l.used)).collect();
        assert_eq!(got, [("5-Hour Limit", Some(21)), ("Weekly Limit", Some(0)), ("Credits", None)], "a window past its reset is whole");
        assert!(e.lines[0].detail.starts_with("resets in"));
    }

    #[test]
    fn reads_githubs_copilot_quota() {
        let v = json!({
            "copilot_plan": "individual",
            "quota_reset_date": "2027-01-01",
            "quota_snapshots": {
                "premium_interactions": { "entitlement": 300, "remaining": 225, "percent_remaining": 75.0, "unlimited": false },
                "chat": { "unlimited": true },
                "completions": { "unlimited": true }
            }
        });
        let e = parse_copilot(&v);
        assert_eq!(e.plan.as_deref(), Some("Copilot Individual"));
        assert_eq!(e.lines.len(), 1, "unlimited chat and completions aren't limits");
        assert_eq!(e.lines[0].used, Some(25));
        assert_eq!(e.lines[0].detail, "225 of 300 left · resets 2027-01-01");
    }

    #[test]
    fn reads_code_assists_quota() {
        let v = json!({ "buckets": [
            { "modelId": "gemini-2.5-pro", "tokenType": "REQUESTS", "remainingFraction": 0.9, "resetTime": "2099-01-01T00:00:00Z" },
            { "modelId": "gemini-2.5-flash", "remainingFraction": 1.0 }
        ]});
        let e = parse_gemini(&v);
        let got: Vec<(&str, Option<u8>)> = e.lines.iter().map(|l| (l.title.as_str(), l.used)).collect();
        assert_eq!(got, [("gemini-2.5-pro", Some(10)), ("gemini-2.5-flash", Some(0))]);
        assert!(parse_gemini(&json!({})).note.is_some());
    }

    #[test]
    fn reads_api_balances() {
        let or = parse_balance("openrouter", "API · OR", &json!({ "data": { "usage": 2.5, "limit": 10.0 } }));
        assert_eq!(or.lines[0].used, Some(25));
        let unlimited = parse_balance("openrouter", "API · OR", &json!({ "data": { "usage": 2.5, "limit": null } }));
        assert_eq!(unlimited.lines[0].badge, "$2.50");
        let ds = parse_balance("deepseek", "API · DS", &json!({ "is_available": true, "balance_infos": [{ "currency": "USD", "total_balance": "4.20" }] }));
        assert_eq!(ds.lines[0].badge, "4.20 USD");
        let kimi = parse_balance("moonshot", "API · Kimi", &json!({ "data": { "available_balance": 7.0 } }));
        assert_eq!(kimi.lines[0].badge, "7.00 USD");
        assert_eq!(balance_provider("https://openrouter.ai/api/v1"), Some("openrouter"));
        assert_eq!(balance_provider("https://api.moonshot.cn/v1"), Some("moonshot.cn"));
        assert_eq!(balance_provider("http://localhost:11434/v1"), None);
    }

    #[test]
    fn reads_grok_status_and_pools_across_machines() {
        let g = parse_grok(&json!({ "name": "Dev Key", "api_key_blocked": false, "acls": ["a", "b"] }));
        assert_eq!(g.plan.as_deref(), Some("xAI · Dev Key"));
        assert_eq!(g.lines[0].badge, "Active");

        let dir = std::env::temp_dir().join(format!("korupsi-pool-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("quota-pool.json");
        let now_s = 10_000;
        let peer_codex = EngineLimits {
            engine: "Codex".into(),
            plan: Some("ChatGPT Plus".into()),
            lines: vec![Line::meter("5-Hour Limit", 60.0, String::new())],
            note: None,
        };
        let _ = pool_limits(&[peer_codex], &file, "mac-studio", now_s - 60);
        let local_codex = EngineLimits {
            engine: "Codex".into(),
            plan: Some("ChatGPT Plus".into()),
            lines: vec![Line::meter("5-Hour Limit", 20.0, String::new())],
            note: None,
        };
        let pooled = pool_limits(&[local_codex], &file, "macbook", now_s);
        assert_eq!(pooled.len(), 1);
        assert_eq!(pooled[0].lines[0].used, Some(40), "average of 20% and 60%");
        assert!(pooled[0].lines[0].badge.contains("pooled (2)"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
