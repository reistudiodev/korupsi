//! Paired phones, one token each (G10). A phone that pairs gets its own
//! token, so one can be cut off or limited without re-pairing the others.
//! Only a SHA-256 of each token is kept on disk.
//!
//! The bridge's older single token still works: it is what the QR code
//! carries, and a phone that connects with it is handed a token of its own
//! (newer app) or listed as "Older Korupsi app" (an app that can't take one).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What a phone may do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Chat, approvals, shell commands, folders: everything.
    #[default]
    Full,
    /// Chat and approvals, but no shell commands.
    Chat,
    /// Read conversations and folders; can't send, approve or run anything.
    View,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Full => "Full Access",
            Scope::Chat => "Chat Only",
            Scope::View => "View Only",
        }
    }

    /// Full → Chat → View → Full, for a picker that cycles.
    pub fn next(self) -> Scope {
        match self {
            Scope::Full => Scope::Chat,
            Scope::Chat => Scope::View,
            Scope::View => Scope::Full,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Full => "full",
            Scope::Chat => "chat",
            Scope::View => "view",
        }
    }

    /// Whether a phone with this scope may send `message` (a `type`).
    pub fn allows(self, message: &str) -> bool {
        match self {
            Scope::Full => true,
            Scope::Chat => !matches!(message, "exec" | "kill"),
            Scope::View => matches!(
                message,
                "listSessions" | "listProjects" | "openSession" | "moreHistory" | "listPrs" | "prDetail" | "listDir" | "setCwd" | "registerPush" | "appState" | "ping"
            ),
        }
    }

    /// Whether shell output (the bridge's commands) may reach this phone.
    pub fn sees_shell(self) -> bool {
        self == Scope::Full
    }
}

/// The id of the device a token-less older app is listed under.
pub const LEGACY: &str = "legacy";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Hex SHA-256 of the token; empty for [`LEGACY`] (it uses the shared one).
    #[serde(default)]
    pub token_sha256: String,
    #[serde(default)]
    pub scope: Scope,
    /// Unix seconds.
    #[serde(default)]
    pub paired_at: u64,
    #[serde(default)]
    pub last_seen: u64,
}

pub fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The device whose token is `token`.
pub fn find<'a>(devices: &'a mut [Device], token: &str) -> Option<&'a mut Device> {
    if token.is_empty() {
        return None;
    }
    let h = hash(token);
    devices.iter_mut().find(|d| !d.token_sha256.is_empty() && crate::pairing::constant_time_eq(&d.token_sha256, &h))
}

/// Adds a phone and returns its id and its new token (shown to it once).
pub fn add(devices: &mut Vec<Device>, name: &str) -> (String, String) {
    let token = crate::pairing::new_token();
    let id = crate::pairing::new_token()[..8].to_owned();
    let t = now();
    devices.push(Device { id: id.clone(), name: clean_name(name), token_sha256: hash(&token), scope: Scope::Full, paired_at: t, last_seen: t });
    (id, token)
}

/// The [`LEGACY`] entry, added on first use.
pub fn legacy(devices: &mut Vec<Device>) -> &mut Device {
    if let Some(i) = devices.iter().position(|d| d.id == LEGACY) {
        return &mut devices[i];
    }
    let t = now();
    let i = devices.len();
    devices.push(Device { id: LEGACY.into(), name: "Older Korupsi app".into(), token_sha256: String::new(), scope: Scope::Full, paired_at: t, last_seen: t });
    &mut devices[i]
}

/// A name from the phone, trimmed to something safe to show.
fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
    let name = name.trim();
    if name.is_empty() { "Phone".into() } else { name.into() }
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
pub fn ago(then: u64, now: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ if s < 2 * 86400 => "yesterday".into(),
        _ => format!("{} days ago", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_per_device_and_hashed() {
        let mut list = Vec::new();
        let (a_id, a) = add(&mut list, "Pixel 8");
        let (b_id, b) = add(&mut list, "  iPhone\u{7}  ");
        assert_ne!(a, b);
        assert_eq!(list[1].name, "iPhone");
        assert!(!list.iter().any(|d| d.token_sha256 == a || d.token_sha256 == b), "tokens are not stored");
        assert_eq!(find(&mut list, &a).unwrap().id, a_id);
        assert_eq!(find(&mut list, &b).unwrap().id, b_id);
        assert!(find(&mut list, "nope").is_none());
        assert!(find(&mut list, "").is_none());
        legacy(&mut list);
        legacy(&mut list);
        assert_eq!(list.iter().filter(|d| d.id == LEGACY).count(), 1);
        assert!(find(&mut list, "").is_none(), "the legacy entry has no token of its own");
    }

    #[test]
    fn scopes() {
        assert!(Scope::Full.allows("exec"));
        assert!(Scope::Chat.allows("chat") && Scope::Chat.allows("permission") && !Scope::Chat.allows("exec") && !Scope::Chat.allows("kill"));
        assert!(Scope::View.allows("openSession") && !Scope::View.allows("chat") && !Scope::View.allows("permission") && !Scope::View.allows("interrupt"));
        assert!(Scope::View.allows("prDetail") && !Scope::View.allows("prReview") && !Scope::View.allows("pinSession") && Scope::Chat.allows("prReview"));
        assert_eq!(Scope::Full.next().next().next(), Scope::Full);
        let json = serde_json::to_string(&Scope::Chat).unwrap();
        assert_eq!(json, "\"chat\"");
    }

    #[test]
    fn ages() {
        assert_eq!(ago(100, 110), "just now");
        assert_eq!(ago(0, 300), "5 min ago");
        assert_eq!(ago(0, 7200), "2 h ago");
        assert_eq!(ago(0, 90_000), "yesterday");
        assert_eq!(ago(0, 3 * 86400), "3 days ago");
    }
}
