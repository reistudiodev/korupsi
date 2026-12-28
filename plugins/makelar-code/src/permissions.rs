//! Claude Code's permission rules ("Bash(npm test:*)", "Read"…), as the
//! extension shows them: listed by the session (`list_permission_rules`),
//! changed by `claude edit-permission-rules --json`, which writes the right
//! settings file. The session picks the change up by itself.

use serde_json::{json, Value};

/// allow, ask, deny: how the panel groups them.
pub const BEHAVIORS: &[(&str, &str)] = &[("allow", "Allow"), ("ask", "Ask"), ("deny", "Deny")];

/// Where a rule can be saved, as Claude Code names the settings files.
pub const DESTINATIONS: &[(&str, &str)] = &[
    ("localSettings", "This project, only me (.claude/settings.local.json)"),
    ("projectSettings", "This project, shared (.claude/settings.json)"),
    ("userSettings", "All projects (~/.claude/settings.json)"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// "allow", "ask" or "deny".
    pub behavior: String,
    /// "localSettings", "projectSettings", "userSettings", "policySettings", "cliArg"…
    pub source: String,
    pub rule: String,
    /// Claude Code's reading of it: "Any Bash command starting with npm test".
    pub description: String,
    /// Kept in a settings file the panel can change.
    pub editable: bool,
}

impl Rule {
    pub fn source_label(&self) -> &str {
        match self.source.as_str() {
            "localSettings" => "Local",
            "projectSettings" => "Project",
            "userSettings" => "User",
            "policySettings" | "managedSettings" => "Managed",
            "cliArg" => "Command line",
            "session" => "This session",
            other => other,
        }
    }
}

/// The rules in Claude Code's answer to `list_permission_rules`.
pub fn parse_rules(response: &Value) -> Vec<Rule> {
    let Some(list) = response["state"]["rules"].as_array() else { return Vec::new() };
    list.iter()
        .filter_map(|r| {
            let rule = r["rule"].as_str().filter(|s| !s.is_empty())?.to_string();
            let d = &r["description"];
            let description = ["prefix", "emphasis", "suffix"].iter().filter_map(|k| d[*k].as_str()).collect::<String>();
            let source = r["source"].as_str().unwrap_or_default().to_string();
            Some(Rule {
                behavior: r["behavior"].as_str().unwrap_or("allow").to_string(),
                editable: r["editability"] == "persistent"
                    && matches!(source.as_str(), "localSettings" | "projectSettings" | "userSettings"),
                source,
                description,
                rule,
            })
        })
        .collect()
}

/// `edit-permission-rules` input adding `rules`.
pub fn add_request(rules: &[String], behavior: &str, destination: &str) -> Result<Value, String> {
    if rules.is_empty() {
        return Err("Enter a rule, such as Bash(npm test:*) or WebFetch(domain:docs.rs).".into());
    }
    check(behavior, destination)?;
    Ok(json!({ "op": "add", "rules": rules, "behavior": behavior, "destination": destination }))
}

/// `edit-permission-rules` input removing `rule` from `source`.
pub fn remove_request(rule: &str, behavior: &str, source: &str) -> Result<Value, String> {
    check(behavior, source)?;
    Ok(json!({ "op": "remove", "rule": rule, "behavior": behavior, "source": source }))
}

fn check(behavior: &str, destination: &str) -> Result<(), String> {
    if !BEHAVIORS.iter().any(|(b, _)| *b == behavior) {
        return Err(format!("Unknown kind of rule “{behavior}”."));
    }
    if !DESTINATIONS.iter().any(|(d, _)| *d == destination) {
        return Err(format!("Rules can't be saved to “{destination}”."));
    }
    Ok(())
}

/// What the edit reported: warnings worth showing.
pub fn edit_warnings(last_line: &str) -> Vec<String> {
    serde_json::from_str::<Value>(last_line)
        .ok()
        .and_then(|v| v["warnings"].as_array().map(|w| w.iter().filter_map(Value::as_str).map(String::from).collect()))
        .unwrap_or_default()
}

/// Rules typed into the field: one per line or comma, outside parentheses
/// ("Bash(git diff:*), Read" is two).
pub fn split_rules(input: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in input.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' | '\n' if depth == 0 => {
                rules.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    rules.push(current);
    rules.into_iter().map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From Claude Code 2.1.316's answer to `list_permission_rules`.
    #[test]
    fn rules_are_read_with_their_description() {
        let response = json!({ "state": { "rules": [
            { "behavior": "allow", "source": "localSettings", "rule": "Bash(npm test:*)",
              "description": { "prefix": "Any Bash command starting with ", "emphasis": "npm test" }, "editability": "persistent" },
            { "behavior": "deny", "source": "policySettings", "rule": "WebFetch",
              "description": { "prefix": "Any use of the ", "emphasis": "WebFetch", "suffix": " tool" }, "editability": "readonly" }
        ], "workspaceDirectories": [], "managedOnly": false }});
        let rules = parse_rules(&response);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].description, "Any Bash command starting with npm test");
        assert!(rules[0].editable);
        assert_eq!(rules[1].description, "Any use of the WebFetch tool");
        assert!(!rules[1].editable, "managed rules stay");
        assert_eq!(rules[1].source_label(), "Managed");
    }

    #[test]
    fn edit_requests_have_the_extensions_shape() {
        let add = add_request(&["Read".into()], "allow", "localSettings").unwrap();
        assert_eq!(add, json!({ "op": "add", "rules": ["Read"], "behavior": "allow", "destination": "localSettings" }));
        let remove = remove_request("Read", "deny", "userSettings").unwrap();
        assert_eq!(remove["op"], "remove");
        assert_eq!(remove["source"], "userSettings");
        assert!(add_request(&[], "allow", "localSettings").is_err());
        assert!(add_request(&["Read".into()], "always", "localSettings").is_err());
        assert!(remove_request("Read", "allow", "policySettings").is_err());
    }

    #[test]
    fn typed_rules_split_outside_parentheses() {
        assert_eq!(split_rules("Bash(git diff:*, git log:*), Read\nWebFetch(domain:docs.rs)"), [
            "Bash(git diff:*, git log:*)",
            "Read",
            "WebFetch(domain:docs.rs)"
        ]);
        assert!(split_rules(" , ").is_empty());
    }

    #[test]
    fn warnings_come_from_the_last_line() {
        assert_eq!(edit_warnings(r#"{"warnings":["Rule shadowed"],"stored":["Read"]}"#), ["Rule shadowed"]);
        assert!(edit_warnings("not json").is_empty());
    }
}
