//! The `agy` Makelar runs: the user's own while it's within `agyVersion`
//! to `agyMaxVersion` in plugin.json, else Makelar's copy of the tested
//! release (`agyInstall`), downloaded once into the plugin's folder and
//! checked against its sha512, as Claude Code's tested copy is.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use antigravity::agy::{self, Install};
use serde_json::Value;
use sha2::{Digest, Sha512};

use crate::claude::{compatible_version, parse_version_string, resolve_plugin_dir};

/// Where agy's releases are, by build (`agyInstall.build`).
const RELEASES: &str = "https://storage.googleapis.com/antigravity-public/antigravity-cli";

/// This machine's key in `agyInstall.sha512`, and its release file.
fn platform() -> Option<(&'static str, &'static str)> {
    platform_for(std::env::consts::OS, std::env::consts::ARCH, musl())
}

fn platform_for(os: &str, arch: &str, musl: bool) -> Option<(&'static str, &'static str)> {
    Some(match (os, arch, musl) {
        ("macos", "aarch64", _) => ("darwin_arm64", "darwin-arm/cli_mac_arm64.tar.gz"),
        ("macos", "x86_64", _) => ("darwin_amd64", "darwin-x64/cli_mac_x64.tar.gz"),
        ("linux", "x86_64", false) => ("linux_amd64", "linux-x64/cli_linux_x64.tar.gz"),
        ("linux", "aarch64", false) => ("linux_arm64", "linux-arm/cli_linux_arm64.tar.gz"),
        ("linux", "x86_64", true) => ("linux_amd64_musl", "linux-x64-musl/cli_linux_x64_musl.tar.gz"),
        ("linux", "aarch64", true) => ("linux_arm64_musl", "linux-arm-musl/cli_linux_arm64_musl.tar.gz"),
        ("windows", "x86_64", _) => ("windows_amd64", "windows-x64/cli_windows_x64.exe"),
        ("windows", "aarch64", _) => ("windows_arm64", "windows-arm/cli_windows_arm64.exe"),
        _ => return None,
    })
}

/// A musl Linux (Alpine…), checked as agy's installer does: by its loader.
fn musl() -> bool {
    cfg!(target_os = "linux") && ["/lib/libc.musl-x86_64.so.1", "/lib/libc.musl-aarch64.so.1"].iter().any(|p| Path::new(p).exists())
}

struct Range {
    min: Option<String>,
    max: Option<String>,
}

impl Range {
    fn read(dir: &Path) -> Range {
        Range { min: crate::claude::manifest_string(dir, "agyVersion"), max: crate::claude::manifest_string(dir, "agyMaxVersion") }
    }

    fn fits(&self, install: &Install) -> bool {
        let Some(min) = &self.min else { return true };
        parse_version_string(&install.version).is_some_and(|v| compatible_version(&v, min, self.max.as_deref()))
    }
}

fn local_bin(dir: &Path) -> PathBuf {
    dir.join("bin").join(if cfg!(windows) { "agy.exe" } else { "agy" })
}

/// The agy to run without downloading: $KORUPSI_AGY as it is, the user's
/// own when it fits, then Makelar's copy when it does. The error says why
/// the user's own can't run (or that there is none).
pub fn find() -> Result<Install, String> {
    if let Some(install) = std::env::var_os("KORUPSI_AGY").and_then(|p| agy::at(Path::new(&p))) {
        return Ok(install);
    }
    let dir = resolve_plugin_dir();
    let range = Range::read(&dir);
    let global = agy::global();
    if let Some(install) = global.as_ref().filter(|i| range.fits(i)) {
        return Ok(install.clone());
    }
    if let Some(install) = agy::at(&local_bin(&dir)).filter(|i| range.fits(i)) {
        return Ok(install);
    }
    Err(match global {
        Some(install) => crate::engine::status::agy_version_problem(&install.version).unwrap_or_else(|| "agy can't run".into()),
        None => "Antigravity (agy) isn't installed".into(),
    })
}

/// `find`, else the tested release downloaded into Makelar's folder.
/// Slow the first time (tens of MB): not on the UI thread.
pub fn locate() -> Result<Install, String> {
    find().or_else(|why| {
        let dir = resolve_plugin_dir();
        download(&dir).map_err(|e| format!("{why}, and Makelar couldn't get agy itself: {e}"))?;
        agy::at(&local_bin(&dir)).filter(|i| Range::read(&dir).fits(i)).ok_or_else(|| format!("{why}, and the agy Makelar downloaded doesn't run"))
    })
}

/// Downloads `agyInstall` for this machine to `<dir>/bin/agy`.
fn download(dir: &Path) -> Result<(), String> {
    let data = std::fs::read_to_string(dir.join("plugin.json")).map_err(|e| e.to_string())?;
    let manifest: Value = serde_json::from_str(&data).map_err(|e| e.to_string())?;
    let spec = &manifest["agyInstall"];
    let build = spec["build"].as_str().ok_or("plugin.json names no agy build")?;
    let (key, file) = platform().ok_or("no agy release for this machine")?;
    let sha512 = spec["sha512"][key].as_str().ok_or("plugin.json has no agy checksum for this machine")?;

    let staging = dir.join("staging");
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let payload = staging.join(file.rsplit('/').next().unwrap_or("agy"));
    let url = format!("{RELEASES}/{build}/{file}");
    let result = fetch(&url, &payload).and_then(|()| {
        let bytes = std::fs::read(&payload).map_err(|e| e.to_string())?;
        if hex(&Sha512::digest(&bytes)) != sha512.to_ascii_lowercase() {
            return Err("the download doesn't match its checksum".into());
        }
        let binary = if file.ends_with(".tar.gz") {
            let ok = Command::new("tar").arg("-xzf").arg(&payload).arg("-C").arg(&staging).arg("antigravity").stdin(Stdio::null()).status().is_ok_and(|s| s.success());
            if !ok {
                return Err("couldn't unpack the download".into());
            }
            staging.join("antigravity")
        } else {
            payload.clone()
        };
        let target = local_bin(dir);
        std::fs::create_dir_all(target.parent().unwrap_or(dir)).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&target);
        std::fs::rename(&binary, &target).or_else(|_| std::fs::copy(&binary, &target).map(|_| ())).map_err(|e| e.to_string())?;
        korupsi_plugin_sdk::exe::make_executable(&target).map_err(|e| e.to_string())?;
        Ok(())
    });
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// curl ships with macOS, Linux distributions and Windows 10 on.
fn fetch(url: &str, to: &Path) -> Result<(), String> {
    let ok = Command::new("curl").args(["-fsSL", "--retry", "2", "-o"]).arg(to).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if ok { Ok(()) } else { Err(format!("couldn't download {url}")) }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(version: &str) -> Install {
        Install { program: PathBuf::from("/bin/agy"), path_env: None, version: version.into() }
    }

    #[test]
    fn the_range_comes_from_the_manifest() {
        let range = Range { min: Some("1.5".into()), max: Some("1.6".into()) };
        assert!(range.fits(&install("1.5.20")));
        assert!(range.fits(&install("agy 1.6.2")));
        assert!(!range.fits(&install("1.4.9")));
        assert!(!range.fits(&install("1.7.0")));
        assert!(!range.fits(&install("unknown")));
        assert!(Range { min: None, max: None }.fits(&install("unknown")));
    }

    #[test]
    fn every_platform_has_a_checksum() {
        let manifest: Value = serde_json::from_str(include_str!("../../plugin.json")).unwrap();
        for (os, arch) in [("macos", "aarch64"), ("macos", "x86_64"), ("linux", "x86_64"), ("linux", "aarch64"), ("windows", "x86_64"), ("windows", "aarch64")] {
            for musl in [false, true] {
                let (key, _) = platform_for(os, arch, musl).unwrap();
                assert!(manifest["agyInstall"]["sha512"][key].as_str().is_some_and(|h| h.len() == 128), "{key}");
            }
        }
    }

    #[test]
    fn hashes_read_as_lowercase_hex() {
        assert_eq!(hex(&[0x0a, 0xff]), "0aff");
    }

    /// Downloads the pinned agy (~86 MB) into a scratch plugin folder.
    #[test]
    #[ignore]
    fn downloads_the_pinned_release() {
        let dir = std::env::temp_dir().join(format!("makelar-agy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.json"), dir.join("plugin.json")).unwrap();
        download(&dir).unwrap();
        let got = agy::at(&local_bin(&dir)).unwrap();
        assert!(Range::read(&dir).fits(&got), "{}", got.version);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
