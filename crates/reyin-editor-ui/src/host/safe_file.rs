//! Small, careful file operations of the pack library host: open a file the person chose,
//! and write a file next to where it will stay.
//!
//! * [`open_plain`] opens for reading without following a link and without waiting on a pipe
//!   (`O_NOFOLLOW | O_NONBLOCK` on Unix), then asks the open descriptor, not the path, whether it is a
//!   plain file. A path swapped for a pipe between a check and the open cannot block the host.
//! * [`write_replacing`] writes a temporary file in the target's own folder (created new, mode 0600,
//!   never through a link), syncs it and renames it over the target. A failed write leaves the target
//!   as it was. A target that exists and is not a plain file (a link, a folder) is refused.
//!
//! Windows reparse points and hard links are not detected by either (the standard library has no
//! portable test): on Windows a plain-file check of the open handle and the exclusive create of the
//! temporary file are the whole defence, and the person chose both paths.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn not_plain() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a plain file")
}

/// Open `path` to read: no link followed, no wait on a pipe, and the open file must be a plain file.
///
/// # Errors
/// The open error, or `InvalidInput` when the open file is not a plain file.
pub(super) fn open_plain(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_plain());
    }
    Ok(file)
}

/// The temporary file of a write: hidden, in `dir`, swept by the pack store when stale.
fn temp_path(dir: &Path, name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()))
}

/// Write `bytes` to `dir/name`: a new temporary file in `dir`, synced, then renamed over the target.
///
/// # Errors
/// Any I/O error, or `InvalidInput` when the target exists and is not a plain file.
pub(super) fn write_replacing(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let target = dir.join(name);
    match std::fs::symlink_metadata(&target) {
        Ok(m) if !m.file_type().is_file() => return Err(not_plain()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let temp = temp_path(dir, name);
    let mut options = OpenOptions::new();
    // `create_new` is O_EXCL: it also refuses a planted link.
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    // The target may have been swapped for a link since the check: a rename replaces the link
    // itself, it never writes through it, so the check is a courtesy and the rename is the guard.
    std::fs::rename(&temp, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_replacing_replaces_whole_and_leaves_no_temp() {
        let dir = tempfile::tempdir().expect("dir");
        write_replacing(dir.path(), "a.json", b"one").expect("first");
        write_replacing(dir.path(), "a.json", b"two").expect("second");
        assert_eq!(
            std::fs::read(dir.path().join("a.json")).expect("read"),
            b"two"
        );
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }

    #[cfg(unix)]
    #[test]
    fn write_replacing_refuses_a_link_and_a_folder_and_keeps_the_link_target() {
        let dir = tempfile::tempdir().expect("dir");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "keep").expect("victim");
        std::os::unix::fs::symlink(&victim, dir.path().join("link.json")).expect("link");
        assert!(write_replacing(dir.path(), "link.json", b"x").is_err());
        assert_eq!(std::fs::read(&victim).expect("read"), b"keep");
        std::fs::create_dir(dir.path().join("sub.json")).expect("folder");
        assert!(write_replacing(dir.path(), "sub.json", b"x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn open_plain_does_not_wait_on_a_pipe_and_refuses_it() {
        let dir = tempfile::tempdir().expect("dir");
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(open_plain(&path).map(|_| ()));
        });
        let answer = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("open returned without a writer on the pipe");
        assert!(answer.is_err(), "a pipe is not a plain file");
    }

    #[cfg(unix)]
    #[test]
    fn open_plain_refuses_a_link() {
        let dir = tempfile::tempdir().expect("dir");
        let real = dir.path().join("real.json");
        std::fs::write(&real, "x").expect("real");
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        assert!(open_plain(&link).is_err());
        assert!(open_plain(&real).is_ok());
    }
}
