//! Safe Egress Operations:
//! 1. [`export_patch`] — extracts pure-text `git diff` from container + Risk Scan.
//! 2. [`host_proxied_push`] / [`push_bundle_via_bare_host_repo`] — pushes commits
//!    from the container to a remote using `git bundle` and a bare temporary host
//!    repo (`core.hooksPath=/dev/null`, zero working-tree checkout, **zero Git
//!    tokens or SSH keys ever placed inside the container!**).
//! 3. [`safe_apply_patch_to_host`] — validates patch against symlink traversal &
//!    `.git/` writes before calling `git apply` on a host repository.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::error::{IsolationError, Result};
use crate::risk_scanner::{scan_unified_diff, validate_patch_for_host_apply, DiffScanReport};
use crate::runtime::{ContainerId, ContainerRuntime};

/// Extracts a clean unified diff (`git diff --no-ext-diff HEAD`) from the
/// isolated container, scans it with [`scan_unified_diff`], and writes the
/// plain-text `.patch` file to `dest_file` on the host.
pub fn export_patch(
    runtime: &dyn ContainerRuntime,
    container_id: &ContainerId,
    workspace_dir: &str,
    dest_file: &Path,
) -> Result<DiffScanReport> {
    let out = runtime.exec(
        container_id,
        &[
            "git",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "diff",
            "--no-ext-diff",
            "HEAD",
        ],
        Some(workspace_dir),
    )?;
    if !out.success() {
        return Err(IsolationError::RuntimeCommand {
            command: "git diff HEAD".into(),
            stderr: out.stderr_lossy().trim().to_owned(),
        });
    }
    let patch_text = out.stdout_lossy();
    let report = scan_unified_diff(&patch_text);
    if let Some(parent) = dest_file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest_file, patch_text.as_bytes())?;
    Ok(report)
}

/// Pushes `HEAD` from an isolated container to `remote_url` on `target_branch`
/// **without ever placing Git tokens or SSH keys inside the container**.
///
/// Flow:
/// 1. Extracts `git bundle create - HEAD` from container stdout.
/// 2. Verifies & pushes the bundle via an ephemeral `--bare` host repo
///    (`core.hooksPath=/dev/null`, zero working-tree checkout).
pub fn host_proxied_push(
    runtime: &dyn ContainerRuntime,
    container_id: &ContainerId,
    workspace_dir: &str,
    remote_url: &str,
    target_branch: &str,
) -> Result<DiffScanReport> {
    validate_branch_name(target_branch)?;

    // Capture diff for risk audit before pushing.
    let diff_out = runtime.exec(
        container_id,
        &[
            "git",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "show",
            "--format=",
            "--no-ext-diff",
            "HEAD",
        ],
        Some(workspace_dir),
    )?;
    let report = scan_unified_diff(&diff_out.stdout_lossy());

    // Stream a self-contained git bundle out of the container.
    let bundle_out = runtime.exec(
        container_id,
        &[
            "git",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "bundle",
            "create",
            "-",
            "HEAD",
        ],
        Some(workspace_dir),
    )?;
    if !bundle_out.success() || bundle_out.stdout.is_empty() {
        return Err(IsolationError::RuntimeCommand {
            command: "git bundle create".into(),
            stderr: bundle_out.stderr_lossy().trim().to_owned(),
        });
    }

    push_bundle_via_bare_host_repo(&bundle_out.stdout, remote_url, target_branch)?;
    Ok(report)
}

/// Verifies `bundle_bytes` and pushes its `HEAD` to `remote_url` (`target_branch`)
/// from an ephemeral `--bare` temp repository on the host (zero checkout, zero hooks).
pub fn push_bundle_via_bare_host_repo(
    bundle_bytes: &[u8],
    remote_url: &str,
    target_branch: &str,
) -> Result<()> {
    validate_branch_name(target_branch)?;
    let trimmed_remote = remote_url.trim();
    if trimmed_remote.is_empty() || trimmed_remote.starts_with('-') {
        return Err(IsolationError::PolicyViolation(
            "invalid remote URL for host-proxied push".into(),
        ));
    }

    let sid = crate::policy::generate_session_id();
    let scratch = std::env::temp_dir().join(format!("korupsi-bare-push-{sid}"));
    let bare_dir = scratch.join("repo.git");
    let bundle_path = scratch.join("egress.bundle");
    fs::create_dir_all(&bare_dir)?;
    struct TempGuard(std::path::PathBuf);
    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _guard = TempGuard(scratch);

    fs::write(&bundle_path, bundle_bytes)?;

    run_safe_host_git(&bare_dir, &["init", "--bare"])?;
    run_safe_host_git(
        &bare_dir,
        &["bundle", "verify", &bundle_path.to_string_lossy()],
    )?;
    let refspec = format!("HEAD:refs/heads/{target_branch}");
    run_safe_host_git(
        &bare_dir,
        &["fetch", &bundle_path.to_string_lossy(), &refspec],
    )?;
    let push_spec = format!("refs/heads/{target_branch}:refs/heads/{target_branch}");
    run_safe_host_git(&bare_dir, &["push", "--", trimmed_remote, &push_spec])?;
    Ok(())
}

/// Validates `patch_text` with [`validate_patch_for_host_apply`] and applies it
/// to `host_repo_dir` using `git -c core.hooksPath=/dev/null apply`.
pub fn safe_apply_patch_to_host(
    host_repo_dir: &Path,
    patch_text: &str,
    allow_critical_files: bool,
) -> Result<DiffScanReport> {
    let report = validate_patch_for_host_apply(patch_text, allow_critical_files)?;

    // Dry-run `--check` before modifying host working tree.
    run_safe_host_git_stdin(host_repo_dir, &["apply", "--check"], patch_text.as_bytes())?;
    run_safe_host_git_stdin(host_repo_dir, &["apply"], patch_text.as_bytes())?;
    Ok(report)
}

fn validate_branch_name(branch: &str) -> Result<()> {
    let b = branch.trim();
    if b.is_empty()
        || b.starts_with('-')
        || b.contains("..")
        || b.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(IsolationError::PolicyViolation(format!(
            "invalid target branch name `{branch}`"
        )));
    }
    Ok(())
}

fn run_safe_host_git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
        ])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    if !out.status.success() {
        return Err(IsolationError::RuntimeCommand {
            command: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_safe_host_git_stdin(dir: &Path, args: &[&str], stdin_bytes: &[u8]) -> Result<()> {
    let mut child = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.symlinks=false",
        ])
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(stdin_bytes)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(IsolationError::RuntimeCommand {
            command: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_proxied_bundle_push_delivers_commit_to_bare_remote_without_checkout() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("korupsi-egress-push-{nanos}"));
        let src_repo = root.join("src");
        let remote_bare = root.join("remote.git");
        fs::create_dir_all(&src_repo).unwrap();
        fs::create_dir_all(&remote_bare).unwrap();

        run_safe_host_git(&remote_bare, &["init", "--bare"]).unwrap();
        run_safe_host_git(&src_repo, &["init"]).unwrap();
        run_safe_host_git(&src_repo, &["config", "user.email", "test@korupsi.dev"]).unwrap();
        run_safe_host_git(&src_repo, &["config", "user.name", "Test"]).unwrap();
        fs::write(src_repo.join("solution.rs"), "pub fn solve() -> i32 { 42 }\n").unwrap();
        run_safe_host_git(&src_repo, &["add", "solution.rs"]).unwrap();
        run_safe_host_git(&src_repo, &["commit", "-m", "solve interview task"]).unwrap();

        // Create bundle (simulating container stdout)
        let bundle_file = root.join("out.bundle");
        run_safe_host_git(
            &src_repo,
            &["bundle", "create", &bundle_file.to_string_lossy(), "HEAD"],
        )
        .unwrap();
        let bundle_bytes = fs::read(&bundle_file).unwrap();

        push_bundle_via_bare_host_repo(
            &bundle_bytes,
            &remote_bare.to_string_lossy(),
            "submission",
        )
        .unwrap();

        let log = run_safe_host_git(&remote_bare, &["log", "submission", "--oneline"]).unwrap();
        assert!(log.contains("solve interview task"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_apply_patch_applies_clean_diff_and_rejects_symlink_traversal() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("korupsi-apply-host-{nanos}"));
        fs::create_dir_all(&repo).unwrap();
        run_safe_host_git(&repo, &["init"]).unwrap();
        fs::write(repo.join("a.txt"), "hello\n").unwrap();

        let clean_patch = "\
diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1 +1,2 @@
 hello
+world
";
        let report = safe_apply_patch_to_host(&repo, clean_patch, false).unwrap();
        assert!(!report.has_critical);
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "hello\nworld\n");

        let evil_symlink_patch = "\
diff --git a/evil_link b/evil_link
new file mode 120000
--- /dev/null
+++ b/evil_link
@@ -0,0 +1 @@
+../../etc/passwd
";
        assert!(safe_apply_patch_to_host(&repo, evil_symlink_patch, true).is_err());
        assert!(!repo.join("evil_link").exists());

        let _ = fs::remove_dir_all(&repo);
    }
}
