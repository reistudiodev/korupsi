//! Writing buffers to disk: streamed straight from the rope (no full-text
//! `String`), atomically (temp file + rename), on a background worker for
//! auto-save so the main thread never waits on the disk.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;

use ropey::Rope;

use crate::manager::{self, BufferId};

/// Called when a background save finishes: `error` is None on success;
/// `still_dirty` is true if the write failed or edits arrived meanwhile.
pub type SaveDone = Box<dyn FnOnce(Result<(), String>, bool) + Send>;

struct Job {
    id: BufferId,
    version: u64,
    rope: Rope,
    path: PathBuf,
    /// Auto-save style: participates in the in-flight dedupe.
    background: bool,
    done: SaveDone,
}

/// One worker for every save, blocking ones included, so saves land on
/// disk in the order they were requested: an older auto-save snapshot can
/// never overwrite a newer explicit save.
fn worker() -> &'static Sender<Job> {
    static WORKER: OnceLock<Sender<Job>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("korupsi-save".into())
            .spawn(move || {
                for job in rx {
                    let result = write_atomic(&job.path, &job.rope).map_err(|e| e.to_string());
                    let still_dirty = manager::lock_global().finish_save(job.id, job.version, result.is_ok(), job.background);
                    (job.done)(result, still_dirty);
                }
            })
            .expect("spawn save worker");
        tx
    })
}

/// Saves and waits for it (behind any queued auto-saves). Returns whether
/// the buffer is still dirty. Unknown id -> error.
pub fn save_now(id: BufferId, path: &Path) -> Result<bool, String> {
    let (version, rope) = manager::lock_global().begin_save(id, false).ok_or("unknown buffer")?;
    let (tx, rx) = mpsc::channel();
    let done: SaveDone = Box::new(move |result, still_dirty| {
        let _ = tx.send(result.map(|_| still_dirty));
    });
    worker()
        .send(Job { id, version, rope, path: path.to_path_buf(), background: false, done })
        .map_err(|_| "save worker stopped".to_string())?;
    rx.recv().unwrap_or_else(|_| Err("save worker stopped".into()))
}

/// Queues a save and returns immediately. False when nothing was queued
/// (unknown id, or this exact version is already being saved); `done` is
/// then never called.
pub fn save_in_background(id: BufferId, path: PathBuf, done: SaveDone) -> bool {
    let Some((version, rope)) = manager::lock_global().begin_save(id, true) else { return false };
    worker().send(Job { id, version, rope, path, background: true, done }).is_ok()
}

/// Writes `rope` to a temp file next to `path`, then renames it over
/// `path`. Follows a symlink to its target, and keeps the existing file's
/// permissions.
pub fn write_atomic(path: &Path, rope: &Rope) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let tmp = dir.join(format!(
        ".{}.korupsi-save-{}-{}",
        name.to_string_lossy(),
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let result = (|| {
        let mut writer = BufWriter::with_capacity(256 * 1024, File::create(&tmp)?);
        for chunk in rope.chunks() {
            writer.write_all(chunk.as_bytes())?;
        }
        writer.into_inner().map_err(io::IntoInnerError::into_error)?;
        if let Ok(meta) = fs::metadata(&target) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::Duration;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("korupsi-save-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn writes_atomically_and_keeps_permissions() {
        let dir = temp_dir("perm");
        let path = dir.join("script.sh");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();

        let big = "line 🎌\n".repeat(100_000);
        write_atomic(&path, &Rope::from_str(&big)).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), big);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o755);
        // No temp files left behind.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn writes_through_symlink() {
        let dir = temp_dir("link");
        let real = dir.join("real.txt");
        let link = dir.join("link.txt");
        fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        write_atomic(&link, &Rope::from_str("new")).unwrap();

        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "new");
    }

    #[test]
    fn background_save_marks_clean_only_if_unchanged() {
        let dir = temp_dir("bg");
        let path = dir.join("a.txt");
        let id = manager::lock_global().open("abc");
        manager::lock_global().apply_edit(id, 3, 3, "d");

        // Hold the one save worker on another buffer's save, so the edit
        // below surely lands before this save finishes.
        let blocker = manager::lock_global().open("x");
        manager::lock_global().apply_edit(blocker, 1, 1, "y");
        let (release, held) = mpsc::channel::<()>();
        assert!(save_in_background(blocker, dir.join("blocker.txt"), Box::new(move |_, _| {
            let _ = held.recv();
        })));

        // Edit after the snapshot: the save writes "abcd" but must leave
        // the buffer dirty because "abcde" was never written.
        let (tx, rx) = mpsc::channel();
        let queued = save_in_background(id, path.clone(), Box::new(move |r, dirty| tx.send((r, dirty)).unwrap()));
        assert!(queued);
        manager::lock_global().apply_edit(id, 4, 4, "e");
        release.send(()).unwrap();
        let (result, still_dirty) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(result.is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap().len(), 4);
        assert!(still_dirty);
        assert!(manager::lock_global().is_dirty(id));

        // Saving again with no edits in between leaves it clean.
        let (tx, rx) = mpsc::channel();
        assert!(save_in_background(id, path.clone(), Box::new(move |r, dirty| tx.send((r, dirty)).unwrap())));
        let (result, still_dirty) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(result.is_ok() && !still_dirty);
        assert_eq!(fs::read_to_string(&path).unwrap(), "abcde");
        assert!(!manager::lock_global().is_dirty(id));
        manager::lock_global().close(id);
    }

    #[test]
    fn duplicate_background_save_is_not_queued() {
        let dir = temp_dir("dup");
        let id = manager::lock_global().open("x");
        manager::lock_global().apply_edit(id, 1, 1, "y");
        // A second request for the same version is refused while the
        // first is in flight.
        assert!(manager::lock_global().begin_save(id, true).is_some());
        assert!(manager::lock_global().begin_save(id, true).is_none());
        assert!(!save_in_background(id, dir.join("x.txt"), Box::new(|_, _| {})));
        manager::lock_global().close(id);
    }

    #[test]
    fn blocking_save_lands_after_queued_auto_save() {
        let dir = temp_dir("order");
        let path = dir.join("o.txt");
        let big = "x".repeat(8 * 1024 * 1024);
        let id = manager::lock_global().open(&big);
        manager::lock_global().apply_edit(id, 0, 0, "1");
        assert!(save_in_background(id, path.clone(), Box::new(|_, _| {})));
        manager::lock_global().apply_edit(id, 0, 1, "2");
        assert_eq!(save_now(id, &path), Ok(false));
        assert!(fs::read_to_string(&path).unwrap().starts_with('2'));
        manager::lock_global().close(id);
    }

    #[test]
    fn sync_save_reports_errors() {
        let id = manager::lock_global().open("x");
        assert!(save_now(id, Path::new("/nonexistent-dir/x.txt")).is_err());
        assert!(save_now(INVALID, Path::new("/tmp/x")).is_err());
        manager::lock_global().close(id);
    }

    const INVALID: BufferId = crate::manager::INVALID_ID;
}
