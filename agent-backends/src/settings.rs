//! What the user picked in the panel, kept in `settings.json` in the
//! plugin's data folder and merged with user / workspace JSON settings
//! (`makelarCode.connections`, `makelarCode.activeConnection`, `makelarCode.selectedModel`, etc.).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// A saved provider/endpoint connection profile (from JSON config or UI Settings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub name: String,
    pub api_type: String,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub provider: Option<String>,
}

impl Connection {
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "name": self.name,
            "apiType": self.api_type,
            "baseUrl": self.base_url,
            "model": self.model,
        });
        if let Some(ref k) = self.api_key {
            v["apiKey"] = json!(k);
        }
        if let Some(ref p) = self.provider {
            v["provider"] = json!(p);
        }
        v
    }
    pub fn effective_provider(&self) -> String {
        if let Some(p) = &self.provider {
            let p_trim = p.trim().to_lowercase();
            if !p_trim.is_empty() {
                return p_trim;
            }
        }
        infer_provider(&self.api_type, &self.base_url, &self.model)
    }

    /// Keychain account identifier for this connection.
    pub fn keychain_account(&self) -> String {
        format!("conn:{}", self.name.trim())
    }
}

pub fn infer_provider(api_type: &str, base_url: &str, model: &str) -> String {
    let t = api_type.trim().to_lowercase();
    let u = base_url.trim().to_lowercase();
    let m = model.trim().to_lowercase();

    if t == "anthropic" || u.contains("anthropic") || m.starts_with("claude-") {
        "anthropic".to_string()
    } else if u.contains("volces") || u.contains("byteplus") || u.contains("ark") || m.starts_with("ep-") {
        "byteplus".to_string()
    } else if u.contains("deepseek") || (u.is_empty() && m.starts_with("deepseek-")) {
        "deepseek".to_string()
    } else if m.starts_with("gemini-") {
        "google".to_string()
    } else {
        "openai".to_string()
    }
}


/// Models offered in the panel: (provider, model id, label).
pub const MODELS: &[(&str, &str, &str)] = &[
    ("deepseek", "deepseek-flash", "DeepSeek Flash"),
    ("deepseek", "deepseek-v4-pro", "DeepSeek V4 Pro"),
    ("anthropic", "claude-3-7-sonnet", "Claude 3.7 Sonnet"),
    ("anthropic", "claude-3-5-sonnet", "Claude 3.5 Sonnet"),
    ("openai", "gpt-4o", "GPT-4o"),
    ("openai", "o3-mini", "o3-mini"),
    ("google", "gemini-2.5-pro", "Gemini 2.5 Pro"),
    ("google", "gemini-2.5-flash", "Gemini 2.5 Flash"),
    ("byteplus", "ep-deepseek-v3", "BytePlus DeepSeek V3"),
    ("byteplus", "ep-deepseek-r1", "BytePlus DeepSeek R1"),
];

/// Returns whether the given model supports images/vision.
pub fn model_supports_images(model: &str) -> bool {
    let m = model.to_lowercase();
    m.contains("flash")
        || m.contains("claude")
        || m.contains("gpt-4")
        || m.contains("gemini")
        || m.contains("vision")
        || m.contains("omni")
        || m.contains("vl")
}

/// Every `--thinking` level Pi knows.
pub const THINKING: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Offered until Pi has said what the model supports: levels every
/// thinking model has.
pub const THINKING_FALLBACK: &[&str] = &["off", "low", "high"];

/// Code graph modes: "auto" turns it on in large workspaces.
pub const GRAPH_MODES: &[(&str, &str)] = &[("auto", "Auto"), ("on", "On"), ("off", "Off")];

/// KORUPSI_APPROVAL values (see ai-agent/extensions/korupsi-approval.ts).
pub const APPROVAL: &[(&str, &str)] = &[("ask", "Ask before edits"), ("edits", "Edit automatically"), ("auto", "Auto")];

/// Environment variable Pi reads each provider's key from.
pub fn key_env(provider: &str) -> Option<&'static str> {
    match provider {
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "openai" | "byteplus" | "ark" => Some("OPENAI_API_KEY"),
        "google" | "gemini" => Some("GEMINI_API_KEY"),
        "openai-codex" | "codex" => Some("OPENAI_API_KEY"),
        "groq" => Some("GROQ_API_KEY"),
        "mistral" => Some("MISTRAL_API_KEY"),
        "openrouter" => Some("OPENROUTER_API_KEY"),
        "xai" => Some("XAI_API_KEY"),
        "azure" => Some("AZURE_OPENAI_API_KEY"),
        "together" => Some("TOGETHER_API_KEY"),
        "fireworks" => Some("FIREWORKS_API_KEY"),
        "cerebras" => Some("CEREBRAS_API_KEY"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub provider: String,
    pub model: String,
    pub thinking: String,
    pub approval: String,
    /// How to start Pi, when not found on its own: a `pi` binary or Pi's
    /// `cli.js` (run with node).
    pub pi_path: Option<String>,
    /// Where `grok` is, when not found on its own.
    pub grok_path: Option<String>,
    /// Compress shell output with RTK (needs the rtk binary).
    pub rtk: bool,
    /// One of GRAPH_MODES: when Pi gets the code graph (needs code-review-graph).
    pub graph_mode: String,
    /// Pi may stop and ask the user (ask_user).
    pub ask_user: bool,
    /// Custom environment variables passed to the Makelar process
    /// (legacy support + internal env mappings).
    pub env: Vec<(String, String)>,
    /// Custom API key specified in JSON settings or active connection.
    pub api_key: Option<String>,
    /// Custom Base URL (OpenAI-compatible proxy, BytePlus, Anthropic proxy, Ollama, etc.).
    pub base_url: Option<String>,
    /// Protocol / response type format: "openai" (OpenAI Chat Completions) or "anthropic" (Anthropic Messages API).
    pub api_type: Option<String>,
    /// Custom CLI flags passed to `makelar`.
    pub custom_flags: Vec<String>,
    /// Saved connection profiles (merged from JSON config + UI settings).
    pub connections: Vec<Connection>,
    /// Name of the currently active connection profile, if any.
    pub active_connection: Option<String>,
    /// The agent program ("pi" or "grok"), chosen on the Welcome screen.
    pub agent_backend: String,
}

/// The backend compiled into this build.
pub const BUILTIN_BACKEND: &str = if cfg!(feature = "backend-grok") {
    crate::backend::GROK
} else {
    crate::backend::PI
};

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: "deepseek".into(),
            model: "deepseek-flash".into(),
            thinking: "off".into(),
            approval: "ask".into(),
            pi_path: None,
            grok_path: None,
            rtk: false,
            graph_mode: "auto".into(),
            ask_user: true,
            env: Vec::new(),
            api_key: None,
            base_url: None,
            api_type: None,
            custom_flags: Vec::new(),
            connections: Vec::new(),
            active_connection: None,
            agent_backend: BUILTIN_BACKEND.into(),
        }
    }
}

impl Settings {
    pub fn file(data_dir: &Path) -> PathBuf {
        data_dir.join("settings.json")
    }

    /// Saved connections belong to the user, not to one workspace. The host
    /// gives each workspace its own data folder (`makelar-code-<hash>`), so
    /// they're kept next to those, in `makelar-code-shared/connections.json`.
    /// None when `data_dir` isn't a host workspace folder (tests).
    pub fn shared_file(data_dir: &Path) -> Option<PathBuf> {
        let name = data_dir.file_name()?.to_str()?;
        let (plugin, hash) = name.rsplit_once('-')?;
        if hash.len() != 8 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        Some(data_dir.parent()?.join(format!("{plugin}-shared")).join("connections.json"))
    }

    /// The agent compiled into this build: the `backend-grok` (default) or
    /// `backend-pi` feature.
    pub fn chosen_backend(_data_dir: &Path) -> String {
        BUILTIN_BACKEND.into()
    }

    /// Reads the shared connections into `s`; the last connection used, if
    /// any. Before the shared file exists, gathers the connections saved in
    /// every workspace folder of the plugin, so none made earlier are lost.
    fn load_shared(file: &Path, data_dir: &Path, s: &mut Settings) -> Option<String> {
        if let Ok(content) = fs::read_to_string(file) {
            let v = serde_json::from_str::<Value>(&content).ok()?;
            if let Some(conns) = v.get("connections") {
                parse_connections(conns, s);
            }
            return v["activeConnection"].as_str().filter(|a| !a.is_empty()).map(str::to_string);
        }
        let plugin = data_dir.file_name()?.to_str()?.rsplit_once('-')?.0.to_string();
        let mut dirs: Vec<PathBuf> = fs::read_dir(data_dir.parent()?)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).and_then(|n| n.rsplit_once('-')).is_some_and(|(name, _)| name == plugin))
            .collect();
        // The current workspace last: its copy of a connection wins.
        dirs.sort_by_key(|d| d == data_dir);
        for dir in dirs {
            let Ok(content) = fs::read_to_string(Self::file(&dir)) else { continue };
            if let Some(conns) = serde_json::from_str::<Value>(&content).ok().as_ref().and_then(|v| v.get("connections")) {
                parse_connections(conns, s);
            }
        }
        None
    }

    /// Translates internal/custom provider aliases to the backend provider Pi knows.
    pub fn effective_provider(&self) -> &str {
        match self.provider.as_str() {
            "byteplus" | "ark" | "ollama" | "vllm" | "lmstudio" => "openai",
            "gemini" => "google",
            "codex" => "openai-codex",
            other => other,
        }
    }

    /// Upserts a connection by name (case-insensitive) into `self.connections`.
    pub fn upsert_connection(&mut self, conn: Connection) {
        let name_lower = conn.name.trim().to_lowercase();
        if name_lower.is_empty() {
            return;
        }
        if let Some(existing) = self.connections.iter_mut().find(|c| c.name.trim().to_lowercase() == name_lower) {
            let prev_key = existing.api_key.clone();
            *existing = conn;
            if existing.api_key.is_none() {
                existing.api_key = prev_key;
            }
        } else {
            self.connections.push(conn);
        }
    }

    /// Removes a saved connection by name. If it was active, clears `active_connection`.
    pub fn remove_connection(&mut self, name: &str) -> bool {
        let name_lower = name.trim().to_lowercase();
        let before = self.connections.len();
        self.connections.retain(|c| c.name.trim().to_lowercase() != name_lower);
        if self.active_connection.as_ref().is_some_and(|a| a.trim().to_lowercase() == name_lower) {
            self.active_connection = None;
        }
        self.connections.len() < before
    }

    /// Activates a saved connection by name and applies its protocol, base URL, model, provider, and API key.
    pub fn activate_connection(&mut self, name: &str) -> bool {
        let name_lower = name.trim().to_lowercase();
        let Some(conn) = self.connections.iter().find(|c| c.name.trim().to_lowercase() == name_lower).cloned() else {
            return false;
        };
        self.active_connection = Some(conn.name.clone());
        let api_type = if conn.api_type.trim().to_lowercase().contains("anthropic") {
            "anthropic".to_string()
        } else {
            "openai".to_string()
        };
        self.api_type = Some(api_type);
        let base_trim = conn.base_url.trim();
        self.base_url = if base_trim.is_empty() { None } else { Some(base_trim.to_string()) };
        if !conn.model.trim().is_empty() {
            self.model = conn.model.trim().to_string();
        }
        self.provider = conn.effective_provider();
        if let Some(ref k) = conn.api_key {
            if !k.trim().is_empty() {
                self.api_key = Some(k.trim().to_string());
            }
        }
        true
    }

    /// Loads settings for the given workspace and data directory, merging user-level settings
    /// with workspace-level overrides and UI panel choices.
    pub fn load(data_dir: Option<&Path>, workspace: Option<&str>) -> Self {
        let mut s = Settings::default();
        let mut env_map: HashMap<String, String> = HashMap::new();
        let mut custom_flags: Vec<String> = Vec::new();

        // Candidate configuration files in order of lowest to highest priority:
        let mut candidate_paths: Vec<PathBuf> = Vec::new();

        if !cfg!(test) {
            // VS Code's and Antigravity's user settings, in the OS's
            // settings folder (Application Support, %APPDATA%, ~/.config).
            if let Some(apps) = korupsi_plugin_sdk::dirs::config_root() {
                candidate_paths.push(apps.join("Code/User/settings.json"));
                candidate_paths.push(apps.join("Antigravity IDE/User/settings.json"));
            }
            if let Some(home) = korupsi_plugin_sdk::home_dir() {
                if cfg!(target_os = "macos") {
                    candidate_paths.push(home.join("Library/Korupsi/settings.json"));
                }
                candidate_paths.push(home.join(".korupsi/settings.json"));
            }
            candidate_paths.extend(korupsi_plugin_sdk::dirs::user_settings_file());
        }

        if let Some(ws) = workspace {
            let ws_path = Path::new(ws);
            candidate_paths.push(ws_path.join(".vscode/settings.json"));
            candidate_paths.push(ws_path.join(".korupsi/settings.json"));
        }

        // Apply external JSON settings files
        for path in candidate_paths {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<Value>(&content) {
                    Self::apply_value(&value, &mut s, &mut env_map, &mut custom_flags);
                }
            }
        }

        if let Some(dir) = data_dir {
            s.agent_backend = Self::chosen_backend(dir);
        }

        // Connections shared by every workspace.
        let shared = data_dir.and_then(|d| Self::shared_file(d).map(|f| (d, f)));
        let last_active = shared.as_ref().and_then(|(dir, file)| Self::load_shared(file, dir, &mut s));

        // Apply plugin's UI data directory settings (panel choices take priority)
        if let Some(dir) = data_dir {
            let workspace_file = fs::read_to_string(Self::file(dir)).ok();
            if workspace_file.is_none() {
                // A workspace with no choices of its own yet starts on the
                // connection used last.
                if let Some(active) = &last_active {
                    let _ = s.activate_connection(active);
                }
            }
            if let Some(content) = workspace_file {
                if let Ok(v) = serde_json::from_str::<Value>(&content) {
                    let text = |key: &str| v[key].as_str().filter(|x| !x.is_empty()).map(str::to_string);
                    // Older versions kept connections here; the shared list
                    // (already loaded, and newer) replaces them.
                    if shared.is_none() {
                        if let Some(conns_val) = v.get("connections") {
                            parse_connections(conns_val, &mut s);
                        }
                    }
                    if let (Some(provider), Some(model)) = (text("provider"), text("model")) {
                        s.provider = provider;
                        s.model = model;
                    }
                    if let Some(t) = text("thinking").filter(|t| THINKING.contains(&t.as_str())) {
                        s.thinking = t;
                    }
                    if let Some(a) = text("approval").filter(|a| APPROVAL.iter().any(|(id, _)| id == a)) {
                        s.approval = a;
                    }
                    if let Some(p) = text("piPath") {
                        s.pi_path = Some(p);
                    }
                    if let Some(r) = v["rtk"].as_bool() {
                        s.rtk = r;
                    }
                    if let Some(u) = v["askUser"].as_bool() {
                        s.ask_user = u;
                    }
                    if let Some(url) = text("baseUrl") {
                        s.base_url = Some(url);
                    }
                    if let Some(t) = text("apiType") {
                        s.api_type = Some(t);
                    }
                    if let Some(active) = text("activeConnection") {
                        let _ = s.activate_connection(&active);
                    }
                    if let Some(m) = match (text("graphMode"), v["graph"].as_bool()) {
                        (Some(m), _) if GRAPH_MODES.iter().any(|(id, _)| *id == m) => Some(m),
                        (_, Some(true)) => Some("on".into()),
                        (_, Some(false)) => Some("auto".into()),
                        _ => None,
                    } {
                        s.graph_mode = m;
                    }
                }
            }
        }

        s.sync_env_map(&mut env_map);

        let mut env: Vec<(String, String)> = env_map.into_iter().collect();
        env.sort_by(|a, b| a.0.cmp(&b.0));
        s.env = env;
        s.custom_flags = custom_flags;

        s
    }

    fn sync_env_map(&self, env_map: &mut HashMap<String, String>) {
        // Synchronize environment map with effective base_url and api_key
        if let Some(url) = &self.base_url {
            if self.api_type.as_deref() == Some("anthropic") {
                env_map.insert("ANTHROPIC_BASE_URL".into(), url.clone());
            } else {
                env_map.insert("OPENAI_BASE_URL".into(), url.clone());
            }
        }

        if let Some(key) = &self.api_key {
            if self.api_type.as_deref() == Some("anthropic") {
                env_map.insert("ANTHROPIC_API_KEY".into(), key.clone());
            } else if self.provider == "byteplus" || self.provider == "ark" {
                env_map.insert("OPENAI_API_KEY".into(), key.clone());
                env_map.insert("ARK_API_KEY".into(), key.clone());
            } else if self.provider == "deepseek" && self.base_url.is_none() {
                env_map.insert("DEEPSEEK_API_KEY".into(), key.clone());
            } else {
                env_map.insert("OPENAI_API_KEY".into(), key.clone());
            }
        }

        // Handle provider-specific environment defaults
        if self.provider == "byteplus" || self.provider == "ark" {
            if !env_map.contains_key("OPENAI_BASE_URL") {
                env_map.insert("OPENAI_BASE_URL".into(), "https://ark.cn-beijing.volces.com/api/v3".into());
            }
            if let Some(ark_key) = env_map.get("ARK_API_KEY").cloned() {
                if !env_map.contains_key("OPENAI_API_KEY") {
                    env_map.insert("OPENAI_API_KEY".into(), ark_key);
                }
            }
        }
    }

    /// Parses both flat keys ("makelarCode.connections", "makelarCode.activeConnection", etc.)
    /// and nested objects ("makelarCode": { "connections": ... }).
    /// Also recognizes aliases like "makelar.*" and "korupsiAgent.*".
    pub fn apply_value(
        value: &Value,
        s: &mut Settings,
        env_map: &mut HashMap<String, String>,
        custom_flags: &mut Vec<String>,
    ) {
        let nested = value.get("makelarCode")
            .or_else(|| value.get("makelar"))
            .or_else(|| value.get("korupsiAgent"));

        // 0. Saved connections array / object ("makelarCode.connections")
        let conns_val = value.get("makelarCode.connections")
            .or_else(|| value.get("makelar.connections"))
            .or_else(|| value.get("korupsiAgent.connections"))
            .or_else(|| nested.and_then(|n| n.get("connections")));
        if let Some(v) = conns_val {
            parse_connections(v, s);
        }

        // 1. Legacy environment variables (kept for backward compatibility)
        let env_val = value.get("makelarCode.environmentVariables")
            .or_else(|| value.get("makelar.environmentVariables"))
            .or_else(|| value.get("korupsiAgent.environmentVariables"))
            .or_else(|| nested.and_then(|n| n.get("environmentVariables")));
        if let Some(v) = env_val {
            parse_env(v, env_map);
        }

        // Check if generic or specific environment variables configure base URL or API key
        if let Some(url) = env_map.get("BASE_URL").cloned() {
            if s.base_url.is_none() {
                s.base_url = Some(url);
            }
        }
        if let Some(url) = env_map.get("OPENAI_BASE_URL").cloned() {
            if s.base_url.is_none() {
                s.base_url = Some(url);
            }
        }
        if let Some(url) = env_map.get("ANTHROPIC_BASE_URL").cloned() {
            if s.base_url.is_none() {
                s.base_url = Some(url);
            }
            if s.api_type.is_none() {
                s.api_type = Some("anthropic".into());
            }
        }
        if let Some(key) = env_map.get("API_KEY").cloned() {
            if s.api_key.is_none() {
                s.api_key = Some(key);
            }
        }

        // 2. Protocol / API type (OpenAI-compatible vs Anthropic Messages API)
        let api_type_val = value.get("makelarCode.apiType")
            .or_else(|| value.get("makelarCode.api"))
            .or_else(|| value.get("makelarCode.protocol"))
            .or_else(|| value.get("makelarCode.responseType"))
            .or_else(|| value.get("makelar.apiType"))
            .or_else(|| value.get("makelar.api"))
            .or_else(|| value.get("makelar.protocol"))
            .or_else(|| value.get("korupsiAgent.apiType"))
            .or_else(|| nested.and_then(|n| n.get("apiType").or_else(|| n.get("api")).or_else(|| n.get("protocol")).or_else(|| n.get("responseType"))));
        if let Some(t) = api_type_val.and_then(Value::as_str) {
            let t_lower = t.trim().to_lowercase();
            if t_lower.contains("anthropic") || t_lower.contains("messages") {
                s.api_type = Some("anthropic".into());
            } else if t_lower.contains("openai") || t_lower.contains("completions") || t_lower.contains("chat") {
                s.api_type = Some("openai".into());
            }
        } else if s.api_type.is_none() {
            if let Some(t) = env_map.get("API_TYPE").or_else(|| env_map.get("RESPONSE_TYPE")).or_else(|| env_map.get("PROTOCOL")) {
                let t_lower = t.trim().to_lowercase();
                if t_lower.contains("anthropic") || t_lower.contains("messages") {
                    s.api_type = Some("anthropic".into());
                } else if t_lower.contains("openai") || t_lower.contains("completions") || t_lower.contains("chat") {
                    s.api_type = Some("openai".into());
                }
            }
        }

        // 3. Custom base URL (e.g. for BytePlus, Ollama, vLLM, custom OpenAI or Anthropic proxy)
        let base_url_val = value.get("makelarCode.baseUrl")
            .or_else(|| value.get("makelarCode.baseURL"))
            .or_else(|| value.get("makelarCode.base_url"))
            .or_else(|| value.get("makelar.baseUrl"))
            .or_else(|| value.get("makelar.baseURL"))
            .or_else(|| nested.and_then(|n| n.get("baseUrl").or_else(|| n.get("baseURL")).or_else(|| n.get("base_url"))));
        if let Some(url) = base_url_val.and_then(Value::as_str) {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                s.base_url = Some(trimmed.to_string());
            }
        }

        // 4. Custom API key
        let api_key_val = value.get("makelarCode.apiKey")
            .or_else(|| value.get("makelarCode.api_key"))
            .or_else(|| value.get("makelar.apiKey"))
            .or_else(|| value.get("makelar.api_key"))
            .or_else(|| nested.and_then(|n| n.get("apiKey").or_else(|| n.get("api_key"))));
        if let Some(key) = api_key_val.and_then(Value::as_str) {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                s.api_key = Some(trimmed.to_string());
            }
        }

        // 5. Selected provider
        let provider_val = value.get("makelarCode.provider")
            .or_else(|| value.get("makelar.provider"))
            .or_else(|| value.get("korupsiAgent.provider"))
            .or_else(|| nested.and_then(|n| n.get("provider")));
        if let Some(p) = provider_val.and_then(Value::as_str) {
            let trimmed = p.trim().to_lowercase();
            if !trimmed.is_empty() {
                s.provider = trimmed;
            }
        }

        // 6. Selected model
        let model_val = value.get("makelarCode.selectedModel")
            .or_else(|| value.get("makelarCode.model"))
            .or_else(|| value.get("makelar.selectedModel"))
            .or_else(|| value.get("makelar.model"))
            .or_else(|| value.get("korupsiAgent.model"))
            .or_else(|| nested.and_then(|n| n.get("selectedModel").or_else(|| n.get("model"))));
        if let Some(m) = model_val.and_then(Value::as_str) {
            let trimmed = m.trim();
            if !trimmed.is_empty() {
                s.model = trimmed.to_string();

                // If provider wasn't explicitly set, infer provider from model name
                if provider_val.is_none() {
                    let m_lower = trimmed.to_lowercase();
                    if m_lower.starts_with("claude-") {
                        s.provider = "anthropic".into();
                        s.api_type = Some("anthropic".into());
                    } else if m_lower.starts_with("gpt-") || m_lower.starts_with("o1") || m_lower.starts_with("o3") || m_lower.starts_with("o4") {
                        s.provider = "openai".into();
                        s.api_type = Some("openai".into());
                    } else if m_lower.starts_with("gemini-") {
                        s.provider = "google".into();
                    } else if m_lower.starts_with("deepseek-") {
                        s.provider = "deepseek".into();
                    } else if m_lower.starts_with("ep-") {
                        s.provider = "byteplus".into();
                        s.api_type = Some("openai".into());
                    }
                }
            }
        }

        // 6b. Active / selected connection profile ("makelarCode.activeConnection")
        let active_conn_val = value.get("makelarCode.activeConnection")
            .or_else(|| value.get("makelarCode.selectedConnection"))
            .or_else(|| value.get("makelar.activeConnection"))
            .or_else(|| value.get("makelar.selectedConnection"))
            .or_else(|| value.get("korupsiAgent.activeConnection"))
            .or_else(|| nested.and_then(|n| n.get("activeConnection").or_else(|| n.get("selectedConnection"))));
        if let Some(active_name) = active_conn_val.and_then(Value::as_str) {
            let trimmed = active_name.trim();
            if !trimmed.is_empty() {
                let _ = s.activate_connection(trimmed);
            }
        }

        // Auto-detect api_type if still unset
        if s.api_type.is_none() {
            if s.provider == "anthropic"
                || s.model.to_lowercase().starts_with("claude-")
                || env_map.contains_key("ANTHROPIC_BASE_URL")
                || env_map.contains_key("ANTHROPIC_API_KEY")
                || s.base_url.as_ref().is_some_and(|u| u.to_lowercase().contains("anthropic"))
            {
                s.api_type = Some("anthropic".into());
            } else if s.base_url.is_some()
                || env_map.contains_key("OPENAI_BASE_URL")
                || env_map.contains_key("OPENAI_API_KEY")
                || env_map.contains_key("ARK_API_KEY")
                || s.provider == "openai"
                || s.provider == "byteplus"
                || s.provider == "ark"
            {
                s.api_type = Some("openai".into());
            }
        }

        // Auto-adapt provider and default model according to protocol and base URL
        if provider_val.is_none() && s.active_connection.is_none() {
            if s.api_type.as_deref() == Some("anthropic") {
                if s.provider == "deepseek" {
                    s.provider = "anthropic".into();
                    if s.model.starts_with("deepseek") {
                        s.model = "claude-3-7-sonnet".into();
                    }
                }
            } else if s.api_type.as_deref() == Some("openai") {
                if s.provider == "deepseek" {
                    if let Some(base) = &s.base_url {
                        let b_lower = base.to_lowercase();
                        if b_lower.contains("volces.com") || b_lower.contains("byteplus.com") || b_lower.contains("ark") {
                            s.provider = "byteplus".into();
                            if s.model.starts_with("deepseek-flash") {
                                s.model = "ep-deepseek-v3".into();
                            }
                        } else {
                            s.provider = "openai".into();
                            if s.model.starts_with("deepseek-flash") {
                                s.model = "gpt-4o".into();
                            }
                        }
                    } else if (env_map.contains_key("OPENAI_API_KEY") || env_map.contains_key("ARK_API_KEY")) && !env_map.contains_key("DEEPSEEK_API_KEY") {
                        if env_map.get("OPENAI_BASE_URL").is_some_and(|u| u.contains("volces.com") || u.contains("byteplus.com") || u.contains("ark")) {
                            s.provider = "byteplus".into();
                            if s.model.starts_with("deepseek-flash") {
                                s.model = "ep-deepseek-v3".into();
                            }
                        } else {
                            s.provider = "openai".into();
                            if s.model.starts_with("deepseek-flash") {
                                s.model = "gpt-4o".into();
                            }
                        }
                    }
                }
            } else if env_map.contains_key("GEMINI_API_KEY") && !env_map.contains_key("DEEPSEEK_API_KEY") && s.provider == "deepseek" {
                s.provider = "google".into();
                if s.model.starts_with("deepseek") {
                    s.model = "gemini-2.5-pro".into();
                }
            }
        }

        // Synchronize environment map with effective base_url and api_key
        if let Some(url) = &s.base_url {
            if s.api_type.as_deref() == Some("anthropic") {
                env_map.entry("ANTHROPIC_BASE_URL".into()).or_insert_with(|| url.clone());
            } else {
                env_map.entry("OPENAI_BASE_URL".into()).or_insert_with(|| url.clone());
            }
        }

        if let Some(key) = &s.api_key {
            if s.api_type.as_deref() == Some("anthropic") {
                env_map.entry("ANTHROPIC_API_KEY".into()).or_insert_with(|| key.clone());
            } else if s.provider == "byteplus" || s.provider == "ark" {
                env_map.entry("OPENAI_API_KEY".into()).or_insert_with(|| key.clone());
                env_map.entry("ARK_API_KEY".into()).or_insert_with(|| key.clone());
            } else if s.provider == "deepseek" && s.base_url.is_none() {
                env_map.entry("DEEPSEEK_API_KEY".into()).or_insert_with(|| key.clone());
            } else {
                env_map.entry("OPENAI_API_KEY".into()).or_insert_with(|| key.clone());
            }
        }

        // 7. Thinking level
        let thinking_val = value.get("makelarCode.thinking")
            .or_else(|| value.get("makelar.thinking"))
            .or_else(|| nested.and_then(|n| n.get("thinking")));
        if let Some(t) = thinking_val.and_then(Value::as_str).filter(|t| THINKING.contains(&t.trim())) {
            s.thinking = t.trim().to_string();
        }

        // 8. Approval mode
        let approval_val = value.get("makelarCode.approval")
            .or_else(|| value.get("makelar.approval"))
            .or_else(|| nested.and_then(|n| n.get("approval")));
        if let Some(a) = approval_val.and_then(Value::as_str).filter(|a| APPROVAL.iter().any(|(id, _)| id == &a.trim())) {
            s.approval = a.trim().to_string();
        }

        // 9. Custom flags
        let flags_val = value.get("makelarCode.customFlags")
            .or_else(|| value.get("makelar.customFlags"))
            .or_else(|| nested.and_then(|n| n.get("customFlags")));
        if let Some(fv) = flags_val {
            parse_flags(fv, custom_flags);
        }

        // 10. Custom binary path
        let path_val = value.get("makelarCode.path")
            .or_else(|| value.get("makelarCode.piPath"))
            .or_else(|| value.get("makelar.path"))
            .or_else(|| nested.and_then(|n| n.get("path").or_else(|| n.get("piPath"))));
        if let Some(p) = path_val.and_then(Value::as_str) {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                s.pi_path = Some(trimmed.to_string());
            }
        }

        if let Some(p) = value.get("makelarCode.grokPath").or_else(|| nested.and_then(|n| n.get("grokPath"))).and_then(Value::as_str) {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                s.grok_path = Some(trimmed.to_string());
            }
        }

        // 11. Booleans
        if let Some(rtk) = value.get("makelarCode.rtk").or_else(|| nested.and_then(|n| n.get("rtk"))).and_then(Value::as_bool) {
            s.rtk = rtk;
        }
        if let Some(ask_user) = value.get("makelarCode.askUser").or_else(|| nested.and_then(|n| n.get("askUser"))).and_then(Value::as_bool) {
            s.ask_user = ask_user;
        }
        if let Some(gm) = value.get("makelarCode.graphMode").or_else(|| nested.and_then(|n| n.get("graphMode"))).and_then(Value::as_str) {
            if GRAPH_MODES.iter().any(|(id, _)| *id == gm.trim()) {
                s.graph_mode = gm.trim().to_string();
            }
        }
    }

    pub fn save(&self, data_dir: Option<&Path>) {
        let Some(dir) = data_dir else { return };
        let mut v = json!({
            "provider": self.provider,
            "model": self.model,
            "thinking": self.thinking,
            "approval": self.approval,
            "piPath": self.pi_path,
            "rtk": self.rtk,
            "graphMode": self.graph_mode,
            "askUser": self.ask_user,
        });
        if let Some(u) = &self.base_url {
            v["baseUrl"] = json!(u);
        }
        if let Some(t) = &self.api_type {
            v["apiType"] = json!(t);
        }
        let connections = Value::Array(self.connections.iter().map(Connection::to_json).collect());
        match Self::shared_file(dir) {
            // Written even when empty, so removing the last one sticks.
            Some(file) => {
                let shared = json!({ "connections": connections, "activeConnection": self.active_connection });
                if let Some(parent) = file.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::write(&file, format!("{shared:#}\n")) {
                    eprintln!("settings: can't save connections: {e}");
                }
            }
            None if !self.connections.is_empty() => v["connections"] = connections,
            None => {}
        }
        if let Some(active) = &self.active_connection {
            v["activeConnection"] = json!(active);
        }
        let _ = std::fs::create_dir_all(dir);
        if let Err(e) = std::fs::write(Self::file(dir), format!("{v:#}\n")) {
            eprintln!("settings: can't save: {e}");
        }
    }

    pub fn model_label(&self) -> &str {
        MODELS.iter().find(|(p, m, _)| *p == self.provider && *m == self.model).map_or(self.model.as_str(), |(_, _, l)| l)
    }
}

fn parse_connections(val: &Value, s: &mut Settings) {
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(conn) = parse_single_connection(None, item) {
                s.upsert_connection(conn);
            }
        }
    } else if let Some(obj) = val.as_object() {
        for (k, item) in obj {
            if let Some(conn) = parse_single_connection(Some(k), item) {
                s.upsert_connection(conn);
            }
        }
    }
}

fn parse_single_connection(default_name: Option<&str>, item: &Value) -> Option<Connection> {
    let obj = item.as_object()?;
    let name = obj
        .get("name")
        .or_else(|| obj.get("id"))
        .or_else(|| obj.get("label"))
        .and_then(Value::as_str)
        .or(default_name)?
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }
    let raw_type = obj
        .get("apiType")
        .or_else(|| obj.get("api_type"))
        .or_else(|| obj.get("protocol"))
        .or_else(|| obj.get("api"))
        .and_then(Value::as_str)
        .unwrap_or("openai");
    let api_type = if raw_type.trim().to_lowercase().contains("anthropic") {
        "anthropic".to_string()
    } else {
        "openai".to_string()
    };
    let base_url = obj
        .get("baseUrl")
        .or_else(|| obj.get("baseURL"))
        .or_else(|| obj.get("base_url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let model = obj
        .get("model")
        .or_else(|| obj.get("selectedModel"))
        .or_else(|| obj.get("modelId"))
        .and_then(Value::as_str)
        .unwrap_or(if api_type == "anthropic" { "claude-3-7-sonnet" } else { "gpt-4o" })
        .trim()
        .to_string();
    let api_key = obj
        .get("apiKey")
        .or_else(|| obj.get("api_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string);
    let provider = obj
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);

    Some(Connection {
        name,
        api_type,
        base_url,
        model,
        api_key,
        provider,
    })
}

fn parse_env(val: &Value, env_map: &mut HashMap<String, String>) {
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(obj) = item.as_object() {
                let name = obj.get("name").and_then(Value::as_str);
                let value = obj.get("value").and_then(Value::as_str);
                if let (Some(n), Some(v)) = (name, value) {
                    let n = n.trim();
                    if !n.is_empty() {
                        env_map.insert(n.to_string(), v.to_string());
                    }
                }
            }
        }
    } else if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                let k = k.trim();
                if !k.is_empty() {
                    env_map.insert(k.to_string(), s.to_string());
                }
            }
        }
    }
}

fn parse_flags(val: &Value, flags: &mut Vec<String>) {
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(s) = item.as_str() {
                let s = s.trim();
                if !s.is_empty() && !flags.iter().any(|f| f == s) {
                    flags.push(s.to_string());
                }
            }
        }
    } else if let Some(s) = val.as_str() {
        for part in s.split_whitespace() {
            if !part.is_empty() && !flags.iter().any(|f| f == part) {
                flags.push(part.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_the_data_folder() {
        let dir = std::env::temp_dir().join(format!("korupsi-settings-{}", std::process::id()));
        let s = Settings { model: "deepseek-v4-pro".into(), thinking: "high".into(), approval: "edits".into(), pi_path: Some("/x/pi".into()), rtk: true, graph_mode: "off".into(), ask_user: false, ..Settings::default() };
        s.save(Some(&dir));
        assert_eq!(Settings::load(Some(&dir), None), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_graph_switch_maps_to_a_mode() {
        let dir = std::env::temp_dir().join(format!("korupsi-settings-graph-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(Settings::file(&dir), r#"{"graph":true}"#).unwrap();
        assert_eq!(Settings::load(Some(&dir), None).graph_mode, "on");
        std::fs::write(Settings::file(&dir), r#"{"graph":false}"#).unwrap();
        assert_eq!(Settings::load(Some(&dir), None).graph_mode, "auto");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_values_fall_back() {
        let dir = std::env::temp_dir().join(format!("korupsi-settings-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(Settings::file(&dir), r#"{"thinking":"ultra","approval":"yolo"}"#).unwrap();
        assert_eq!(Settings::load(Some(&dir), None), Settings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_makelar_environment_variables_array_and_keys() {
        let json = serde_json::json!({
            "makelarCode.environmentVariables": [
                { "name": "OPENAI_API_KEY", "value": "sk-byteplus-123" },
                { "name": "OPENAI_BASE_URL", "value": "https://ark.cn-beijing.volces.com/api/v3" }
            ],
            "makelarCode.provider": "byteplus",
            "makelarCode.model": "ep-deepseek-r1",
            "makelarCode.customFlags": ["--verbose"]
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.provider, "byteplus");
        assert_eq!(s.model, "ep-deepseek-r1");
        assert_eq!(s.effective_provider(), "openai");
        assert_eq!(env_map.get("OPENAI_API_KEY").map(String::as_str), Some("sk-byteplus-123"));
        assert_eq!(env_map.get("OPENAI_BASE_URL").map(String::as_str), Some("https://ark.cn-beijing.volces.com/api/v3"));
        assert_eq!(flags, vec!["--verbose".to_string()]);
    }

    #[test]
    fn parses_nested_makelar_config_and_object_env() {
        let json = serde_json::json!({
            "makelarCode": {
                "provider": "anthropic",
                "selectedModel": "claude-3-7-sonnet",
                "environmentVariables": {
                    "ANTHROPIC_API_KEY": "sk-ant-test"
                },
                "apiKey": "sk-ant-direct"
            }
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.provider, "anthropic");
        assert_eq!(s.model, "claude-3-7-sonnet");
        assert_eq!(s.effective_provider(), "anthropic");
        assert_eq!(s.api_key.as_deref(), Some("sk-ant-direct"));
        assert_eq!(env_map.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-ant-test"));
    }

    #[test]
    fn parses_custom_openai_compatible_endpoint_and_model() {
        let json = serde_json::json!({
            "makelarCode.baseUrl": "https://api.together.xyz/v1",
            "makelarCode.apiKey": "sk-together-xyz",
            "makelarCode.apiType": "openai",
            "makelarCode.selectedModel": "deepseek-ai/DeepSeek-V3"
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.provider, "openai");
        assert_eq!(s.effective_provider(), "openai");
        assert_eq!(s.api_type.as_deref(), Some("openai"));
        assert_eq!(s.base_url.as_deref(), Some("https://api.together.xyz/v1"));
        assert_eq!(s.api_key.as_deref(), Some("sk-together-xyz"));
        assert_eq!(s.model, "deepseek-ai/DeepSeek-V3");
        assert_eq!(env_map.get("OPENAI_BASE_URL").map(String::as_str), Some("https://api.together.xyz/v1"));
        assert_eq!(env_map.get("OPENAI_API_KEY").map(String::as_str), Some("sk-together-xyz"));
    }

    #[test]
    fn parses_custom_anthropic_compatible_endpoint_and_model() {
        let json = serde_json::json!({
            "makelarCode.baseUrl": "https://custom-claude-proxy.corp.internal/v1",
            "makelarCode.apiKey": "sk-ant-proxy-key",
            "makelarCode.apiType": "anthropic",
            "makelarCode.model": "claude-3-7-sonnet-custom"
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.provider, "anthropic");
        assert_eq!(s.effective_provider(), "anthropic");
        assert_eq!(s.api_type.as_deref(), Some("anthropic"));
        assert_eq!(s.base_url.as_deref(), Some("https://custom-claude-proxy.corp.internal/v1"));
        assert_eq!(s.api_key.as_deref(), Some("sk-ant-proxy-key"));
        assert_eq!(s.model, "claude-3-7-sonnet-custom");
        assert_eq!(env_map.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("https://custom-claude-proxy.corp.internal/v1"));
        assert_eq!(env_map.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-ant-proxy-key"));
    }

    #[test]
    fn auto_detects_anthropic_from_claude_model_or_url() {
        let json = serde_json::json!({
            "makelarCode.baseUrl": "https://api.anthropic.com",
            "makelarCode.apiKey": "sk-ant-auto",
            "makelarCode.selectedModel": "claude-3-5-haiku"
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.provider, "anthropic");
        assert_eq!(s.effective_provider(), "anthropic");
        assert_eq!(s.api_type.as_deref(), Some("anthropic"));
        assert_eq!(env_map.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("https://api.anthropic.com"));
        assert_eq!(env_map.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-ant-auto"));
    }

    #[test]
    fn auto_routes_generic_base_url_and_api_key_to_openai_by_default() {
        let json = serde_json::json!({
            "makelarCode.environmentVariables": {
                "BASE_URL": "http://localhost:11434/v1",
                "API_KEY": "ollama",
                "API_TYPE": "openai"
            },
            "makelarCode.model": "qwen2.5-coder:7b"
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.provider, "openai");
        assert_eq!(s.effective_provider(), "openai");
        assert_eq!(s.api_type.as_deref(), Some("openai"));
        assert_eq!(s.model, "qwen2.5-coder:7b");
        assert_eq!(env_map.get("OPENAI_BASE_URL").map(String::as_str), Some("http://localhost:11434/v1"));
        assert_eq!(env_map.get("OPENAI_API_KEY").map(String::as_str), Some("ollama"));
    }

    fn conn(name: &str) -> Connection {
        Connection {
            name: name.into(),
            api_type: "openai".into(),
            base_url: "https://example.test/v1".into(),
            model: "m1".into(),
            api_key: None,
            provider: Some("openai".into()),
        }
    }

    /// A plugin-data folder with two workspace folders, as the host makes them.
    fn plugin_data(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("korupsi-shared-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (a, b) = (root.join("makelar-code-0000000a"), root.join("makelar-code-0000000b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        (root, a, b)
    }

    #[test]
    fn a_connection_made_in_one_workspace_is_there_in_another() {
        let (root, a, b) = plugin_data("ab");
        let mut s = Settings::load(Some(&a), None);
        s.upsert_connection(conn("Work"));
        assert!(s.activate_connection("Work"));
        s.save(Some(&a));

        let other = Settings::load(Some(&b), None);
        assert_eq!(other.connections.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Work"]);
        assert_eq!(other.active_connection.as_deref(), Some("Work"), "a new workspace starts on the last connection");

        // Removing it anywhere removes it everywhere, even the last one.
        let mut other = other;
        assert!(other.remove_connection("Work"));
        other.save(Some(&b));
        assert!(Settings::load(Some(&a), None).connections.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn connections_saved_per_workspace_before_are_gathered() {
        let (root, a, b) = plugin_data("migrate");
        fs::write(Settings::file(&a), json!({"connections": [conn("Old A").to_json()]}).to_string()).unwrap();
        fs::write(Settings::file(&b), json!({"connections": [conn("Old B").to_json()]}).to_string()).unwrap();
        let s = Settings::load(Some(&b), None);
        let mut names: Vec<_> = s.connections.iter().map(|c| c.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["Old A", "Old B"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn the_agent_backend_comes_from_the_build() {
        let (root, a, _) = plugin_data("backend");
        // Always the built-in backend, regardless of any file on disk.
        assert_eq!(Settings::load(Some(&a), None).agent_backend, BUILTIN_BACKEND);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_host_workspace_folders_share() {
        assert!(Settings::shared_file(Path::new("/x/makelar-code-8993ea0f")).is_some());
        assert!(Settings::shared_file(Path::new("/tmp/korupsi-settings-12345")).is_none());
    }

    #[test]
    fn parses_saved_connections_and_activates_selected_connection() {
        let json = serde_json::json!({
            "makelarCode.connections": [
                {
                    "name": "BytePlus Ark",
                    "apiType": "openai",
                    "baseUrl": "https://ark.cn-beijing.volces.com/api/v3",
                    "model": "ep-deepseek-r1",
                    "apiKey": "sk-ark-test"
                },
                {
                    "name": "Claude Proxy",
                    "apiType": "anthropic",
                    "baseUrl": "https://claude.internal/v1",
                    "model": "claude-3-7-sonnet",
                    "apiKey": "sk-ant-proxy"
                }
            ],
            "makelarCode.activeConnection": "Claude Proxy"
        });

        let mut s = Settings::default();
        let mut env_map = HashMap::new();
        let mut flags = Vec::new();

        Settings::apply_value(&json, &mut s, &mut env_map, &mut flags);

        assert_eq!(s.connections.len(), 2);
        assert_eq!(s.active_connection.as_deref(), Some("Claude Proxy"));
        assert_eq!(s.api_type.as_deref(), Some("anthropic"));
        assert_eq!(s.provider, "anthropic");
        assert_eq!(s.base_url.as_deref(), Some("https://claude.internal/v1"));
        assert_eq!(s.model, "claude-3-7-sonnet");
        assert_eq!(s.api_key.as_deref(), Some("sk-ant-proxy"));
        assert_eq!(env_map.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("https://claude.internal/v1"));
        assert_eq!(env_map.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-ant-proxy"));

        // Switch to the first connection dynamically
        assert!(s.activate_connection("BytePlus Ark"));
        assert_eq!(s.active_connection.as_deref(), Some("BytePlus Ark"));
        assert_eq!(s.api_type.as_deref(), Some("openai"));
        assert_eq!(s.provider, "byteplus");
        assert_eq!(s.effective_provider(), "openai");
        assert_eq!(s.model, "ep-deepseek-r1");
        assert_eq!(s.api_key.as_deref(), Some("sk-ark-test"));
    }
}
