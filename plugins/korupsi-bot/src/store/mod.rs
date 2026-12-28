//! Local-first persistent storage for Korupsi Bot (`korupsi-bot-shared/`).
//!
//! All user-facing state (roster, bot configs, `SOUL.md`, `MEMORY.md`,
//! `skills-library/`, `skills-review/`, `playbooks/`, and append-only
//! `transcript.jsonl`) lives in plain readable files under a shared folder
//! sibling to the plugin's per-workspace data directory, so bots persist
//! across workspaces. Secrets are never stored here.

pub mod about_me;
pub mod attachment_contents;
pub mod attachments;
pub mod backup;
pub mod changes;
pub mod data_sql;
pub mod mcp_servers;
pub mod native_skills;
pub mod notifications;
pub mod playbook;
pub mod presets;
pub mod profile_versions;
pub mod rooms;
pub mod roster;
pub mod routines;
pub mod search;
pub mod sentinel;
pub mod skills;
pub mod threads;
pub mod transcript;
pub mod vault;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_runtime::RuntimeKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DepartmentSkillSharing {
    #[default]
    Off,
    Ask,
    Automatic,
}

impl DepartmentSkillSharing {
    pub fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::Automatic => "automatic",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id.trim().to_ascii_lowercase().as_str() {
            "ask" => Self::Ask,
            "automatic" | "auto" => Self::Automatic,
            _ => Self::Off,
        }
    }
}

/// Global plugin settings stored in `korupsi-bot-shared/config.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalConfig {
    /// Maximum number of bots allowed to execute turns concurrently.
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_bots: usize,
    /// Maximum delegation chain depth (e.g., 3 prevents runaway recursion).
    #[serde(default = "default_max_depth")]
    pub max_delegation_depth: usize,
    /// Allow bots to write/update their own skills ("Bots may write their own skills").
    #[serde(default = "default_true")]
    pub skill_authoring: bool,
    /// Automatically review tool-heavy conversations to learn skills ("Learn skills automatically").
    #[serde(default)]
    pub auto_learn_skills: bool,
    /// Suggest the person's likely next message after a reply (the last
    /// exchange goes to the fast helper model). Off by default.
    #[serde(default)]
    pub suggest_replies: bool,
    /// What happens to learned skills within a department (`off` | `ask` | `automatic`).
    #[serde(default)]
    pub department_skill_sharing: DepartmentSkillSharing,
    /// Default engine for newly created bots.
    #[serde(default)]
    pub default_engine: RuntimeKind,
    /// "Pause every bot": no bot takes a new turn until resumed.
    #[serde(default)]
    pub all_paused: bool,
    /// Optional local HTTP webhook receiver toggle & port (`127.0.0.1:8800` by default).
    #[serde(default = "default_true")]
    pub webhooks_enabled: bool,
    #[serde(default = "default_webhook_port")]
    pub webhook_port: u16,
    /// Defaults applied to newly created bots.
    #[serde(default)]
    pub new_bot_defaults: presets::NewBotDefaults,
    /// Custom executable paths per engine / ACP preset ID (`claude`, `codex`, `grok`, `agy`, `opencode`, …).
    #[serde(default)]
    pub cli_paths: std::collections::BTreeMap<String, String>,
    /// The repository templates were last published to (`owner/repo`) and the folder in it.
    #[serde(default)]
    pub share_repo: String,
    #[serde(default)]
    pub share_repo_folder: String,
    /// Zero-code custom ACP CLI definitions.
    #[serde(default)]
    pub custom_acp: Vec<agent_runtime::acp::CustomAcpSpec>,
    /// Simple vs Advanced UI density.
    #[serde(default)]
    pub interface_mode: crate::view::insights::InterfaceMode,
    /// Global daily & monthly USD spending caps.
    #[serde(default)]
    pub usage_caps: crate::view::insights::UsageCaps,
    /// Shell command prefixes always allowed without approval prompts.
    #[serde(default)]
    pub command_allowlist: Vec<String>,
    /// The person's own safety-floor rules: command prefixes never approved
    /// without asking (`harness::safety_floor`), on top of the built-in ones.
    #[serde(default)]
    pub safety_floor_rules: Vec<String>,
    /// Optional local HTTP Bot API (`127.0.0.1:8801`, off by default).
    #[serde(default)]
    pub bot_api_enabled: bool,
    /// Auto-delete closed non-pinned, non-main threads after N days (`0` = off).
    #[serde(default)]
    pub closed_thread_retention_days: u32,
    /// Custom Claude Code API endpoints (`ANTHROPIC_BASE_URL` + Keychain key) for LiteLLM/OmniRoute gateways.
    #[serde(default)]
    pub claude_endpoints: Vec<ClaudeEndpoint>,
    /// Reusable built-in browser profiles that multiple bots can share (`builtin:<id>`).
    #[serde(default)]
    pub browser_profiles: Vec<BrowserProfileSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserProfileSpec {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeEndpoint {
    pub id: String,
    pub name: String,
    pub base_url: String,
}

pub fn claude_endpoint_keychain_name(id: &str) -> String {
    format!("korupsi-bot-claude-ep:{id}")
}

fn default_webhook_port() -> u16 {
    8800
}

fn default_max_concurrent() -> usize {
    4
}

fn default_max_depth() -> usize {
    3
}

fn default_true() -> bool {
    true
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            max_concurrent_bots: default_max_concurrent(),
            max_delegation_depth: default_max_depth(),
            skill_authoring: true,
            auto_learn_skills: false,
            suggest_replies: false,
            department_skill_sharing: DepartmentSkillSharing::Off,
            default_engine: RuntimeKind::Claude,
            all_paused: false,
            webhooks_enabled: true,
            webhook_port: default_webhook_port(),
            new_bot_defaults: presets::NewBotDefaults::default(),
            cli_paths: std::collections::BTreeMap::new(),
            share_repo: String::new(),
            share_repo_folder: String::new(),
            custom_acp: Vec::new(),
            interface_mode: crate::view::insights::InterfaceMode::Simple,
            usage_caps: crate::view::insights::UsageCaps::default(),
            command_allowlist: Vec::new(),
            safety_floor_rules: Vec::new(),
            bot_api_enabled: false,
            closed_thread_retention_days: 0,
            claude_endpoints: Vec::new(),
            browser_profiles: Vec::new(),
        }
    }
}

/// Handle to the local Korupsi Bot data root.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Resolves the shared cross-workspace directory from a plugin instance's
    /// `dataDirectory` (`.../plugin-data/korupsi-bot-<hash>` → `.../plugin-data/korupsi-bot-shared`),
    /// honouring `KORUPSI_BOT_HOME` when set.
    pub fn resolve_shared_dir(plugin_data_dir: Option<&Path>) -> PathBuf {
        if let Some(override_dir) = std::env::var_os("KORUPSI_BOT_HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(override_dir);
        }
        if let Some(dir) = plugin_data_dir {
            if let Some(parent) = dir.parent() {
                return parent.join("korupsi-bot-shared");
            }
            return dir.join("korupsi-bot-shared");
        }
        let base = korupsi_plugin_sdk::dirs::plugins_dir()
            .and_then(|d| d.parent().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        base.join("plugin-data").join("korupsi-bot-shared")
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn bots_dir(&self) -> PathBuf {
        self.root.join("bots")
    }

    pub fn bot_dir(&self, bot_id: &str) -> PathBuf {
        self.bots_dir().join(sanitize_slug(bot_id))
    }

    pub fn skills_library_dir(&self) -> PathBuf {
        self.root.join("skills-library")
    }

    pub fn skills_review_dir(&self) -> PathBuf {
        self.root.join("skills-review")
    }

    pub fn playbooks_dir(&self) -> PathBuf {
        self.root.join("playbooks")
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.json")
    }

    pub fn roster_path(&self) -> PathBuf {
        self.root.join("roster.json")
    }

    /// Ensures the directory tree exists and seeds starter bots & skills on
    /// first launch.
    pub fn init(&self) -> Result<(), String> {
        for dir in [self.root(), &self.bots_dir(), &self.skills_library_dir(), &self.skills_review_dir(), &self.playbooks_dir()] {
            fs::create_dir_all(dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        }
        if !self.config_path().exists() {
            self.save_config(&GlobalConfig::default())?;
        }
        skills::ensure_starter_skills(self)?;
        roster::ensure_seeded(self)?;
        Ok(())
    }

    pub fn load_config(&self) -> GlobalConfig {
        fs::read_to_string(self.config_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save_config(&self, cfg: &GlobalConfig) -> Result<(), String> {
        let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
        self.with_lock(|| atomic_write(&self.config_path(), json.as_bytes()))
    }

    /// Whether process `pid` runs the automations scheduler: the one whose
    /// lease (`<root>/scheduler.lease`) is fresh. Every Korupsi window runs
    /// its own Korupsi Bot over the same bots, and only one may start their
    /// automations; a lease not renewed for 90 seconds is free.
    pub fn claim_scheduler(&self, pid: u32, now: u64) -> bool {
        const STALE_SECS: u64 = 90;
        let path = self.root.join("scheduler.lease");
        self.with_lock(|| {
            let held = fs::read_to_string(&path).ok().and_then(|t| {
                let (holder, beat) = t.trim().split_once(' ')?;
                Some((holder.parse::<u32>().ok()?, beat.parse::<u64>().ok()?))
            });
            let free = match held {
                Some((holder, beat)) => holder == pid || now.saturating_sub(beat) > STALE_SECS,
                None => true,
            };
            if free {
                atomic_write(&path, format!("{pid} {now}").as_bytes())?;
            }
            Ok(free)
        })
        .unwrap_or(false)
    }

    /// Executes `f` under an advisory lockfile (`<root>/.lock`) with stale
    /// lock recovery so concurrent Korupsi windows don't corrupt shared JSON.
    pub fn with_lock<R>(&self, f: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
        let _ = fs::create_dir_all(&self.root);
        let lock_path = self.root.join(".lock");
        let mut acquired = false;
        for attempt in 0..40 {
            match OpenOptions::new().write(true).create_new(true).open(&lock_path) {
                Ok(mut file) => {
                    let _ = writeln!(file, "{}", std::process::id());
                    acquired = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Break locks older than 10 seconds (left by a crashed process).
                    if let Ok(meta) = fs::metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().unwrap_or_default() > Duration::from_secs(10) {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    if attempt == 39 {
                        let _ = fs::remove_file(&lock_path);
                    } else {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
                Err(_) => break,
            }
        }
        let result = f();
        if acquired {
            let _ = fs::remove_file(&lock_path);
        }
        result
    }
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Atomically writes `bytes` to `path` via a sibling temporary file + rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.tmp.{}.{seq}", std::process::id()));
    let mut file = fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
    file.write_all(bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    file.sync_all().ok();
    drop(file);
    if cfg!(windows) && path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), path.display())
    })
}

/// Converts arbitrary text into a safe filesystem slug (`a-z`, `0-9`, `-`).
pub fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() { "item".to_string() } else { trimmed }
}

/// Current UNIX timestamp in seconds.
pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_slug_normalizes_unsafe_names() {
        assert_eq!(sanitize_slug("Chief of Staff!"), "chief-of-staff");
        assert_eq!(sanitize_slug("../../etc/passwd"), "etc-passwd");
        assert_eq!(sanitize_slug("   "), "item");
    }

    #[test]
    fn store_init_creates_layout_and_seeds_defaults() {
        let dir = std::env::temp_dir().join(format!("kbot-store-init-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        assert!(store.config_path().exists());
        assert!(store.roster_path().exists());
        assert!(!skills::list_library(&store).is_empty());
        assert!(!roster::load_bots(&store).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
