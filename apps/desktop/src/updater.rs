//! App auto-updater: checks GitHub Releases against the
//! running version, pre-downloads the platform installer in the background
//! before restart, and installs when the user chooses.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_RELEASE_URL: &str = "https://api.github.com/repos/reistudiodev/korupsi/releases/latest";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub tag: String,
    pub notes: String,
    pub html_url: String,
    pub asset_url: Option<String>,
    pub asset_name: Option<String>,
}

/// Parses `"v0.4.2"` or `"0.4.2-beta"` into `(major, minor, patch)`.
pub fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let clean = s.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// True when `candidate` is strictly newer than `current`.
pub fn is_newer(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(c), Some(n)) => n > c,
        _ => false,
    }
}

/// Picks the best release asset for this OS and CPU architecture.
pub fn select_platform_asset(assets: &[Value]) -> Option<(String, String)> {
    let arch = std::env::consts::ARCH; // "aarch64" | "x86_64"
    let exts: &[&str] = if cfg!(target_os = "macos") {
        &[".dmg", ".pkg", ".zip"]
    } else if cfg!(windows) {
        &[".msi", ".exe", ".zip"]
    } else {
        &[".AppImage", ".deb", ".tar.gz"]
    };
    let mut best: Option<(i32, String, String)> = None;
    for a in assets {
        let (Some(name), Some(url)) = (a["name"].as_str(), a["browser_download_url"].as_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".sha256") || lower.ends_with(".sig") || lower.ends_with(".blockmap") {
            continue;
        }
        let Some(ext_rank) = exts.iter().position(|e| lower.ends_with(&e.to_ascii_lowercase())) else {
            continue;
        };
        let mut score = 100 - (ext_rank as i32) * 10;
        if (arch == "aarch64" && (lower.contains("arm64") || lower.contains("aarch64")))
            || (arch == "x86_64" && (lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x64")))
        {
            score += 20;
        } else if lower.contains("universal") {
            score += 10;
        }
        if best.as_ref().is_none_or(|(b, _, _)| score > *b) {
            best = Some((score, name.to_string(), url.to_string()));
        }
    }
    best.map(|(_, n, u)| (n, u))
}

pub fn updates_dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".korupsi").join("updates")
}

/// Checks for a newer release (blocking — call on a background thread).
pub fn check_latest() -> Result<Option<Release>, String> {
    let url = std::env::var("KORUPSI_UPDATE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_URL.to_string());
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "12", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: Korupsi-Updater", &url])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't check for updates: {e}"))?;
    if !out.status.success() {
        return Err(format!("Update check failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("Invalid release JSON: {e}"))?;
    parse_release(&v, CURRENT_VERSION)
}

pub fn parse_release(v: &Value, current: &str) -> Result<Option<Release>, String> {
    let tag = v["tag_name"].as_str().unwrap_or("").trim().to_string();
    if tag.is_empty() {
        return Ok(None);
    }
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    if !is_newer(current, &version) {
        return Ok(None);
    }
    let assets = v["assets"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let (asset_name, asset_url) = match select_platform_asset(assets) {
        Some((n, u)) => (Some(n), Some(u)),
        None => (None, None),
    };
    Ok(Some(Release {
        version,
        tag,
        notes: v["body"].as_str().unwrap_or("").chars().take(600).collect(),
        html_url: v["html_url"].as_str().unwrap_or("").to_string(),
        asset_url,
        asset_name,
    }))
}

/// Pre-downloads `release` into `~/.korupsi/updates/<version>/` so it is ready
/// to install whenever the user chooses to restart.
pub fn download_release(release: &Release) -> Result<PathBuf, String> {
    let (Some(url), Some(name)) = (&release.asset_url, &release.asset_name) else {
        return Err("No downloadable installer found for this platform.".into());
    };
    let dir = updates_dir().join(&release.version);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(name);
    if dest.is_file() && std::fs::metadata(&dest).map_or(0, |m| m.len()) > 1024 {
        return Ok(dest);
    }
    let part = dir.join(format!("{name}.part"));
    let out = Command::new("curl")
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&part)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't download update: {e}"))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Download failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Opens the downloaded installer (DMG on macOS, MSI/EXE on Windows, folder/AppImage on Linux).
pub fn open_downloaded(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn().map_err(|e| e.to_string())?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        Command::new("cmd").args(["/C", "start", ""]).arg(path).spawn().map_err(|e| e.to_string())?;
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target = path.parent().unwrap_or(path);
        Command::new("xdg-open").arg(target).spawn().map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_semver_versions() {
        assert!(is_newer("0.1.0", "v0.2.0"));
        assert!(is_newer("0.2.0", "0.2.1"));
        assert!(!is_newer("0.2.1", "0.2.1"));
        assert!(!is_newer("1.0.0", "0.9.9"));
    }

    #[test]
    fn parses_release_and_picks_platform_asset() {
        let v = json!({
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/reistudiodev/korupsi/releases/tag/v9.9.9",
            "body": "Big release",
            "assets": [
                { "name": "Korupsi-9.9.9-arm64.dmg", "browser_download_url": "https://example.com/arm64.dmg" },
                { "name": "Korupsi-9.9.9-x86_64.dmg", "browser_download_url": "https://example.com/x64.dmg" },
                { "name": "Korupsi-9.9.9-x86_64.AppImage", "browser_download_url": "https://example.com/x64.AppImage" },
                { "name": "Korupsi-9.9.9-x64.msi", "browser_download_url": "https://example.com/x64.msi" }
            ]
        });
        let rel = parse_release(&v, "0.1.0").unwrap().expect("newer release");
        assert_eq!(rel.version, "9.9.9");
        assert!(rel.asset_name.is_some());
        assert!(parse_release(&v, "9.9.9").unwrap().is_none());
    }
}
