//! Makelar's connections and behavior, set up in this panel: the same
//! `settings.json` and shared `connections.json` the earlier Makelar Code
//! panel wrote (K17), and the key in the Keychain under `conn:<name>`.

use agent_backends::settings::{infer_provider, Connection, Settings};

/// What the connection form holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConnectionForm {
    pub name: String,
    pub api_type: String,
    pub base_url: String,
    pub model: String,
    /// Empty keeps the key already saved.
    pub api_key: String,
}

/// Protocols a connection can speak.
pub const API_TYPES: &[(&str, &str)] = &[("openai", "OpenAI Compatible"), ("anthropic", "Anthropic Messages")];

/// A connection in a line: "Anthropic · deepseek-v4-pro · ark.ap-southeast…".
pub fn summary(conn: &Connection) -> String {
    let protocol = if conn.api_type == "anthropic" { "Anthropic" } else { "OpenAI" };
    let host = conn.base_url.trim().trim_start_matches("https://").trim_start_matches("http://");
    let host = host.split('/').next().unwrap_or_default();
    [protocol, conn.model.trim(), host].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

/// The keychain account a connection's key is kept under.
pub fn key_account(name: &str) -> String {
    format!("conn:{}", name.trim())
}

/// Saves `form` as a connection and makes it the one in use; the key goes
/// to `store_key`, never into the settings. The name saved.
pub fn save_connection(settings: &mut Settings, form: &ConnectionForm, store_key: impl FnOnce(&str, &str) -> Result<(), String>) -> Result<String, String> {
    let name = form.name.trim();
    if name.is_empty() {
        return Err("Give the connection a name.".into());
    }
    let model = form.model.trim();
    if model.is_empty() {
        return Err("Enter the model ID the endpoint serves.".into());
    }
    let base_url = form.base_url.trim();
    if !base_url.is_empty() && !base_url.starts_with("https://") && !base_url.starts_with("http://") {
        return Err("The base URL starts with https:// (or http:// for a local server).".into());
    }
    let api_type = if form.api_type.trim() == "anthropic" { "anthropic" } else { "openai" };
    let key = form.api_key.trim();
    let saved_before = settings.connections.iter().any(|c| c.name.trim().eq_ignore_ascii_case(name));
    let local = ["localhost", "127.0.0.1"].iter().any(|h| base_url.contains(h));
    if key.is_empty() && !saved_before && !local {
        return Err("Paste the API key for this connection.".into());
    }
    if !key.is_empty() {
        store_key(&key_account(name), key)?;
    }
    settings.upsert_connection(Connection {
        name: name.to_string(),
        api_type: api_type.to_string(),
        base_url: base_url.to_string(),
        model: model.to_string(),
        api_key: None,
        provider: Some(infer_provider(api_type, base_url, model)),
    });
    settings.activate_connection(name);
    Ok(name.to_string())
}

/// The form filled with the connection in use, or empty for a new one.
pub fn form_for(settings: &Settings) -> ConnectionForm {
    let active = settings.active_connection.as_deref().unwrap_or_default();
    match settings.connections.iter().find(|c| c.name.trim().eq_ignore_ascii_case(active.trim())) {
        Some(c) => ConnectionForm { name: c.name.clone(), api_type: c.api_type.clone(), base_url: c.base_url.clone(), model: c.model.clone(), api_key: String::new() },
        None => ConnectionForm { api_type: "openai".into(), ..ConnectionForm::default() },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(name: &str, key: &str) -> ConnectionForm {
        ConnectionForm {
            name: name.into(),
            api_type: "openai".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            model: "deepseek-v4".into(),
            api_key: key.into(),
        }
    }

    #[test]
    fn the_key_goes_to_the_keychain_not_the_settings() {
        let mut s = Settings::default();
        let mut stored = None;
        let name = save_connection(&mut s, &form(" DeepSeek ", "sk-1"), |account, key| {
            stored = Some((account.to_string(), key.to_string()));
            Ok(())
        })
        .unwrap();
        assert_eq!(name, "DeepSeek");
        assert_eq!(stored, Some(("conn:DeepSeek".into(), "sk-1".into())));
        assert!(s.connections.iter().all(|c| c.api_key.is_none()), "no key in the JSON");
        assert_eq!(s.active_connection.as_deref(), Some("DeepSeek"));
        assert_eq!(s.model, "deepseek-v4");
        assert_eq!(s.provider, "deepseek");
    }

    #[test]
    fn saving_again_without_a_key_keeps_it() {
        let mut s = Settings::default();
        save_connection(&mut s, &form("DeepSeek", "sk-1"), |_, _| Ok(())).unwrap();
        let mut f = form("deepseek", "");
        f.model = "deepseek-v4-pro".into();
        save_connection(&mut s, &f, |_, _| panic!("no key to store")).unwrap();
        assert_eq!(s.connections.len(), 1, "the same connection, by name");
        assert_eq!(s.model, "deepseek-v4-pro");
    }

    #[test]
    fn what_is_missing_is_said() {
        let mut s = Settings::default();
        assert!(save_connection(&mut s, &form("", "sk"), |_, _| Ok(())).is_err());
        assert!(save_connection(&mut s, &ConnectionForm { model: String::new(), ..form("A", "sk") }, |_, _| Ok(())).is_err());
        assert!(save_connection(&mut s, &ConnectionForm { base_url: "api.x.com".into(), ..form("A", "sk") }, |_, _| Ok(())).is_err());
        assert!(save_connection(&mut s, &form("A", ""), |_, _| Ok(())).is_err(), "a new hosted connection needs a key");
        let refused = save_connection(&mut s, &form("A", "sk"), |_, _| Err("Keychain refused".into()));
        assert!(refused.is_err() && s.connections.is_empty(), "nothing saved when the key isn't");
    }

    #[test]
    fn a_local_server_needs_no_key() {
        let mut s = Settings::default();
        let f = ConnectionForm { base_url: "http://localhost:11434/v1".into(), ..form("Ollama", "") };
        assert!(save_connection(&mut s, &f, |_, _| Ok(())).is_ok());
    }

    #[test]
    fn the_form_shows_the_connection_in_use() {
        let mut s = Settings::default();
        assert_eq!(form_for(&s).name, "", "none yet: a new one");
        save_connection(&mut s, &form("DeepSeek", "sk"), |_, _| Ok(())).unwrap();
        assert_eq!(form_for(&s), form("DeepSeek", ""));
        assert_eq!(summary(&s.connections[0]), "OpenAI · deepseek-v4 · api.deepseek.com");
    }
}
