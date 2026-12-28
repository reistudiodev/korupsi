//! API keys in pasted text: one per line, alone or as
//! `NAME=value`. Recognized formats only (Anthropic, OpenAI, OpenRouter,
//! GitHub, AWS, Google, Stripe, Slack, Hugging Face, Groq, xAI); a key
//! inside a sentence is left alone.

/// A key found in a pasted line: the name it goes by and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastedKey {
    pub name: String,
    pub value: String,
}

/// (prefix, name for a bare key, shortest whole length)
const FORMATS: &[(&str, &str, usize)] = &[
    ("sk-ant-", "ANTHROPIC_API_KEY", 40),
    ("sk-or-", "OPENROUTER_API_KEY", 40),
    ("sk-proj-", "OPENAI_API_KEY", 40),
    ("sk-", "OPENAI_API_KEY", 40),
    ("github_pat_", "GITHUB_TOKEN", 40),
    ("ghp_", "GITHUB_TOKEN", 36),
    ("gho_", "GITHUB_TOKEN", 36),
    ("ghs_", "GITHUB_TOKEN", 36),
    ("AKIA", "AWS_ACCESS_KEY_ID", 20),
    ("AIza", "GOOGLE_API_KEY", 39),
    ("sk_live_", "STRIPE_SECRET_KEY", 24),
    ("sk_test_", "STRIPE_SECRET_KEY", 24),
    ("rk_live_", "STRIPE_RESTRICTED_KEY", 24),
    ("xoxb-", "SLACK_BOT_TOKEN", 24),
    ("xoxp-", "SLACK_USER_TOKEN", 24),
    ("hf_", "HF_TOKEN", 30),
    ("gsk_", "GROQ_API_KEY", 40),
    ("xai-", "XAI_API_KEY", 40),
    ("glpat-", "GITLAB_TOKEN", 26),
];

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

/// The name a bare `value` goes by, when it looks like a key.
pub fn key_name(value: &str) -> Option<&'static str> {
    if value.is_empty() || !value.chars().all(is_key_char) {
        return None;
    }
    FORMATS.iter().find(|(prefix, _, min)| value.starts_with(prefix) && value.len() >= *min).map(|(_, name, _)| *name)
}

fn is_env_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit())
}

/// The keys in `text`, and the lines that aren't keys (kept for the
/// draft). `None` when there are no keys: the paste goes as it is.
pub fn split(text: &str) -> Option<(Vec<PastedKey>, String)> {
    let mut keys = Vec::new();
    let mut rest = Vec::new();
    for line in text.lines() {
        let t = line.trim().trim_start_matches("export ").trim();
        let (name, value) = match t.split_once('=') {
            Some((n, v)) if is_env_name(n.trim()) => (Some(n.trim()), v.trim().trim_matches(['"', '\''])),
            _ => (None, t),
        };
        match key_name(value) {
            Some(known) => keys.push(PastedKey { name: name.unwrap_or(known).to_owned(), value: value.to_owned() }),
            None => rest.push(line),
        }
    }
    if keys.is_empty() {
        return None;
    }
    // The same name twice: the later one gets a number.
    let mut seen: Vec<String> = Vec::new();
    for k in &mut keys {
        let base = k.name.clone();
        let mut n = 2;
        while seen.contains(&k.name) {
            k.name = format!("{base}_{n}");
            n += 1;
        }
        seen.push(k.name.clone());
    }
    Some((keys, rest.join("\n").trim_matches('\n').to_owned()))
}

/// `text` safe to show while sharing the screen: API keys
/// masked, email addresses hidden, `home` written as `~`.
pub fn mask_sensitive(text: &str, home: Option<&str>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if key_name(word).is_some() {
            out.push_str(&masked(word));
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if is_key_char(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    let mut out = hide_emails(&out);
    if let Some(home) = home.filter(|h| h.len() > 1) {
        out = out.replace(home, "~");
    }
    out
}

/// `name@host.tld` → `•••@•••`.
fn hide_emails(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (n, part) in text.split(' ').enumerate() {
        if n > 0 {
            out.push(' ');
        }
        let core = part.trim_matches(|c: char| !c.is_alphanumeric());
        let is_email = core.split_once('@').is_some_and(|(user, host)| {
            !user.is_empty() && host.contains('.') && !host.starts_with('.') && user.chars().all(|c| c.is_alphanumeric() || "._%+-".contains(c))
        });
        if is_email {
            out.push_str(&part.replace(core, "•••@•••"));
        } else {
            out.push_str(part);
        }
    }
    out
}

/// `sk-a…wxyz`: enough to tell keys apart, never the key.
pub fn masked(value: &str) -> String {
    let n = value.chars().count();
    if n <= 10 {
        return "•".repeat(n.max(4));
    }
    let head: String = value.chars().take(4).collect();
    let tail: String = value.chars().skip(n - 4).collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_taken_out_of_a_paste() {
        let ant = format!("sk-ant-api03-{}", "a".repeat(40));
        let gh = format!("ghp_{}", "B".repeat(36));
        let text = format!("Use these:\n{ant}\nMY_GH={gh}\nthanks");
        let (keys, rest) = split(&text).unwrap();
        assert_eq!(keys, [PastedKey { name: "ANTHROPIC_API_KEY".into(), value: ant.clone() }, PastedKey { name: "MY_GH".into(), value: gh }]);
        assert_eq!(rest, "Use these:\nthanks");
        assert_eq!(masked(&ant), "sk-a…aaaa");
    }

    #[test]
    fn prose_and_short_strings_stay() {
        assert_eq!(split("my key is sk-ant-abc in the docs"), None);
        assert_eq!(split("sk-short"), None);
        assert_eq!(split("hello"), None);
    }

    #[test]
    fn sharing_the_screen_hides_keys_emails_and_home() {
        let key = format!("ghp_{}", "Z".repeat(36));
        let text = format!("Token {key} for ana@corp.io in /Users/ana/app (see sk-short).");
        assert_eq!(mask_sensitive(&text, Some("/Users/ana")), "Token ghp_…ZZZZ for •••@••• in ~/app (see sk-short).");
    }

    #[test]
    fn the_same_name_twice_gets_a_number() {
        let a = format!("sk-proj-{}", "x".repeat(40));
        let b = format!("sk-proj-{}", "y".repeat(40));
        let (keys, _) = split(&format!("{a}\n{b}")).unwrap();
        assert_eq!((keys[0].name.as_str(), keys[1].name.as_str()), ("OPENAI_API_KEY", "OPENAI_API_KEY_2"));
    }
}
