//! Devices (`/devices`): the iOS Simulators (`xcrun simctl`)
//! and Android devices and emulators (`adb`, `emulator`) on this computer:
//! boot or shut one down, open a URL on it, and take a screenshot that
//! goes into the chat as an attachment. Every call runs on a worker.

use std::path::{Path, PathBuf};
use std::process::Command;

use korupsi_plugin_sdk::view::*;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Platform {
    Ios,
    Android,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub platform: Platform,
    /// A Simulator's UDID, an adb serial, or `avd:<name>` for an emulator
    /// that isn't running.
    pub id: String,
    pub name: String,
    /// "iOS 26.1", "Android".
    pub os: String,
    pub booted: bool,
}

/// `xcrun simctl list devices --json`: the available ones, booted first.
pub fn parse_simctl(v: &Value) -> Vec<Device> {
    let mut out = Vec::new();
    for (runtime, list) in v["devices"].as_object().into_iter().flatten() {
        // com.apple.CoreSimulator.SimRuntime.iOS-26-1 → iOS 26.1
        let os = runtime.rsplit('.').next().unwrap_or(runtime).replacen('-', " ", 1).replace('-', ".");
        for d in list.as_array().into_iter().flatten().filter(|d| d["isAvailable"] != false) {
            let (Some(id), Some(name)) = (d["udid"].as_str(), d["name"].as_str()) else { continue };
            out.push(Device { platform: Platform::Ios, id: id.into(), name: name.into(), os: os.clone(), booted: d["state"] == "Booted" });
        }
    }
    out.sort_by(|a, b| b.booted.cmp(&a.booted).then(a.name.cmp(&b.name)));
    out
}

/// `adb devices -l`: the devices and emulators adb reaches.
pub fn parse_adb(text: &str) -> Vec<Device> {
    text.lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let serial = words.next()?;
            let rest: Vec<&str> = words.collect();
            (rest.first() == Some(&"device")).then(|| {
                let model = rest.iter().find_map(|w| w.strip_prefix("model:")).map_or_else(|| serial.to_string(), |m| m.replace('_', " "));
                Device { platform: Platform::Android, id: serial.into(), name: model, os: "Android".into(), booted: true }
            })
        })
        .collect()
}

/// The Android SDK's tools (`adb`, `emulator`): on PATH, else in the SDK.
fn sdk_tool(name: &str) -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(name)).find(|p| p.is_file()));
    let sdk = std::env::var_os("ANDROID_HOME")
        .or_else(|| std::env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| korupsi_plugin_sdk::home_dir().map(|h| h.join(if cfg!(target_os = "macos") { "Library/Android/sdk" } else { "Android/Sdk" })));
    let sub = if name == "adb" { "platform-tools" } else { "emulator" };
    on_path.or_else(|| sdk.map(|s| s.join(sub).join(name)).filter(|p| p.is_file()))
}

fn run(program: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program).args(args).output().map_err(|e| format!("Couldn't run {}: {e}", program.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Every device found, and what couldn't be looked at (no Xcode, no SDK).
pub fn list() -> (Vec<Device>, Vec<String>) {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    if cfg!(target_os = "macos") {
        match run(Path::new("xcrun"), &["simctl", "list", "devices", "--json"]).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string())) {
            Ok(v) => found.extend(parse_simctl(&v)),
            Err(_) => missing.push("iOS Simulators need Xcode (xcode-select --install isn't enough).".to_string()),
        }
    }
    match sdk_tool("adb") {
        Some(adb) => {
            let running = run(&adb, &["devices", "-l"]).map(|t| parse_adb(&t)).unwrap_or_default();
            found.extend(running.iter().cloned());
            // Emulators not running yet, to boot.
            if let Some(emulator) = sdk_tool("emulator") {
                let avds = run(&emulator, &["-list-avds"]).unwrap_or_default();
                for avd in avds.lines().map(str::trim).filter(|a| !a.is_empty() && !a.starts_with("INFO")) {
                    found.push(Device { platform: Platform::Android, id: format!("avd:{avd}"), name: avd.replace('_', " "), os: "Android emulator".into(), booted: false });
                }
            }
        }
        None => missing.push("Android devices need the Android SDK's platform-tools (adb).".to_string()),
    }
    (found, missing)
}

/// Boots (`true`) or shuts down a device.
pub fn power(d: &Device, on: bool) -> Result<String, String> {
    match (&d.platform, on) {
        (Platform::Ios, true) => {
            run(Path::new("xcrun"), &["simctl", "boot", &d.id])?;
            // Its window, so it can be seen and used.
            let _ = Command::new("open").args(["-a", "Simulator"]).status();
            Ok(format!("{} is starting.", d.name))
        }
        (Platform::Ios, false) => run(Path::new("xcrun"), &["simctl", "shutdown", &d.id]).map(|_| format!("{} shut down.", d.name)),
        (Platform::Android, true) => {
            let avd = d.id.strip_prefix("avd:").ok_or("It's already running.")?;
            let emulator = sdk_tool("emulator").ok_or("The Android SDK's emulator isn't installed.")?;
            Command::new(emulator).args(["-avd", avd]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map_err(|e| e.to_string())?;
            Ok(format!("{} is starting (a minute or so).", d.name))
        }
        (Platform::Android, false) => {
            let adb = sdk_tool("adb").ok_or("adb isn't installed.")?;
            run(&adb, &["-s", &d.id, "emu", "kill"]).map(|_| format!("{} shut down.", d.name))
        }
    }
}

/// Opens `url` on a running device (its browser, or the app for a deep link).
pub fn open_url(d: &Device, url: &str) -> Result<String, String> {
    match d.platform {
        Platform::Ios => run(Path::new("xcrun"), &["simctl", "openurl", &d.id, url]),
        Platform::Android => run(&sdk_tool("adb").ok_or("adb isn't installed.")?, &["-s", &d.id, "shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", url]),
    }
    .map(|_| format!("Opened {url} on {}.", d.name))
}

/// A PNG of the device's screen in `dir`.
pub fn screenshot(d: &Device, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis());
    let path = dir.join(format!("device-{stamp}.png"));
    let target = path.to_string_lossy().into_owned();
    match d.platform {
        Platform::Ios => {
            run(Path::new("xcrun"), &["simctl", "io", &d.id, "screenshot", &target])?;
        }
        Platform::Android => {
            let adb = sdk_tool("adb").ok_or("adb isn't installed.")?;
            let out = Command::new(adb).args(["-s", &d.id, "exec-out", "screencap", "-p"]).output().map_err(|e| e.to_string())?;
            if !out.status.success() || !out.stdout.starts_with(b"\x89PNG") {
                return Err(format!("{} gave no screenshot: {}", d.name, String::from_utf8_lossy(&out.stderr).trim()));
            }
            std::fs::write(&path, out.stdout).map_err(|e| e.to_string())?;
        }
    }
    Ok(path)
}

/// The Devices page: each device with what can be done with it.
pub fn view(devices: &[Device], missing: &[String], busy: Option<&str>, message: &Option<(String, bool)>) -> Node {
    let head = hstack([
        button("Done", "devices_close").icon("chevron.left").borderless(),
        spacer(),
        label("Devices", "iphone").font("headline"),
        spacer(),
        button("Refresh", "devices_open").icon("arrow.clockwise").borderless(),
    ])
    .spacing(8.0)
    .padding(10.0);
    let mut rows: Vec<Node> = Vec::new();
    if let Some(b) = busy {
        rows.push(hstack([progress(None).width(60.0), text(b).font("caption").foreground("secondary")]).spacing(8.0));
    }
    rows.extend(crate::view::outcome_line(message));
    rows.push(hstack([text_field("devices_url", "URL to open on a running device (http://localhost:5173, myapp://…)"), spacer()]).spacing(6.0));
    for (i, d) in devices.iter().enumerate() {
        let icon = if d.platform == Platform::Ios { "iphone" } else { "candybarphone" };
        let mut actions: Vec<Node> = vec![image(icon), vstack([text(&d.name).font("callout"), text(&format!("{} · {}", d.os, if d.booted { "running" } else { "off" })).font("caption").foreground("secondary")]).spacing(2.0).align("leading"), spacer()];
        if d.booted {
            actions.push(button("Screenshot", &format!("devices_shot:{i}")).icon("camera").borderless().help("Attach its screen to your next message"));
            actions.push(button("Open URL", &format!("devices_url:{i}")).icon("link").borderless());
            actions.push(button("Shut Down", &format!("devices_off:{i}")).borderless());
        } else {
            actions.push(button("Boot", &format!("devices_on:{i}")).icon("power").borderless());
        }
        rows.push(hstack(actions).spacing(6.0));
    }
    if devices.is_empty() && busy.is_none() {
        rows.push(text("No Simulators or Android devices found.").font("caption").foreground("secondary"));
    }
    for m in missing {
        rows.push(text(m).font("caption").foreground("secondary"));
    }
    vstack([head, divider(), vstack(rows).spacing(10.0).padding(14.0).align("leading")]).spacing(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulators_and_android_devices_are_read() {
        let v = serde_json::json!({ "devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-26-1": [
                { "udid": "A", "name": "iPhone 17 Pro", "state": "Shutdown", "isAvailable": true },
                { "udid": "B", "name": "iPad Air", "state": "Booted", "isAvailable": true },
                { "udid": "C", "name": "Old", "state": "Shutdown", "isAvailable": false },
            ]
        }});
        let sims = parse_simctl(&v);
        assert_eq!(sims.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["B", "A"], "booted first, unavailable left out");
        assert_eq!(sims[0].os, "iOS 26.1");
        let adb = "* daemon started successfully\nList of devices attached\nemulator-5554          device product:sdk model:Pixel_8 device:emu transport_id:1\nR58M offline\n\n";
        let phones = parse_adb(adb);
        assert_eq!(phones.len(), 1);
        assert_eq!((phones[0].id.as_str(), phones[0].name.as_str(), phones[0].booted), ("emulator-5554", "Pixel 8", true));
    }
}
