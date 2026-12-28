use std::collections::HashMap;

/// Reads "key = value" lines. Blank lines and lines starting with '#' are
/// skipped. `port` is required and must be a number from 1 to 65535.
pub fn parse(text: &str) -> Result<HashMap<String, String>, String> {
    let mut map = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line.split_once('=').ok_or(format!("line {}: expected key = value", i + 1))?;
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    let port = map.get("port").ok_or("missing key: port")?;
    match port.parse::<u16>() {
        Ok(p) if p > 0 => {}
        _ => return Err(format!("invalid port: {port}")),
    }
    Ok(map)
}
