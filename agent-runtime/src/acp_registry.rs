//! The official ACP Registry: the agents listed at
//! `cdn.agentclientprotocol.com`, installed here on request. A binary agent
//! is downloaded, checked against the registry's SHA-256 and unpacked
//! under `<data root>/tools/<id>/<version>/`; an npx or uvx agent runs
//! through `npx -y` / `uvx` with the exact version the registry names.
//! Installed agents join the ACP engines (`acp::register`).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const REGISTRY_URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// An agent as the registry lists it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub authors: Vec<String>,
    pub license: Option<String>,
    pub repository: Option<String>,
    pub website: Option<String>,
    /// Platform ("darwin-aarch64", …) → its download.
    pub binary: Vec<(String, BinaryTarget)>,
    pub npx: Option<Package>,
    pub uvx: Option<Package>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BinaryTarget {
    pub archive: String,
    /// The program inside the archive, relative to where it unpacks.
    pub cmd: String,
    pub sha256: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Package {
    /// `name@1.2.3` (uvx also `name==1.2.3`).
    pub package: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// How an agent gets onto this computer.
#[derive(Debug, Clone, PartialEq)]
pub enum Method<'a> {
    Binary(&'a BinaryTarget),
    Npx(&'a Package),
    Uvx(&'a Package),
}

impl Method<'_> {
    pub fn label(&self) -> &'static str {
        match self {
            Method::Binary(_) => "binary",
            Method::Npx(_) => "npx",
            Method::Uvx(_) => "uvx",
        }
    }
}

/// An agent installed from the registry: how to start it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// "binary", "npx" or "uvx".
    pub distribution: String,
    /// The program: a full path (binary) or a command found on PATH.
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// The binary's checksum was checked (false: the registry gave none).
    #[serde(default)]
    pub verified: bool,
}

/// The registry's agents that are well formed; the rest are left out.
pub fn parse(json: &str) -> Result<Vec<Agent>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("The ACP Registry's list isn't readable: {e}"))?;
    let agents = v["agents"].as_array().ok_or("The ACP Registry's list has no agents.")?;
    Ok(agents.iter().take(512).filter_map(parse_agent).collect())
}

fn parse_agent(v: &Value) -> Option<Agent> {
    let text = |k: &str, max: usize| v[k].as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= max).map(str::to_owned);
    let url = |k: &str| v[k].as_str().filter(|u| https(u)).map(str::to_owned);
    let id = text("id", 128).filter(|id| valid_id(id))?;
    let dist = &v["distribution"];
    let binary = dist["binary"]
        .as_object()
        .map(|targets| {
            targets
                .iter()
                .filter_map(|(platform, t)| {
                    let archive = t["archive"].as_str().filter(|u| https(u))?.to_owned();
                    let cmd = t["cmd"].as_str().filter(|c| safe_relative(c).is_some())?.to_owned();
                    let sha256 = match t.get("sha256") {
                        None | Some(Value::Null) => None,
                        Some(s) => Some(s.as_str().filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))?.to_ascii_lowercase()),
                    };
                    Some((platform.clone(), BinaryTarget { archive, cmd, sha256, args: strings(&t["args"]), env: env(&t["env"]) }))
                })
                .collect()
        })
        .unwrap_or_default();
    let package = |p: &Value, uvx: bool| {
        let package = p["package"].as_str().filter(|s| exact_package(s, uvx))?.to_owned();
        Some(Package { package, args: strings(&p["args"]), env: env(&p["env"]) })
    };
    let agent = Agent {
        name: text("name", 160).unwrap_or_else(|| id.clone()),
        version: text("version", 128)?,
        description: v["description"].as_str().unwrap_or_default().chars().take(1024).collect(),
        authors: strings(&v["authors"]).into_iter().take(16).collect(),
        license: text("license", 128),
        repository: url("repository"),
        website: url("website"),
        binary,
        npx: package(&dist["npx"], false),
        uvx: package(&dist["uvx"], true),
        id,
    };
    (!agent.binary.is_empty() || agent.npx.is_some() || agent.uvx.is_some()).then_some(agent)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).take(64).collect()
}

fn env(v: &Value) -> Vec<(String, String)> {
    v.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect()
}

fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// An https address without a user or password in it.
fn https(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty() && !host.contains('@') && url.len() <= 2048
}

/// `name@1.2.3` (and `name==1.2.3` for uvx): an exact version, so what
/// runs is what the registry lists.
fn exact_package(spec: &str, uvx: bool) -> bool {
    let (name, version) = match (spec.rfind('@'), uvx.then(|| spec.find("==")).flatten()) {
        (_, Some(at)) => (&spec[..at], &spec[at + 2..]),
        (Some(at), _) if at > 0 => (&spec[..at], &spec[at + 1..]),
        _ => return false,
    };
    let version = version.strip_prefix('v').unwrap_or(version);
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let numbers: Vec<&str> = core.split('.').collect();
    !name.is_empty() && !name.contains(char::is_whitespace) && spec.len() <= 256 && numbers.len() == 3 && numbers.iter().all(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// `cmd` as path parts inside the install folder; None when it would
/// leave it (absolute, a drive, `..`).
fn safe_relative(cmd: &str) -> Option<Vec<String>> {
    let normalized = cmd.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    let parts: Vec<String> = normalized.split('/').filter(|p| !p.is_empty()).map(str::to_owned).collect();
    let drive = normalized.len() >= 2 && normalized.as_bytes()[1] == b':';
    (!parts.is_empty() && !normalized.starts_with('/') && !drive && !parts.iter().any(|p| p == "." || p == "..")).then_some(parts)
}

/// This computer as the registry names platforms.
pub fn platform() -> Option<&'static str> {
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64"
    } else {
        return None;
    };
    Some(match (std::env::consts::OS, arch) {
        ("macos", "aarch64") => "darwin-aarch64",
        ("macos", _) => "darwin-x86_64",
        ("linux", "aarch64") if cfg!(target_env = "musl") => "linux-aarch64-musl",
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", _) if cfg!(target_env = "musl") => "linux-x86_64-musl",
        ("linux", _) => "linux-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        ("windows", _) => "windows-x86_64",
        _ => return None,
    })
}

/// How `agent` installs on `platform`: its binary for it (Windows on ARM
/// also takes the x86-64 one), else npx, else uvx.
pub fn method<'a>(agent: &'a Agent, platform: Option<&str>) -> Option<Method<'a>> {
    let candidates: Vec<&str> = match platform {
        Some("windows-aarch64") => vec!["windows-aarch64", "windows-x86_64"],
        Some(p) => vec![p],
        None => Vec::new(),
    };
    candidates
        .iter()
        .find_map(|p| agent.binary.iter().find(|(name, _)| name == p).map(|(_, t)| Method::Binary(t)))
        .or_else(|| agent.npx.as_ref().map(Method::Npx))
        .or_else(|| agent.uvx.as_ref().map(Method::Uvx))
}

/// The agents matching `query`, best first (all of them by name when it's
/// empty): the id or name exactly, then starting with it, then its words.
pub fn search<'a>(agents: &'a [Agent], query: &str) -> Vec<&'a Agent> {
    let query = query.trim().to_lowercase();
    let rank = |a: &Agent| -> Option<u8> {
        if query.is_empty() {
            return Some(100);
        }
        let (id, name) = (a.id.to_lowercase(), a.name.to_lowercase());
        let authors = a.authors.join(" ").to_lowercase();
        let all = format!("{id} {name} {authors} {}", a.description.to_lowercase());
        let terms: Vec<&str> = query.split_whitespace().collect();
        let tokens: Vec<String> = format!("{id} {name}").split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_owned).collect();
        if id == query || name == query {
            Some(0)
        } else if id.starts_with(&query) || name.starts_with(&query) {
            Some(10)
        } else if terms.iter().all(|t| tokens.iter().any(|tok| tok.starts_with(t))) {
            Some(20)
        } else if terms.iter().all(|t| id.contains(t) || name.contains(t)) {
            Some(30)
        } else if terms.iter().all(|t| authors.contains(t)) {
            Some(40)
        } else if terms.iter().all(|t| all.contains(t)) {
            Some(50)
        } else {
            None
        }
    };
    let mut found: Vec<(u8, &Agent)> = agents.iter().filter_map(|a| Some((rank(a)?, a))).collect();
    found.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    found.into_iter().map(|(_, a)| a).collect()
}

/// Where agents are installed: `<data root>/tools`.
pub fn tools_dir() -> Option<PathBuf> {
    korupsi_plugin_sdk::dirs::data_root().map(|d| d.join("tools"))
}

fn cache_file() -> Option<PathBuf> {
    korupsi_plugin_sdk::dirs::cache_root().map(|d| d.join("acp-registry").join("registry.json"))
}

/// The registry's list as last downloaded.
pub fn cached() -> Option<Vec<Agent>> {
    parse(&std::fs::read_to_string(cache_file()?).ok()?).ok()
}

/// The registry's list, downloaded now (and kept); the one kept last time
/// when the download fails.
pub fn fetch() -> Result<Vec<Agent>, String> {
    let downloaded = download_text(REGISTRY_URL).and_then(|text| parse(&text).map(|agents| (text, agents)));
    match downloaded {
        Ok((text, agents)) => {
            if let Some(file) = cache_file() {
                let _ = std::fs::create_dir_all(file.parent().unwrap_or(Path::new(".")));
                let _ = std::fs::write(file, text);
            }
            Ok(agents)
        }
        Err(e) => cached().filter(|a| !a.is_empty()).ok_or(e),
    }
}

fn download_text(url: &str) -> Result<String, String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "20", url])
        .output()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("Couldn't reach the ACP Registry: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|_| "The ACP Registry sent something unreadable.".into())
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "900", "-o"])
        .arg(to)
        .arg(url)
        .output()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("Couldn't download {url}: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn sha256_hex(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

/// Every agent installed from the registry, by id.
pub fn installed() -> Vec<Installed> {
    installed_in(tools_dir().as_deref())
}

fn installed_in(tools: Option<&Path>) -> Vec<Installed> {
    let Some(entries) = tools.and_then(|t| std::fs::read_dir(t).ok()) else { return Vec::new() };
    let mut out: Vec<Installed> = entries
        .flatten()
        .filter_map(|e| serde_json::from_str::<Installed>(&std::fs::read_to_string(e.path().join("installed.json")).ok()?).ok())
        .filter(|i| valid_id(&i.id))
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Installs `agent` for this computer (replacing an earlier version).
pub fn install(agent: &Agent) -> Result<Installed, String> {
    let tools = tools_dir().ok_or("There's no folder to install agents into.")?;
    install_into(agent, &tools, platform())
}

fn install_into(agent: &Agent, tools: &Path, platform: Option<&str>) -> Result<Installed, String> {
    if !valid_id(&agent.id) {
        return Err(format!("“{}” isn't a valid agent id.", agent.id));
    }
    let method = method(agent, platform).ok_or_else(|| format!("{} has no download for this computer.", agent.name))?;
    let root = tools.join(&agent.id);
    std::fs::create_dir_all(&root).map_err(|e| format!("Couldn't make {}: {e}", root.display()))?;
    let mut installed = Installed {
        id: agent.id.clone(),
        name: agent.name.clone(),
        version: agent.version.clone(),
        description: agent.description.clone(),
        distribution: method.label().into(),
        ..Installed::default()
    };
    match method {
        Method::Binary(target) => {
            let parts = safe_relative(&target.cmd).ok_or("The registry's command for it isn't inside its folder.")?;
            let version_dir = root.join(sanitize(&agent.version));
            let staging = root.join(format!(".staging-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
            let result = unpack_binary(target, &staging, &parts);
            if let Err(e) = result {
                let _ = std::fs::remove_dir_all(&staging);
                return Err(e);
            }
            let _ = std::fs::remove_dir_all(&version_dir);
            std::fs::rename(&staging, &version_dir).map_err(|e| format!("Couldn't put it in place: {e}"))?;
            let program = parts.iter().fold(version_dir.clone(), |p, part| p.join(part));
            let _ = korupsi_plugin_sdk::exe::make_executable(&program);
            installed.program = program.to_string_lossy().into_owned();
            installed.args = target.args.clone();
            installed.env = target.env.clone();
            installed.verified = target.sha256.is_some();
            // Older versions go.
            for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
                if e.path().is_dir() && e.path() != version_dir {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        Method::Npx(p) => {
            installed.program = "npx".into();
            installed.args = ["-y".to_owned(), p.package.clone()].into_iter().chain(p.args.iter().cloned()).collect();
            installed.env = p.env.clone();
        }
        Method::Uvx(p) => {
            installed.program = "uvx".into();
            installed.args = std::iter::once(p.package.replacen("==", "@", 1)).chain(p.args.iter().cloned()).collect();
            installed.env = p.env.clone();
        }
    }
    let receipt = serde_json::to_string_pretty(&installed).map_err(|e| e.to_string())?;
    std::fs::write(root.join("installed.json"), receipt).map_err(|e| format!("Couldn't save what was installed: {e}"))?;
    Ok(installed)
}

/// Downloads `target` into `dir`, checks it, and unpacks it there.
fn unpack_binary(target: &BinaryTarget, dir: &Path, cmd: &[String]) -> Result<(), String> {
    let lower = target.archive.split(['?', '#']).next().unwrap_or_default().to_lowercase();
    let kind = if [".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz"].iter().any(|ext| lower.ends_with(ext)) {
        "tar"
    } else if lower.ends_with(".zip") {
        "zip"
    } else {
        "raw"
    };
    let file = dir.join(match kind {
        "tar" => ".agent-archive.tar",
        "zip" => ".agent-archive.zip",
        _ => ".agent-download",
    });
    download(&target.archive, &file)?;
    let got = sha256_hex(&file)?;
    if let Some(want) = &target.sha256 {
        if &got != want {
            return Err(format!("The download's SHA-256 ({got}) isn't the one the ACP Registry lists ({want}): not installed."));
        }
    }
    match kind {
        "raw" => {
            let to = cmd.iter().fold(dir.to_path_buf(), |p, part| p.join(part));
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&file, &to).map_err(|e| e.to_string())?;
            return Ok(());
        }
        _ => {
            let entries = list_archive(&file, kind)?;
            if !entries.iter().all(|e| e == "./" || safe_relative(e).is_some()) {
                return Err("The archive has files that would land outside its folder: not installed.".into());
            }
            extract_archive(&file, kind, dir)?;
            let _ = std::fs::remove_file(&file);
        }
    }
    let program = cmd.iter().fold(dir.to_path_buf(), |p, part| p.join(part));
    if !program.is_file() {
        return Err(format!("The archive has no {}.", cmd.join("/")));
    }
    Ok(())
}

/// Linux's GNU tar can't read zips: unzip does there. macOS and Windows
/// tar (bsdtar) reads both.
fn zip_tool() -> bool {
    cfg!(target_os = "linux") && korupsi_plugin_sdk::exe::find_in_path("unzip", None).is_some()
}

fn list_archive(file: &Path, kind: &str) -> Result<Vec<String>, String> {
    let out = if kind == "zip" && zip_tool() {
        Command::new("unzip").arg("-Z1").arg(file).output()
    } else {
        Command::new("tar").arg("-tf").arg(file).output()
    }
    .map_err(|e| format!("Couldn't read the archive: {e}"))?;
    if !out.status.success() {
        return Err(format!("Couldn't read the archive: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect())
}

fn extract_archive(file: &Path, kind: &str, dir: &Path) -> Result<(), String> {
    let out = if kind == "zip" && zip_tool() {
        Command::new("unzip").arg("-q").arg("-o").arg(file).arg("-d").arg(dir).output()
    } else {
        Command::new("tar").arg("-xf").arg(file).arg("-C").arg(dir).output()
    }
    .map_err(|e| format!("Couldn't unpack the archive: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("Couldn't unpack the archive: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// A version as a folder name.
fn sanitize(version: &str) -> String {
    version.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') { c } else { '_' }).collect()
}

/// Removes agent `id` and everything installed for it.
pub fn uninstall(id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err(format!("“{id}” isn't a valid agent id."));
    }
    let tools = tools_dir().ok_or("There's no folder agents are installed in.")?;
    let dir = tools.join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("Couldn't remove {}: {e}", dir.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{ "version": "1.0.0", "agents": [
        { "id": "amp-acp", "name": "Amp", "version": "0.14.0", "description": "ACP wrapper for Amp", "authors": ["tao"],
          "distribution": { "binary": {
            "darwin-aarch64": { "archive": "https://example.com/amp.tar.gz", "cmd": "./amp-acp", "sha256": "4401CE379163BA45B05CD36DD83BFD74D9886980DD2B1CACFD2E00663C0BDBB6" },
            "windows-x86_64": { "archive": "https://example.com/amp.zip", "cmd": "amp-acp.exe" } } } },
        { "id": "gemini", "name": "Gemini CLI", "version": "0.74.1", "description": "Google's agent",
          "distribution": { "npx": { "package": "@google/gemini-cli@0.74.1", "args": ["--acp"] } } },
        { "id": "fast-agent", "name": "fast-agent", "version": "0.10.66", "description": "",
          "distribution": { "uvx": { "package": "fast-agent-acp==0.10.66", "args": ["-x"], "env": { "FAST_AGENT_MODEL": "codexplan" } } } },
        { "id": "loose", "name": "Loose", "version": "1", "description": "", "distribution": { "npx": { "package": "loose@latest" } } },
        { "id": "escape", "name": "Escape", "version": "1", "description": "", "distribution": { "binary": {
            "darwin-aarch64": { "archive": "https://example.com/e.tgz", "cmd": "../../bin/sh" } } } },
        { "id": "Bad Id", "name": "x", "version": "1", "description": "", "distribution": { "npx": { "package": "x@1.0.0" } } },
        { "id": "plain-http", "name": "x", "version": "1", "description": "", "distribution": { "binary": {
            "darwin-aarch64": { "archive": "http://example.com/x.tgz", "cmd": "x" } } } }
    ] }"#;

    #[test]
    fn only_well_formed_agents_are_kept() {
        let agents = parse(SAMPLE).unwrap();
        let ids: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["amp-acp", "gemini", "fast-agent"], "no exact version, a path out, a bad id, plain http: left out");
        assert_eq!(agents[0].binary[0].1.sha256.as_deref(), Some("4401ce379163ba45b05cd36dd83bfd74d9886980dd2b1cacfd2e00663c0bdbb6"));
        assert_eq!(agents[2].uvx.as_ref().unwrap().env, [("FAST_AGENT_MODEL".to_owned(), "codexplan".to_owned())]);
    }

    #[test]
    fn the_binary_for_this_platform_comes_first() {
        let agents = parse(SAMPLE).unwrap();
        assert!(matches!(method(&agents[0], Some("darwin-aarch64")), Some(Method::Binary(t)) if t.cmd == "./amp-acp"));
        assert!(matches!(method(&agents[0], Some("windows-aarch64")), Some(Method::Binary(t)) if t.cmd == "amp-acp.exe"), "ARM Windows runs x86-64");
        assert_eq!(method(&agents[0], Some("linux-x86_64")), None);
        assert!(matches!(method(&agents[1], Some("darwin-aarch64")), Some(Method::Npx(_))));
        assert!(matches!(method(&agents[2], None), Some(Method::Uvx(_))));
    }

    #[test]
    fn search_ranks_names_before_descriptions() {
        let agents = parse(SAMPLE).unwrap();
        let names = |q: &str| search(&agents, q).iter().map(|a| a.id.clone()).collect::<Vec<_>>();
        assert_eq!(names("gem"), ["gemini"]);
        assert_eq!(names("google"), ["gemini"], "the description counts too");
        assert_eq!(names("tao"), ["amp-acp"], "and the authors");
        assert_eq!(names(""), ["amp-acp", "fast-agent", "gemini"], "all, by name");
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn package_versions_must_be_exact() {
        assert!(exact_package("@google/gemini-cli@0.74.1", false));
        assert!(exact_package("cline@3.0.77", false));
        assert!(exact_package("x@1.2.3-beta.1", false));
        assert!(!exact_package("cline@latest", false));
        assert!(!exact_package("@scope/pkg", false));
        assert!(exact_package("fast-agent-acp==0.10.66", true));
        assert!(!exact_package("fast-agent-acp==0.10", true));
    }

    #[test]
    fn commands_stay_inside_their_folder() {
        assert_eq!(safe_relative("./bin\\devin.exe").unwrap(), ["bin", "devin.exe"]);
        assert!(safe_relative("/usr/bin/x").is_none());
        assert!(safe_relative("C:/x.exe").is_none());
        assert!(safe_relative("a/../../x").is_none());
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("acp-registry-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A tar.gz holding `bin/agent`, as a file:// address and its SHA-256.
    #[cfg(unix)]
    fn archive(dir: &Path) -> (String, String) {
        let src = dir.join("src");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(src.join("bin/agent"), "#!/bin/sh\necho hi\n").unwrap();
        let file = dir.join("agent.tar.gz");
        assert!(Command::new("tar").arg("-czf").arg(&file).arg("-C").arg(&src).arg("bin").status().unwrap().success());
        (format!("file://{}", file.display()), sha256_hex(&file).unwrap())
    }

    #[cfg(unix)]
    fn binary_agent(archive: String, sha256: Option<String>) -> Agent {
        Agent {
            id: "demo".into(),
            name: "Demo".into(),
            version: "1.0.0".into(),
            binary: vec![("test-os".into(), BinaryTarget { archive, cmd: "./bin/agent".into(), sha256, args: vec!["acp".into()], env: Vec::new() })],
            ..Agent::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_installs_after_its_checksum_matches() {
        let dir = scratch("ok");
        let (url, sha) = archive(&dir);
        let tools = dir.join("tools");
        let got = install_into(&binary_agent(url, Some(sha)), &tools, Some("test-os")).unwrap();
        assert!(got.verified && got.args == ["acp"]);
        assert_eq!(Path::new(&got.program), tools.join("demo/1.0.0/bin/agent"));
        assert!(korupsi_plugin_sdk::exe::is_executable(Path::new(&got.program)));
        assert_eq!(installed_in(Some(&tools)), [got]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_whose_checksum_differs_is_not_installed() {
        let dir = scratch("bad");
        let (url, _) = archive(&dir);
        let tools = dir.join("tools");
        let e = install_into(&binary_agent(url, Some("0".repeat(64))), &tools, Some("test-os")).unwrap_err();
        assert!(e.contains("SHA-256") && e.contains("not installed"), "{e}");
        assert!(installed_in(Some(&tools)).is_empty());
        assert!(!tools.join("demo/1.0.0").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn npx_and_uvx_agents_run_their_exact_package() {
        let dir = scratch("pkg");
        let agents = parse(SAMPLE).unwrap();
        let gemini = install_into(&agents[1], &dir, Some("darwin-aarch64")).unwrap();
        assert_eq!((gemini.program.as_str(), gemini.args.clone()), ("npx", vec!["-y".to_owned(), "@google/gemini-cli@0.74.1".into(), "--acp".into()]));
        let fast = install_into(&agents[2], &dir, None).unwrap();
        assert_eq!(fast.args, ["fast-agent-acp@0.10.66", "-x"]);
        assert_eq!(installed_in(Some(&dir)).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
