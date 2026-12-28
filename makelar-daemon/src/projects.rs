//! `makelar-daemon project`: the projects in Vibe's sidebar,
//! read and changed in Makelar Code's own `projects.json` (written by the
//! plugin's `projects.rs`), so a project added here shows up in the app.
//! Only the `projects` list is touched; pins, groups and the rest stay.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Makelar Code's data folder that has Vibe's projects (the first install
/// with a `projects.json`, else the default one).
pub fn data_dir() -> Option<PathBuf> {
    let root = korupsi_plugin_sdk::dirs::plugin_data_root()?;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("makelar-code"))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    Some(dirs.iter().find(|d| d.join("projects.json").is_file()).cloned().unwrap_or_else(|| root.join("makelar-code")))
}

fn load(dir: &Path) -> Value {
    std::fs::read_to_string(dir.join("projects.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}))
}

fn save(dir: &Path, v: &Value) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("projects.json"), serde_json::to_string_pretty(v).unwrap_or_default()).map_err(|e| e.to_string())
}

fn folders(p: &Value) -> Vec<String> {
    p["folders"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(String::from)).collect()
}

/// `name<TAB>folder, folder…` per project, archived ones marked.
pub fn list(dir: &Path) -> Vec<String> {
    load(dir)["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let archived = if p["archived"] == true { " (archived)" } else { "" };
            format!("{}{archived}\t{}", p["name"].as_str().unwrap_or_default(), folders(p).join(", "))
        })
        .collect()
}

/// Adds `folder` as a project of its own, named after it (as the app's
/// *Add Project Folder* does). Its name, or an error when a project has it.
pub fn add(dir: &Path, folder: &str) -> Result<String, String> {
    let folder = std::fs::canonicalize(folder).map_err(|e| format!("{folder}: {e}"))?;
    if !folder.is_dir() {
        return Err(format!("{} isn't a folder.", folder.display()));
    }
    let folder = folder.to_string_lossy().into_owned();
    let mut v = load(dir);
    if !v["projects"].is_array() {
        v["projects"] = json!([]);
    }
    let list = v["projects"].as_array_mut().expect("array");
    if let Some(p) = list.iter().find(|p| folders(p).contains(&folder)) {
        return Err(format!("{folder} is already in the project {}.", p["name"].as_str().unwrap_or_default()));
    }
    let base = Path::new(&folder).file_name().map_or_else(|| folder.clone(), |n| n.to_string_lossy().into_owned());
    let mut name = base.clone();
    let mut n = 2;
    while list.iter().any(|p| p["name"] == name.as_str()) {
        name = format!("{base} {n}");
        n += 1;
    }
    list.push(json!({ "name": name, "folders": [folder], "pinned": false, "archived": false, "icon": "" }));
    save(dir, &v)?;
    Ok(name)
}

/// Takes the project named `which`, or the one with that folder, out of
/// the sidebar (its conversations stay on disk). Its name.
pub fn remove(dir: &Path, which: &str) -> Result<String, String> {
    let folder = std::fs::canonicalize(which).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| which.to_owned());
    let mut v = load(dir);
    let list = v["projects"].as_array_mut().ok_or("There are no projects.")?;
    let i = list
        .iter()
        .position(|p| p["name"] == which || folders(p).iter().any(|f| f == &folder || f == which))
        .ok_or_else(|| format!("No project named or with the folder {which}."))?;
    let name = list.remove(i)["name"].as_str().unwrap_or_default().to_owned();
    // Conversations moved to it go back under their own folders.
    if let Some(assigned) = v["assigned"].as_object_mut() {
        assigned.retain(|_, p| p != name.as_str());
    }
    save(dir, &v)?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove_keep_the_rest_of_the_file() {
        let dir = std::env::temp_dir().join(format!("makelar-daemon-proj-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = dir.join("app");
        std::fs::create_dir_all(&ws).unwrap();
        save(&dir, &json!({ "projects": [{ "name": "app", "folders": ["/elsewhere/app"] }], "pinned": ["s1"], "assigned": { "s2": "app" } })).unwrap();
        let name = add(&dir, &ws.to_string_lossy()).unwrap();
        assert_eq!(name, "app 2", "a free name");
        assert!(add(&dir, &ws.to_string_lossy()).is_err(), "listed once");
        assert_eq!(list(&dir).len(), 2);
        assert_eq!(remove(&dir, "app").unwrap(), "app");
        let v = load(&dir);
        assert_eq!(v["pinned"], json!(["s1"]));
        assert_eq!(v["assigned"], json!({}));
        assert_eq!(remove(&dir, &ws.to_string_lossy()).unwrap(), "app 2");
        assert!(remove(&dir, "nope").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
