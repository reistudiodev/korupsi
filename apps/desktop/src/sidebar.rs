//! The sidebar's other views, beside the explorer (as the macOS app's
//! `SidebarMode`): search, source control, run and debug, plugins. Each is
//! read from the shared Rust crates; the UI only draws the rows.

use korupsi_sync::LockExt;
use std::path::{Path, PathBuf};


/// One search result: a file's header row (`line` = None) or a matching line.
pub struct SearchRow {
    pub path: PathBuf,
    pub rel: String,
    pub line: Option<usize>,
    pub text: String,
}

/// At most this many matching lines, so a one-letter query stays quick.
const MAX_HITS: usize = 2000;

/// Find in Files, through the macOS app's search (rust-core): what
/// `.gitignore` lets through, narrowed by `include` / `exclude` (comma-
/// separated globs: `*.rs, src/**`; a bare folder name means everything in
/// it). Returns the rows, sorted by file, and whether it stopped at
/// `MAX_HITS`; `Err` for a bad pattern or glob, as one line.
pub fn search(
    root: &Path,
    query: &str,
    options: editor_core::search::FindOptions,
    include: &str,
    exclude: &str,
) -> Result<(Vec<SearchRow>, bool), String> {
    use editor_core::search::{search_workspace, Hit, WorkspaceQuery};
    if query.is_empty() {
        return Ok((Vec::new(), false));
    }
    let q = WorkspaceQuery { root, pattern: query, options, include, exclude, max_results: MAX_HITS };
    let found: std::sync::Mutex<Vec<(PathBuf, Vec<Hit>)>> = Default::default();
    let summary = search_workspace(&q, &Default::default(), &std::sync::atomic::AtomicBool::new(false), &|path, hits| {
        found.locked().push((path.to_path_buf(), hits.to_vec()));
    })?;
    let mut files = found.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut rows = Vec::new();
    for (path, hits) in files {
        rows.push(SearchRow { rel: relative(root, &path), path: path.clone(), line: None, text: String::new() });
        for h in hits {
            rows.push(SearchRow { rel: String::new(), path: path.clone(), line: Some(h.line as usize), text: h.preview.trim().to_owned() });
        }
    }
    Ok((rows, summary.truncated))
}

/// Replaces every match of `query` in `text`. In regex mode `$1` and
/// `${name}` expand to groups (as the find bar); otherwise `with` is
/// literal. Returns the new text and how many were replaced.
pub fn replace_matches(text: &str, query: &str, options: editor_core::search::FindOptions, with: &str) -> Result<(String, usize), String> {
    let mut pattern = if options.regex { query.to_owned() } else { regex::escape(query) };
    if options.whole_word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    let re = regex::RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .multi_line(true)
        .build()
        .map_err(|e| e.to_string())?;
    let count = re.find_iter(text).count();
    let out = if options.regex { re.replace_all(text, with) } else { re.replace_all(text, regex::NoExpand(with)) };
    Ok((out.into_owned(), count))
}

/// One changed file of the review sheet.
pub struct ReviewFile {
    /// Relative to the repository.
    pub path: String,
    pub letter: String,
    pub added: usize,
    pub removed: usize,
}

/// One line of a file's diff: 0 hunk heading, 1 context, 2 added, 3
/// removed; its old and new line numbers (0 = none).
#[derive(Debug, PartialEq)]
pub struct ReviewLine {
    pub kind: i32,
    pub old: usize,
    pub new: usize,
    pub text: String,
}

/// Every uncommitted file (against HEAD), with its added/removed counts,
/// as GitHub's "Files changed".
pub fn review_files(root: &Path) -> Vec<ReviewFile> {
    let git = korupsi_git::Git::new(root);
    let mut counts = std::collections::HashMap::new();
    for line in git.run(&["diff", "HEAD", "--numstat", "--no-color"]).unwrap_or_default().lines() {
        let mut p = line.splitn(3, '\t');
        let (a, r, path) = (p.next().unwrap_or("0"), p.next().unwrap_or("0"), p.next().unwrap_or_default());
        counts.insert(path.to_owned(), (a.parse().unwrap_or(0), r.parse().unwrap_or(0)));
    }
    let view = git_status(root);
    let mut seen = std::collections::HashSet::new();
    view.rows
        .into_iter()
        .filter(|r| seen.insert(r.path.clone()))
        .map(|r| {
            let (added, removed) = counts.get(&r.path).copied().unwrap_or_else(|| {
                // Untracked: every line is new.
                let n = std::fs::read_to_string(root.join(&r.path)).map(|t| t.lines().count()).unwrap_or(0);
                (n, 0)
            });
            ReviewFile { path: r.path, letter: r.letter, added, removed }
        })
        .collect()
}

/// The review sheet's file tree (as GitHub's): a folder row for each new
/// folder level, then its files, sorted by path. (depth, name, is_folder,
/// index into `files` for a file).
pub fn review_tree(files: &[ReviewFile]) -> Vec<(usize, String, bool, usize)> {
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| files[a].path.cmp(&files[b].path));
    let mut out = Vec::new();
    let mut open: Vec<&str> = Vec::new();
    for i in order {
        // `\\` too: a path from Windows.
        let parts: Vec<&str> = files[i].path.split(['/', '\\']).collect();
        let (dirs, name) = parts.split_at(parts.len() - 1);
        let same = open.iter().zip(dirs).take_while(|(a, b)| a == b).count();
        open.truncate(same);
        for (d, dir) in dirs.iter().enumerate().skip(same) {
            out.push((d, (*dir).to_owned(), true, 0));
            open.push(dir);
        }
        out.push((dirs.len(), name[0].to_owned(), false, i));
    }
    out
}

/// A file's whole diff against HEAD (an untracked one: all of it, added).
pub fn review_diff(root: &Path, path: &str) -> Vec<ReviewLine> {
    review_diff_opts(root, path, false)
}

/// Like `review_diff`, optionally ignoring whitespace changes (`-w`).
pub fn review_diff_opts(root: &Path, path: &str, hide_ws: bool) -> Vec<ReviewLine> {
    let git = korupsi_git::Git::new(root);
    let mut args = vec!["diff", "HEAD", "--no-color", "--no-ext-diff"];
    if hide_ws {
        args.push("-w");
    }
    args.push("--");
    args.push(path);
    let diff = git.run(&args).unwrap_or_default();
    if diff.trim().is_empty() {
        let text = std::fs::read_to_string(root.join(path)).unwrap_or_default();
        return text.lines().enumerate().map(|(i, l)| ReviewLine { kind: 2, old: 0, new: i + 1, text: l.to_owned() }).collect();
    }
    parse_diff(&diff)
}

/// Filters diff lines by substring search and/or collapsed-hunks mode.
pub fn filter_diff_lines(lines: Vec<ReviewLine>, query: &str, collapsed: bool) -> Vec<ReviewLine> {
    let q = query.trim().to_lowercase();
    if collapsed && q.is_empty() {
        return lines.into_iter().filter(|l| l.kind == 0).collect();
    }
    if q.is_empty() {
        return lines;
    }
    let mut out = Vec::new();
    let mut pending_hunk: Option<ReviewLine> = None;
    for l in lines {
        if l.kind == 0 {
            pending_hunk = Some(l);
        } else if l.text.to_lowercase().contains(&q) {
            out.extend(pending_hunk.take());
            out.push(l);
        }
    }
    out
}

/// Two texts' diff as numbered lines, as `review_diff` gives git's (a
/// plugin's changes: the file before the chat touched it, and now), with
/// the counts of added and removed lines.
pub fn text_diff(before: &str, after: &str) -> (Vec<ReviewLine>, usize, usize) {
    use editor_core::diff::{Layout, LineDiff, RowKind};
    let d = LineDiff::new(before.as_bytes().to_vec(), after.as_bytes().to_vec());
    let text = |t: &editor_core::diff::Text, i: u32| String::from_utf8_lossy(t.line_content(i)).replace('\t', "    ");
    // Context rows name their line in `before`; the line in `after` is counted.
    let mut new = 0usize;
    let lines = d
        .rows(Layout::Unified, 0, d.row_count(Layout::Unified))
        .into_iter()
        .filter_map(|row| {
            let c = row.left;
            Some(match c.kind {
                RowKind::Header => {
                    let h = &d.hunks[c.line as usize];
                    new = h.after.start as usize;
                    let text = format!("@@ -{},{} +{},{} @@", h.before.start + 1, h.before.len(), h.after.start + 1, h.after.len());
                    ReviewLine { kind: 0, old: 0, new: 0, text }
                }
                RowKind::Context => {
                    new += 1;
                    ReviewLine { kind: 1, old: c.line as usize + 1, new, text: text(&d.before, c.line) }
                }
                RowKind::Removed => ReviewLine { kind: 3, old: c.line as usize + 1, new: 0, text: text(&d.before, c.line) },
                RowKind::Added => {
                    new = c.line as usize + 1;
                    ReviewLine { kind: 2, old: 0, new, text: text(&d.after, c.line) }
                }
                RowKind::Empty => return None,
            })
        })
        .collect();
    (lines, d.added as usize, d.removed as usize)
}

/// A unified diff as numbered lines (file headers left out).
pub fn parse_diff(diff: &str) -> Vec<ReviewLine> {
    let (mut old, mut new) = (0usize, 0usize);
    let mut out = Vec::new();
    let mut in_hunk = false;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("@@") {
            // "@@ -12,5 +12,7 @@ fn name"
            let nums: Vec<usize> = rest
                .split_whitespace()
                .take(2)
                .filter_map(|p| p.trim_start_matches(['-', '+']).split(',').next()?.parse().ok())
                .collect();
            old = nums.first().copied().unwrap_or(1);
            new = nums.get(1).copied().unwrap_or(1);
            in_hunk = true;
            out.push(ReviewLine { kind: 0, old: 0, new: 0, text: line.to_owned() });
        } else if !in_hunk {
            continue;
        } else if let Some(t) = line.strip_prefix('+') {
            out.push(ReviewLine { kind: 2, old: 0, new, text: t.to_owned() });
            new += 1;
        } else if let Some(t) = line.strip_prefix('-') {
            out.push(ReviewLine { kind: 3, old, new: 0, text: t.to_owned() });
            old += 1;
        } else if line.starts_with('\\') {
            continue;
        } else {
            out.push(ReviewLine { kind: 1, old, new, text: line.strip_prefix(' ').unwrap_or(line).to_owned() });
            old += 1;
            new += 1;
        }
    }
    out
}

/// Source control: the branch line and the changed files, staged first.
pub struct GitView {
    pub branch: String,
    pub rows: Vec<GitRow>,
    pub error: Option<String>,
}

pub struct GitRow {
    pub path: String,
    /// "M", "A", "D", "R", "U" (conflict), "?" (untracked).
    pub letter: String,
    pub staged: bool,
}

pub fn git_status(root: &Path) -> GitView {
    let git = korupsi_git::Git::new(root);
    let status = match git.status() {
        Ok(s) => s,
        Err(e) => return GitView { branch: String::new(), rows: Vec::new(), error: Some(e.to_string()) },
    };
    let mut branch = status.branch.clone().or(status.head_short_hash.clone()).unwrap_or_else(|| "(no branch)".into());
    if status.ahead > 0 || status.behind > 0 {
        branch.push_str(&format!("  ↑{} ↓{}", status.ahead, status.behind));
    }
    let row = |c: &korupsi_git::FileChange, staged: bool| {
        use korupsi_git::ChangeKind;
        let code = if staged { c.index } else { c.worktree };
        let letter = match c.kind {
            ChangeKind::Untracked => "?".to_string(),
            ChangeKind::Unmerged => "U".to_string(),
            ChangeKind::Renamed => "R".to_string(),
            ChangeKind::Ordinary => code.to_string(),
        };
        GitRow { path: c.path.clone(), letter, staged }
    };
    let mut rows: Vec<GitRow> = status.staged().map(|c| row(c, true)).collect();
    rows.extend(status.unstaged().map(|c| row(c, false)));
    GitView { branch, rows, error: None }
}

pub fn git_stage(root: &Path, path: &str, stage: bool) -> Result<(), String> {
    let git = korupsi_git::Git::new(root);
    let result = if stage { git.stage(&[path]) } else { git.unstage(&[path]) };
    result.map_err(|e| e.to_string())
}

/// Stages or unstages every change in the repository (`:/` = its root,
/// wherever the open folder sits in it).
pub fn git_stage_all(root: &Path, stage: bool) -> Result<(), String> {
    let git = korupsi_git::Git::new(root);
    let result = if stage { git.stage(&[":/"]) } else { git.unstage(&[":/"]) };
    result.map_err(|e| e.to_string())
}

/// Commits what's staged; with nothing staged, stages everything first
/// ("Stage All and Commit", as the macOS app).
pub fn git_commit(root: &Path, message: &str) -> Result<(), String> {
    let git = korupsi_git::Git::new(root);
    let staged = git.status().map(|s| s.staged().next().is_some()).unwrap_or(true);
    if !staged {
        git.stage(&[":/"]).map_err(|e| e.to_string())?;
    }
    git.commit(message).map_err(|e| e.to_string())
}

/// One commit of the History list, with its row of the graph.
pub struct HistoryRow {
    pub hash: String,
    pub subject: String,
    /// "author · hash · 2 hours ago".
    pub detail: String,
    /// (name, 0 local branch / 1 remote / 2 tag, is HEAD's branch).
    pub refs: Vec<(String, i32, bool)>,
    pub is_head: bool,
    pub is_merge: bool,
    pub graph: korupsi_git::graph::GraphRow,
}

/// The newest `limit` commits of every branch, laid out as a graph.
pub fn git_history(root: &Path, limit: usize) -> Result<Vec<HistoryRow>, String> {
    let commits = korupsi_git::Git::new(root).log(limit).map_err(|e| e.to_string())?;
    let graph = korupsi_git::graph::layout(&commits);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    Ok(commits
        .into_iter()
        .zip(graph)
        .map(|(c, graph)| HistoryRow {
            hash: c.hash.clone(),
            detail: format!("{} · {} · {}", c.author, c.short_hash(), relative_time(now - c.time)),
            refs: c
                .refs
                .iter()
                .map(|r| {
                    let kind = match r.kind {
                        korupsi_git::RefKind::LocalBranch => 0,
                        korupsi_git::RefKind::RemoteBranch => 1,
                        korupsi_git::RefKind::Tag => 2,
                    };
                    (r.name.clone(), kind, r.is_head)
                })
                .collect(),
            is_head: c.is_head,
            is_merge: c.parents.len() > 1,
            subject: c.subject,
            graph,
        })
        .collect())
}

/// "just now", "5 minutes ago", "3 days ago", "2 years ago".
pub fn relative_time(seconds: i64) -> String {
    let s = seconds.max(0);
    let (n, unit) = match s {
        0..=59 => return "just now".into(),
        60..=3599 => (s / 60, "minute"),
        3600..=86_399 => (s / 3600, "hour"),
        86_400..=604_799 => (s / 86_400, "day"),
        604_800..=2_629_799 => (s / 604_800, "week"),
        2_629_800..=31_557_599 => (s / 2_629_800, "month"),
        _ => (s / 31_557_600, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// Lane spacing and row height of the graph, in logical pixels (as the
/// macOS app's `CommitGraphCell`).
pub const LANE: f32 = 12.0;
pub const ROW: f32 = 40.0;
pub const MAX_LANES: usize = 12;

fn lane_x(lane: usize) -> f32 {
    lane as f32 * LANE + LANE / 2.0 + 2.0
}

/// SVG path commands for one segment of a graph row: lines straight in a
/// lane, curves when they change lanes (into or out of the commit's dot).
pub fn segment_path(row: &korupsi_git::graph::GraphRow, seg: &korupsi_git::graph::Segment) -> String {
    use korupsi_git::graph::SegmentKind;
    let (mid, node, lx) = (ROW / 2.0, lane_x(row.lane), lane_x(seg.lane));
    match seg.kind {
        SegmentKind::Through => format!("M {lx} 0 L {lx} {ROW}"),
        SegmentKind::IntoNode if seg.lane == row.lane => format!("M {lx} 0 L {node} {mid}"),
        SegmentKind::IntoNode => format!("M {lx} 0 Q {lx} {mid} {node} {mid}"),
        SegmentKind::OutOfNode if seg.lane == row.lane => format!("M {node} {mid} L {lx} {ROW}"),
        SegmentKind::OutOfNode => format!("M {node} {mid} Q {lx} {mid} {lx} {ROW}"),
    }
}

/// Where a lane's dot sits.
pub fn dot_x(lane: usize) -> f32 {
    lane_x(lane)
}

/// Run and debug: the launch configurations of `.korupsi/launch.json`, else
/// `.vscode/launch.json` (the files the macOS app reads), and which file.
pub fn launch_configurations(root: &Path) -> (Vec<String>, Option<PathBuf>) {
    for file in [root.join(".korupsi/launch.json"), root.join(".vscode/launch.json")] {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let value: serde_json::Value = match serde_json::from_str(&strip_comments(&text)) {
            Ok(v) => v,
            Err(_) => return (Vec::new(), Some(file)),
        };
        let names = value["configurations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(korupsi_dap::launch::LaunchConfiguration::from_json)
            .map(|c| c.name)
            .collect();
        return (names, Some(file));
    }
    (Vec::new(), None)
}

/// launch.json allows `//` comments; drops them (outside strings).
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut in_string, mut escaped) = (false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            escaped = !escaped && c == '\\';
            if c == '"' && !escaped {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                escaped = false;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|c| *c != '\n') {
                    chars.next();
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// One row of the Plugins view.
pub struct Plugin {
    pub info: korupsi_plugin_client::InstalledPlugin,
    /// Shipped with the app (the language grammars), not installed.
    pub bundled: bool,
    /// `contributes.languages`, as "Rust (.rs)".
    pub languages: Vec<String>,
    pub has_themes: bool,
    /// As the macOS app's list: `ui.title` (else the name), and the
    /// description.
    pub title: String,
    pub description: Option<String>,
    /// The language labels ("Rust") and their extensions (".rs").
    pub language_labels: Vec<String>,
    pub extensions: Vec<String>,
}

/// Installed plugins, from the same folder the plugin host uses:
/// `KORUPSI_PLUGINS`, else `~/Library/Application Support/Korupsi/plugins`,
/// `%APPDATA%\Korupsi\plugins`, or `$XDG_DATA_HOME/korupsi/plugins`;
/// then the bundled ones (as the macOS app). An installed copy, maybe a
/// newer version, hides the bundled plugin of the same name.
pub fn plugins() -> (Vec<Plugin>, Option<PathBuf>) {
    let dir = plugins_dir();
    let mut list: Vec<Plugin> = Vec::new();
    let sources = [(dir.clone(), false), (Some(bundled_plugins_dir()), true)];
    for (folder, bundled) in sources {
        let Some(folder) = folder else { continue };
        for info in korupsi_plugin_client::discover(&folder) {
            if list.iter().any(|p| p.info.name == info.name) {
                continue;
            }
            let manifest: serde_json::Value = std::fs::read_to_string(info.folder.join("plugin.json"))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let contributes = &manifest["contributes"];
            let languages = contributes["languages"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| {
                    let label = l["label"].as_str().or(l["id"].as_str()).unwrap_or_default();
                    let exts: Vec<String> = l["extensions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e.as_str().map(|e| format!(".{}", e.trim_start_matches('.'))))
                        .collect();
                    if exts.is_empty() { label.to_owned() } else { format!("{label} ({})", exts.join(" ")) }
                })
                .collect();
            let has_themes = contributes["themes"].as_array().is_some_and(|t| !t.is_empty());
            let langs = contributes["languages"].as_array().cloned().unwrap_or_default();
            let language_labels = langs.iter().filter_map(|l| l["label"].as_str().or(l["id"].as_str()).map(str::to_owned)).collect();
            let extensions = langs
                .iter()
                .flat_map(|l| l["extensions"].as_array().cloned().unwrap_or_default())
                .filter_map(|e| e.as_str().map(|e| format!(".{}", e.trim_start_matches('.'))))
                .collect();
            let title = manifest["ui"]["title"].as_str().unwrap_or(&info.name).to_owned();
            let description = manifest["description"].as_str().filter(|d| !d.is_empty()).map(str::to_owned);
            list.push(Plugin { info, bundled, languages, has_themes, title, description, language_labels, extensions });
        }
    }
    (list, dir)
}

/// Plugins shipped with the app: `KORUPSI_BUNDLED_PLUGINS_DIR` (or the
/// older `KORUPSI_LANGUAGES`), else `languages/` beside the binary, else
/// the repo's `plugins/languages` (development).
fn bundled_plugins_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("KORUPSI_BUNDLED_PLUGINS_DIR").or_else(|| std::env::var_os("KORUPSI_LANGUAGES")) {
        return dir.into();
    }
    // Beside the binary, or in a macOS app's Contents/Resources (data can't
    // sit in Contents/MacOS of a signed app).
    if let Some(bin) = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)) {
        for dir in [bin.join("languages"), bin.join("../Resources/languages")] {
            if dir.is_dir() {
                return dir;
            }
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/languages")
}

/// The plugin's logo (`ui.logo` in plugin.json), if the file is there.
pub fn plugin_logo(folder: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(folder.join("plugin.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    let logo = folder.join(manifest["ui"]["logo"].as_str()?);
    // Stays inside the plugin's folder.
    (logo.starts_with(folder) && logo.is_file()).then_some(logo)
}

fn plugins_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KORUPSI_PLUGINS") {
        return Some(dir.into());
    }
    // Where plugin-host and the plugins look too (macOS: Application
    // Support/Korupsi/plugins, as the macOS app).
    korupsi_plugin_sdk::dirs::data_root().map(|d| d.join("plugins"))
}

pub fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_diff_numbers_both_sides() {
        let (lines, added, removed) = text_diff("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!((added, removed), (2, 1));
        let shown: Vec<(i32, usize, usize, &str)> = lines.iter().map(|l| (l.kind, l.old, l.new, l.text.as_str())).collect();
        assert_eq!(shown[0].0, 0, "a hunk heading first");
        assert_eq!(shown[1..], [(1, 1, 1, "a"), (3, 2, 0, "b"), (2, 0, 2, "B"), (1, 3, 3, "c"), (2, 0, 4, "d")]);
    }

    #[test]
    fn relative_times_and_graph_paths() {
        assert_eq!(relative_time(5), "just now");
        assert_eq!(relative_time(60), "1 minute ago");
        assert_eq!(relative_time(7200), "2 hours ago");
        assert_eq!(relative_time(86_400 * 3), "3 days ago");
        use korupsi_git::graph::{GraphRow, Segment, SegmentKind};
        let row = GraphRow { lane: 0, color: 0, segments: vec![], lane_count: 2 };
        let through = Segment { kind: SegmentKind::Through, lane: 1, color: 1 };
        assert_eq!(segment_path(&row, &through), "M 20 0 L 20 40");
        let merge_in = Segment { kind: SegmentKind::OutOfNode, lane: 1, color: 1 };
        assert_eq!(segment_path(&row, &merge_in), "M 8 20 Q 20 20 20 40");
    }

    #[test]
    fn stage_all_commit_and_history() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").args(args).current_dir(&dir).output().unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("sub/b.txt"), "b").unwrap();
        // Nothing staged: commit stages everything first.
        git_commit(&dir.join("sub"), "first").unwrap();
        std::fs::write(dir.join("a.txt"), "changed").unwrap();
        // From a subfolder, stage all still reaches the whole repository.
        git_stage_all(&dir.join("sub"), true).unwrap();
        assert!(git_status(&dir).rows.iter().all(|r| r.staged));
        git_stage_all(&dir, false).unwrap();
        assert!(git_status(&dir).rows.iter().all(|r| !r.staged));
        let history = git_history(&dir, 10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].subject, "first");
        assert!(history[0].is_head && history[0].refs.iter().any(|r| r.0 == "main" && r.2));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn review_tree_lists_folders_then_their_files() {
        let f = |p: &str| ReviewFile { path: p.into(), letter: "M".into(), added: 0, removed: 0 };
        let files = [f("src/b.rs"), f("README.md"), f("src/a.rs"), f("src/ui/x.slint")];
        let tree: Vec<(usize, String, bool)> = review_tree(&files).into_iter().map(|(d, n, dir, _)| (d, n, dir)).collect();
        assert_eq!(
            tree,
            [(0, "README.md".into(), false), (0, "src".into(), true), (1, "a.rs".into(), false), (1, "b.rs".into(), false), (1, "ui".into(), true), (2, "x.slint".into(), false)]
        );
    }

    #[test]
    fn parses_a_unified_diff_with_line_numbers() {
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -3,3 +3,4 @@ fn f\n keep\n-old\n+new\n+more\n tail\n";
        let rows = parse_diff(diff);
        let got: Vec<(i32, usize, usize, &str)> = rows.iter().map(|r| (r.kind, r.old, r.new, r.text.as_str())).collect();
        assert_eq!(got, [(0, 0, 0, "@@ -3,3 +3,4 @@ fn f"), (1, 3, 3, "keep"), (3, 4, 0, "old"), (2, 0, 4, "new"), (2, 0, 5, "more"), (1, 5, 6, "tail")]);
    }

    #[test]
    fn searches_and_reads_launch_configurations() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-sidebar-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".vscode")).unwrap();
        std::fs::write(dir.join("a.rs"), "fn main() {}\n// Main loop\n").unwrap();
        std::fs::write(dir.join("b.txt"), "nothing\n").unwrap();
        use editor_core::search::FindOptions;
        let (rows, capped) = search(&dir, "MAIN", FindOptions::default(), "", "").unwrap();
        assert!(!capped);
        let lines: Vec<_> = rows.iter().map(|r| (r.rel.as_str(), r.line, r.text.as_str())).collect();
        assert_eq!(lines, vec![("a.rs", None, ""), ("", Some(0), "fn main() {}"), ("", Some(1), "// Main loop")]);
        let re = FindOptions { regex: true, case_sensitive: true, whole_word: false };
        let (rows, _) = search(&dir, r"^fn \w+\(", re, "", "").unwrap();
        assert_eq!(rows.len(), 2, "the header and fn main");
        assert!(search(&dir, "(", re, "", "").is_err());
        // Include / exclude globs.
        assert!(search(&dir, "n", FindOptions::default(), "*.txt", "").unwrap().0.iter().all(|r| !r.path.ends_with("a.rs")));
        assert!(search(&dir, "n", FindOptions::default(), "", "*.rs").unwrap().0.iter().all(|r| !r.path.ends_with("a.rs")));
        // Replace: literal, whole word, regex groups.
        assert_eq!(replace_matches("a.b axb", "a.b", FindOptions::default(), "$0").unwrap(), ("$0 axb".into(), 1));
        let word = FindOptions { whole_word: true, ..Default::default() };
        assert_eq!(replace_matches("main domain Main", "main", word, "x").unwrap(), ("x domain x".into(), 2));
        assert_eq!(replace_matches("fn a(", r"fn (\w+)", re, "let $1").unwrap(), ("let a(".into(), 1));

        std::fs::write(
            dir.join(".vscode/launch.json"),
            "{ // comment\n \"configurations\": [{\"name\": \"Run // app\", \"type\": \"lldb\", \"request\": \"launch\"}] }",
        )
        .unwrap();
        let (names, file) = launch_configurations(&dir);
        assert_eq!(names, vec!["Run // app".to_string()]);
        assert!(file.unwrap().ends_with(".vscode/launch.json"));
    }
}
