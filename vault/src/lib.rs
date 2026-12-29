//! Shared AEAD (XChaCha20-Poly1305) encrypted secrets vault.
//!
//! Secrets are stored sealed at rest in `<root>/vault.enc` (`0600` on Unix)
//! with a random 24-byte nonce and the vault's `scope` bound as Associated
//! Data (AAD) so one scope's vault file cannot be replayed into another.
//! The 32-byte master key is stored in the OS Keychain when available (never
//! in `#[cfg(test)]`) with an atomic `0600` fallback file.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const VAULT_VERSION: u8 = 2;
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "com.korupsi.vault";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultEnvelope {
    version: u8,
    nonce_b64: String,
    ciphertext_b64: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultPlain {
    secrets: BTreeMap<String, SecretEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretEntry {
    value: String,
    updated_secs: u64,
}

/// Process-local master key cache keyed by vault root directory so concurrent
/// callers initializing a vault cannot race and generate two different keys.
static MASTER_KEYS: Mutex<Vec<(PathBuf, [u8; 32])>> = Mutex::new(Vec::new());

/// Why a vault operation failed.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("secret name cannot be empty")]
    EmptyName,
    /// Reading or writing the vault or its key file (`what` says which step).
    #[error("{what}: {source}")]
    Io {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
    /// The vault file isn't one this version can read.
    #[error("{0}")]
    Corrupt(String),
    #[error("vault decryption failed (wrong key, scope, or tampered ciphertext)")]
    Decrypt,
    #[error("vault encryption failed")]
    Encrypt,
    #[error("RNG error: {0}")]
    Rng(getrandom::Error),
    #[error("serialize vault: {0}")]
    Serialize(#[from] serde_json::Error),
}

/// Callers that report errors as text can still use `?`.
impl From<VaultError> for String {
    fn from(e: VaultError) -> Self {
        e.to_string()
    }
}

fn io(what: &'static str) -> impl FnOnce(std::io::Error) -> VaultError {
    move |source| VaultError::Io { what, source }
}

/// A scoped, AEAD-sealed secret store rooted at `root`.
#[derive(Debug, Clone)]
pub struct Vault {
    root: PathBuf,
    scope: String,
    use_keychain: bool,
}

impl Vault {
    /// Opens (or prepares) a vault rooted at `root` bound to `scope`.
    pub fn open(root: impl AsRef<Path>, scope: impl Into<String>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
            scope: scope.into(),
            use_keychain: !cfg!(test),
        }
    }

    /// Opens a vault that strictly uses the local `0600` master key file
    /// (useful for deterministic tests or headless environments).
    pub fn open_local(root: impl AsRef<Path>, scope: impl Into<String>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
            scope: scope.into(),
            use_keychain: false,
        }
    }

    pub fn vault_path(&self) -> PathBuf {
        self.root.join("vault.enc")
    }

    fn fallback_key_path(&self) -> PathBuf {
        self.root.join(".vault-master.key")
    }

    /// Stores or updates secret `name` with plaintext `value`, sealing the vault
    /// atomically to disk.
    pub fn set(&self, name: &str, value: &str) -> Result<String, VaultError> {
        let key = sanitize_name(name);
        if key.is_empty() {
            return Err(VaultError::EmptyName);
        }
        let mut plain = self.load_plain()?;
        plain.secrets.insert(
            key.clone(),
            SecretEntry {
                value: value.to_string(),
                updated_secs: now_secs(),
            },
        );
        self.save_plain(&plain)?;
        Ok(key)
    }

    /// Retrieves secret `name`, if present.
    pub fn get(&self, name: &str) -> Result<Option<String>, VaultError> {
        let key = sanitize_name(name);
        if key.is_empty() {
            return Ok(None);
        }
        let plain = self.load_plain()?;
        Ok(plain.secrets.get(&key).map(|e| e.value.clone()))
    }

    /// Deletes secret `name`. Returns `true` if a secret was removed.
    pub fn delete(&self, name: &str) -> Result<bool, VaultError> {
        let key = sanitize_name(name);
        let mut plain = self.load_plain()?;
        let removed = plain.secrets.remove(&key).is_some();
        if removed {
            self.save_plain(&plain)?;
        }
        Ok(removed)
    }

    /// Lists stored secret names (never values), sorted alphabetically.
    pub fn list_names(&self) -> Result<Vec<String>, VaultError> {
        let plain = self.load_plain()?;
        Ok(plain.secrets.keys().cloned().collect())
    }

    /// Expands `${vault:NAME}` placeholders in `input` using decrypted secrets,
    /// and a whole `op://vault/item/field` value from 1Password (`resolve_op`).
    /// Unknown placeholders are left unchanged.
    pub fn expand_str(&self, input: &str) -> String {
        if is_op_ref(input) {
            return resolve_op(input);
        }
        if !input.contains("${vault:") {
            return input.to_string();
        }
        let Ok(plain) = self.load_plain() else {
            return input.to_string();
        };
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(start) = rest.find("${vault:") {
            out.push_str(&rest[..start]);
            let after_prefix = &rest[start + 8..];
            if let Some(end) = after_prefix.find('}') {
                let raw_name = &after_prefix[..end];
                let clean = sanitize_name(raw_name);
                if let Some(entry) = plain.secrets.get(&clean) {
                    out.push_str(&entry.value);
                } else {
                    out.push_str(&rest[start..start + 8 + end + 1]);
                }
                rest = &after_prefix[end + 1..];
            } else {
                out.push_str(&rest[start..]);
                return out;
            }
        }
        out.push_str(rest);
        out
    }

    /// Redacts any stored secret values (length >= 6) appearing in `input`.
    pub fn scrub(&self, input: &str) -> String {
        let Ok(plain) = self.load_plain() else {
            return input.to_string();
        };
        if plain.secrets.is_empty() || input.is_empty() {
            return input.to_string();
        }
        let mut out = input.to_string();
        for entry in plain.secrets.values() {
            if entry.value.len() >= 6 && out.contains(&entry.value) {
                out = out.replace(&entry.value, "[REDACTED]");
            }
        }
        out
    }

    fn load_plain(&self) -> Result<VaultPlain, VaultError> {
        let path = self.vault_path();
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(VaultPlain::default()),
            Err(e) => return Err(io("read vault")(e)),
        };
        let env: VaultEnvelope = serde_json::from_str(&raw).map_err(|e| VaultError::Corrupt(format!("parse vault envelope: {e}")))?;
        if env.version != VAULT_VERSION {
            return Err(VaultError::Corrupt(format!("unsupported vault version {}", env.version)));
        }
        let nonce_bytes = base64::engine::general_purpose::STANDARD
            .decode(&env.nonce_b64)
            .map_err(|e| VaultError::Corrupt(format!("decode nonce: {e}")))?;
        let nonce_arr: [u8; 24] = nonce_bytes
            .try_into()
            .map_err(|_| VaultError::Corrupt("invalid vault nonce length".into()))?;
        let ciphertext = base64::engine::general_purpose::STANDARD
            .decode(&env.ciphertext_b64)
            .map_err(|e| VaultError::Corrupt(format!("decode ciphertext: {e}")))?;
        let master = self.load_or_create_master_key()?;
        let subkey = derive_subkey(&master, &self.scope);
        let cipher = XChaCha20Poly1305::new(&subkey.into());
        let plaintext = cipher
            .decrypt(
                &XNonce::from(nonce_arr),
                Payload {
                    msg: &ciphertext,
                    aad: self.scope.as_bytes(),
                },
            )
            .map_err(|_| VaultError::Decrypt)?;
        serde_json::from_slice(&plaintext).map_err(|e| VaultError::Corrupt(format!("parse vault payload: {e}")))
    }

    fn save_plain(&self, plain: &VaultPlain) -> Result<(), VaultError> {
        let master = self.load_or_create_master_key()?;
        let subkey = derive_subkey(&master, &self.scope);
        let cipher = XChaCha20Poly1305::new(&subkey.into());
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(VaultError::Rng)?;
        let plaintext = serde_json::to_vec(plain)?;
        let ciphertext = cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &plaintext,
                    aad: self.scope.as_bytes(),
                },
            )
            .map_err(|_| VaultError::Encrypt)?;
        let env = VaultEnvelope {
            version: VAULT_VERSION,
            nonce_b64: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(ciphertext),
        };
        let bytes = serde_json::to_vec_pretty(&env)?;
        let path = self.vault_path();
        atomic_write(&path, &bytes)?;
        set_mode_0600(&path);
        Ok(())
    }

    fn load_or_create_master_key(&self) -> Result<[u8; 32], VaultError> {
        let mut cache = MASTER_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, k)) = cache.iter().find(|(r, _)| r == &self.root) {
            return Ok(*k);
        }
        let account = format!("korupsi-vault-{}", sanitize_name(&self.scope));
        if self.use_keychain {
            if let Some(hex) = keychain_get(&account) {
                if let Some(decoded) = decode_hex_32(&hex) {
                    cache.push((self.root.clone(), decoded));
                    return Ok(decoded);
                }
            }
        }
        let fb = self.fallback_key_path();
        if let Ok(raw) = fs::read_to_string(&fb) {
            if let Some(decoded) = decode_hex_32(raw.trim()) {
                cache.push((self.root.clone(), decoded));
                return Ok(decoded);
            }
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(VaultError::Rng)?;
        let hex_str: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let stored_in_keychain = self.use_keychain
            && keychain_set(&account, &hex_str).is_ok()
            && keychain_get(&account).is_some();
        if !stored_in_keychain {
            atomic_write(&fb, hex_str.as_bytes())?;
            set_mode_0600(&fb);
        }
        cache.push((self.root.clone(), key));
        Ok(key)
    }
}

/// A 1Password secret reference (`op://vault/item/field`).
pub fn is_op_ref(value: &str) -> bool {
    let v = value.trim();
    v.starts_with("op://") && v[5..].split('/').filter(|p| !p.is_empty()).count() >= 3
}

/// `value` read from 1Password with its CLI (`op read`) when it's an
/// `op://` reference; unchanged when it isn't, or `op` can't read it.
pub fn resolve_op(value: &str) -> String {
    resolve_op_with(value, |reference| {
        let out = std::process::Command::new("op").args(["read", "--no-newline", reference]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    })
}

pub fn resolve_op_with(value: &str, read: impl Fn(&str) -> Option<String>) -> String {
    if !is_op_ref(value) {
        return value.to_string();
    }
    read(value.trim()).filter(|v| !v.is_empty()).unwrap_or_else(|| value.to_string())
}

/// Formats a `${vault:NAME}` placeholder for writing into config files without
/// exposing the plaintext secret.
pub fn secret_ref(name: &str) -> String {
    format!("${{vault:{}}}", sanitize_name(name))
}

/// Normalizes a secret name to lowercase `[a-z0-9_-]`.
pub fn sanitize_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

/// Returns `true` if an HTTP header or env var name looks like a credential or
/// secret token that should be stored in the vault rather than plaintext JSON.
pub fn is_secret_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization"
            | "proxy-authorization"
            | "x-api-key"
            | "api-key"
            | "apikey"
            | "x-auth-token"
            | "cookie"
            | "set-cookie"
    ) || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("password")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("bearer")
}

fn derive_subkey(master: &[u8; 32], scope: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"korupsi-vault-v2:");
    h.update(scope.as_bytes());
    h.update(b":");
    h.update(master);
    h.finalize().into()
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io("create dir"))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(io("write tmp"))?;
    set_mode_0600(&tmp);
    fs::rename(&tmp, path).map_err(io("rename tmp"))
}

fn set_mode_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(target_os = "macos")]
fn keychain_get(account: &str) -> Option<String> {
    let out = std::process::Command::new("security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", account, "-w"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(target_os = "macos")]
fn keychain_set(account: &str, value: &str) -> Result<(), String> {
    let out = std::process::Command::new("security")
        .args(["add-generic-password", "-U", "-s", KEYCHAIN_SERVICE, "-a", account, "-w", value])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(not(target_os = "macos"))]
fn keychain_get(_account: &str) -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
fn keychain_set(_account: &str, _value: &str) -> Result<(), String> {
    Err("OS Keychain unavailable on this platform; using 0600 fallback".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_password_references_are_read_with_op() {
        assert!(is_op_ref("op://Work/Stripe/credential") && !is_op_ref("op://Work") && !is_op_ref("sk-123"));
        let read = |r: &str| (r == "op://Work/Stripe/credential").then(|| "sk_live_x".to_string());
        assert_eq!(resolve_op_with("op://Work/Stripe/credential", read), "sk_live_x");
        assert_eq!(resolve_op_with("op://Work/Missing/credential", read), "op://Work/Missing/credential", "kept when op can't read it");
        assert_eq!(resolve_op_with("plain", read), "plain");
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tmp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("korupsi-vault-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn seals_unseals_and_never_stores_plaintext_on_disk() {
        let dir = tmp_dir("roundtrip");
        let v = Vault::open_local(&dir, "makelar-mcp");
        let secret = "sk-live-super-secret-token-9999";
        v.set("github_auth", secret).unwrap();
        assert_eq!(v.get("github_auth").unwrap().as_deref(), Some(secret));
        assert_eq!(v.list_names().unwrap(), vec!["github_auth".to_string()]);

        let disk = fs::read_to_string(v.vault_path()).unwrap();
        assert!(!disk.contains(secret), "plaintext secret leaked into vault.enc!");
        assert!(!disk.contains("github_auth"), "secret name leaked unencrypted!");

        assert!(v.delete("github_auth").unwrap());
        assert_eq!(v.get("github_auth").unwrap(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_tampering_and_wrong_scope_aad() {
        let dir = tmp_dir("tamper");
        let v = Vault::open_local(&dir, "scope-a");
        v.set("token", "my-secret-value").unwrap();

        // Wrong scope cannot decrypt (AAD mismatch + subkey mismatch)
        let other = Vault::open_local(&dir, "scope-b");
        assert!(other.get("token").is_err());

        // Flipping ciphertext fails authentication
        let mut env: VaultEnvelope = serde_json::from_str(&fs::read_to_string(v.vault_path()).unwrap()).unwrap();
        let mut ct = base64::engine::general_purpose::STANDARD.decode(&env.ciphertext_b64).unwrap();
        ct[0] ^= 0xff;
        env.ciphertext_b64 = base64::engine::general_purpose::STANDARD.encode(ct);
        fs::write(v.vault_path(), serde_json::to_vec(&env).unwrap()).unwrap();
        assert!(v.get("token").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expands_placeholders_and_scrubs_secrets() {
        let dir = tmp_dir("expand");
        let v = Vault::open_local(&dir, "makelar");
        v.set("mcp_linear_authorization", "Bearer lin_api_12345678").unwrap();
        let ref_str = secret_ref("mcp_linear_authorization");
        assert_eq!(ref_str, "${vault:mcp_linear_authorization}");
        assert_eq!(v.expand_str(&ref_str), "Bearer lin_api_12345678");
        assert_eq!(v.expand_str("prefix ${vault:unknown} suffix"), "prefix ${vault:unknown} suffix");
        assert_eq!(
            v.scrub("curl -H 'Authorization: Bearer lin_api_12345678' https://api.linear.app"),
            "curl -H 'Authorization: [REDACTED]' https://api.linear.app"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classifies_secret_headers() {
        assert!(is_secret_header("Authorization"));
        assert!(is_secret_header("X-API-Key"));
        assert!(is_secret_header("X-Custom-Token"));
        assert!(!is_secret_header("Content-Type"));
        assert!(!is_secret_header("Accept"));
    }
}
