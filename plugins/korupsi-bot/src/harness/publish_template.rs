//! Publishes an exported template folder to a Git repository the person can
//! write to: their own GitHub repository (`owner/repo`, through `gh`, which
//! holds their sign-in) or any other Git remote. The template goes in `<folder>/<slug>/` as one commit, on a
//! new branch `korupsi-bot-<slug>-<6 hex>` with a pull request, or straight on the
//! default branch. Files already in that folder under other names stay.
//!
//! The token never reaches Korupsi Bot: `gh` and `git` use the person's own
//! credentials. Nothing runs unless the person presses Publish.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq)]
pub struct PublishTarget {
    /// `owner/repo` on GitHub, or any Git URL or path.
    pub repo: String,
    /// Folder inside the repository ("" for its root).
    pub folder: String,
    /// Commit on the default branch instead of a branch + pull request.
    pub direct: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Published {
    pub branch: String,
    /// The pull request, or the folder on GitHub; `None` for a non-GitHub remote.
    pub url: Option<String>,
    pub pull_request: bool,
}

/// `owner/repo` (a GitHub repository by name) rather than a URL or path.
pub fn is_github_name(repo: &str) -> bool {
    let parts: Vec<&str> = repo.split('/').collect();
    parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
}

/// A folder path made only of plain names.
fn clean_folder(folder: &str) -> Result<String, String> {
    let parts: Vec<&str> = folder.split('/').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == "." || *p == ".." || p.starts_with('.') || p.contains('\\')) {
        return Err(format!("The folder \"{folder}\" isn't a plain path in the repository."));
    }
    Ok(parts.join("/"))
}

fn run(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd.stdin(Stdio::null()).output().map_err(|e| format!("Couldn't run {what}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("failed");
        Err(format!("{what}: {line}"))
    }
}

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).env("GIT_TERMINAL_PROMPT", "0");
    c
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else { continue };
        let to = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir(&p, &to)?;
        } else if meta.is_file() {
            fs::copy(&p, &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn random_hex() -> String {
    let mut b = [0u8; 3];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Whether `gh` is installed and signed in.
pub fn gh_ready() -> Result<(), String> {
    run(Command::new("gh").args(["auth", "status"]), "gh auth status")
        .map(|_| ())
        .map_err(|e| if e.starts_with("Couldn't run") { "GitHub CLI (`gh`) isn't installed. Install it, then run `gh auth login`.".into() } else { format!("Sign in to GitHub first with `gh auth login` ({e}).") })
}

/// Publishes `template` (an exported template folder named `slug`) to `target`.
pub fn publish(template: &Path, slug: &str, label: &str, target: &PublishTarget) -> Result<Published, String> {
    let folder = clean_folder(&target.folder)?;
    let repo = target.repo.trim();
    if repo.is_empty() {
        return Err("Name a repository (owner/repo).".into());
    }
    let github = is_github_name(repo);
    if github {
        gh_ready()?;
    }
    let work: PathBuf = std::env::temp_dir().join(format!("kbot-publish-{slug}-{}", random_hex()));
    let result = (|| {
        if github {
            run(Command::new("gh").args(["repo", "clone", repo]).arg(&work).args(["--", "--depth", "1"]), "gh repo clone")?;
        } else {
            run(Command::new("git").args(["clone", "--depth", "1", repo]).arg(&work).env("GIT_TERMINAL_PROMPT", "0"), "git clone")?;
        }
        let default_branch = run(git(&work).args(["rev-parse", "--abbrev-ref", "HEAD"]), "git rev-parse")?;
        let branch = if target.direct { default_branch.clone() } else { format!("korupsi-bot-{slug}-{}", random_hex()) };
        if !target.direct {
            run(git(&work).args(["checkout", "-b", &branch]), "git checkout")?;
        }
        let rel = if folder.is_empty() { slug.to_string() } else { format!("{folder}/{slug}") };
        copy_dir(template, &work.join(&rel))?;
        run(git(&work).args(["add", "--", &rel]), "git add")?;
        let staged = run(git(&work).args(["status", "--porcelain", "--", &rel]), "git status")?;
        if staged.is_empty() {
            return Err(format!("{repo} already has this exact template in {rel}."));
        }
        let message = format!("Add the {label} template (Korupsi Bot)");
        let mut commit = git(&work);
        // The person's own name when git has one, else Korupsi Bot's.
        if run(git(&work).args(["config", "user.email"]), "git config").is_err() {
            commit.args(["-c", "user.name=Korupsi Bot", "-c", "user.email=korupsi-bot@localhost"]);
        }
        run(commit.args(["commit", "-m", &message]), "git commit")?;
        run(git(&work).args(["push", "-u", "origin", &branch]), "git push")?;
        let (url, pull_request) = if github && !target.direct {
            let body = format!("A Korupsi Bot template: `{rel}/`.\n\nImport it in Korupsi Bot with Import & Share Templates → GitHub URL.");
            let pr = run(
                Command::new("gh").current_dir(&work).args(["pr", "create", "--title", &message, "--body", &body, "--head", &branch, "--base", &default_branch]),
                "gh pr create",
            )?;
            (pr.lines().rfind(|l| l.starts_with("https://github.com/")).map(str::to_string), true)
        } else if github {
            (Some(format!("https://github.com/{repo}/tree/{branch}/{rel}")), false)
        } else {
            (None, false)
        };
        Ok(Published { branch, url, pull_request })
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

/// GitHub's own upload page for the folder, for publishing by hand.
pub fn upload_page(repo: &str, folder: &str) -> Option<String> {
    is_github_name(repo.trim()).then(|| {
        let folder = clean_folder(folder).unwrap_or_default();
        format!("https://github.com/{}/upload/HEAD/{folder}", repo.trim()).trim_end_matches('/').to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kbot-pub-test-{name}-{}-{}", std::process::id(), random_hex()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        run(git(dir).args(args).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t"), "git").unwrap()
    }

    /// A bare remote with one commit on `main`.
    fn remote() -> (PathBuf, PathBuf) {
        let root = temp("remote");
        let bare = root.join("origin.git");
        let seed = root.join("seed");
        run(Command::new("git").args(["init", "--bare", "-b", "main"]).arg(&bare), "git init").unwrap();
        run(Command::new("git").args(["init", "-b", "main"]).arg(&seed), "git init").unwrap();
        fs::write(seed.join("README.md"), "teams").unwrap();
        git_ok(&seed, &["add", "."]);
        git_ok(&seed, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-m", "seed"]);
        git_ok(&seed, &["push", bare.to_str().unwrap(), "main"]);
        (root, bare)
    }

    fn template(root: &Path) -> PathBuf {
        let t = root.join("export/research");
        fs::create_dir_all(t.join("skills/brief")).unwrap();
        fs::write(t.join("team.md"), "---\nversion: 2\n---\n").unwrap();
        fs::write(t.join("skills/brief/SKILL.md"), "# Brief").unwrap();
        t
    }

    #[test]
    fn names_and_folders_are_checked() {
        assert!(is_github_name("acme-labs/agent-teams"));
        assert!(!is_github_name("https://github.com/a/b"));
        assert!(!is_github_name("a/b/c"));
        assert_eq!(clean_folder(" teams/ research ").unwrap(), "teams/research");
        assert!(clean_folder("../etc").is_err());
        assert_eq!(upload_page("a/b", "teams").as_deref(), Some("https://github.com/a/b/upload/HEAD/teams"));
    }

    #[test]
    fn a_template_goes_on_a_new_branch_or_straight_on_main() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let (root, bare) = remote();
        let t = template(&root);
        let spec = bare.to_string_lossy().into_owned();

        let on_branch = publish(&t, "research", "Research", &PublishTarget { repo: spec.clone(), folder: "teams".into(), direct: false }).unwrap();
        assert!(on_branch.branch.starts_with("korupsi-bot-research-"), "{on_branch:?}");
        assert_eq!((on_branch.url, on_branch.pull_request), (None, false));
        let files = git_ok(&bare, &["ls-tree", "-r", "--name-only", &on_branch.branch]);
        assert!(files.contains("teams/research/team.md") && files.contains("teams/research/skills/brief/SKILL.md"), "{files}");
        assert!(!git_ok(&bare, &["ls-tree", "-r", "--name-only", "main"]).contains("teams/"), "main is untouched");

        let direct = publish(&t, "research", "Research", &PublishTarget { repo: spec.clone(), folder: String::new(), direct: true }).unwrap();
        assert_eq!(direct.branch, "main");
        assert!(git_ok(&bare, &["ls-tree", "-r", "--name-only", "main"]).contains("research/team.md"));

        // The same template again changes nothing, and says so.
        let again = publish(&t, "research", "Research", &PublishTarget { repo: spec, folder: String::new(), direct: true });
        assert!(again.unwrap_err().contains("already has this exact template"));
        let _ = fs::remove_dir_all(&root);
    }
}
