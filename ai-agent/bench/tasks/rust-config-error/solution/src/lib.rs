use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum ConfigError {
    Missing(String),
    InvalidPort(String),
    Syntax { line: usize },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Missing(k) => write!(f, "missing key: {k}"),
            ConfigError::InvalidPort(p) => write!(f, "invalid port: {p}"),
            ConfigError::Syntax { line } => write!(f, "line {line}: expected key = value"),
        }
    }
}

impl std::error::Error for ConfigError {}

pub fn parse(text: &str) -> Result<HashMap<String, String>, ConfigError> {
    let mut map = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line.split_once('=').ok_or(ConfigError::Syntax { line: i + 1 })?;
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    let port = map.get("port").ok_or_else(|| ConfigError::Missing("port".into()))?;
    match port.parse::<u16>() {
        Ok(p) if p > 0 => {}
        _ => return Err(ConfigError::InvalidPort(port.clone())),
    }
    Ok(map)
}
