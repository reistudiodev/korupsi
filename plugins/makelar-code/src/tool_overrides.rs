//! MCP servers and skills turned off for one chat: `/tools` lists them, `/tools off github` and
//! `/tools off skill:pdf` turn one off in this chat only, `/tools on …`
//! back on. Kept per session in the session meta; the next start of the
//! chat's engine applies it (Claude Code: `--disallowedTools`; the others
//! aren't given the server).

/// An entry: `mcp:<server>` or `skill:<name>`.
pub fn entry(word: &str) -> Option<String> {
    let word = word.trim();
    let (kind, name) = match word.split_once(':') {
        Some((k @ ("mcp" | "skill"), n)) => (k, n.trim()),
        Some(_) => return None,
        None => ("mcp", word),
    };
    let ok = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    ok.then(|| format!("{kind}:{name}"))
}

/// What `/tools <args>` asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    List,
    Off(Vec<String>),
    On(Vec<String>),
    /// Everything back on.
    Reset,
    Bad(String),
}

pub fn parse(args: &str) -> Command {
    let mut words = args.split_whitespace();
    let verb = words.next().unwrap_or_default();
    let names: Vec<&str> = words.collect();
    let entries = || -> Result<Vec<String>, String> {
        if names.is_empty() {
            return Err(format!("/tools {verb} <server> (or skill:<name>)"));
        }
        names.iter().map(|w| entry(w).ok_or_else(|| format!("“{w}” isn't a server or skill:<name>."))).collect()
    };
    match verb {
        "" | "list" => Command::List,
        "reset" => Command::Reset,
        "off" | "disable" => entries().map_or_else(Command::Bad, Command::Off),
        "on" | "enable" => entries().map_or_else(Command::Bad, Command::On),
        other => Command::Bad(format!("/tools {other}? Use /tools, /tools off <name>, /tools on <name>, or /tools reset.")),
    }
}

/// `off` with `cmd` applied; whether it changed.
pub fn apply(off: &mut Vec<String>, cmd: &Command) -> bool {
    let before = off.clone();
    match cmd {
        Command::Off(add) => {
            for e in add {
                if !off.contains(e) {
                    off.push(e.clone());
                }
            }
        }
        Command::On(remove) => off.retain(|e| !remove.contains(e)),
        Command::Reset => off.clear(),
        Command::List | Command::Bad(_) => {}
    }
    *off != before
}

/// Claude Code's flags for the entries: a server's every tool
/// (`mcp__<server>`), a skill (`Skill(<name>)`).
pub fn claude_flags(off: &[String]) -> Vec<String> {
    off.iter()
        .filter_map(|e| match e.split_once(':') {
            Some(("mcp", n)) => Some(format!("mcp__{n}")),
            Some(("skill", n)) => Some(format!("Skill({n})")),
            _ => None,
        })
        .flat_map(|rule| ["--disallowedTools".to_owned(), rule])
        .collect()
}

/// Whether the server `name` is off in this chat.
pub fn server_off(off: &[String], name: &str) -> bool {
    off.iter().any(|e| e.strip_prefix("mcp:") == Some(name))
}

/// `/tools`' answer: what's off, and the servers there are.
pub fn describe(off: &[String], servers: &[String]) -> String {
    let mut out = if off.is_empty() {
        "Every MCP server and skill is on in this chat.".to_owned()
    } else {
        format!("Off in this chat: {}.", off.iter().map(|e| format!("`{}`", e.trim_start_matches("mcp:"))).collect::<Vec<_>>().join(", "))
    };
    if !servers.is_empty() {
        let list: Vec<String> = servers.iter().map(|s| if server_off(off, s) { format!("~~{s}~~") } else { s.clone() }).collect();
        out.push_str(&format!("\n\nMCP servers: {}.", list.join(", ")));
    }
    out.push_str("\n\n`/tools off <server>` or `/tools off skill:<name>` turns one off here only; `/tools on …` or `/tools reset` turns them back on. It applies from the next message.");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_and_entries() {
        assert_eq!(parse(""), Command::List);
        assert_eq!(parse("off github skill:pdf"), Command::Off(vec!["mcp:github".into(), "skill:pdf".into()]));
        assert_eq!(parse("on mcp:github"), Command::On(vec!["mcp:github".into()]));
        assert_eq!(parse("reset"), Command::Reset);
        assert!(matches!(parse("off"), Command::Bad(_)));
        assert!(matches!(parse("off rm;-rf"), Command::Bad(_)));
        assert!(matches!(parse("off tool:x"), Command::Bad(_)));
        assert!(matches!(parse("toggle x"), Command::Bad(_)));
    }

    #[test]
    fn applying_and_claude_flags() {
        let mut off = Vec::new();
        assert!(apply(&mut off, &parse("off github skill:pdf")));
        assert!(!apply(&mut off, &parse("off github")), "already off");
        assert_eq!(claude_flags(&off), ["--disallowedTools", "mcp__github", "--disallowedTools", "Skill(pdf)"]);
        assert!(server_off(&off, "github") && !server_off(&off, "pdf"));
        assert!(apply(&mut off, &parse("on github")));
        assert_eq!(off, ["skill:pdf"]);
        assert!(apply(&mut off, &Command::Reset));
        assert!(off.is_empty());
    }

    #[test]
    fn describes_what_is_off() {
        let text = describe(&["mcp:github".into()], &["github".into(), "linear".into()]);
        assert!(text.contains("Off in this chat: `github`") && text.contains("~~github~~, linear"), "{text}");
    }
}
