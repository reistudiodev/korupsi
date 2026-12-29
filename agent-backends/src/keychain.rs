//! Provider API keys in the system's own secret store: the login Keychain
//! on macOS (through /usr/bin/security; writes go through `security -i` on
//! stdin so the key never shows up in the process list), Credential Manager
//! on Windows, the Secret Service on Linux (`secret-tool`: GNOME Keyring,
//! KWallet), else a file only the user can read (as Claude Code keeps its
//! own sign-in there).

const SERVICE: &str = "dev.korupsi.agent";

/// The key saved for `account` (a provider id such as "deepseek").
pub fn get(account: &str) -> Option<String> {
    store::get(account).filter(|k| !k.is_empty())
}

/// A key Pi can use for `provider`: in the Keychain, or already in the
/// environment (development, benchmark runs).
pub fn available(provider: &str) -> bool {
    crate::settings::key_env(provider).is_some_and(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty())) || get(provider).is_some()
}

/// Returns whether a key is available for `provider`:
/// via `settings.api_key`, active connection Keychain entry, `settings.env`, existing shell environment, or macOS Keychain.
pub fn is_key_available(provider: &str, settings: &crate::settings::Settings) -> bool {
    if settings.api_key.as_ref().is_some_and(|k| !k.trim().is_empty()) {
        return true;
    }
    if let Some(active) = &settings.active_connection {
        if get(&format!("conn:{}", active.trim())).is_some() {
            return true;
        }
        if settings
            .connections
            .iter()
            .find(|c| c.name.trim().eq_ignore_ascii_case(active.trim()))
            .and_then(|c| c.api_key.as_ref())
            .is_some_and(|k| !k.trim().is_empty())
        {
            return true;
        }
    }
    if settings.env.iter().any(|(k, v)| (k == "API_KEY" || k == "OPENAI_API_KEY" || k == "ANTHROPIC_API_KEY" || k == "DEEPSEEK_API_KEY") && !v.trim().is_empty()) {
        return true;
    }
    if let Some(var) = crate::settings::key_env(provider) {
        if settings.env.iter().any(|(k, v)| k == var && !v.trim().is_empty()) {
            return true;
        }
        if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
            return true;
        }
    }
    // Local endpoints like Ollama or custom local proxies don't require an API key
    if provider == "ollama" || settings.base_url.as_ref().is_some_and(|u| u.contains("localhost") || u.contains("127.0.0.1")) {
        return true;
    }
    // For byteplus / ark / openai, check if ARK_API_KEY or OPENAI_API_KEY is in settings.env
    if (provider == "byteplus" || provider == "ark" || provider == "openai")
        && settings.env.iter().any(|(k, v)| (k == "OPENAI_API_KEY" || k == "ARK_API_KEY") && !v.trim().is_empty())
    {
        return true;
    }
    if settings.api_type.as_deref() == Some("anthropic") && get("anthropic").is_some() {
        return true;
    }
    if settings.api_type.as_deref() == Some("openai") && (get("openai").is_some() || get("deepseek").is_some()) {
        return true;
    }
    get(provider).is_some()
}

/// Resolves the effective API key for `settings`:
/// 1. Active connection's `api_key` in JSON/memory or `conn:<name>` in Keychain
/// 2. `settings.api_key` (from JSON config)
/// 3. Keychain entry for `settings.provider` (or `"anthropic"` / `"openai"`)
/// 4. Environment variable in `settings.env`
pub fn resolve_key(settings: &crate::settings::Settings) -> Option<String> {
    if let Some(active) = &settings.active_connection {
        if let Some(conn) = settings.connections.iter().find(|c| c.name.trim().eq_ignore_ascii_case(active.trim())) {
            if let Some(k) = &conn.api_key {
                if !k.trim().is_empty() {
                    return Some(k.trim().to_string());
                }
            }
        }
        if let Some(k) = get(&format!("conn:{}", active.trim())) {
            return Some(k);
        }
    }
    if let Some(k) = &settings.api_key {
        if !k.trim().is_empty() {
            return Some(k.trim().to_string());
        }
    }
    if let Some(k) = get(&settings.provider) {
        return Some(k);
    }
    if settings.api_type.as_deref() == Some("anthropic") {
        if let Some(k) = get("anthropic") {
            return Some(k);
        }
    } else if settings.api_type.as_deref() == Some("openai") {
        if let Some(k) = get("openai").or_else(|| get("deepseek")) {
            return Some(k);
        }
    }
    if let Some(var) = crate::settings::key_env(&settings.provider) {
        if let Some((_, v)) = settings.env.iter().find(|(k, v)| k == var && !v.trim().is_empty()) {
            return Some(v.clone());
        }
    }
    if settings.provider == "byteplus" || settings.provider == "ark" {
        if let Some((_, v)) = settings.env.iter().find(|(k, v)| (k == "OPENAI_API_KEY" || k == "ARK_API_KEY") && !v.trim().is_empty()) {
            return Some(v.clone());
        }
    }
    None
}

pub fn set(account: &str, key: &str) -> Result<(), String> {
    if key.is_empty() || key.contains(['"', '\\', '\n', '\r']) {
        return Err("The key has characters a Keychain entry can't take here.".into());
    }
    store::set(account, key)
}

pub fn delete(account: &str) {
    store::delete(account);
}

#[cfg(target_os = "macos")]
mod store {
    use std::io::Write;
    use std::process::{Command, Stdio};

    use super::SERVICE;

    pub fn get(account: &str) -> Option<String> {
        let out = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", SERVICE, "-a", account, "-w"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let key = String::from_utf8(out.stdout).ok()?.trim_end_matches('\n').to_string();
        (out.status.success() && !key.is_empty()).then_some(key)
    }

    pub fn set(account: &str, key: &str) -> Result<(), String> {
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        {
            let mut stdin = child.stdin.take().ok_or("no stdin")?;
            writeln!(stdin, r#"add-generic-password -U -s "{SERVICE}" -a "{account}" -w "{key}""#).map_err(|e| e.to_string())?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() && stderr.trim().is_empty() { Ok(()) } else { Err(format!("Keychain refused the key: {}", stderr.trim())) }
    }

    pub fn delete(account: &str) {
        let _ = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", SERVICE, "-a", account])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Windows: Credential Manager, a generic credential per account
/// ("dev.korupsi.agent/<account>"), kept for this user on this computer.
#[cfg(windows)]
mod store {
    use windows_sys::Win32::Security::Credentials::{CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC};

    use super::SERVICE;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn target(account: &str) -> Vec<u16> {
        wide(&format!("{SERVICE}/{account}"))
    }

    pub fn get(account: &str) -> Option<String> {
        let target = target(account);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name; the credential Windows returns is
        // read, then freed with CredFree.
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 || cred.is_null() {
                return None;
            }
            let c = &*cred;
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec();
            CredFree(cred as *const _);
            String::from_utf8(bytes).ok()
        }
    }

    pub fn set(account: &str, key: &str) -> Result<(), String> {
        let mut target = target(account);
        let mut user = wide(account);
        let mut blob = key.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: user.as_mut_ptr(),
            ..Default::default()
        };
        // SAFETY: every pointer is to a buffer alive for the call.
        if unsafe { CredWriteW(&cred, 0) } == 0 {
            return Err(format!("Credential Manager refused the key: {}", std::io::Error::last_os_error()));
        }
        Ok(())
    }

    pub fn delete(account: &str) {
        let target = target(account);
        // SAFETY: a NUL-terminated name.
        unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
    }
}

/// Linux: the Secret Service through `secret-tool` (libsecret) when the
/// desktop has one; else `agent-keys.json` in Korupsi's settings folder,
/// readable by the user only.
#[cfg(all(unix, not(target_os = "macos")))]
mod store {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use serde_json::{Map, Value};

    use super::SERVICE;

    fn secret_tool() -> Option<PathBuf> {
        korupsi_plugin_sdk::exe::find_in_path("secret-tool", None)
    }

    pub fn get(account: &str) -> Option<String> {
        if let Some(tool) = secret_tool() {
            let out = Command::new(tool).args(["lookup", "service", SERVICE, "account", account]).stderr(Stdio::null()).output().ok();
            if let Some(key) = out.filter(|o| o.status.success()).and_then(|o| String::from_utf8(o.stdout).ok()) {
                let key = key.trim_end_matches('\n').to_string();
                if !key.is_empty() {
                    return Some(key);
                }
            }
        }
        file_get(&keys_file()?, account)
    }

    pub fn set(account: &str, key: &str) -> Result<(), String> {
        if let Some(tool) = secret_tool() {
            // The key goes on stdin, never in the process list.
            let child = Command::new(tool)
                .args(["store", "--label", &format!("Korupsi agent: {account}"), "service", SERVICE, "account", account])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut child) = child {
                let wrote = child.stdin.take().is_some_and(|mut stdin| stdin.write_all(key.as_bytes()).is_ok());
                if wrote && child.wait().is_ok_and(|s| s.success()) {
                    if let Some(file) = keys_file() {
                        remove_from_file(&file, account);
                    }
                    return Ok(());
                }
            }
        }
        file_set(&keys_file().ok_or("No home folder to keep the key in.")?, account, key)
    }

    pub fn delete(account: &str) {
        if let Some(tool) = secret_tool() {
            let _ = Command::new(tool).args(["clear", "service", SERVICE, "account", account]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        if let Some(file) = keys_file() {
            remove_from_file(&file, account);
        }
    }

    fn keys_file() -> Option<PathBuf> {
        korupsi_plugin_sdk::dirs::config_root().map(|d| d.join("korupsi").join("agent-keys.json"))
    }

    fn file_keys(file: &Path) -> Option<Map<String, Value>> {
        let text = std::fs::read_to_string(file).ok()?;
        serde_json::from_str::<Value>(&text).ok()?.as_object().cloned()
    }

    pub(super) fn file_get(file: &Path, account: &str) -> Option<String> {
        file_keys(file)?.get(account)?.as_str().map(str::to_owned)
    }

    pub(super) fn file_set(file: &Path, account: &str, key: &str) -> Result<(), String> {
        let mut keys = file_keys(file).unwrap_or_default();
        keys.insert(account.to_owned(), Value::String(key.to_owned()));
        write_keys(file, &keys)
    }

    pub(super) fn remove_from_file(file: &Path, account: &str) {
        if let Some(mut keys) = file_keys(file) {
            if keys.remove(account).is_some() {
                let _ = write_keys(file, &keys);
            }
        }
    }

    fn write_keys(file: &Path, keys: &Map<String, Value>) -> Result<(), String> {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(&Value::Object(keys.clone())).map_err(|e| e.to_string())?;
        let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(file).map_err(|e| format!("Couldn't save the key: {e}"))?;
        out.write_all(text.as_bytes()).map_err(|e| format!("Couldn't save the key: {e}"))
    }
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::store::{file_get, file_set, remove_from_file};

    /// Without a Secret Service the key lives in a file only the user can
    /// read, and goes when deleted.
    #[test]
    fn keys_fall_back_to_a_private_file() {
        let dir = std::env::temp_dir().join(format!("korupsi-keys-{}", std::process::id()));
        let file = dir.join("korupsi/agent-keys.json");
        file_set(&file, "test-account", "sk-123").unwrap();
        assert_eq!(file_get(&file, "test-account").as_deref(), Some("sk-123"));
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        remove_from_file(&file, "test-account");
        assert_eq!(file_get(&file, "test-account"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
