// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The local files of `reyin flow`: a flow or a trigger payload read with a hard bound, and
//! an export written to a new file.
//!
//! Kept apart from `flow.rs` so that module can promise it creates no file at all (a scan
//! test checks it): the only place the flow commands touch the file system is here, and the
//! only file they ever create is the one `export -o` names.
//!
//! * A file is opened without following a link and without blocking (`O_NOFOLLOW`,
//!   `O_NONBLOCK`), then checked on the descriptor itself: a regular file, and no larger than
//!   the bound. The bound is applied again while reading, so a file that grows after the check
//!   is still cut off. The caller reads before it connects, so a file over the bound never
//!   reaches the daemon.
//! * An export is created with `O_EXCL` and owner-only permissions: it never replaces a file
//!   and never writes through a link.

use std::io::Read as _;
use std::path::Path;

use crate::parse::usage;
use crate::safe;

/// The largest flow file the CLI reads: the flow format's own limit (32 KiB).
pub(crate) const MAX_FLOW_BYTES: u64 = 32 * 1024;

/// The largest trigger payload file the CLI reads: the daemon's limit (16 KiB).
pub(crate) const MAX_PAYLOAD_BYTES: u64 = 16 * 1024;

/// Read `path` as UTF-8 text of at most `max` bytes. `what` names the file in messages.
pub(crate) fn read_text(path: &Path, what: &str, max: u64) -> Result<String, reyin::Error> {
    let shown = safe::text(&path.display().to_string());
    let cannot = || usage(format!("cannot read the {what} {shown}"));
    let too_big = || {
        usage(format!(
            "the {what} {shown} is larger than {} KiB; nothing was sent",
            max / 1024
        ))
    };
    let file: std::fs::File = {
        use rustix::fs::{Mode, OFlags, open};
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| cannot())?
        .into()
    };
    let opened = file.metadata().map_err(|_| cannot())?;
    if !opened.is_file() {
        return Err(usage(format!(
            "the {what} {shown} is not a regular file (links, devices and pipes are refused)"
        )));
    }
    if opened.len() > max {
        return Err(too_big());
    }
    // The bound holds while reading too: a file that grows after the check is cut off.
    let bytes = read_capped(file, max)
        .map_err(|_| cannot())?
        .ok_or_else(too_big)?;
    String::from_utf8(bytes).map_err(|_| usage(format!("the {what} {shown} is not UTF-8 text")))
}

/// Read at most `max` bytes from `reader`: `None` when it holds more. Never reads more than
/// `max + 1` bytes, however much the reader would yield.
fn read_capped(reader: impl std::io::Read, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader.take(max + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max).then_some(bytes))
}

/// Create the file `path` with `bytes`, owner-only, failing when it already exists.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<(), reyin::Error> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let shown = safe::text(&path.display().to_string());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                usage(format!(
                    "{shown} already exists; the export never replaces a file"
                ))
            } else {
                usage(format!("cannot create {shown}"))
            }
        })?;
    if file.write_all(bytes).and_then(|()| file.flush()).is_err() {
        // No half-written export is left behind (the file is ours: it was just created).
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(usage(format!("cannot write {shown}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_file_over_the_bound_is_refused_and_one_at_the_bound_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.json");
        std::fs::write(&path, "x".repeat(32 * 1024)).unwrap();
        assert_eq!(
            read_text(&path, "flow file", MAX_FLOW_BYTES).unwrap().len(),
            32 * 1024
        );
        std::fs::write(&path, "x".repeat(32 * 1024 + 1)).unwrap();
        let message = read_text(&path, "flow file", MAX_FLOW_BYTES)
            .unwrap_err()
            .message;
        assert!(message.contains("nothing was sent"), "{message}");
    }

    #[test]
    fn links_pipes_directories_and_missing_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.json");
        std::fs::write(&real, "{}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(read_text(&link, "flow file", MAX_FLOW_BYTES).is_err());
        assert!(read_text(dir.path(), "flow file", MAX_FLOW_BYTES).is_err());
        assert!(read_text(&dir.path().join("none"), "flow file", MAX_FLOW_BYTES).is_err());
        assert_eq!(read_text(&real, "flow file", MAX_FLOW_BYTES).unwrap(), "{}");
    }

    /// A file that grows while it is read is cut off at the bound: the reader is asked for
    /// no more than `max + 1` bytes, however much it would yield.
    #[test]
    fn a_reader_that_yields_more_is_never_read_past_the_bound() {
        struct Counting(
            std::io::Take<std::io::Repeat>,
            std::rc::Rc<std::cell::Cell<u64>>,
        );
        impl std::io::Read for Counting {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(buf)?;
                self.1.set(self.1.get() + n as u64);
                Ok(n)
            }
        }
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let reader = Counting(
            std::io::Read::take(std::io::repeat(b'x'), 1 << 20),
            count.clone(),
        );
        assert!(read_capped(reader, 1000).unwrap().is_none());
        assert_eq!(count.get(), 1001, "read past the bound");
        let ok = read_capped(&b"abc"[..], 3).unwrap().unwrap();
        assert_eq!(ok, b"abc");
        assert!(read_capped(&b"abcd"[..], 3).unwrap().is_none());
    }

    #[test]
    fn text_that_is_not_utf8_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.json");
        std::fs::write(&path, [0xff, 0xfe, 0x7b]).unwrap();
        assert!(read_text(&path, "flow file", MAX_FLOW_BYTES).is_err());
    }

    #[test]
    fn an_export_never_replaces_a_file_or_follows_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.json");
        write_new(&path, b"{}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777
        };
        assert_eq!(mode, 0o600);
        assert!(write_new(&path, b"other").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        let target = dir.path().join("target.json");
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(write_new(&link, b"x").is_err());
        assert!(!target.exists(), "the link was followed");
    }
}
