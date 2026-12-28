pub fn create_user(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name must not be empty".into());
    }
    if name.len() > 32 {
        return Err("name is too long".into());
    }
    Ok(format!("user:{name}"))
}

pub fn create_team(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name must not be empty".into());
    }
    if name.len() > 32 {
        return Err("name is too long".into());
    }
    Ok(format!("team:{name}"))
}

pub fn rename(old: &str, new: &str) -> Result<String, String> {
    let new = new.trim();
    if new.is_empty() {
        return Err("name must not be empty".into());
    }
    if new.len() > 32 {
        return Err("name is too long".into());
    }
    Ok(format!("{old} -> {new}"))
}
