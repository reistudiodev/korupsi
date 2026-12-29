//! The six-digit code shown on the computer for pairing a new phone, and
//! the long-lived token a paired phone uses afterwards.

use korupsi_sync::LockExt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine;

pub const LIFETIME: Duration = Duration::from_secs(10 * 60);
pub const MAX_ATTEMPTS: u32 = 5;

struct State {
    code: String,
    expires: Instant,
    attempts: u32,
}

/// A code that lasts ten minutes, works once, and is replaced after five
/// wrong guesses.
pub struct PairingCode(Mutex<State>);

impl Default for PairingCode {
    fn default() -> Self {
        Self(Mutex::new(State { code: String::new(), expires: Instant::now(), attempts: 0 }))
    }
}

impl PairingCode {
    /// The code to show, and when it expires (a new one once it has).
    pub fn current(&self) -> (String, Instant) {
        let mut s = self.0.locked();
        if Instant::now() >= s.expires {
            renew(&mut s);
        }
        (s.code.clone(), s.expires)
    }

    pub fn renew(&self) {
        renew(&mut self.0.locked());
    }

    /// Whether `attempt` is the code; a right one is used up.
    pub fn consume(&self, attempt: &str) -> bool {
        let mut s = self.0.locked();
        if Instant::now() >= s.expires {
            return false;
        }
        if constant_time_eq(attempt, &s.code) {
            renew(&mut s);
            return true;
        }
        s.attempts += 1;
        if s.attempts >= MAX_ATTEMPTS {
            renew(&mut s);
        }
        false
    }
}

fn renew(s: &mut State) {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).expect("system random numbers");
    s.code = format!("{:06}", u32::from_ne_bytes(bytes) % 1_000_000);
    s.expires = Instant::now() + LIFETIME;
    s.attempts = 0;
}

/// A new pairing token: 18 random bytes, URL-safe base64.
pub fn new_token() -> String {
    let mut bytes = [0u8; 18];
    getrandom::fill(&mut bytes).expect("system random numbers");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Compares without leaking where the strings differ.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_work_once_and_lock_after_guesses() {
        let pc = PairingCode::default();
        let (code, _) = pc.current();
        assert_eq!(code.len(), 6);
        assert!(pc.consume(&code));
        assert!(!pc.consume(&code), "used up");
        let (code, _) = pc.current();
        for _ in 0..MAX_ATTEMPTS {
            assert!(!pc.consume("xxxxxx"));
        }
        assert!(!pc.consume(&code), "replaced after too many wrong guesses");
    }

    #[test]
    fn tokens() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 24);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert!(constant_time_eq("abc", "abc") && !constant_time_eq("abc", "abd") && !constant_time_eq("a", "ab"));
    }
}
