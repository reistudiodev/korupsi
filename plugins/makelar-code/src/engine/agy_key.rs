//! The Gemini API key Antigravity can run on instead of a Google sign-in:
//! the way Google supports for agy inside another app. Kept in the
//! Keychain; handed to agy for each session only (its own settings.json
//! stays as the user left it).

const ACCOUNT: &str = "antigravity:gemini-api-key";

pub fn get() -> Option<String> {
    agent_backends::keychain::get(ACCOUNT)
}

pub fn set(key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Paste a Gemini API key first.".into());
    }
    agent_backends::keychain::set(ACCOUNT, key)
}

pub fn delete() {
    agent_backends::keychain::delete(ACCOUNT);
}
