//! Pi-Style Non-Destructive Session Tree (DAG JSONL + `/tree` Navigator +
//! Branch Summarization).
//!
//! Stores every conversation turn as an immutable node linked by `parent_id`
//! so switching back to an earlier turn creates a new branch while preserving
//! all prior branches intact inside the same JSONL file.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use korupsi_plugin_sdk::view::*;

use crate::state::State;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub text: String,
    pub label: Option<String>,
    pub checkpoint: Option<usize>,
    pub at: u64,
}

impl TreeNode {
    fn to_json_line(&self) -> String {
        serde_json::json!({
            "id": self.id,
            "parentId": self.parent_id,
            "role": self.role,
            "text": self.text,
            "label": self.label,
            "checkpoint": self.checkpoint,
            "at": self.at,
        })
        .to_string()
    }

    #[cfg(test)]
    fn from_json(v: &serde_json::Value) -> Option<Self> {
        Some(Self {
            id: v["id"].as_str()?.to_string(),
            parent_id: v["parentId"].as_str().map(String::from),
            role: v["role"].as_str()?.to_string(),
            text: v["text"].as_str()?.to_string(),
            label: v["label"].as_str().map(String::from),
            checkpoint: v["checkpoint"].as_u64().map(|n| n as usize),
            at: v["at"].as_u64().unwrap_or(0),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct SessionTree {
    pub nodes: Vec<TreeNode>,
    pub active_leaf: Option<String>,
    next_seq: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDisplayRow {
    pub id: String,
    pub depth: usize,
    pub role: String,
    pub preview: String,
    pub label: Option<String>,
    pub is_on_active_path: bool,
    pub is_active_leaf: bool,
    pub child_count: usize,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl SessionTree {
    pub fn store_path(data_dir: &Path, session_id: &str) -> PathBuf {
        let safe: String = session_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
            .collect();
        data_dir.join("session-trees").join(format!("{safe}.jsonl"))
    }

    /// Loads a DAG JSONL tree (backwards-compatible with flat linear JSONL
    /// records that have no `id`/`parentId`).
    #[cfg(test)]
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut tree = Self::default();
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if let Some(node) = TreeNode::from_json(&v) {
                    tree.active_leaf = Some(node.id.clone());
                    tree.nodes.push(node);
                    tree.next_seq += 1;
                } else if let (Some(role), Some(text)) = (v["role"].as_str(), v["text"].as_str()) {
                    // Linear fallback: chain onto previous leaf.
                    tree.append(role, text, None);
                }
            }
        }
        tree
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut buf = String::new();
        for node in &self.nodes {
            buf.push_str(&node.to_json_line());
            buf.push('\n');
        }
        fs::write(path, buf).map_err(|e| format!("write session tree: {e}"))
    }

    /// Appends a new immutable node whose parent is the current `active_leaf`.
    pub fn append(&mut self, role: &str, text: &str, checkpoint: Option<usize>) -> String {
        self.next_seq += 1;
        let id = format!("n{}", self.next_seq);
        let node = TreeNode {
            id: id.clone(),
            parent_id: self.active_leaf.clone(),
            role: role.to_string(),
            text: text.to_string(),
            label: None,
            checkpoint,
            at: now_secs(),
        };
        self.nodes.push(node);
        self.active_leaf = Some(id.clone());
        id
    }

    pub fn set_label(&mut self, node_id: &str, label: &str) -> bool {
        let Some(node) = self.nodes.iter_mut().find(|n| n.id == node_id) else {
            return false;
        };
        let clean = label.trim();
        node.label = (!clean.is_empty()).then(|| clean.to_string());
        true
    }

    /// Walks from `active_leaf` up to root and returns nodes in chronological order.
    pub fn active_path(&self) -> Vec<&TreeNode> {
        let Some(leaf) = self.active_leaf.as_deref() else {
            return Vec::new();
        };
        self.path_to(leaf)
    }

    pub fn path_to(&self, node_id: &str) -> Vec<&TreeNode> {
        let by_id: HashMap<&str, &TreeNode> = self.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut rev = Vec::new();
        let mut cur = Some(node_id);
        let mut guard = 0usize;
        while let Some(id) = cur {
            guard += 1;
            if guard > self.nodes.len() + 1 {
                break;
            }
            let Some(&node) = by_id.get(id) else { break };
            rev.push(node);
            cur = node.parent_id.as_deref();
        }
        rev.reverse();
        rev
    }

    /// Non-destructively moves `active_leaf` to `target_id`. When
    /// `carry_summary` is true, returns a concise handoff summary of any nodes
    /// from the previous branch that are not ancestors of `target_id`.
    pub fn switch_to(&mut self, target_id: &str, carry_summary: bool) -> Result<Option<String>, String> {
        if !self.nodes.iter().any(|n| n.id == target_id) {
            return Err(format!("No tree node `{target_id}`."));
        }
        let summary = if carry_summary {
            let old_path: Vec<TreeNode> = self.active_path().into_iter().cloned().collect();
            let new_ids: std::collections::HashSet<String> = self.path_to(target_id).into_iter().map(|n| n.id.clone()).collect();
            let abandoned: Vec<&TreeNode> = old_path.iter().filter(|n| !new_ids.contains(&n.id)).collect();
            if abandoned.is_empty() {
                None
            } else {
                let mut s = String::from("<branch-summary>\nLessons/work from an alternate branch you explored:\n");
                for n in abandoned.iter().take(10) {
                    let line: String = n.text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().chars().take(160).collect();
                    s.push_str(&format!("- [{} {}] {line}\n", n.id, n.role));
                }
                s.push_str("</branch-summary>");
                Some(s)
            }
        } else {
            None
        };
        self.active_leaf = Some(target_id.to_string());
        Ok(summary)
    }

    /// Builds a flat DFS list of nodes with depth & active-branch flags for UI rendering.
    pub fn display_rows(&self) -> Vec<TreeDisplayRow> {
        let mut children: HashMap<Option<&str>, Vec<&TreeNode>> = HashMap::new();
        for n in &self.nodes {
            children.entry(n.parent_id.as_deref()).or_default().push(n);
        }
        let active_ids: std::collections::HashSet<&str> = self.active_path().into_iter().map(|n| n.id.as_str()).collect();
        let leaf = self.active_leaf.as_deref();
        let mut out = Vec::new();
        fn dfs<'a>(
            parent: Option<&'a str>,
            depth: usize,
            children: &HashMap<Option<&'a str>, Vec<&'a TreeNode>>,
            active_ids: &std::collections::HashSet<&str>,
            leaf: Option<&str>,
            out: &mut Vec<TreeDisplayRow>,
        ) {
            let Some(kids) = children.get(&parent) else { return };
            for node in kids {
                let child_count = children.get(&Some(node.id.as_str())).map_or(0, Vec::len);
                let preview: String = node
                    .text
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("(empty)")
                    .trim()
                    .chars()
                    .take(100)
                    .collect();
                out.push(TreeDisplayRow {
                    id: node.id.clone(),
                    depth,
                    role: node.role.clone(),
                    preview,
                    label: node.label.clone(),
                    is_on_active_path: active_ids.contains(node.id.as_str()),
                    is_active_leaf: leaf == Some(node.id.as_str()),
                    child_count,
                });
                dfs(Some(node.id.as_str()), depth + 1, children, active_ids, leaf, out);
            }
        }
        dfs(None, 0, &children, &active_ids, leaf, &mut out);
        out
    }

    /// Builds a transcript seed string for the currently active path (used when
    /// resuming a switched branch on a fresh engine session).
    pub fn active_seed_context(&self) -> String {
        let path = self.active_path();
        if path.is_empty() {
            return String::new();
        }
        let mut out = String::from("<session-branch-history>\n");
        for node in path {
            let clipped: String = node.text.chars().take(1_200).collect();
            out.push_str(&format!("[{}]: {clipped}\n\n", node.role));
            if out.len() > 16_000 {
                break;
            }
        }
        out.push_str("</session-branch-history>");
        out
    }
}

/// Declarative `/tree` Navigator view.
pub fn tree_view(s: &State) -> Node {
    let head = hstack([
        button("Done", "toggle_tree").icon("chevron.left").borderless().help("Return to conversation"),
        spacer(),
        label("Session Tree (/tree)", "arrow.triangle.branch").font("headline"),
        spacer(),
    ])
    .spacing(8.0)
    .padding(8.0);

    let rows = s.session_tree.display_rows();
    if rows.is_empty() {
        return vstack([
            head,
            divider(),
            vstack([text("No turns recorded in this session tree yet. Send a message first, then branch non-destructively from any node.").font("caption").foreground("secondary")]).padding(16.0),
        ])
        .spacing(0.0);
    }

    let mut content: Vec<Node> = vec![
        text(&format!("{} node(s) across all branches · click any node to branch non-destructively without losing previous work.", rows.len()))
            .font("caption")
            .foreground("secondary"),
    ];

    for r in rows {
        let indent = "  ".repeat(r.depth.min(8));
        let marker = if r.is_active_leaf {
            "●"
        } else if r.is_on_active_path {
            "│"
        } else {
            "◇"
        };
        let badge = r.label.as_deref().map(|l| format!(" [{l}]")).unwrap_or_default();
        let branches = if r.child_count > 1 { format!(" ({} branches)", r.child_count) } else { String::new() };
        let title = format!("{indent}{marker} {} · {}{badge}{branches}", r.id, r.role);
        let mut btns = Vec::new();
        if !r.is_active_leaf {
            btns.push(button("Switch", &format!("tree_switch:{}", r.id)));
            btns.push(button("Switch + Summary", &format!("tree_switch_summary:{}", r.id)));
        } else {
            btns.push(text("Active").font("caption").foreground("secondary"));
        }
        content.push(
            hstack([
                vstack([text(&title).font("headline"), text(&r.preview).font("caption").max_lines(2)])
                    .spacing(2.0)
                    .align("leading"),
                spacer(),
                hstack(btns).spacing(6.0),
            ])
            .spacing(8.0)
            .padding(8.0)
            .background("fill")
            .corner_radius(6.0)
            .bordered(),
        );
    }

    vstack([head, divider(), scroll(content).spacing(8.0).padding(12.0)]).spacing(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_destructive_branching_preserves_old_branch_and_summarizes_handoff() {
        let mut tree = SessionTree::default();
        let n1 = tree.append("user", "Build parser", Some(0));
        let n2 = tree.append("assistant", "Using recursive descent", None);
        let _n3 = tree.append("user", "Try regex instead", Some(1));
        let _n4 = tree.append("assistant", "Regex hit backtracking limits", None);

        // Jump back to n2 and carry summary of the abandoned regex branch!
        let summary = tree.switch_to(&n2, true).unwrap().unwrap();
        assert!(summary.contains("Regex hit backtracking limits"));
        assert_eq!(tree.active_path().len(), 2);

        // Start a brand-new branch B from n2 without deleting n3/n4!
        let n5 = tree.append("user", "Stick with recursive descent + Pratt", Some(2));
        assert_eq!(tree.nodes.len(), 5);
        assert_eq!(tree.active_path().iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec![n1.as_str(), n2.as_str(), n5.as_str()]);

        // Round-trip save & load JSONL.
        let path = std::env::temp_dir().join(format!("makelar-tree-test-{}.jsonl", std::process::id()));
        tree.save(&path).unwrap();
        let reloaded = SessionTree::load(&path);
        assert_eq!(reloaded.nodes.len(), 5);
        let rows = reloaded.display_rows();
        assert!(rows.iter().any(|r| r.id == n2 && r.child_count == 2));
        let _ = fs::remove_file(&path);
    }
}
