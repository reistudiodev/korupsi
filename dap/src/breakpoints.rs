//! Source breakpoints, watches and exception filters of a workspace, as
//! `BreakpointStore.swift` (minus the UI notifications): toggled by line,
//! moved along when lines are inserted or removed above them, saved to a
//! JSON file.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBreakpoint {
    pub id: String,
    pub path: String,
    /// 1-based.
    pub line: u32,
    #[serde(default = "yes")]
    pub is_enabled: bool,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub log_message: Option<String>,
}

fn yes() -> bool {
    true
}

impl SourceBreakpoint {
    pub fn new(path: impl Into<String>, line: u32) -> Self {
        Self { id: new_id(), path: path.into(), line, is_enabled: true, condition: None, hit_condition: None, log_message: None }
    }

    pub fn is_plain(&self) -> bool {
        self.condition.is_none() && self.hit_condition.is_none() && self.log_message.is_none()
    }
}

fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{t:x}-{:x}", N.fetch_add(1, Ordering::Relaxed))
}

/// What the adapter said about a breakpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub verified: bool,
    pub message: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    breakpoints: Vec<SourceBreakpoint>,
    #[serde(default)]
    watches: Vec<String>,
    #[serde(default)]
    exception_filters: Vec<String>,
}

pub struct Breakpoints {
    file: Option<PathBuf>,
    list: Vec<SourceBreakpoint>,
    pub watches: Vec<String>,
    pub exception_filters: BTreeSet<String>,
    statuses: HashMap<String, Status>,
}

impl Breakpoints {
    /// Loads from `file` (none = kept in memory only).
    pub fn open(file: Option<PathBuf>) -> Self {
        let stored: Stored =
            file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            file,
            list: stored.breakpoints,
            watches: stored.watches,
            exception_filters: stored.exception_filters.into_iter().collect(),
            statuses: HashMap::new(),
        }
    }

    /// Where a workspace's breakpoints live under the app's data folder.
    pub fn storage_path(data_root: &Path, workspace: &str) -> PathBuf {
        // FNV-1a, as the macOS app.
        let hash = workspace.bytes().fold(14_695_981_039_346_656_037u64, |h, b| (h ^ b as u64).wrapping_mul(1_099_511_628_211));
        data_root.join("breakpoints").join(format!("{hash:x}.json"))
    }

    pub fn all(&self) -> &[SourceBreakpoint] {
        &self.list
    }

    pub fn at(&self, path: &str, line: u32) -> Option<&SourceBreakpoint> {
        self.list.iter().find(|b| b.path == path && b.line == line)
    }

    /// A file's breakpoints by line.
    pub fn in_file(&self, path: &str) -> BTreeMap<u32, &SourceBreakpoint> {
        self.list.iter().filter(|b| b.path == path).map(|b| (b.line, b)).collect()
    }

    pub fn paths(&self) -> BTreeSet<&str> {
        self.list.iter().map(|b| b.path.as_str()).collect()
    }

    pub fn toggle(&mut self, path: &str, line: u32) {
        match self.at(path, line).map(|b| b.id.clone()) {
            Some(id) => self.remove(&id),
            None => self.set(SourceBreakpoint::new(path, line)),
        }
    }

    /// Adds or replaces (by id).
    pub fn set(&mut self, bp: SourceBreakpoint) {
        self.list.retain(|b| b.id != bp.id && !(b.path == bp.path && b.line == bp.line));
        self.list.push(bp);
        self.save();
    }

    pub fn remove(&mut self, id: &str) {
        self.list.retain(|b| b.id != id);
        self.statuses.remove(id);
        self.save();
    }

    pub fn remove_all(&mut self) {
        self.list.clear();
        self.statuses.clear();
        self.save();
    }

    /// Lines changed in `path`: `delta` lines inserted (> 0) or removed
    /// (< 0) at `line`. Breakpoints below move with their code; ones in
    /// removed lines land on `line`; two on one line become one.
    pub fn shift(&mut self, path: &str, line: u32, delta: i64, at_line_start: bool) {
        if delta == 0 || !self.list.iter().any(|b| b.path == path) {
            return;
        }
        let line = line as i64;
        let removed_end = line - delta;
        self.list.sort_by_key(|b| b.line);
        let mut seen = BTreeSet::new();
        let mut kept = Vec::with_capacity(self.list.len());
        for mut b in std::mem::take(&mut self.list) {
            if b.path == path {
                let l = b.line as i64;
                let moved = if delta > 0 {
                    if l > line || (l == line && at_line_start) { l + delta } else { l }
                } else if l > removed_end {
                    l + delta
                } else if l > line {
                    line
                } else {
                    l
                };
                b.line = moved.max(1) as u32;
                if !seen.insert(b.line) {
                    self.statuses.remove(&b.id);
                    continue;
                }
            }
            kept.push(b);
        }
        self.list = kept;
        self.save();
    }

    pub fn status(&self, id: &str) -> Option<&Status> {
        self.statuses.get(id)
    }

    pub fn set_status(&mut self, id: &str, status: Status) {
        self.statuses.insert(id.into(), status);
    }

    pub fn clear_statuses(&mut self) {
        self.statuses.clear();
    }

    /// The adapter placed a breakpoint on another line (no code on the
    /// requested one): follow it, unless another breakpoint is there.
    pub fn move_verified(&mut self, id: &str, line: u32) {
        let Some(path) = self.list.iter().find(|b| b.id == id).map(|b| b.path.clone()) else { return };
        if self.at(&path, line).is_some_and(|b| b.id != id) {
            return;
        }
        if let Some(b) = self.list.iter_mut().find(|b| b.id == id) {
            b.line = line;
        }
        self.save();
    }

    /// The `setBreakpoints` arguments for one file.
    pub fn dap_arguments(&self, path: &str) -> serde_json::Value {
        let bps: Vec<serde_json::Value> = self
            .in_file(path)
            .values()
            .filter(|b| b.is_enabled)
            .map(|b| {
                let mut v = serde_json::json!({ "line": b.line });
                if let Some(c) = &b.condition {
                    v["condition"] = c.clone().into();
                }
                if let Some(h) = &b.hit_condition {
                    v["hitCondition"] = h.clone().into();
                }
                if let Some(m) = &b.log_message {
                    v["logMessage"] = m.clone().into();
                }
                v
            })
            .collect();
        serde_json::json!({ "source": { "path": path }, "breakpoints": bps })
    }

    pub fn save(&self) {
        let Some(file) = &self.file else { return };
        let stored = Stored {
            breakpoints: self.list.clone(),
            watches: self.watches.clone(),
            exception_filters: self.exception_filters.iter().cloned().collect(),
        };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(&stored) {
            let _ = std::fs::write(file, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_shifts_and_persists() {
        let file = std::env::temp_dir().join(format!("korupsi-bp-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut bps = Breakpoints::open(Some(file.clone()));
        bps.toggle("a.rs", 10);
        bps.toggle("a.rs", 20);
        bps.toggle("b.rs", 5);
        bps.toggle("b.rs", 5);
        assert_eq!(bps.all().len(), 2);

        // Three lines inserted above line 10 move both.
        bps.shift("a.rs", 3, 3, false);
        assert_eq!(bps.in_file("a.rs").keys().copied().collect::<Vec<_>>(), [13, 23]);
        // Lines 13..23 removed (delta -10 at 13): 13 stays, 23 lands on 13 → merged.
        bps.shift("a.rs", 13, -10, true);
        assert_eq!(bps.in_file("a.rs").keys().copied().collect::<Vec<_>>(), [13]);

        let mut bp = bps.at("a.rs", 13).unwrap().clone();
        bp.condition = Some("x > 1".into());
        bps.set(bp);
        bps.watches.push("x".into());
        bps.save();

        let again = Breakpoints::open(Some(file.clone()));
        assert_eq!(again.watches, ["x"]);
        let args = again.dap_arguments("a.rs");
        assert_eq!(args["breakpoints"][0]["line"], 13);
        assert_eq!(args["breakpoints"][0]["condition"], "x > 1");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn storage_path_is_stable() {
        let a = Breakpoints::storage_path(Path::new("/data"), "/ws");
        assert_eq!(a, Breakpoints::storage_path(Path::new("/data"), "/ws"));
        assert_ne!(a, Breakpoints::storage_path(Path::new("/data"), "/other"));
    }
}
