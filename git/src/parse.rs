//! What git prints, as data. Formats match the commands in `lib.rs`.

use crate::{ChangeKind, Commit, FileChange, Ref, RefKind, Remote, Stash, Status};

/// `git log --format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s%x1e --decorate=full`.
pub fn parse_log(output: &str) -> Vec<Commit> {
    output
        .split('\u{1e}')
        .filter_map(|record| {
            let fields: Vec<&str> = record.trim_matches(['\n', '\r']).split('\u{1f}').collect();
            if fields.len() < 6 || fields[0].is_empty() {
                return None;
            }
            let (refs, is_head) = parse_refs(fields[4]);
            Some(Commit {
                hash: fields[0].to_owned(),
                parents: fields[1].split(' ').filter(|p| !p.is_empty()).map(str::to_owned).collect(),
                author: fields[2].to_owned(),
                time: fields[3].parse().unwrap_or(0),
                // A subject may itself contain the separator; keep the rest.
                subject: fields[5..].join(" "),
                refs,
                is_head,
            })
        })
        .collect()
}

/// `%D` with `--decorate=full`: "HEAD -> refs/heads/main,
/// refs/remotes/origin/main, tag: refs/tags/v1, HEAD".
pub fn parse_refs(decoration: &str) -> (Vec<Ref>, bool) {
    let mut refs = Vec::new();
    let mut is_head = false;
    for part in decoration.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if part == "HEAD" {
            is_head = true;
            continue;
        }
        let (mut name, points_here) = match part.strip_prefix("HEAD -> ") {
            Some(rest) => {
                is_head = true;
                (rest, true)
            }
            None => (part, false),
        };
        name = name.strip_prefix("tag: ").unwrap_or(name);
        if let Some(short) = name.strip_prefix("refs/heads/") {
            refs.push(Ref { name: short.into(), kind: RefKind::LocalBranch, is_head: points_here });
        } else if let Some(short) = name.strip_prefix("refs/remotes/") {
            // origin/HEAD is an alias, not a branch.
            if !short.ends_with("/HEAD") {
                refs.push(Ref { name: short.into(), kind: RefKind::RemoteBranch, is_head: false });
            }
        } else if let Some(short) = name.strip_prefix("refs/tags/") {
            refs.push(Ref { name: short.into(), kind: RefKind::Tag, is_head: false });
        }
    }
    // Checked-out branch first, then branches, remotes, tags.
    let order = |k: RefKind| match k {
        RefKind::LocalBranch => 0,
        RefKind::RemoteBranch => 1,
        RefKind::Tag => 2,
    };
    refs.sort_by_key(|r| (!r.is_head, order(r.kind)));
    (refs, is_head)
}

/// `git status --porcelain=v2 -z --branch`.
pub fn parse_status(output: &str) -> Status {
    let mut status = Status::default();
    let mut records = output.split('\0').filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            let Some((key, value)) = header.split_once(' ') else { continue };
            match key {
                "branch.head" => status.branch = (value != "(detached)").then(|| value.to_owned()),
                "branch.oid" => status.head_short_hash = (value != "(initial)").then(|| value.chars().take(8).collect()),
                "branch.upstream" => status.upstream = Some(value.to_owned()),
                "branch.ab" => {
                    for v in value.split(' ') {
                        if let Some(n) = v.strip_prefix('+') {
                            status.ahead = n.parse().unwrap_or(0);
                        } else if let Some(n) = v.strip_prefix('-') {
                            status.behind = n.parse().unwrap_or(0);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        let fields: Vec<&str> = record.split(' ').collect();
        let xy = || {
            let mut code = fields.get(1).copied().unwrap_or("").chars();
            (code.next().unwrap_or('.'), code.next().unwrap_or('.'))
        };
        // The path is the last field and may contain spaces.
        let path = |after: usize| fields.get(after..).map(|f| f.join(" ")).unwrap_or_default();
        let change = match fields[0] {
            "1" => {
                let (x, y) = xy();
                FileChange { path: path(8), original_path: None, kind: ChangeKind::Ordinary, index: x, worktree: y }
            }
            "2" => {
                let (x, y) = xy();
                // -z puts the original path in the next record.
                let original = records.next().map(str::to_owned);
                FileChange { path: path(9), original_path: original, kind: ChangeKind::Renamed, index: x, worktree: y }
            }
            "u" => {
                let (x, y) = xy();
                FileChange { path: path(10), original_path: None, kind: ChangeKind::Unmerged, index: x, worktree: y }
            }
            "?" => FileChange { path: path(1), original_path: None, kind: ChangeKind::Untracked, index: '.', worktree: '?' },
            _ => continue, // "!" ignored files
        };
        status.changes.push(change);
    }
    status.changes.sort_by_key(|c| c.path.to_lowercase());
    status
}

/// `git stash list --format=%gd%x1f%s%x1f%ct`.
pub fn parse_stashes(output: &str) -> Vec<Stash> {
    output
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\u{1f}').collect();
            (f.len() == 3).then(|| Stash { reference: f[0].into(), message: f[1].into(), time: f[2].parse().unwrap_or(0) })
        })
        .collect()
}

/// `git remote -v` (each remote is listed for fetch and push; kept once).
pub fn parse_remotes(output: &str) -> Vec<Remote> {
    let mut out: Vec<Remote> = Vec::new();
    for line in output.lines() {
        let mut f = line.split(['\t', ' ']).filter(|s| !s.is_empty());
        let (Some(name), Some(url)) = (f.next(), f.next()) else { continue };
        if !out.iter().any(|r| r.name == name) {
            out.push(Remote { name: name.into(), url: url.into() });
        }
    }
    out
}
