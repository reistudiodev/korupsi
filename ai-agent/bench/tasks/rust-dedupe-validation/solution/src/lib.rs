fn valid_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name must not be empty".into());
    }
    if name.len() > 32 {
        return Err("name is too long".into());
    }
    Ok(name)
}

pub fn create_user(name: &str) -> Result<String, String> {
    Ok(format!("user:{}", valid_name(name)?))
}

pub fn create_team(name: &str) -> Result<String, String> {
    Ok(format!("team:{}", valid_name(name)?))
}

pub fn rename(old: &str, new: &str) -> Result<String, String> {
    Ok(format!("{old} -> {}", valid_name(new)?))
}
