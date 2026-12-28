//! Open in ▸: the code editors installed here, and the
//! command that opens a file in one at a line.
//!
//! macOS: an editor is found by its app bundle (/Applications or
//! ~/Applications) and run through the command-line tool inside it, so the
//! line is honored without anything on PATH. Elsewhere: its command on PATH.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// How an editor takes a file and a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    /// `-g file:line` (VS Code and its forks).
    Goto,
    /// `file:line` (Zed, Sublime Text).
    Suffix,
    /// `--line N file` (JetBrains).
    Flag,
    /// `-l N file` (Xcode's `xed`).
    Xed,
}

struct Known {
    name: &'static str,
    /// App bundles (macOS) and the tool inside one, relative to it.
    bundles: &'static [&'static str],
    tool_in_bundle: &'static str,
    /// The command on PATH (Windows and Linux; macOS when no bundle).
    command: &'static str,
    line: Line,
}

const KNOWN: &[Known] = &[
    Known { name: "Visual Studio Code", bundles: &["Visual Studio Code.app"], tool_in_bundle: "Contents/Resources/app/bin/code", command: "code", line: Line::Goto },
    Known { name: "Cursor", bundles: &["Cursor.app"], tool_in_bundle: "Contents/Resources/app/bin/cursor", command: "cursor", line: Line::Goto },
    Known { name: "Windsurf", bundles: &["Windsurf.app"], tool_in_bundle: "Contents/Resources/app/bin/windsurf", command: "windsurf", line: Line::Goto },
    Known { name: "VSCodium", bundles: &["VSCodium.app"], tool_in_bundle: "Contents/Resources/app/bin/codium", command: "codium", line: Line::Goto },
    Known { name: "Zed", bundles: &["Zed.app", "Zed Preview.app"], tool_in_bundle: "Contents/MacOS/cli", command: "zed", line: Line::Suffix },
    Known { name: "Sublime Text", bundles: &["Sublime Text.app"], tool_in_bundle: "Contents/SharedSupport/bin/subl", command: "subl", line: Line::Suffix },
    Known { name: "Xcode", bundles: &["Xcode.app"], tool_in_bundle: "Contents/Developer/usr/bin/xed", command: "", line: Line::Xed },
    Known { name: "IntelliJ IDEA", bundles: &["IntelliJ IDEA.app", "IntelliJ IDEA CE.app", "IntelliJ IDEA Ultimate.app"], tool_in_bundle: "Contents/MacOS/idea", command: "idea", line: Line::Flag },
    Known { name: "RustRover", bundles: &["RustRover.app"], tool_in_bundle: "Contents/MacOS/rustrover", command: "rustrover", line: Line::Flag },
    Known { name: "WebStorm", bundles: &["WebStorm.app"], tool_in_bundle: "Contents/MacOS/webstorm", command: "webstorm", line: Line::Flag },
    Known { name: "PyCharm", bundles: &["PyCharm.app", "PyCharm CE.app", "PyCharm Professional Edition.app"], tool_in_bundle: "Contents/MacOS/pycharm", command: "pycharm", line: Line::Flag },
    Known { name: "GoLand", bundles: &["GoLand.app"], tool_in_bundle: "Contents/MacOS/goland", command: "goland", line: Line::Flag },
];

/// An editor found here: its name and the program that opens files in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub name: &'static str,
    program: PathBuf,
    line: Line,
}

/// The editors installed here, found once (in the menus' order).
pub fn editors() -> &'static [Editor] {
    static FOUND: OnceLock<Vec<Editor>> = OnceLock::new();
    FOUND.get_or_init(|| {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut app_dirs = vec![PathBuf::from("/Applications")];
        app_dirs.extend(home.map(|h| h.join("Applications")));
        let path_dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        find(&app_dirs, &path_dirs, cfg!(target_os = "macos"), |p| p.is_file())
    })
}

/// The editors among `KNOWN` whose program `exists`: in an app bundle under
/// `app_dirs` (macOS), else a command in `path_dirs`.
fn find(app_dirs: &[PathBuf], path_dirs: &[PathBuf], macos: bool, exists: impl Fn(&Path) -> bool) -> Vec<Editor> {
    KNOWN
        .iter()
        .filter_map(|k| {
            let in_bundle = macos
                .then(|| app_dirs.iter().flat_map(|d| k.bundles.iter().map(move |b| d.join(b).join(k.tool_in_bundle))).find(|p| exists(p)))
                .flatten();
            let program = in_bundle.or_else(|| {
                if k.command.is_empty() {
                    return None;
                }
                let names: &[&str] = if cfg!(windows) { &[".cmd", ".exe", ""] } else { &[""] };
                path_dirs.iter().flat_map(|d| names.iter().map(move |ext| d.join(format!("{}{ext}", k.command)))).find(|p| exists(p))
            })?;
            Some(Editor { name: k.name, program, line: k.line })
        })
        .collect()
}

impl Editor {
    /// The program and its arguments opening `file` at `line` (1-based;
    /// none: the file's top, as the editor remembers it).
    pub fn command(&self, file: &Path, line: Option<usize>) -> (PathBuf, Vec<String>) {
        let f = file.to_string_lossy().into_owned();
        let args = match (self.line, line) {
            (_, None) => vec![f],
            (Line::Goto, Some(n)) => vec!["-g".into(), format!("{f}:{n}")],
            (Line::Suffix, Some(n)) => vec![format!("{f}:{n}")],
            (Line::Flag, Some(n)) => vec!["--line".into(), n.to_string(), f],
            (Line::Xed, Some(n)) => vec!["-l".into(), n.to_string(), f],
        };
        (self.program.clone(), args)
    }

    /// Opens `file` (at `line`) in this editor, without waiting.
    pub fn open(&self, file: &Path, line: Option<usize>) -> std::io::Result<()> {
        let (program, args) = self.command(file, line);
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(drop)
    }
}

/// The editor called `name`, if it's here.
pub fn by_name(name: &str) -> Option<&'static Editor> {
    editors().iter().find(|e| e.name == name)
}

/// The menu action opening a file in `name` ("open-in:Zed").
pub const ACTION: &str = "open-in:";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_on_macos_and_commands_elsewhere() {
        let apps = vec![PathBuf::from("/Applications")];
        let path = vec![PathBuf::from("/usr/local/bin")];
        let here = |p: &Path| {
            let p = p.to_string_lossy();
            p == "/Applications/Zed Preview.app/Contents/MacOS/cli" || p == "/usr/local/bin/code" || p == "/usr/local/bin/idea"
        };
        let mac: Vec<&str> = find(&apps, &path, true, here).iter().map(|e| e.name).collect();
        assert_eq!(mac, ["Visual Studio Code", "Zed", "IntelliJ IDEA"], "a bundle, or else the command");
        let zed = find(&apps, &path, true, here).into_iter().find(|e| e.name == "Zed").unwrap();
        assert_eq!(zed.program, PathBuf::from("/Applications/Zed Preview.app/Contents/MacOS/cli"));
        if !cfg!(windows) {
            let linux: Vec<&str> = find(&apps, &path, false, here).iter().map(|e| e.name).collect();
            assert_eq!(linux, ["Visual Studio Code", "IntelliJ IDEA"], "no bundles off macOS");
        }
    }

    #[test]
    fn each_editor_gets_the_line_its_own_way() {
        let ed = |line| Editor { name: "x", program: PathBuf::from("/bin/x"), line };
        let f = Path::new("/w/src/main.rs");
        assert_eq!(ed(Line::Goto).command(f, Some(12)).1, ["-g", "/w/src/main.rs:12"]);
        assert_eq!(ed(Line::Suffix).command(f, Some(12)).1, ["/w/src/main.rs:12"]);
        assert_eq!(ed(Line::Flag).command(f, Some(12)).1, ["--line", "12", "/w/src/main.rs"]);
        assert_eq!(ed(Line::Xed).command(f, Some(12)).1, ["-l", "12", "/w/src/main.rs"]);
        assert_eq!(ed(Line::Goto).command(f, None).1, ["/w/src/main.rs"]);
    }
}
