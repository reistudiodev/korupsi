//! One Chrome tab per bot, opened in the bot's chosen profile of the
//! person's own Chrome, and the browser tools that drive it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};

use super::builtin::{builtin_profile_key_and_dir, is_builtin_profile, BuiltinPool};
use super::cdp::Cdp;
use super::{guidance, installs, profiles, ChromeInstall, Problem};

/// Page text a tool returns at most (the bot can ask for less).
const MAX_TEXT: usize = 40_000;

struct Tab {
    cdp: Cdp,
    target_id: String,
    session_id: String,
    profile: String,
}

/// Metadata for one open browser tab shown in the right-hand Browser Panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabInfo {
    pub target_id: String,
    pub title: String,
    pub url: String,
    pub active: bool,
}

/// A captured live-preview frame for the embedded Browser Screen panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserPreviewFrame {
    pub path: PathBuf,
    pub title: String,
    pub url: String,
    pub updated_secs: u64,
    pub tabs: Vec<BrowserTabInfo>,
}

/// What the person does on the Browser Panel's page while holding Take
/// Control, in the host's action form (`browser_input:<bot>:<this>`).
#[derive(Debug, Clone, PartialEq)]
pub enum UserInput {
    /// A click at a fraction (0–1) of the page's width and height.
    Click { fx: f64, fy: f64 },
    /// A wheel scroll at a fraction of the page, by points (down positive).
    Wheel { fx: f64, fy: f64, dx: f64, dy: f64 },
    /// One key press as the host gives it: a character, or a control or
    /// arrow key's code (Slint's `Key` values).
    Key(String),
    /// Command/Control with a letter: select all, copy, cut, paste, undo.
    Shortcut(char),
}

impl UserInput {
    /// Parses "click:fx:fy", "wheel:fx:fy:dx:dy", "key:<text>" or "cmd:<letter>".
    pub fn parse(s: &str) -> Option<Self> {
        let (kind, rest) = s.split_once(':')?;
        let nums = || rest.split(':').map(|n| n.trim().parse::<f64>().ok().filter(|v| v.is_finite())).collect::<Option<Vec<f64>>>();
        match kind {
            "click" => match nums()?.as_slice() {
                [fx, fy] if (0.0..=1.0).contains(fx) && (0.0..=1.0).contains(fy) => Some(Self::Click { fx: *fx, fy: *fy }),
                _ => None,
            },
            "wheel" => match nums()?.as_slice() {
                [fx, fy, dx, dy] => Some(Self::Wheel { fx: fx.clamp(0.0, 1.0), fy: fy.clamp(0.0, 1.0), dx: *dx, dy: *dy }),
                _ => None,
            },
            "key" if !rest.is_empty() => Some(Self::Key(rest.to_string())),
            "cmd" => rest.chars().next().map(|c| Self::Shortcut(c.to_ascii_lowercase())),
            _ => None,
        }
    }
}

/// A non-text key's CDP name, code and Windows key code, from the
/// character the host sends for it (Slint's `Key` values).
fn special_key(c: char) -> Option<(&'static str, &'static str, i64)> {
    Some(match c {
        '\u{8}' => ("Backspace", "Backspace", 8),
        '\t' => ("Tab", "Tab", 9),
        '\n' | '\r' => ("Enter", "Enter", 13),
        '\u{1b}' => ("Escape", "Escape", 27),
        '\u{7f}' => ("Delete", "Delete", 46),
        '\u{F700}' => ("ArrowUp", "ArrowUp", 38),
        '\u{F701}' => ("ArrowDown", "ArrowDown", 40),
        '\u{F702}' => ("ArrowLeft", "ArrowLeft", 37),
        '\u{F703}' => ("ArrowRight", "ArrowRight", 39),
        '\u{F729}' => ("Home", "Home", 36),
        '\u{F72B}' => ("End", "End", 35),
        '\u{F72C}' => ("PageUp", "PageUp", 33),
        '\u{F72D}' => ("PageDown", "PageDown", 34),
        _ => return None,
    })
}

/// The bots' open tabs, keyed by conversation tab key.
#[derive(Default)]
pub struct Sessions {
    tabs: Mutex<HashMap<String, Arc<Mutex<Option<Tab>>>>>,
    /// Isolated per-bot built-in headless Chrome processes (`profile == "builtin"`).
    builtin: BuiltinPool,
    /// Bots whose browser is currently paused because the user clicked "Take Control".
    held_bots: Mutex<HashSet<String>>,
    /// Monotonic counter so each captured preview uses a fresh filename (bypasses UI image cache).
    frame_seq: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Sessions {
    /// Runs one browser tool for `bot_id`, whose browser setting is `profile`;
    /// `cwd` is where screenshots are saved and `tab_key` names the conversation.
    #[expect(clippy::too_many_arguments, reason = "one browser tool call: bot, tab, profile, store, cwd, tool and args")]
    pub fn call(&self, bot_id: &str, tab_key: &str, profile: &str, store_root: &Path, cwd: &str, tool: &str, args: &Value) -> Result<String, String> {
        if self.is_control_held(bot_id) && tool != "browser_close" {
            return Err("The person currently has Take Control of the browser. Wait until they click Return to Bot before driving the page again.".into());
        }
        self.call_now(bot_id, tab_key, profile, store_root, cwd, tool, args)
    }

    /// Pauses or resumes a bot's browser access during manual "Take Control".
    pub fn set_control_held(&self, bot_id: &str, held: bool) {
        let mut set = lock(&self.held_bots);
        if held {
            set.insert(bot_id.to_string());
        } else {
            set.remove(bot_id);
        }
    }

    /// True while the user holds manual "Take Control" of `bot_id`'s browser.
    pub fn is_control_held(&self, bot_id: &str) -> bool {
        lock(&self.held_bots).contains(bot_id)
    }

    /// Captures a lightweight JPEG live-preview frame from `tab_key`'s active
    /// Chrome tab into `preview_dir` using alternating filenames so the host UI
    /// always reloads the latest frame.
    pub fn capture_preview(&self, tab_key: &str, preview_dir: &Path) -> Result<BrowserPreviewFrame, String> {
        let slot = lock(&self.tabs)
            .get(tab_key)
            .cloned()
            .ok_or_else(|| "No active browser tab yet. Type a URL above, click + New Tab, or ask the bot to open a page.".to_string())?;
        let mut guard = lock(&slot);
        let tab = guard
            .as_mut()
            .ok_or_else(|| "No active browser tab yet.".to_string())?;
        let shot = tab
            .cdp
            .call("Page.captureScreenshot", json!({ "format": "jpeg", "quality": 68 }), Some(&tab.session_id))
            .map_err(lost_or)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(shot["data"].as_str().unwrap_or_default())
            .map_err(|e| e.to_string())?;
        let info_raw = eval(tab, "JSON.stringify({ title: document.title, url: location.href })").unwrap_or(Value::Null);
        let info: Value = serde_json::from_str(info_raw.as_str().unwrap_or("{}")).unwrap_or_default();
        let title = info["title"].as_str().unwrap_or("").to_string();
        let url = info["url"].as_str().unwrap_or("").to_string();
        let tabs = list_tabs_on(tab);

        std::fs::create_dir_all(preview_dir).map_err(|e| e.to_string())?;
        let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed);
        let path = preview_dir.join(format!("frame-{}.jpg", seq % 4));
        std::fs::write(&path, bytes).map_err(|e| format!("Couldn't save preview frame: {e}"))?;
        let updated_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Ok(BrowserPreviewFrame { path, title, url, updated_secs, tabs })
    }

    /// Opens a new browser tab inside `tab_key`'s browser (starting the
    /// built-in browser if needed) and makes it the active tab.
    pub fn new_tab(&self, bot_id: &str, tab_key: &str, profile: &str, store_root: &Path, url: Option<&str>) -> Result<(), String> {
        let target_url = url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(|u| if u.contains("://") { u.to_string() } else { format!("https://{u}") })
            .unwrap_or_else(|| "about:blank".to_string());
        let slot = lock(&self.tabs).entry(tab_key.to_string()).or_default().clone();
        let mut guard = lock(&slot);
        if let Some(tab) = guard.as_mut() {
            if let Ok(created) = tab.cdp.call("Target.createTarget", json!({ "url": target_url }), None) {
                if let Some(tid) = created["targetId"].as_str() {
                    let attached = tab.cdp.call("Target.attachToTarget", json!({ "targetId": tid, "flatten": true }), None)?;
                    if let Some(sid) = attached["sessionId"].as_str() {
                        let _ = tab.cdp.call("Target.activateTarget", json!({ "targetId": tid }), None);
                        tab.target_id = tid.to_string();
                        tab.session_id = sid.to_string();
                        if target_url != "about:blank" {
                            let _ = wait_loaded(tab);
                        }
                        return Ok(());
                    }
                }
            }
        }
        let mut fresh = if is_builtin_profile(profile) {
            self.open_builtin_tab(store_root, bot_id, profile)?
        } else {
            open_tab(profile)?
        };
        if target_url != "about:blank" {
            let _ = fresh.cdp.call("Page.navigate", json!({ "url": target_url }), Some(&fresh.session_id));
            let _ = wait_loaded(&mut fresh);
        }
        *guard = Some(fresh);
        Ok(())
    }

    /// Switches the active preview/bot tab to an existing Chrome `target_id`.
    pub fn switch_tab(&self, tab_key: &str, target_id: &str) -> Result<(), String> {
        let slot = lock(&self.tabs).get(tab_key).cloned().ok_or("No active browser session.")?;
        let mut guard = lock(&slot);
        let tab = guard.as_mut().ok_or("No active browser session.")?;
        let attached = tab.cdp.call("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)?;
        let sid = attached["sessionId"].as_str().ok_or("Could not attach to tab.")?.to_string();
        let _ = tab.cdp.call("Target.activateTarget", json!({ "targetId": target_id }), None);
        tab.target_id = target_id.to_string();
        tab.session_id = sid;
        Ok(())
    }

    /// Closes a specific tab by `target_id` and falls back to another open tab if present.
    pub fn close_tab_by_id(&self, tab_key: &str, target_id: &str) -> Result<(), String> {
        let slot = lock(&self.tabs).get(tab_key).cloned().ok_or("No active browser session.")?;
        let mut guard = lock(&slot);
        let Some(tab) = guard.as_mut() else { return Ok(()) };
        let _ = tab.cdp.call("Target.closeTarget", json!({ "targetId": target_id }), None);
        if tab.target_id == target_id {
            let remaining = list_tabs_on(tab);
            if let Some(next) = remaining.into_iter().find(|t| t.target_id != target_id) {
                if let Ok(attached) = tab.cdp.call("Target.attachToTarget", json!({ "targetId": next.target_id, "flatten": true }), None) {
                    if let Some(sid) = attached["sessionId"].as_str() {
                        let _ = tab.cdp.call("Target.activateTarget", json!({ "targetId": next.target_id }), None);
                        tab.target_id = next.target_id;
                        tab.session_id = sid.to_string();
                        return Ok(());
                    }
                }
            }
            *guard = None;
        }
        Ok(())
    }

    /// Navigates the active tab (opening one if needed) to `raw_url`.
    pub fn navigate(&self, bot_id: &str, tab_key: &str, profile: &str, store_root: &Path, raw_url: &str) -> Result<(), String> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Err("Enter a URL.".into());
        }
        let url = if trimmed.contains("://") { trimmed.to_string() } else { format!("https://{trimmed}") };
        let slot = lock(&self.tabs).entry(tab_key.to_string()).or_default().clone();
        let mut guard = lock(&slot);
        if guard.is_none() {
            let fresh = if is_builtin_profile(profile) {
                self.open_builtin_tab(store_root, bot_id, profile)?
            } else {
                open_tab(profile)?
            };
            *guard = Some(fresh);
        }
        if let Some(tab) = guard.as_mut() {
            tab.cdp.call("Page.navigate", json!({ "url": url }), Some(&tab.session_id)).map_err(lost_or)?;
            let _ = wait_loaded(tab);
        }
        Ok(())
    }

    /// Runs a browser navigation/scroll action (`back`, `forward`, `reload`, `scroll_up`, `scroll_down`).
    pub fn nav_action(&self, tab_key: &str, action: &str) -> Result<(), String> {
        let slot = lock(&self.tabs).get(tab_key).cloned().ok_or("No active browser tab.")?;
        let mut guard = lock(&slot);
        let tab = guard.as_mut().ok_or("No active browser tab.")?;
        match action {
            "back" => {
                let _ = eval(tab, "history.back()");
                let _ = wait_loaded(tab);
            }
            "forward" => {
                let _ = eval(tab, "history.forward()");
                let _ = wait_loaded(tab);
            }
            "reload" => {
                tab.cdp.call("Page.reload", json!({}), Some(&tab.session_id)).map_err(lost_or)?;
                let _ = wait_loaded(tab);
            }
            "scroll_up" => {
                let _ = eval(tab, "window.scrollBy(0, -450)");
            }
            "scroll_down" => {
                let _ = eval(tab, "window.scrollBy(0, 450)");
            }
            other => return Err(format!("Unknown browser action `{other}`.")),
        }
        Ok(())
    }

    /// Replays the person's click, scroll or key press on `tab_key`'s page,
    /// as real input events (so the page reacts as to a person).
    pub fn user_input(&self, tab_key: &str, input: &UserInput) -> Result<(), String> {
        let slot = lock(&self.tabs).get(tab_key).cloned().ok_or("No active browser tab.")?;
        let mut guard = lock(&slot);
        let tab = guard.as_mut().ok_or("No active browser tab.")?;
        let send = |tab: &mut Tab, method: &str, params: Value| tab.cdp.call(method, params, Some(&tab.session_id)).map(|_| ()).map_err(lost_or);
        match input {
            UserInput::Click { .. } | UserInput::Wheel { .. } => {
                // The preview is the viewport, so its fractions scale to CSS pixels.
                let size = eval(tab, "[innerWidth, innerHeight]")?;
                let (w, h) = (size[0].as_f64().unwrap_or(0.0), size[1].as_f64().unwrap_or(0.0));
                match *input {
                    UserInput::Click { fx, fy } => {
                        let (x, y) = (fx * w, fy * h);
                        send(tab, "Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }))?;
                        for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
                            send(tab, "Input.dispatchMouseEvent", json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1 }))?;
                        }
                    }
                    UserInput::Wheel { fx, fy, dx, dy } => {
                        send(tab, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": fx * w, "y": fy * h, "deltaX": dx, "deltaY": dy }))?;
                    }
                    _ => unreachable!(),
                }
            }
            UserInput::Key(text) => {
                for c in text.chars() {
                    if let Some((key, code, vk)) = special_key(c) {
                        let mut down = json!({ "type": "rawKeyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk });
                        if key == "Enter" {
                            down["type"] = json!("keyDown");
                            down["text"] = json!("\r");
                        }
                        send(tab, "Input.dispatchKeyEvent", down)?;
                        send(tab, "Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }))?;
                    } else if !c.is_control() && !('\u{E000}'..='\u{F8FF}').contains(&c) {
                        let t = c.to_string();
                        send(tab, "Input.dispatchKeyEvent", json!({ "type": "keyDown", "key": t, "text": t, "unmodifiedText": t }))?;
                        send(tab, "Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": t }))?;
                    }
                }
            }
            UserInput::Shortcut(letter) => {
                let command = match letter {
                    'a' => "selectAll",
                    'c' => "copy",
                    'x' => "cut",
                    'v' => "paste",
                    'z' => "undo",
                    _ => return Ok(()),
                };
                let key = letter.to_string();
                send(tab, "Input.dispatchKeyEvent", json!({ "type": "rawKeyDown", "key": key, "modifiers": 4, "commands": [command] }))?;
                send(tab, "Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": key, "modifiers": 4 }))?;
            }
        }
        Ok(())
    }

    /// Closes `tab_key`'s tab, if it has one (when its conversation ends).
    pub fn close(&self, tab_key: &str) {
        let Some(slot) = lock(&self.tabs).remove(tab_key) else { return };
        let tab = lock(&slot).take();
        if let Some(mut t) = tab {
            let _ = t.cdp.call("Target.closeTarget", json!({ "targetId": t.target_id }), None);
        }
    }

    /// Stops the built-in Chrome process for `pool_key` (`bot:<id>` or `shared:<id>`).
    pub fn stop_builtin(&self, pool_key: &str) {
        self.builtin.stop(pool_key);
    }

    /// Opens a visible Chrome window on the resolved built-in profile (`bot:<id>`
    /// or `shared:<profile_id>`) so the user can log in manually (saving cookies
    /// and cache for all bots on that profile) or watch bots live.
    pub fn open_builtin_window(&self, store_root: &Path, bot_id: &str, profile: &str, initial_url: Option<&str>) -> Result<(), String> {
        let (pool_key, profile_dir) = builtin_profile_key_and_dir(store_root, bot_id, profile);
        // Drop any cached tab handles tied to the replaced headless process for this profile.
        lock(&self.tabs).retain(|_, slot| lock(slot).as_ref().is_none_or(|t| t.profile != profile));
        self.builtin.open_visible(&pool_key, &profile_dir, initial_url)
    }

    /// Moves `tab_key`'s page into a visible window on the same built-in
    /// profile ("pop out"): the hidden browser quits cleanly (keeping its
    /// logins), the window opens on the same page, and the bot carries on in
    /// that window's tab.
    pub fn pop_out(&self, store_root: &Path, bot_id: &str, tab_key: &str, profile: &str) -> Result<(), String> {
        let url = self.current_url(tab_key);
        let (pool_key, profile_dir) = builtin_profile_key_and_dir(store_root, bot_id, profile);
        lock(&self.tabs).retain(|_, slot| lock(slot).as_ref().is_none_or(|t| t.profile != profile));
        self.builtin.open_visible(&pool_key, &profile_dir, url.as_deref())?;
        // Take the window's page as the conversation's tab.
        let mut cdp = self.builtin.connect(&pool_key, &profile_dir)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let target_id = loop {
            if let Some(id) = page_ids(&mut cdp)?.into_iter().next() {
                break id;
            }
            if Instant::now() > deadline {
                return Err("The browser window opened without a page.".into());
            }
            std::thread::sleep(Duration::from_millis(150));
        };
        let attached = cdp.call("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)?;
        let session_id = attached["sessionId"].as_str().ok_or("Could not attach to the window's tab.")?.to_string();
        let slot = lock(&self.tabs).entry(tab_key.to_string()).or_default().clone();
        *lock(&slot) = Some(Tab { cdp, target_id, session_id, profile: profile.to_string() });
        Ok(())
    }

    /// Brings `pool_key`'s visible window's page to the front.
    pub fn raise_window(&self, pool_key: &str) {
        let Some((port, ws_path)) = self.builtin.visible_endpoint(pool_key) else { return };
        let Ok(mut cdp) = Cdp::connect(port, &ws_path, Duration::from_secs(2)) else { return };
        if let Some(id) = page_ids(&mut cdp).ok().and_then(|ids| ids.into_iter().next()) {
            let _ = cdp.call("Target.activateTarget", json!({ "targetId": id }), None);
        }
    }

    /// While `pool_key`'s browser is a visible window with a page open:
    /// the URL of its first page (`Some("")` if it can't be read). `None`
    /// once the window is gone: Chrome quit, or (macOS) its last window was
    /// closed while the app stays running.
    pub fn window_page(&self, pool_key: &str) -> Option<String> {
        let (port, ws_path) = self.builtin.visible_endpoint(pool_key)?;
        let Ok(mut cdp) = Cdp::connect(port, &ws_path, Duration::from_secs(2)) else { return Some(String::new()) };
        let Ok(t) = cdp.call("Target.getTargets", json!({}), None) else { return Some(String::new()) };
        let pages: Vec<&Value> = t["targetInfos"].as_array().map(|a| a.iter().filter(|x| x["type"] == "page").collect()).unwrap_or_default();
        pages.first().map(|p| p["url"].as_str().unwrap_or_default().to_string())
    }

    /// Brings a popped-out browser back to the hidden one ("pop in"): the
    /// window quits cleanly and `tab_key` reopens `url` headless.
    pub fn pop_in(&self, store_root: &Path, bot_id: &str, tab_key: &str, profile: &str, url: Option<&str>) -> Result<(), String> {
        let (pool_key, _) = builtin_profile_key_and_dir(store_root, bot_id, profile);
        self.builtin.stop(&pool_key);
        lock(&self.tabs).retain(|_, slot| lock(slot).as_ref().is_none_or(|t| t.profile != profile));
        match url.map(str::trim).filter(|u| !u.is_empty() && !u.starts_with("chrome://") && *u != "about:blank") {
            Some(url) => self.navigate(bot_id, tab_key, profile, store_root, url),
            None => Ok(()),
        }
    }

    /// The page `tab_key` shows, if it has one.
    fn current_url(&self, tab_key: &str) -> Option<String> {
        let slot = lock(&self.tabs).get(tab_key).cloned()?;
        let mut guard = lock(&slot);
        let tab = guard.as_mut()?;
        eval(tab, "location.href").ok()?.as_str().map(str::to_string).filter(|u| u.contains("://") && !u.starts_with("chrome://"))
    }

    /// Forgets the tabs open on `profile` (its browser was stopped).
    pub fn forget_profile(&self, profile: &str) {
        lock(&self.tabs).retain(|_, slot| lock(slot).as_ref().is_none_or(|t| t.profile != profile));
    }

    fn open_builtin_tab(&self, store_root: &Path, bot_id: &str, profile: &str) -> Result<Tab, String> {
        let (pool_key, profile_dir) = builtin_profile_key_and_dir(store_root, bot_id, profile);
        let mut cdp = self.builtin.connect(&pool_key, &profile_dir)?;
        let created = cdp.call("Target.createTarget", json!({ "url": "about:blank" }), None)?;
        let target_id = created["targetId"].as_str().ok_or("Built-in Chrome did not create a tab.")?.to_string();
        let attached = cdp.call("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)?;
        let session_id = attached["sessionId"].as_str().ok_or("Built-in Chrome did not attach to the tab.")?.to_string();
        Ok(Tab { cdp, target_id, session_id, profile: profile.to_string() })
    }

    #[expect(clippy::too_many_arguments, reason = "one browser tool call: bot, tab, profile, store, cwd, tool and args")]
    fn call_now(&self, bot_id: &str, tab_key: &str, profile: &str, store_root: &Path, cwd: &str, tool: &str, args: &Value) -> Result<String, String> {
        let slot = lock(&self.tabs).entry(tab_key.to_string()).or_default().clone();
        let mut tab = lock(&slot);
        if tool == "browser_close" {
            return Ok(match tab.take() {
                Some(mut t) => {
                    let _ = t.cdp.call("Target.closeTarget", json!({ "targetId": t.target_id }), None);
                    "Closed this bot's tab.".into()
                }
                None => "This bot has no open tab.".into(),
            });
        }
        // A tab from another profile, or one the person closed, is replaced.
        if tab.as_ref().is_some_and(|t| t.profile != profile) {
            *tab = None;
        }
        if let Some(t) = tab.as_mut() {
            match run(t, cwd, tool, args) {
                Err(e) if e.starts_with(LOST) => *tab = None,
                done => return done,
            }
        }
        let mut fresh = if is_builtin_profile(profile) {
            self.open_builtin_tab(store_root, bot_id, profile)?
        } else {
            open_tab(profile)?
        };
        let done = run(&mut fresh, cwd, tool, args);
        *tab = Some(fresh);
        done
    }
}

const LOST: &str = "lost:";

/// Finds the install that has `profile` and is sharing itself.
fn install_for(profile: &str) -> Result<ChromeInstall, String> {
    let all = installs();
    let with_profile: Vec<ChromeInstall> = all.into_iter().filter(|i| profiles(&i.dir).iter().any(|p| p.dir == profile)).collect();
    let Some(first) = with_profile.first() else {
        return Err(guidance(Problem::NoProfile, "Chrome", profile));
    };
    with_profile
        .iter()
        .find(|i| super::active_port(&i.dir).is_some())
        .cloned()
        .ok_or_else(|| guidance(Problem::NoChrome, first.label, profile))
}

fn page_ids(cdp: &mut Cdp) -> Result<Vec<String>, String> {
    let t = cdp.call("Target.getTargets", json!({}), None)?;
    Ok(t["targetInfos"]
        .as_array()
        .map(|a| a.iter().filter(|t| t["type"] == "page").filter_map(|t| t["targetId"].as_str().map(str::to_string)).collect())
        .unwrap_or_default())
}

fn list_tabs_on(tab: &mut Tab) -> Vec<BrowserTabInfo> {
    let Ok(t) = tab.cdp.call("Target.getTargets", json!({}), None) else { return Vec::new() };
    t["targetInfos"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|x| x["type"] == "page")
                .filter_map(|x| {
                    let target_id = x["targetId"].as_str()?.to_string();
                    let title = x["title"].as_str().unwrap_or("New Tab").to_string();
                    let url = x["url"].as_str().unwrap_or("").to_string();
                    let active = target_id == tab.target_id;
                    Some(BrowserTabInfo { target_id, title, url, active })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Asks Chrome to open a new tab in `profile`, then takes the tab that
/// appeared. (DevTools can only create tabs in Chrome's first profile, so
/// Chrome itself opens it, the way a link from another app would.)
fn open_tab(profile: &str) -> Result<Tab, String> {
    let install = install_for(profile)?;
    let mut cdp = super::connect(&install).map_err(|p| guidance(p, install.label, profile))?;
    let before = page_ids(&mut cdp)?;
    launch_in_profile(&install, profile)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Some(target_id) = page_ids(&mut cdp)?.into_iter().find(|id| !before.contains(id)) {
            let attached = cdp.call("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)?;
            let session_id = attached["sessionId"].as_str().ok_or("Chrome did not attach to the tab.")?.to_string();
            return Ok(Tab { cdp, target_id, session_id, profile: profile.to_string() });
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(format!("Chrome did not open a tab in profile `{profile}`."))
}

fn launch_in_profile(install: &ChromeInstall, profile: &str) -> Result<(), String> {
    let flag = format!("--profile-directory={profile}");
    let status = if cfg!(target_os = "macos") {
        std::process::Command::new("/usr/bin/open").args(["-na", install.app, "--args", &flag]).status()
    } else {
        let exe = install.executable().ok_or_else(|| format!("Can't find the {} program to open a tab.", install.label))?;
        std::process::Command::new(exe).arg(&flag).spawn().map(|_| Default::default())
    };
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Opening {} failed ({s}).", install.label)),
        Err(e) => Err(format!("Opening {} failed: {e}", install.label)),
    }
}

/// Runs a page script and returns its value. Errors from a closed tab or a
/// dropped connection start with [`LOST`] so the caller opens a new tab.
fn eval(tab: &mut Tab, expression: &str) -> Result<Value, String> {
    let r = tab
        .cdp
        .call(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true, "userGesture": true }),
            Some(&tab.session_id),
        )
        .map_err(lost_or)?;
    if let Some(ex) = r.get("exceptionDetails") {
        let msg = ex["exception"]["description"].as_str().or(ex["text"].as_str()).unwrap_or("the script failed");
        return Err(format!("Page script error: {msg}"));
    }
    Ok(r["result"]["value"].clone())
}

fn lost_or(e: String) -> String {
    let gone = ["closed", "No session", "No target", "Lost the Chrome", "not found"];
    if gone.iter().any(|g| e.contains(g)) {
        format!("{LOST} {e}")
    } else {
        e
    }
}

fn wait_loaded(tab: &mut Tab) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    std::thread::sleep(Duration::from_millis(300));
    while Instant::now() < deadline {
        if eval(tab, "document.readyState").ok().as_ref().and_then(Value::as_str) == Some("complete") {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

fn where_now(tab: &mut Tab) -> Result<String, String> {
    let v = eval(tab, "JSON.stringify({ title: document.title, url: location.href })")?;
    let v: Value = serde_json::from_str(v.as_str().unwrap_or("{}")).unwrap_or_default();
    Ok(format!("{} — {}", v["title"].as_str().unwrap_or(""), v["url"].as_str().unwrap_or("")))
}

/// A JS string literal.
fn js(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Finds an element by CSS `selector`, or else by its visible `text`.
fn find_element_js(args: &Value) -> Result<String, String> {
    if let Some(sel) = args["selector"].as_str().filter(|s| !s.trim().is_empty()) {
        return Ok(format!("document.querySelector({})", js(sel)));
    }
    if let Some(text) = args["text"].as_str().filter(|s| !s.trim().is_empty()) {
        return Ok(format!(
            "(() => {{ const want = {}.toLowerCase(); const all = [...document.querySelectorAll('a,button,input,textarea,select,[role=button],[role=link],[role=tab],[role=menuitem],label,summary,[onclick]')]; \
             return all.find(e => (e.innerText || e.value || e.getAttribute('aria-label') || '').trim().toLowerCase() === want) \
             || all.find(e => (e.innerText || e.value || e.getAttribute('aria-label') || '').toLowerCase().includes(want)); }})()",
            js(text)
        ));
    }
    Err("Give a `selector` (CSS) or the element's visible `text`.".into())
}

fn run(tab: &mut Tab, cwd: &str, tool: &str, args: &Value) -> Result<String, String> {
    match tool {
        "browser_open" => {
            let url = args["url"].as_str().filter(|u| !u.trim().is_empty()).ok_or("Give a `url`.")?;
            let url = if url.contains("://") { url.to_string() } else { format!("https://{url}") };
            let r = tab.cdp.call("Page.navigate", json!({ "url": url }), Some(&tab.session_id)).map_err(lost_or)?;
            if let Some(err) = r["errorText"].as_str() {
                return Err(format!("Couldn't open {url}: {err}"));
            }
            wait_loaded(tab)?;
            Ok(format!("Opened {}", where_now(tab)?))
        }
        "browser_read" => {
            let max = args["max_chars"].as_u64().map(|n| n as usize).unwrap_or(MAX_TEXT).min(MAX_TEXT);
            let root = match args["selector"].as_str().filter(|s| !s.trim().is_empty()) {
                Some(sel) => format!("document.querySelector({})", js(sel)),
                None => "document.body".into(),
            };
            let text = eval(tab, &format!("(() => {{ const r = {root}; return r ? r.innerText : null; }})()"))?;
            let text = text.as_str().ok_or("Nothing matches that selector.")?;
            let mut out = format!("{}\n\n", where_now(tab)?);
            out.extend(text.chars().take(max));
            if text.chars().count() > max {
                out.push_str("\n…(cut; use `selector` or browser_eval for the rest)");
            }
            Ok(out)
        }
        "browser_click" => {
            let el = find_element_js(args)?;
            // Where a real mouse would click it: its center, if that point is the element itself.
            let spot = eval(
                tab,
                &format!(
                    "(() => {{ const e = {el}; if (!e) return null; e.scrollIntoView({{block:'center', inline:'center'}}); \
                     const r = e.getBoundingClientRect(); const x = r.left + r.width / 2, y = r.top + r.height / 2; \
                     const hit = document.elementFromPoint(x, y); \
                     return {{ x, y, clear: r.width > 0 && r.height > 0 && !!hit && (hit === e || e.contains(hit) || hit.contains(e)) }}; }})()"
                ),
            )?;
            if spot.is_null() {
                return Err("No element matches; read the page and try another selector or text.".into());
            }
            if spot["clear"] == Value::Bool(true) {
                let (x, y) = (spot["x"].as_f64().unwrap_or(0.0), spot["y"].as_f64().unwrap_or(0.0));
                for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
                    let mut event = json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons });
                    if kind != "mouseMoved" {
                        event["clickCount"] = json!(1);
                    }
                    tab.cdp.call("Input.dispatchMouseEvent", event, Some(&tab.session_id)).map_err(lost_or)?;
                }
            } else {
                // Hidden or covered: a real click would land on something else.
                eval(tab, &format!("(() => {{ const e = {el}; if (e) e.click(); }})()"))?;
            }
            wait_loaded(tab)?;
            Ok(format!("Clicked. Now on {}", where_now(tab)?))
        }
        "browser_type" => {
            let el = find_element_js(args)?;
            let text = args["value"].as_str().ok_or("Give the `value` to type.")?;
            let submit = args["submit"].as_bool().unwrap_or(false);
            // Focus the field and select what is in it, so typing replaces it.
            let focused = eval(
                tab,
                &format!(
                    "(() => {{ const e = {el}; if (!e) return null; e.scrollIntoView({{block:'center'}}); e.focus(); \
                     if (typeof e.select === 'function') e.select(); \
                     else if (e.isContentEditable) {{ const r = document.createRange(); r.selectNodeContents(e); const s = getSelection(); s.removeAllRanges(); s.addRange(r); }} \
                     return document.activeElement === e || e.contains(document.activeElement); }})()"
                ),
            )?;
            if focused.is_null() {
                return Err("No field matches; read the page and try another selector or text.".into());
            }
            if focused == Value::Bool(true) {
                tab.cdp.call("Input.insertText", json!({ "text": text }), Some(&tab.session_id)).map_err(lost_or)?;
                if submit {
                    for kind in ["keyDown", "keyUp"] {
                        let mut key = json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13 });
                        if kind == "keyDown" {
                            key["text"] = json!("\r");
                        }
                        tab.cdp.call("Input.dispatchKeyEvent", key, Some(&tab.session_id)).map_err(lost_or)?;
                    }
                    wait_loaded(tab)?;
                }
                return Ok(format!("Typed into the field{}.", if submit { " and submitted" } else { "" }));
            }
            // It won't take focus: set its value from the page instead.
            let done = eval(
                tab,
                &format!(
                    "(() => {{ const e = {el}; if (!e) return false; e.focus(); \
                     const proto = e instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; \
                     const set = Object.getOwnPropertyDescriptor(proto, 'value')?.set; \
                     if (set && (e instanceof HTMLInputElement || e instanceof HTMLTextAreaElement)) set.call(e, {v}); else e.textContent = {v}; \
                     e.dispatchEvent(new Event('input', {{bubbles:true}})); e.dispatchEvent(new Event('change', {{bubbles:true}})); \
                     if ({submit}) {{ e.dispatchEvent(new KeyboardEvent('keydown', {{key:'Enter', code:'Enter', keyCode:13, bubbles:true}})); if (e.form) e.form.requestSubmit ? e.form.requestSubmit() : e.form.submit(); }} \
                     return true; }})()",
                    v = js(text)
                ),
            )?;
            if done != Value::Bool(true) {
                return Err("No field matches; read the page and try another selector or text.".into());
            }
            if submit {
                wait_loaded(tab)?;
            }
            Ok(format!("Typed into the field{}.", if submit { " and submitted" } else { "" }))
        }
        "browser_eval" => {
            let expr = args["expression"].as_str().filter(|e| !e.trim().is_empty()).ok_or("Give an `expression`.")?;
            let v = eval(tab, expr)?;
            let text = if let Some(s) = v.as_str() { s.to_string() } else { serde_json::to_string_pretty(&v).unwrap_or_default() };
            Ok(text.chars().take(MAX_TEXT).collect())
        }
        "browser_screenshot" => {
            let full = args["full_page"].as_bool().unwrap_or(false);
            let r = tab
                .cdp
                .call("Page.captureScreenshot", json!({ "format": "png", "captureBeyondViewport": full }), Some(&tab.session_id))
                .map_err(lost_or)?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(r["data"].as_str().unwrap_or_default()).map_err(|e| e.to_string())?;
            let name = args["file_name"].as_str().filter(|n| !n.trim().is_empty()).map(str::to_string).unwrap_or_else(|| {
                format!("screenshot-{}.png", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
            });
            let name = Path::new(&name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(name);
            let path = Path::new(cwd).join(name);
            std::fs::create_dir_all(cwd).map_err(|e| e.to_string())?;
            std::fs::write(&path, bytes).map_err(|e| format!("Couldn't save the screenshot: {e}"))?;
            Ok(format!("Saved {}", path.display()))
        }
        other => Err(format!("Unknown browser tool `{other}`.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elements_are_found_by_selector_or_text() {
        assert_eq!(find_element_js(&json!({ "selector": "#go" })).unwrap(), "document.querySelector(\"#go\")");
        assert!(find_element_js(&json!({ "text": "Sign \"in\"" })).unwrap().contains("\"Sign \\\"in\\\"\""));
        assert!(find_element_js(&json!({})).is_err());
    }

    #[test]
    fn a_closed_tab_is_told_apart_from_a_page_error() {
        assert!(lost_or("Target.attachToTarget: No target with given id found".into()).starts_with(LOST));
        assert!(lost_or("Chrome closed the connection.".into()).starts_with(LOST));
        assert!(!lost_or("Page script error: x is not defined".into()).starts_with(LOST));
    }

    #[test]
    fn take_control_hold_blocks_bot_browser_tools_until_released() {
        let s = Sessions::default();
        assert!(!s.is_control_held("bot-1"));
        s.set_control_held("bot-1", true);
        assert!(s.is_control_held("bot-1"));
        let err = s
            .call("bot-1", "chat:bot-1:t1", "builtin", Path::new("/tmp"), "/tmp", "browser_open", &json!({ "url": "https://example.com" }))
            .unwrap_err();
        assert!(err.contains("Take Control"));
        s.set_control_held("bot-1", false);
        assert!(!s.is_control_held("bot-1"));
    }
}

/// `cargo test my_chrome_end_to_end -- --ignored --nocapture`: drives the
/// person's real Chrome (Profile 10), the way a bot's tools do.
#[cfg(test)]
mod live {
    use super::*;

    /// Take Control by hand in the built-in browser: a click by frame
    /// fractions focuses the field, keys type into it, Enter submits.
    #[test]
    #[ignore]
    fn user_input_drives_the_builtin_browser() {
        let s = Sessions::default();
        let dir = std::env::temp_dir().join("kbot-browser-input");
        let cwd = dir.to_string_lossy().into_owned();
        let key = "chat:hand:t1";
        let call = |tool: &str, args: Value| s.call("hand", key, super::super::BUILTIN_PROFILE, &dir, &cwd, tool, &args);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("input.html");
        std::fs::write(
            &file,
            "<body style='margin:0'><input id=q style='position:fixed;left:0;top:0;width:100vw;height:50vh'>\
             <p id=log></p><script>q.addEventListener('keydown',e=>{if(e.key==='Enter')log.textContent='enter:'+q.value+':'+e.isTrusted})</script>",
        )
        .unwrap();
        let page = format!("file://{}", file.display());
        call("browser_open", json!({ "url": page })).unwrap();
        s.user_input(key, &UserInput::Click { fx: 0.5, fy: 0.25 }).unwrap();
        s.user_input(key, &UserInput::Key("hi you".into())).unwrap();
        s.user_input(key, &UserInput::Key("\u{8}".into())).unwrap();
        s.user_input(key, &UserInput::Key("\n".into())).unwrap();
        let log = call("browser_eval", json!({ "expression": "log.textContent" })).unwrap();
        println!("log: {log}");
        assert!(log.contains("enter:hi yo:true"), "{log}");
        s.user_input(key, &UserInput::Wheel { fx: 0.5, fy: 0.5, dx: 0.0, dy: 100.0 }).unwrap();
        s.stop_builtin(&builtin_profile_key_and_dir(&dir, "hand", super::super::BUILTIN_PROFILE).0);
    }

    /// Pop out and back in, on a real (visible, then hidden) built-in
    /// Chrome: same page in the window, the bot's tab follows, closing the
    /// window's last page counts as closed, and logins survive the switches.
    #[test]
    #[ignore]
    fn pop_out_and_back_in_keeps_page_and_logins() {
        let s = Sessions::default();
        let dir = std::env::temp_dir().join("kbot-browser-popout");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().into_owned();
        let (key, prof) = ("chat:pop:t1", super::super::BUILTIN_PROFILE);
        let call = |tool: &str, args: Value| s.call("pop", key, prof, &dir, &cwd, tool, &args);
        let (pool_key, _) = builtin_profile_key_and_dir(&dir, "pop", prof);
        call("browser_open", json!({ "url": "https://example.com/" })).unwrap();
        call("browser_eval", json!({ "expression": "document.cookie = 'login=yes; max-age=86400; path=/'" })).unwrap();

        s.pop_out(&dir, "pop", key, prof).unwrap();
        let url = s.window_page(&pool_key);
        println!("window page: {url:?}");
        assert!(url.as_deref().is_some_and(|u| u.starts_with("https://example.com")), "{url:?}");
        let cookie = call("browser_eval", json!({ "expression": "document.cookie" })).unwrap();
        assert!(cookie.contains("login=yes"), "in the window: {cookie}");

        // The person closes the window (macOS: Chrome stays running).
        let (port, ws) = s.builtin.visible_endpoint(&pool_key).unwrap();
        let mut cdp = Cdp::connect(port, &ws, Duration::from_secs(2)).unwrap();
        for id in page_ids(&mut cdp).unwrap() {
            let _ = cdp.call("Target.closeTarget", json!({ "targetId": id }), None);
        }
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(s.window_page(&pool_key), None);

        s.pop_in(&dir, "pop", key, prof, url.as_deref()).unwrap();
        assert!(s.builtin.visible_endpoint(&pool_key).is_none(), "back to hidden");
        let back = call("browser_eval", json!({ "expression": "location.href + ' ' + document.cookie" })).unwrap();
        println!("back in panel: {back}");
        assert!(back.contains("example.com") && back.contains("login=yes"), "{back}");
        s.stop_builtin(&pool_key);
    }

    #[test]
    #[ignore]
    fn my_chrome_end_to_end() {
        let s = Sessions::default();
        let dir = std::env::temp_dir().join("kbot-browser-live");
        let cwd = dir.to_string_lossy().into_owned();
        let call = |tool: &str, args: Value| s.call("tester", "chat:tester:t1", "Profile 10", &dir, &cwd, tool, &args);
        println!("open: {:?}", call("browser_open", json!({ "url": "https://example.com" })));
        println!("read: {:?}", call("browser_read", json!({ "max_chars": 120 })));
        println!("eval: {:?}", call("browser_eval", json!({ "expression": "[...document.querySelectorAll('a')].map(a => a.href)" })));
        println!("click: {:?}", call("browser_click", json!({ "text": "Learn more" })));
        println!("shot: {:?}", call("browser_screenshot", json!({ "file_name": "example.png" })));
        let form = "data:text/html,<form action='https://example.com/'><input name=q aria-label=Search><button>Go</button></form><p id=seen></p><script>document.querySelector('button').addEventListener('click', e => document.getElementById('seen').textContent = 'trusted=' + e.isTrusted)</script>";
        println!("form: {:?}", call("browser_open", json!({ "url": form })));
        println!("type: {:?}", call("browser_type", json!({ "selector": "input[name=q]", "value": "hello bot" })));
        println!("typed: {:?}", call("browser_eval", json!({ "expression": "document.querySelector('input').value" })));
        println!("press: {:?}", call("browser_eval", json!({ "expression": "document.querySelector('form').onsubmit = e => { e.preventDefault(); }; 'ok'" })));
        println!("click: {:?}", call("browser_click", json!({ "text": "Go" })));
        println!("trusted: {:?}", call("browser_read", json!({ "selector": "#seen" })));
        println!("submit: {:?}", call("browser_type", json!({ "selector": "input[name=q]", "value": "via enter", "submit": true })));
        println!("close: {:?}", call("browser_close", json!({})));
    }
}

#[cfg(test)]
mod live_lanes {
    use super::*;

    /// `cargo test two_conversations_keep_their_own_tabs -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn two_conversations_keep_their_own_tabs() {
        let s = Sessions::default();
        let dir = std::env::temp_dir().join("kbot-browser-live");
        let cwd = dir.to_string_lossy().into_owned();
        let chat = |tool: &str, args: Value| s.call("ab", "chat:ab:t1", "Profile 10", &dir, &cwd, tool, &args);
        let run = |tool: &str, args: Value| s.call("ab", "run:r-1", "Profile 10", &dir, &cwd, tool, &args);
        println!("chat open: {:?}", chat("browser_open", json!({ "url": "https://example.com" })));
        println!("run open:  {:?}", run("browser_open", json!({ "url": "https://www.iana.org/help/example-domains" })));
        println!("chat sees: {:?}", chat("browser_eval", json!({ "expression": "location.href" })));
        println!("run sees:  {:?}", run("browser_eval", json!({ "expression": "location.href" })));
        let tabs = lock(&s.tabs).len();
        println!("tabs open: {tabs}");
        s.close("run:r-1");
        println!("after run ends: {} tab(s) kept", lock(&s.tabs).len());
        println!("chat still: {:?}", chat("browser_eval", json!({ "expression": "location.href" })));
        s.close("chat:ab:t1");
    }

    #[test]
    fn user_input_parses_the_panels_actions() {
        assert_eq!(UserInput::parse("click:0.5:0.25"), Some(UserInput::Click { fx: 0.5, fy: 0.25 }));
        assert_eq!(UserInput::parse("click:1.5:0.2"), None);
        assert_eq!(UserInput::parse("wheel:0.5:0.5:0:120"), Some(UserInput::Wheel { fx: 0.5, fy: 0.5, dx: 0.0, dy: 120.0 }));
        assert_eq!(UserInput::parse("key:a:b"), Some(UserInput::Key("a:b".into())));
        assert_eq!(UserInput::parse("key:"), None);
        assert_eq!(UserInput::parse("cmd:V"), Some(UserInput::Shortcut('v')));
        assert_eq!(UserInput::parse("drag:1:2"), None);
        assert_eq!(special_key('\u{8}').map(|k| k.0), Some("Backspace"));
        assert_eq!(special_key('\n').map(|k| k.0), Some("Enter"));
        assert_eq!(special_key('a'), None);
    }
}
