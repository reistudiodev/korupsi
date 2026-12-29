//! SnapShots: a picture of another app's window, and the text
//! its accessibility tree shows, attached to Vibe's message box, so the
//! agent sees what you were looking at.
//!
//! "Last window" is the frontmost window behind Korupsi: the one you were
//! in before switching here. "Pick window" lets you click one (picture
//! only: macOS doesn't say which window was clicked).
//!
//! macOS only for now: `screencapture` takes the picture (Screen Recording
//! permission), System Events reads the text (Accessibility permission).

use std::path::PathBuf;

/// What a snapshot made: files for the composer, and what to say.
#[derive(Debug, Default)]
pub struct Snap {
    pub image: Option<PathBuf>,
    pub text: Option<PathBuf>,
    /// "Safari — Pull request #12", for the status bar.
    pub label: String,
    /// Why the text is missing, when it is.
    pub note: Option<String>,
}

/// A window as the window server lists it, front to back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win {
    pub id: u64,
    pub pid: u32,
    pub app: String,
    pub title: String,
    pub width: i64,
    pub height: i64,
}

/// Owners whose windows are never "the window you were in".
const SYSTEM_OWNERS: &[&str] = &["Window Server", "Dock", "Control Center", "Notification Center", "SystemUIServer", "Spotlight", "screencaptureui", "WindowManager"];

/// The window to take for "last window": the frontmost normal-size
/// window of another app.
pub fn behind(windows: &[Win], own_pid: u32) -> Option<&Win> {
    windows.iter().find(|w| w.pid != own_pid && w.width >= 80 && w.height >= 60 && !SYSTEM_OWNERS.contains(&w.app.as_str()))
}

/// Reads the JSON list the window-list script prints.
pub fn parse_windows(json: &str) -> Vec<Win> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(json) else { return Vec::new() };
    list.iter()
        .filter(|w| w["kCGWindowLayer"].as_i64() == Some(0))
        .filter_map(|w| {
            Some(Win {
                id: w["kCGWindowNumber"].as_u64()?,
                pid: w["kCGWindowOwnerPID"].as_u64()? as u32,
                app: w["kCGWindowOwnerName"].as_str().unwrap_or_default().to_owned(),
                title: w["kCGWindowName"].as_str().unwrap_or_default().to_owned(),
                width: w["kCGWindowBounds"]["Width"].as_f64().unwrap_or(0.0) as i64,
                height: w["kCGWindowBounds"]["Height"].as_f64().unwrap_or(0.0) as i64,
            })
        })
        .collect()
}

/// Parses `wmctrl -lpG` lines into `Win` entries (Linux).
/// Format: `<hex_id> <desktop> <pid> <x> <y> <w> <h> <host> <title...>`
#[cfg(any(target_os = "linux", test))]
pub fn parse_wmctrl(text: &str) -> Vec<Win> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let id_hex = parts.next()?.trim_start_matches("0x");
            let id = u64::from_str_radix(id_hex, 16).ok()?;
            let _desktop = parts.next()?;
            let pid: u32 = parts.next()?.parse().ok()?;
            let _x = parts.next()?;
            let _y = parts.next()?;
            let width: i64 = parts.next()?.parse().ok()?;
            let height: i64 = parts.next()?.parse().ok()?;
            let _host = parts.next()?;
            let title = parts.collect::<Vec<_>>().join(" ");
            let app = title.rsplit(" — ").next().or_else(|| title.rsplit(" - ").next()).unwrap_or("Window").to_owned();
            Some(Win { id, pid, app, title, width, height })
        })
        .collect()
}

/// A file name part made safe ("Safari — PR #12/3" → "Safari — PR #12-3").
pub fn file_part(s: &str) -> String {
    let s: String = s.chars().map(|c| if matches!(c, '/' | '\\' | ':' | '\n' | '\r' | '\t') { '-' } else { c }).take(60).collect();
    let s = s.trim().trim_matches('.').to_owned();
    if s.is_empty() { "Window".into() } else { s }
}

/// The text file attached beside the picture: where it came from, then
/// the window's text (capped so one huge page doesn't swamp the prompt).
pub fn text_document(app: &str, title: &str, text: &str) -> String {
    const MAX: usize = 40_000;
    let mut body: String = text.chars().take(MAX).collect();
    if text.chars().count() > MAX {
        body.push_str("\n… (cut here: the window had more text)");
    }
    let what = if title.is_empty() { format!("a {app} window") } else { format!("the {app} window \"{title}\"") };
    format!("Text read from {what} through its accessibility tree (a SnapShot).\n\n{body}\n")
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// The window list, front to back, as JSON (JXA bridges CoreGraphics).
    const LIST_WINDOWS: &str = r#"
ObjC.import('CoreGraphics');
const opts = $.kCGWindowListOptionOnScreenOnly | $.kCGWindowListExcludeDesktopElements;
JSON.stringify(ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(opts, $.kCGNullWindowID))));
"#;

    /// The text of one window (argv: pid, title), at most ~1500 elements.
    const READ_TEXT: &str = r#"
function run(argv) {
  const pid = Number(argv[0]), title = argv[1] || '';
  const se = Application('System Events');
  const proc = se.processes.whose({ unixId: pid })[0];
  let win = null;
  if (title) { try { win = proc.windows.whose({ name: title })[0]; win.name(); } catch (e) { win = null; } }
  if (!win) win = proc.windows[0];
  const keep = ['AXStaticText', 'AXTextField', 'AXTextArea', 'AXHeading', 'AXLink', 'AXCell', 'AXButton'];
  const out = []; let size = 0; let seen = 0;
  for (const el of win.entireContents()) {
    if (++seen > 1500 || size > 60000) break;
    let role = ''; try { role = el.role(); } catch (e) { continue; }
    if (keep.indexOf(role) < 0) continue;
    let v = null; try { v = el.value(); } catch (e) {}
    if (typeof v !== 'string' || !v.trim()) { try { v = el.name(); } catch (e) {} }
    if (typeof v !== 'string' || !v.trim()) { try { v = el.description(); } catch (e) {} }
    if (typeof v === 'string' && v.trim() && out[out.length - 1] !== v.trim()) { out.push(v.trim()); size += v.length; }
  }
  return out.join('\n');
}
"#;

    /// Runs `program`, giving up after `limit`; its stdout on success.
    fn run(program: &str, args: &[&str], limit: Duration) -> Result<String, String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{program}: {e}"))?;
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if start.elapsed() > limit => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("took too long".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(30)),
                Err(e) => return Err(e.to_string()),
            }
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    }

    fn jxa(script: &str, args: &[&str], limit: Duration) -> Result<String, String> {
        let mut all = vec!["-l", "JavaScript", "-e", script];
        all.extend_from_slice(args);
        run("osascript", &all, limit)
    }

    fn dir() -> Result<PathBuf, String> {
        let dir = std::env::temp_dir().join("korupsi-snapshots");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn stamp() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
    }

    pub fn last_window() -> Result<Snap, String> {
        let list = jxa(LIST_WINDOWS, &[], Duration::from_secs(5)).map_err(|e| format!("Couldn't list windows: {e}"))?;
        let windows = parse_windows(&list);
        let win = behind(&windows, std::process::id()).ok_or("There's no other app's window to take")?.clone();
        let name = if win.title.is_empty() { win.app.clone() } else { format!("{} — {}", win.app, win.title) };
        let base = format!("SnapShot {} {}", file_part(&name), stamp());
        let image = dir()?.join(format!("{base}.png"));
        // -l: that window only, -o: no shadow, -x: no sound.
        run("screencapture", &["-x", "-o", "-l", &win.id.to_string(), &image.to_string_lossy()], Duration::from_secs(10))
            .map_err(|e| format!("Couldn't take the picture: {e}"))?;
        let image = image.exists().then_some(image).ok_or("Couldn't take the picture. Allow Korupsi in System Settings ▸ Privacy & Security ▸ Screen Recording.")?;
        let mut snap = Snap { image: Some(image), label: name, ..Snap::default() };
        match jxa(READ_TEXT, &[&win.pid.to_string(), &win.title], Duration::from_secs(8)) {
            Ok(text) if !text.trim().is_empty() => {
                let path = dir()?.join(format!("{base}.txt"));
                std::fs::write(&path, text_document(&win.app, &win.title, &text)).map_err(|e| e.to_string())?;
                snap.text = Some(path);
            }
            Ok(_) => snap.note = Some("the window shows no text to read".into()),
            Err(e) if e.contains("-1719") || e.contains("-25211") || e.to_lowercase().contains("assistive") => {
                snap.note = Some("allow Korupsi in Privacy & Security ▸ Accessibility to include its text".into())
            }
            Err(e) => snap.note = Some(format!("its text couldn't be read ({e})")),
        }
        Ok(snap)
    }

    pub fn pick_window() -> Result<Option<Snap>, String> {
        let image = dir()?.join(format!("SnapShot {}.png", stamp()));
        // -i -W: the user clicks a window (Esc cancels, leaving no file).
        run("screencapture", &["-i", "-W", "-o", "-x", &image.to_string_lossy()], Duration::from_secs(300))?;
        Ok(image.exists().then(|| Snap { image: Some(image), label: "the picked window".into(), ..Snap::default() }))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::process::{Command, Stdio};

    fn dir() -> Result<PathBuf, String> {
        let dir = std::env::temp_dir().join("korupsi-snapshots");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn stamp() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
    }

    fn run(program: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(program).args(args).stdin(Stdio::null()).output().map_err(|e| format!("{program}: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    }

    const ATSPI_TEXT: &str = r#"
import sys
try:
    import pyatspi
except Exception:
    sys.exit(2)
pid = int(sys.argv[1])
desk = pyatspi.Registry.getDesktop(0)
out, seen = [], 0
def walk(acc):
    global seen
    if seen > 1500: return
    seen += 1
    try:
        t = acc.queryText().getText(0, -1).strip()
        if t and (not out or out[-1] != t): out.append(t)
    except Exception:
        name = (acc.name or "").strip()
        if name and (not out or out[-1] != name): out.append(name)
    for i in range(acc.childCount):
        walk(acc[i])
for app in desk:
    try:
        if app.get_process_id() == pid:
            walk(app)
            break
    except Exception:
        pass
print("\n".join(out)[:40000])
"#;

    pub fn last_window() -> Result<Snap, String> {
        let list = run("wmctrl", &["-lpG"]).map_err(|e| format!("Couldn't list windows (install wmctrl): {e}"))?;
        let mut windows = parse_wmctrl(&list);
        windows.reverse();
        let win = behind(&windows, std::process::id()).ok_or("There's no other app's window to take")?.clone();
        let name = if win.title.is_empty() { win.app.clone() } else { win.title.clone() };
        let base = format!("SnapShot {} {}", file_part(&name), stamp());
        let image = dir()?.join(format!("{base}.png"));
        let target = image.to_string_lossy().into_owned();
        let id_hex = format!("0x{:x}", win.id);
        let captured = run("import", &["-window", &id_hex, &target]).is_ok()
            || run("scrot", &["-u", &target]).is_ok()
            || run("grim", &[&target]).is_ok();
        if !captured || !image.exists() {
            return Err("Couldn't capture the window (install ImageMagick `import`, `scrot`, or `grim`).".into());
        }
        let mut snap = Snap { image: Some(image), label: name, ..Snap::default() };
        match run("python3", &["-c", ATSPI_TEXT, &win.pid.to_string()]) {
            Ok(text) if !text.trim().is_empty() => {
                let path = dir()?.join(format!("{base}.txt"));
                std::fs::write(&path, text_document(&win.app, &win.title, &text)).map_err(|e| e.to_string())?;
                snap.text = Some(path);
            }
            _ => snap.note = Some("install python3-pyatspi to include window accessibility text".into()),
        }
        Ok(snap)
    }

    pub fn pick_window() -> Result<Option<Snap>, String> {
        let image = dir()?.join(format!("SnapShot {}.png", stamp()));
        let target = image.to_string_lossy().into_owned();
        let ok = run("import", &[&target]).is_ok() || run("scrot", &["-s", &target]).is_ok();
        if !ok {
            return Err("Install ImageMagick `import` or `scrot` to pick a window.".into());
        }
        Ok(image.exists().then(|| Snap { image: Some(image), label: "the picked window".into(), ..Snap::default() }))
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use std::process::{Command, Stdio};

    fn dir() -> Result<PathBuf, String> {
        let dir = std::env::temp_dir().join("korupsi-snapshots");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn stamp() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
    }

    const PS_CAPTURE: &str = r#"
param($OwnPid, $ImgPath, $TxtPath)
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class WinSnap {
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr hWnd, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@
$target = [IntPtr]::Zero; $title = ""; $rect = New-Object WinSnap+RECT
[WinSnap]::EnumWindows({
    param($h, $l)
    if (-not [WinSnap]::IsWindowVisible($h)) { return $true }
    $p = 0; [void][WinSnap]::GetWindowThreadProcessId($h, [ref]$p)
    if ($p -eq [uint32]$OwnPid) { return $true }
    $sb = New-Object System.Text.StringBuilder 256
    if ([WinSnap]::GetWindowText($h, $sb, 256) -le 0) { return $true }
    $r = New-Object WinSnap+RECT
    [void][WinSnap]::GetWindowRect($h, [ref]$r)
    if (($r.Right - $r.Left) -lt 80 -or ($r.Bottom - $r.Top) -lt 60) { return $true }
    $script:target = $h; $script:title = $sb.ToString(); $script:rect = $r
    return $false
}, [IntPtr]::Zero) | Out-Null
if ($target -eq [IntPtr]::Zero) { exit 2 }
$w = $rect.Right - $rect.Left; $h = $rect.Bottom - $rect.Top
$bmp = New-Object System.Drawing.Bitmap $w, $h
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, $bmp.Size)
$bmp.Save($ImgPath, [System.Drawing.Imaging.ImageFormat]::Png)
try {
    $el = [System.Windows.Automation.AutomationElement]::FromHandle($target)
    $all = $el.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($n in $all) {
        if ($lines.Count -ge 1500) { break }
        $t = $n.Current.Name
        if ($t -and $t.Trim()) { $lines.Add($t.Trim()) }
    }
    if ($lines.Count -gt 0) { [System.IO.File]::WriteAllText($TxtPath, ($lines -join "`n")) }
} catch {}
Write-Output $title
"#;

    pub fn last_window() -> Result<Snap, String> {
        let base = format!("SnapShot {}", stamp());
        let image = dir()?.join(format!("{base}.png"));
        let txt = dir()?.join(format!("{base}.txt"));
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", PS_CAPTURE, &std::process::id().to_string(), &image.to_string_lossy(), &txt.to_string_lossy()])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("PowerShell SnapShot failed: {e}"))?;
        if !out.status.success() || !image.exists() {
            return Err("Couldn't capture the window behind Korupsi.".into());
        }
        let title = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let label = if title.is_empty() { "Last window".into() } else { title.clone() };
        let text = txt.exists().then(|| {
            if let Ok(raw) = std::fs::read_to_string(&txt) {
                let _ = std::fs::write(&txt, text_document("Window", &title, &raw));
            }
            txt
        });
        Ok(Snap { image: Some(image), text, label, note: None })
    }

    pub fn pick_window() -> Result<Option<Snap>, String> {
        last_window().map(Some)
    }
}

/// A picture and the text of the window behind Korupsi.
pub fn last_window() -> Result<Snap, String> {
    #[cfg(target_os = "macos")]
    return mac::last_window();
    #[cfg(target_os = "linux")]
    return linux::last_window();
    #[cfg(target_os = "windows")]
    return windows::last_window();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    Err("SnapShots are not supported on this OS".into())
}

/// A picture of a window the user clicks; `None` when they cancel.
pub fn pick_window() -> Result<Option<Snap>, String> {
    #[cfg(target_os = "macos")]
    return mac::pick_window();
    #[cfg(target_os = "linux")]
    return linux::pick_window();
    #[cfg(target_os = "windows")]
    return windows::pick_window();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    Err("SnapShots are not supported on this OS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_window_behind() {
        let json = r#"[
            {"kCGWindowLayer":25,"kCGWindowNumber":1,"kCGWindowOwnerPID":5,"kCGWindowOwnerName":"Control Center","kCGWindowBounds":{"Width":400,"Height":30}},
            {"kCGWindowLayer":0,"kCGWindowNumber":2,"kCGWindowOwnerPID":42,"kCGWindowOwnerName":"Korupsi","kCGWindowName":"Vibe","kCGWindowBounds":{"Width":1200,"Height":800}},
            {"kCGWindowLayer":0,"kCGWindowNumber":3,"kCGWindowOwnerPID":7,"kCGWindowOwnerName":"Safari","kCGWindowName":"","kCGWindowBounds":{"Width":20,"Height":20}},
            {"kCGWindowLayer":0,"kCGWindowNumber":4,"kCGWindowOwnerPID":7,"kCGWindowOwnerName":"Safari","kCGWindowName":"PR #12","kCGWindowBounds":{"Width":1000,"Height":700}},
            {"kCGWindowLayer":0,"kCGWindowNumber":5,"kCGWindowOwnerPID":9,"kCGWindowOwnerName":"Notes","kCGWindowBounds":{"Width":600,"Height":500}}
        ]"#;
        let list = parse_windows(json);
        assert_eq!(list.len(), 4, "only normal windows (layer 0)");
        let w = behind(&list, 42).unwrap();
        assert_eq!((w.id, w.app.as_str(), w.title.as_str()), (4, "Safari", "PR #12"));
        assert!(behind(&list[..1], 42).is_none());
        assert!(parse_windows("nope").is_empty());
    }

    #[test]
    fn names_and_text() {
        assert_eq!(file_part("Safari — PR #12/3: x"), "Safari — PR #12-3- x");
        assert_eq!(file_part("  ..  "), "Window");
        let doc = text_document("Safari", "PR #12", "hello");
        assert!(doc.starts_with("Text read from the Safari window \"PR #12\""));
        assert!(doc.contains("\n\nhello\n"));
        let long = "x".repeat(50_000);
        assert!(text_document("A", "", &long).contains("(cut here"));
    }

    #[test]
    fn parses_linux_wmctrl_window_list() {
        let out = "0x03200007  0 42     0    0 1200 800 host Korupsi\n0x04400003  0 99   100  100 1000 700 host PR #12 — Firefox\n";
        let list = parse_wmctrl(out);
        assert_eq!(list.len(), 2);
        let w = behind(&list, 42).unwrap();
        assert_eq!((w.id, w.pid, w.app.as_str(), w.title.as_str()), (0x04400003, 99, "Firefox", "PR #12 — Firefox"));
    }
}
