use super::*;

#[test]
fn parses_refs() {
    let (refs, head) = parse_refs("HEAD -> refs/heads/main, refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1");
    assert!(head);
    let names: Vec<_> = refs.iter().map(|r| (r.name.as_str(), r.kind, r.is_head)).collect();
    assert_eq!(names, [("main", RefKind::LocalBranch, true), ("origin/main", RefKind::RemoteBranch, false), ("v1", RefKind::Tag, false)]);
}

#[test]
fn parses_status() {
    let out = "# branch.oid 0123456789abcdef\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa bbb src/a file.rs\0\
2 R. N... 100644 100644 100644 aaa bbb R100 new.rs\0old.rs\0\
? notes.txt\0";
    let s = parse_status(out);
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert_eq!(s.head_short_hash.as_deref(), Some("01234567"));
    assert_eq!((s.ahead, s.behind), (2, 1));
    let paths: Vec<_> = s.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["new.rs", "notes.txt", "src/a file.rs"]);
    let renamed = &s.changes[0];
    assert_eq!(renamed.original_path.as_deref(), Some("old.rs"));
    assert!(renamed.has_staged_changes() && !renamed.has_unstaged_changes());
    assert_eq!(s.staged().count(), 1);
    assert_eq!(s.unstaged().count(), 2);
}

#[test]
fn parses_log_stashes_and_remotes() {
    let log = parse_log("abc\u{1f}p1 p2\u{1f}Ann\u{1f}1700000000\u{1f}HEAD -> refs/heads/main\u{1f}Merge x\u{1f}y\u{1e}\n");
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].parents, ["p1", "p2"]);
    assert_eq!(log[0].subject, "Merge x y");
    assert!(log[0].is_head);
    let stashes = parse_stashes("stash@{0}\u{1f}WIP on main\u{1f}1700000000\n");
    assert_eq!(stashes[0].reference, "stash@{0}");
    let remotes = parse_remotes("origin\tgit@x:y.git (fetch)\norigin\tgit@x:y.git (push)\nup\thttps://u (fetch)\n");
    assert_eq!(remotes.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["origin", "up"]);
}

/// A real repository: stage, commit, branch, stash, tag, undo.
#[test]
fn drives_a_real_repository() {
    let dir = std::env::temp_dir().join(format!("korupsi-git-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let git = Git::new(&dir);
    git.run(&["init", "-q", "-b", "main"]).unwrap();
    git.run(&["config", "user.email", "t@example.com"]).unwrap();
    git.run(&["config", "user.name", "T"]).unwrap();
    git.run(&["config", "commit.gpgsign", "false"]).unwrap();

    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    let s = git.status().unwrap();
    assert_eq!(s.branch.as_deref(), Some("main"));
    assert_eq!(s.head_short_hash, None, "before the first commit");
    assert_eq!(s.changes[0].kind, ChangeKind::Untracked);

    git.stage(&["a.txt"]).unwrap();
    assert_eq!(git.status().unwrap().staged().count(), 1);
    git.commit("first").unwrap();
    assert!(git.status().unwrap().changes.is_empty());

    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    assert!(git.diff("a.txt", false).unwrap().contains("+two"));
    git.stage(&["a.txt"]).unwrap();
    git.unstage(&["a.txt"]).unwrap();
    assert_eq!(git.status().unwrap().staged().count(), 0);

    git.stash(false, Some("wip")).unwrap();
    assert_eq!(git.stashes().unwrap().len(), 1);
    git.apply_stash("stash@{0}", true).unwrap();
    assert!(git.stashes().unwrap().is_empty());

    git.stage(&["a.txt"]).unwrap();
    git.commit("second").unwrap();
    git.create_tag("v1", None).unwrap();
    git.create_branch("feature").unwrap();
    assert_eq!(git.branches().unwrap(), ["feature", "main"]);

    let log = git.log(10).unwrap();
    assert_eq!(log.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["second", "first"]);
    assert!(log[0].refs.iter().any(|r| r.name == "v1" && r.kind == RefKind::Tag));
    assert!(log[0].refs.iter().any(|r| r.name == "feature" && r.is_head));

    assert_eq!(git.undo_last_commit().unwrap(), "second");
    assert_eq!(git.status().unwrap().staged().count(), 1);

    let empty = std::env::temp_dir().join(format!("korupsi-no-repo-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    assert_eq!(Git::new(&empty).status(), Err(Error::NotRepository));
    std::fs::remove_dir_all(&empty).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

const BASE: &str = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\nz\n";

/// Stage one of two changed lines, unstage it again, then discard one.
#[test]
fn stages_unstages_and_discards_single_lines() {
    let dir = std::env::temp_dir().join(format!("korupsi-git-lines-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let git = Git::new(&dir);
    for args in [&["init", "-q", "-b", "main"][..], &["config", "user.email", "t@example.com"], &["config", "user.name", "T"], &["config", "commit.gpgsign", "false"]] {
        git.run(args).unwrap();
    }
    std::fs::write(dir.join("f.txt"), BASE).unwrap();
    git.stage(&["f.txt"]).unwrap();
    git.commit("base").unwrap();
    std::fs::write(dir.join("f.txt"), BASE.replace("a\n", "A\n").replace("z\n", "Z\n")).unwrap();

    let d = git.file_diff("f.txt", false).unwrap();
    assert_eq!(d.line_actions_unavailable, None);
    // Two hunks far apart: a -> A and z -> Z. Stage the first only.
    let first = d.diff.hunk_ids(0);
    let all = staging::all_lines(&d.diff);
    assert!(!first.is_empty() && !all.is_empty());
    git.stage_lines(&d, &first).unwrap();
    let index = git.run(&["show", ":f.txt"]).unwrap();
    assert_eq!(index, BASE.replace("a\n", "A\n"));

    let staged = git.file_diff("f.txt", true).unwrap();
    git.unstage_lines(&staged, &staging::all_lines(&staged.diff)).unwrap();
    assert_eq!(git.run(&["show", ":f.txt"]).unwrap(), BASE);

    let d = git.file_diff("f.txt", false).unwrap();
    git.discard_lines(&d, &staging::all_lines(&d.diff)).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("f.txt")).unwrap(), BASE);
    std::fs::remove_dir_all(&dir).unwrap();
}
