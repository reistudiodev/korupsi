//! Encrypted per-bot Secret Vault (`bots/<id>/vault.enc`, `0600`) backed by an
//! OS Keychain master key (`agent_backends::keychain`), temporary 24-hour `0600`
//! secret handles for bot subprocesses, `request_credential` chat cards, and
//! automatic secret value scrubbing across transcripts & logs.
//!
//! Version 2 seals the vault with XChaCha20-Poly1305 (random 24-byte nonce,
//! the bot's id as associated data, so one bot's vault can't pass for
//! another's). A version 1 vault (the earlier SHA-256 keystream and MAC) is
//! still read, and written again as version 2 the first time it is.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use base64::Engine;
use agent_backends::keychain;
use serde::{Deserialize, Serialize};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use sha2::{Digest, Sha256};

use super::{atomic_write, now_secs, sanitize_slug, Store};

const KEYCHAIN_MASTER_ACCOUNT: &str = "korupsi-bot-vault-master-v1";
const SECRET_FILE_TTL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultEnvelope {
    pub version: u8,
    pub nonce_b64: String,
    /// Version 2: the ciphertext with Poly1305's tag at its end.
    pub ciphertext_b64: String,
    /// Version 1 only (version 2's tag is in the ciphertext).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mac_hex: String,
}

/// What `save_plain` writes.
const VAULT_VERSION: u8 = 2;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultPlain {
    secrets: BTreeMap<String, VaultSecretEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VaultSecretEntry {
    value: String,
    updated_secs: u64,
}

/// Interactive credential request card (`request_credential` MCP tool).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialRequest {
    pub id: String,
    pub bot_id: String,
    pub secret_name: String,
    pub description: String,
    #[serde(default)]
    pub fulfilled: bool,
}

pub fn vault_path(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("vault.enc")
}

fn temp_handles_dir(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join(".vault-handles")
}

fn fallback_master_key_path(store: &Store) -> PathBuf {
    store.root().join(".vault-master.key")
}

/// The Keychain under the real app; tests keep their key in their own
/// store's file, so they never touch (or race on) the person's Keychain.
fn keychain_get(account: &str) -> Option<String> {
    if cfg!(test) { None } else { keychain::get(account) }
}

fn keychain_set(account: &str, value: &str) -> Result<(), String> {
    if cfg!(test) { Err("no Keychain in tests".into()) } else { keychain::set(account, value) }
}

/// Keys already loaded, by store root. Held while a key is made, so two
/// threads opening the vault for the first time can't each make their own
/// (and seal with a key the other then overwrites).
static MASTER_KEYS: std::sync::Mutex<Vec<(PathBuf, [u8; 32])>> = std::sync::Mutex::new(Vec::new());

fn load_or_create_master_key(store: &Store) -> Result<[u8; 32], String> {
    let mut known = MASTER_KEYS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, key)) = known.iter().find(|(root, _)| root == store.root()) {
        return Ok(*key);
    }
    let key = load_or_make_master_key(store)?;
    known.push((store.root().to_path_buf(), key));
    Ok(key)
}

fn load_or_make_master_key(store: &Store) -> Result<[u8; 32], String> {
    if let Some(hex_key) = keychain_get(KEYCHAIN_MASTER_ACCOUNT) {
        if let Some(decoded) = decode_hex_32(&hex_key) {
            return Ok(decoded);
        }
    }
    let fb_path = fallback_master_key_path(store);
    if let Ok(raw) = fs::read_to_string(&fb_path) {
        if let Some(decoded) = decode_hex_32(raw.trim()) {
            return Ok(decoded);
        }
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| format!("RNG error: {e}"))?;
    let hex_str: String = key.iter().map(|b| format!("{b:02x}")).collect();
    if keychain_set(KEYCHAIN_MASTER_ACCOUNT, &hex_str).is_err() {
        atomic_write(&fb_path, hex_str.as_bytes())?;
        set_mode_0600(&fb_path);
    } else {
        // Also persist local `0600` fallback only if Keychain read-back isn't available in headless CI.
        if keychain_get(KEYCHAIN_MASTER_ACCOUNT).is_none() {
            atomic_write(&fb_path, hex_str.as_bytes())?;
            set_mode_0600(&fb_path);
        }
    }
    Ok(key)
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

fn set_mode_0600(path: & std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn derive_subkey(master: &[u8; 32], bot_id: &str, purpose: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"korupsi-bot-vault-v1:");
    h.update(purpose);
    h.update(b":");
    h.update(bot_id.as_bytes());
    h.update(b":");
    h.update(master);
    let digest = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (counter, chunk) in data.chunks(32).enumerate() {
        let mut h = Sha256::new();
        h.update(enc_key);
        h.update(nonce);
        h.update((counter as u64).to_le_bytes());
        let block = h.finalize();
        for (b, k) in chunk.iter().zip(block.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn compute_mac(mac_key: &[u8; 32], nonce: &[u8; 16], ciphertext: &[u8]) -> String {
    let mut inner = Sha256::new();
    inner.update(mac_key);
    inner.update(nonce);
    inner.update(ciphertext);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(mac_key);
    outer.update(b":mac:");
    outer.update(inner_digest);
    outer.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn load_plain(store: &Store, bot_id: &str) -> Result<VaultPlain, String> {
    let path = vault_path(store, bot_id);
    if !path.exists() {
        return Ok(VaultPlain::default());
    }
    let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let env: VaultEnvelope = serde_json::from_str(&raw).map_err(|_| "Corrupted vault envelope.".to_string())?;
    let master = load_or_create_master_key(store)?;
    let b64 = |s: &str, what: &str| base64::engine::general_purpose::STANDARD.decode(s).map_err(|_| format!("Invalid vault {what}."));
    let nonce = b64(&env.nonce_b64, "nonce")?;
    let ciphertext = b64(&env.ciphertext_b64, "ciphertext")?;
    let plain_bytes = match env.version {
        1 => open_v1(&master, bot_id, &nonce, &ciphertext, &env.mac_hex)?,
        2 => open_v2(&master, bot_id, &nonce, &ciphertext)?,
        v => return Err(format!("Vault version {v} is newer than this Korupsi Bot.")),
    };
    let plain: VaultPlain = serde_json::from_slice(&plain_bytes).map_err(|_| "Failed to decode vault payload.".to_string())?;
    if env.version < VAULT_VERSION {
        // Sealed again the current way; still readable now if that fails.
        let _ = save_plain(store, bot_id, &plain);
    }
    Ok(plain)
}

fn associated_data(bot_id: &str) -> Vec<u8> {
    format!("korupsi-bot-vault-v2:{bot_id}").into_bytes()
}

fn open_v2(master: &[u8; 32], bot_id: &str, nonce: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let nonce: [u8; 24] = nonce.try_into().map_err(|_| "Invalid vault nonce length.".to_string())?;
    let aad = associated_data(bot_id);
    XChaCha20Poly1305::new(&(*master).into())
        .decrypt(&XNonce::from(nonce), Payload { msg: ciphertext, aad: &aad })
        .map_err(|_| "Vault integrity check failed (tampered or wrong master key).".into())
}

/// A version 1 vault: SHA-256 keystream, MAC checked before anything is decrypted.
fn open_v1(master: &[u8; 32], bot_id: &str, nonce: &[u8], ciphertext: &[u8], mac_hex: &str) -> Result<Vec<u8>, String> {
    let nonce: [u8; 16] = nonce.try_into().map_err(|_| "Invalid vault nonce length.".to_string())?;
    let enc_key = derive_subkey(master, bot_id, b"enc");
    let mac_key = derive_subkey(master, bot_id, b"mac");
    if !constant_time_eq_str(&compute_mac(&mac_key, &nonce, ciphertext), mac_hex) {
        return Err("Vault integrity check failed (tampered or wrong master key).".into());
    }
    Ok(xor_keystream(&enc_key, &nonce, ciphertext))
}

fn save_plain(store: &Store, bot_id: &str, plain: &VaultPlain) -> Result<(), String> {
    let master = load_or_create_master_key(store)?;
    let mut nonce = [0u8; 24];
    getrandom::fill(&mut nonce).map_err(|e| format!("RNG error: {e}"))?;
    let plain_bytes = serde_json::to_vec(plain).map_err(|e| e.to_string())?;
    let aad = associated_data(bot_id);
    let ciphertext = XChaCha20Poly1305::new(&master.into())
        .encrypt(&XNonce::from(nonce), Payload { msg: &plain_bytes, aad: &aad })
        .map_err(|_| "Couldn't seal the vault.".to_string())?;
    let env = VaultEnvelope {
        version: VAULT_VERSION,
        nonce_b64: base64::engine::general_purpose::STANDARD.encode(nonce),
        ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(&ciphertext),
        mac_hex: String::new(),
    };
    let json = serde_json::to_string_pretty(&env).map_err(|e| e.to_string())?;
    let path = vault_path(store, bot_id);
    atomic_write(&path, json.as_bytes())?;
    set_mode_0600(&path);
    Ok(())
}

pub fn store_secret(store: &Store, bot_id: &str, name: &str, value: &str) -> Result<(), String> {
    let key = sanitize_slug(name).to_uppercase().replace('-', "_");
    if key.is_empty() || value.is_empty() {
        return Err("Secret name and value are required.".into());
    }
    let mut plain = load_plain(store, bot_id)?;
    plain.secrets.insert(
        key,
        VaultSecretEntry {
            value: value.to_string(),
            updated_secs: now_secs(),
        },
    );
    save_plain(store, bot_id, &plain)
}

pub fn get_secret(store: &Store, bot_id: &str, name: &str) -> Result<Option<String>, String> {
    let key = sanitize_slug(name).to_uppercase().replace('-', "_");
    let plain = load_plain(store, bot_id)?;
    Ok(plain.secrets.get(&key).map(|e| e.value.clone()))
}

pub fn list_secret_names(store: &Store, bot_id: &str) -> Vec<(String, u64)> {
    load_plain(store, bot_id)
        .map(|p| p.secrets.into_iter().map(|(k, v)| (k, v.updated_secs)).collect())
        .unwrap_or_default()
}

pub fn delete_secret(store: &Store, bot_id: &str, name: &str) -> Result<bool, String> {
    let key = sanitize_slug(name).to_uppercase().replace('-', "_");
    let mut plain = load_plain(store, bot_id)?;
    let existed = plain.secrets.remove(&key).is_some();
    if existed {
        save_plain(store, bot_id, &plain)?;
    }
    Ok(existed)
}

/// Issues a `0600` temporary secret file valid for at most 24 hours so a bot
/// subprocess can read a credential from disk without putting it on argv or in transcripts.
pub fn issue_temp_secret_file(store: &Store, bot_id: &str, name: &str) -> Result<PathBuf, String> {
    sweep_expired_secret_files(store, bot_id);
    let val = get_secret(store, bot_id, name)?
        .ok_or_else(|| format!("Secret '{name}' is not stored in this bot's vault yet."))?;
    let dir = temp_handles_dir(store, bot_id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Directories need the execute bit to create entries; `0700` keeps it owner-only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    let slug = sanitize_slug(name);
    let mut rand_tag = [0u8; 6];
    let _ = getrandom::fill(&mut rand_tag);
    let tag_hex: String = rand_tag.iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("{slug}-{tag_hex}.sec"));
    atomic_write(&path, val.as_bytes())?;
    set_mode_0600(&path);
    Ok(path)
}

pub fn sweep_expired_secret_files(store: &Store, bot_id: &str) {
    let Ok(entries) = fs::read_dir(temp_handles_dir(store, bot_id)) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let expired = fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() >= SECRET_FILE_TTL_SECS);
        if expired {
            let _ = fs::remove_file(&p);
        }
    }
}

/// Scrubs any stored vault secret values for `bot_id` out of `text` before
/// transcripts or logs touch disk!
pub fn scrub_vault_secrets(store: &Store, bot_id: &str, text: &str) -> String {
    let Ok(plain) = load_plain(store, bot_id) else {
        return text.to_string();
    };
    let mut out = text.to_string();
    for (name, entry) in plain.secrets {
        if entry.value.len() >= 4 && out.contains(&entry.value) {
            out = out.replace(&entry.value, &format!("«vault:{name}»"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_encrypts_detects_tampering_issues_0600_handle_and_scrubs_transcripts() {
        let dir = std::env::temp_dir().join(format!("korupsi-bot-vault-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let bot_id = "chief-of-staff";

        store_secret(&store, bot_id, "prod_db_password", "s3cr3t-Pg-998877!").unwrap();
        assert_eq!(
            get_secret(&store, bot_id, "PROD_DB_PASSWORD").unwrap().as_deref(),
            Some("s3cr3t-Pg-998877!")
        );

        // Raw file on disk must never contain the plaintext secret.
        let raw_enc = fs::read_to_string(vault_path(&store, bot_id)).unwrap();
        assert!(!raw_enc.contains("s3cr3t-Pg-998877!"));

        // Temp file handle is readable and `0600` on Unix.
        let handle = issue_temp_secret_file(&store, bot_id, "prod_db_password").unwrap();
        assert_eq!(fs::read_to_string(&handle).unwrap(), "s3cr3t-Pg-998877!");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&handle).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Transcript scrubber replaces raw secret value with `«vault:PROD_DB_PASSWORD»`.
        let leaked = "Connecting with s3cr3t-Pg-998877! now";
        assert_eq!(
            scrub_vault_secrets(&store, bot_id, leaked),
            "Connecting with «vault:PROD_DB_PASSWORD» now"
        );

        // Sealed as version 2, with no separate MAC.
        let env: VaultEnvelope = serde_json::from_str(&raw_enc).unwrap();
        assert_eq!(env.version, 2);
        assert!(env.mac_hex.is_empty());

        // Another bot's vault file can't be read as this bot's.
        fs::create_dir_all(store.bot_dir("other")).unwrap();
        fs::copy(vault_path(&store, bot_id), vault_path(&store, "other")).unwrap();
        assert!(get_secret(&store, "other", "PROD_DB_PASSWORD").is_err());

        // Tampering with one byte of the ciphertext must fail integrity verification.
        let mut ct = base64::engine::general_purpose::STANDARD.decode(&env.ciphertext_b64).unwrap();
        ct[3] ^= 1;
        let tampered = VaultEnvelope { ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(&ct), ..env };
        fs::write(vault_path(&store, bot_id), serde_json::to_string(&tampered).unwrap()).unwrap();
        assert!(get_secret(&store, bot_id, "PROD_DB_PASSWORD").is_err());

        let _ = fs::remove_dir_all(dir);
    }

    /// A vault written by the version 1 scheme, as it was sealed before.
    fn seal_v1(store: &Store, bot_id: &str, plain: &VaultPlain) {
        let master = load_or_create_master_key(store).unwrap();
        let enc_key = derive_subkey(&master, bot_id, b"enc");
        let mac_key = derive_subkey(&master, bot_id, b"mac");
        let nonce = [7u8; 16];
        let ciphertext = xor_keystream(&enc_key, &nonce, &serde_json::to_vec(plain).unwrap());
        let env = VaultEnvelope {
            version: 1,
            nonce_b64: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(&ciphertext),
            mac_hex: compute_mac(&mac_key, &nonce, &ciphertext),
        };
        fs::create_dir_all(store.bot_dir(bot_id)).unwrap();
        fs::write(vault_path(store, bot_id), serde_json::to_string(&env).unwrap()).unwrap();
    }

    #[test]
    fn a_version_1_vault_is_read_and_sealed_again_as_version_2() {
        let dir = std::env::temp_dir().join(format!("korupsi-bot-vault-v1-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let mut plain = VaultPlain::default();
        plain.secrets.insert("API_KEY".into(), VaultSecretEntry { value: "old-key-123".into(), updated_secs: 1 });
        seal_v1(&store, "b", &plain);

        assert_eq!(get_secret(&store, "b", "api_key").unwrap().as_deref(), Some("old-key-123"));
        let env: VaultEnvelope = serde_json::from_str(&fs::read_to_string(vault_path(&store, "b")).unwrap()).unwrap();
        assert_eq!(env.version, 2, "migrated on first read");
        assert_eq!(get_secret(&store, "b", "API_KEY").unwrap().as_deref(), Some("old-key-123"));

        // A tampered version 1 vault is still refused (and left as it was).
        seal_v1(&store, "c", &plain);
        let mut env: VaultEnvelope = serde_json::from_str(&fs::read_to_string(vault_path(&store, "c")).unwrap()).unwrap();
        env.mac_hex = "00".repeat(32);
        fs::write(vault_path(&store, "c"), serde_json::to_string(&env).unwrap()).unwrap();
        assert!(get_secret(&store, "c", "API_KEY").is_err());

        let _ = fs::remove_dir_all(dir);
    }
}
