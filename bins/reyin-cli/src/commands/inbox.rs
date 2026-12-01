// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reyin inbox put FILE`: copy one file into the inbox of the service-user mode (CA-33).
//!
//! The daemon of the service-user mode runs as another account and cannot read the person's
//! files, so a file for it goes through `/var/lib/reyin-inbox`: a directory the control group can
//! write (mode 2770, no sticky bit), owned by the service account. This command is the safe way
//! to put a file there. It is Linux only, like the mode itself, and it never talks to the
//! daemon: it uses the same checked snapshot of the account and group as the other service-mode
//! commands (CA-31) and then works on the directory alone.
//!
//! The directory is writable by every member of the group, and members can rename or delete each
//! other's entries. So the command never makes a named staging file: a name in that directory
//! is not bound to the inode the command made.
//!
//! * **The writer has no name.** It is an unnamed inode (`O_TMPFILE`, mode 0600) made inside the
//!   inbox. Nobody else can see, rename or swap it, and a partial file is never visible or
//!   readable under any name.
//! * **The published entry is the writer's inode.** After the copy, `fsync` and `fchmod` to
//!   exactly 0660 (the umask cannot narrow it), the same inode is linked to a random name with
//!   `linkat` through `/proc/self/fd` (`AT_SYMLINK_FOLLOW`, which needs no privilege; the
//!   `AT_EMPTY_PATH` form does). `linkat` fails when the name exists, so nothing is ever
//!   replaced; a clash retries with a new name, at most eight times.
//! * **Check after the link.** The new name must show the same device and inode as the writer,
//!   one link, our user, the control group, mode 0660 and the copied size. A mismatch means a
//!   member raced the name: the command reports an internal error that names the entry.
//! * **Cleanup removes only what the command owns.** Before the link there is nothing to
//!   remove (closing the descriptor drops the unnamed inode). After the link the command never
//!   deletes anything, not even on a mismatch, because the entry may no longer be ours.
//! * **No fallback to a named staging file.** If the file system or kernel has no `O_TMPFILE`,
//!   or the link is refused (which can mean `/proc` is not mounted, or that a policy forbids
//!   it), the command refuses and names the manual route (`cp`, then `chmod 660`).
//! * **The inbox is bound to the approved service.** The directory must be a directory (a link
//!   in the last part of its path is refused; links in earlier parts are followed and the
//!   ancestors are not checked), owned by the service account, of the control group, exactly
//!   mode 2770 (the rule the daemon applies at start). The account and group come from
//!   `ServiceEndpoint`, which read them from the root-owned system databases; nothing is read
//!   from the environment or asked of the daemon.
//! * **The source** is opened once, without following a link in the last part of its path,
//!   without blocking and without taking a controlling terminal, checked on the descriptor (a
//!   regular file, at most 64 MiB), and read through that descriptor at most `max + 1` bytes.
//!   Changing the source while it is copied is **unsupported**. As a best effort the command
//!   compares the descriptor's size, modification time and change time before and after the
//!   copy and publishes nothing when they differ; a change that leaves them equal is not
//!   detected, and no further work is done to guarantee detection.
//!
//! Nothing prints a secret: the messages hold the entry name, the inbox path and the source path
//! (cleaned), never file contents.

use std::process::ExitCode;

use clap::ArgMatches;

use crate::Global;

/// `reyin inbox ...`.
pub(crate) fn run(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    #[cfg(target_os = "linux")]
    {
        imp::run(global, sub)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (global, sub);
        Err(crate::parse::usage(
            "service mode and the inbox are Linux only; nothing was created",
        ))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs::File;
    use std::io::{self, Read as _};
    use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;

    use clap::ArgMatches;
    use reyin::{Error, ErrorCode};
    use rustix::fs::{
        AtFlags, CWD, FileType, Mode, OFlags, RawMode, Stat, fchmod, fsync, linkat, open, openat,
        statat,
    };
    use rustix::io::Errno;
    use serde_json::json;

    use crate::Global;
    use crate::commands::control::emit;
    use crate::output;
    use crate::parse::{internal, transport, usage};
    use crate::safe;

    /// The inbox of CA-33. A constant: the client does not read the daemon's configuration.
    const INBOX: &str = "/var/lib/reyin-inbox";

    /// The most bytes a put copies: the registry limit of the control API (64 MiB).
    const MAX_BYTES: u64 = 64 * 1024 * 1024;

    /// The most names tried before the command gives up.
    const MAX_NAME_TRIES: usize = 8;

    /// The mode of a published file, exactly.
    const FILE_MODE: u32 = 0o660;

    /// The mode of the inbox, exactly (setgid, group writable, no sticky bit).
    const DIR_MODE: u32 = 0o2770;

    /// What a refusal that has a manual way round tells the person.
    const MANUAL_ROUTE: &str =
        "copy the file into the inbox with `cp`, then run `chmod 660` on the copy";

    /// What the inbox and the new file must look like.
    #[derive(Clone, Debug)]
    pub(super) struct Policy {
        /// The owner of the inbox: the service account.
        pub(super) dir_uid: u32,
        /// The group of the inbox and of every file made in it: the control group.
        pub(super) gid: u32,
        /// The owner a new file must have: the user of this process.
        pub(super) file_uid: u32,
        /// The most bytes copied.
        pub(super) max_bytes: u64,
        /// The most names tried.
        pub(super) max_tries: usize,
    }

    impl Policy {
        /// The rule of the real install, from the checked service snapshot.
        pub(super) fn service(owner_uid: u32, group_gid: u32) -> Self {
            Self {
                dir_uid: owner_uid,
                gid: group_gid,
                file_uid: rustix::process::geteuid().as_raw(),
                max_bytes: MAX_BYTES,
                max_tries: MAX_NAME_TRIES,
            }
        }
    }

    /// A file's identity and permissions, as `fstat` or `fstatat` report them.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Ident {
        pub(super) dev: u64,
        pub(super) ino: u64,
        pub(super) nlink: u64,
        pub(super) uid: u32,
        pub(super) gid: u32,
        /// The permission bits including setuid, setgid and sticky.
        pub(super) mode: u32,
        pub(super) size: u64,
        pub(super) is_file: bool,
        pub(super) is_dir: bool,
    }

    impl Ident {
        fn of(meta: &std::fs::Metadata) -> Self {
            Self {
                dev: meta.dev(),
                ino: meta.ino(),
                nlink: meta.nlink(),
                uid: meta.uid(),
                gid: meta.gid(),
                mode: meta.mode() & 0o7777,
                size: meta.size(),
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
            }
        }

        /// The field types of `Stat` differ between backends and targets; the casts are
        /// lossless on every one (and no-ops on some).
        #[allow(clippy::unnecessary_cast)]
        fn of_stat(stat: &Stat) -> Self {
            let kind = FileType::from_raw_mode(stat.st_mode as RawMode);
            Self {
                dev: stat.st_dev as u64,
                ino: stat.st_ino as u64,
                nlink: stat.st_nlink as u64,
                uid: stat.st_uid as u32,
                gid: stat.st_gid as u32,
                mode: (stat.st_mode as u32) & 0o7777,
                size: stat.st_size as u64,
                is_file: kind.is_file(),
                is_dir: kind.is_dir(),
            }
        }
    }

    /// What a source looked like when it was opened: it must look the same after the copy.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Stamp {
        size: u64,
        mtime: (i64, i64),
        ctime: (i64, i64),
    }

    impl Stamp {
        fn of(meta: &std::fs::Metadata) -> Self {
            Self {
                size: meta.size(),
                mtime: (meta.mtime(), meta.mtime_nsec()),
                ctime: (meta.ctime(), meta.ctime_nsec()),
            }
        }
    }

    /// The places where a test may look at the run, change something around it, or make a step
    /// fail as if the kernel had refused it. The payloads exist for the tests only.
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    pub(super) enum Point<'a> {
        /// Before the unnamed writer is made. A returned error replaces the `openat`.
        OpenWriter,
        /// The writer exists and has no name yet.
        WriterOpened(BorrowedFd<'a>),
        /// Before the copy. A returned error replaces the copy and is a write failure.
        BeforeCopy,
        /// After the copy, before the source is checked again.
        AfterCopy,
        /// Before each `linkat`. A returned error replaces the call.
        Link {
            writer: BorrowedFd<'a>,
            attempt: usize,
        },
        /// The name exists and has not been checked yet.
        Linked(&'a str),
    }

    /// Everything a test needs to steer. The real run uses [`Real`], which changes nothing.
    pub(super) trait Seams {
        /// The random part of the name for `attempt` (the extension is added by the caller).
        fn name(&mut self, _attempt: usize) -> String {
            random_stem()
        }

        /// Called at a [`Point`]; an error is honoured at the points that document it.
        fn point(&mut self, _point: Point<'_>) -> Option<Errno> {
            None
        }

        /// The identity of the new writer as the command should see it.
        fn observe_writer(&mut self, real: Ident) -> Ident {
            real
        }
    }

    /// The real run: no seam does anything.
    pub(super) struct Real;

    impl Seams for Real {}

    /// What a successful put made.
    #[derive(Debug)]
    pub(super) struct Published {
        /// The name of the new entry inside the inbox.
        pub(super) name: String,
        /// The bytes copied.
        pub(super) bytes: u64,
    }

    /// `reyin inbox ...`.
    pub(super) fn run(global: &Global, sub: &ArgMatches) -> Result<ExitCode, Error> {
        match sub.subcommand() {
            Some(("put", args)) => put(global, args),
            _ => Ok(output::usage(global.json, "inbox needs an action")),
        }
    }

    /// `inbox put FILE`: explicit service mode, the checked snapshot, then the publish.
    fn put(global: &Global, args: &ArgMatches) -> Result<ExitCode, Error> {
        let source = args
            .get_one::<PathBuf>("file")
            .ok_or_else(|| usage("a file is required"))?;
        // The mode is explicit (CA-31): nothing is detected and nothing falls back.
        let Some(control_dir) = reyin::control::control_dir_setting(global.control_dir.as_deref())?
        else {
            return Err(usage(
                "inbox put needs the service mode: pass --control-dir or set REYIN_CONTROL_DIR (it is never detected); nothing was created",
            ));
        };
        // Everything about the account, the group and the control directory is the library's.
        let endpoint = reyin::control::ServiceEndpoint::check(&control_dir)?;
        let policy = Policy::service(endpoint.owner_uid(), endpoint.group_gid());
        let done = put_file(Path::new(INBOX), source, &policy, &mut Real)?;
        let value = json!({
            "path": format!("{INBOX}/{}", done.name),
            "name": done.name,
            "bytes": done.bytes,
            "mode": "0660",
        });
        emit(global, value, |value| {
            println!("{}", value["path"].as_str().unwrap_or_default());
        });
        Ok(ExitCode::SUCCESS)
    }

    /// A refusal of the inbox or of how it is made: transport class (exit 5), naming the check.
    fn refuse(check: &str, why: &str) -> Error {
        transport(format!("inbox put refused (check {check}): {why}"))
    }

    /// Copy `source` into the inbox directory `inbox` and return the new entry.
    ///
    /// The order is the safety argument (see the module documentation): source, inbox, unnamed
    /// writer, copy, `fchmod`, `fsync`, link, check. Every error before the link leaves the
    /// directory as it was; after the link nothing is ever removed.
    pub(super) fn put_file(
        inbox: &Path,
        source: &Path,
        policy: &Policy,
        seams: &mut dyn Seams,
    ) -> Result<Published, Error> {
        let shown = safe::text(&source.display().to_string());
        let (source_file, before) = open_source(source, &shown, policy)?;
        let dir = open_inbox(inbox, policy)?;
        let writer = open_writer(&dir, seams)?;
        check_writer(&writer, policy, seams)?;
        let copied = copy_into(&source_file, &writer, policy, seams)?;
        seams.point(Point::AfterCopy);
        let after = source_file
            .metadata()
            .map(|meta| Stamp::of(&meta))
            .map_err(|_| usage(format!("cannot read the file {shown} again")))?;
        if after != before || copied != before.size {
            return Err(usage(format!(
                "the file {shown} changed while copying; nothing was published"
            )));
        }
        // The mode is set on the descriptor, so the umask cannot narrow it. It comes before
        // `fsync` so the durable inode already has the mode the name will show.
        fchmod(&writer, file_mode())
            .and_then(|()| fsync(&writer))
            .map_err(|errno| {
                internal(format!(
                    "cannot finish the copy: {}",
                    io::Error::from(errno)
                ))
            })?;
        let name = link_into(&dir, &writer, extension_of(source), policy, seams)?;
        seams.point(Point::Linked(&name));
        verify(&dir, &writer, &name, copied, policy)?;
        if fsync(&dir).is_err() {
            eprintln!(
                "reyin: warning: the inbox entry {name} was published but the inbox could not be synced; it may not survive a crash"
            );
        }
        Ok(Published {
            name,
            bytes: copied,
        })
    }

    /// 0660 as a [`Mode`].
    fn file_mode() -> Mode {
        Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::WGRP
    }

    /// Open the source once: a link in the last path part is not followed, no blocking, no
    /// controlling terminal, a regular file within the limit.
    fn open_source(path: &Path, shown: &str, policy: &Policy) -> Result<(File, Stamp), Error> {
        let cannot = || usage(format!("cannot read the file {shown}"));
        let file: File = open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| cannot())?
        .into();
        let meta = file.metadata().map_err(|_| cannot())?;
        if !meta.is_file() {
            return Err(usage(format!(
                "the file {shown} is not a regular file (links, devices, pipes and directories are refused)"
            )));
        }
        if meta.len() > policy.max_bytes {
            return Err(too_large(shown, policy));
        }
        Ok((file, Stamp::of(&meta)))
    }

    fn too_large(shown: &str, policy: &Policy) -> Error {
        Error::new(
            ErrorCode::EDocumentTooLarge,
            format!(
                "the file {shown} is larger than {} MiB; nothing was published",
                policy.max_bytes / (1024 * 1024)
            ),
        )
    }

    /// Open the inbox without following a link in its last path part and check it against the
    /// service: a directory of the service account and the control group, exactly mode 2770.
    /// Links in the earlier parts of the path are followed; this does not check every ancestor.
    fn open_inbox(path: &Path, policy: &Policy) -> Result<File, Error> {
        let dir: File = open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|errno| match errno {
            // With `O_NOFOLLOW | O_DIRECTORY` a symbolic link in the last part of the path is
            // reported as `ELOOP` or `ENOTDIR`, depending on the kernel and file system; a plain
            // file is `ENOTDIR`. The two cannot be told apart reliably, so one check names both.
            Errno::LOOP | Errno::NOTDIR => refuse(
                "inbox_kind",
                "the inbox is not a directory, or its last path part is a symbolic link",
            ),
            Errno::NOENT => refuse(
                "inbox_missing",
                "there is no inbox; is the service installed?",
            ),
            Errno::ACCESS | Errno::PERM => refuse(
                "inbox_access",
                "the inbox cannot be opened; are you a member of the group reyin-control?",
            ),
            _ => refuse("inbox_open", "the inbox cannot be opened"),
        })?
        .into();
        let meta = dir
            .metadata()
            .map_err(|_| refuse("inbox_open", "the inbox cannot be inspected"))?;
        check_inbox(&Ident::of(&meta), policy)?;
        Ok(dir)
    }

    /// The rule for the inbox itself, checked on the opened descriptor.
    fn check_inbox(id: &Ident, policy: &Policy) -> Result<(), Error> {
        if !id.is_dir {
            return Err(refuse("inbox_kind", "the inbox is not a directory"));
        }
        if id.uid != policy.dir_uid {
            return Err(refuse(
                "inbox_owner",
                "the inbox is not owned by the service account",
            ));
        }
        if id.gid != policy.gid {
            return Err(refuse(
                "inbox_group",
                "the inbox does not belong to the control group",
            ));
        }
        if id.mode != DIR_MODE {
            return Err(refuse("inbox_mode", "the inbox is not mode 2770"));
        }
        Ok(())
    }

    /// The unnamed writer: an inode inside the inbox that no name points to. No `O_EXCL`, which
    /// would make the inode impossible to link.
    fn open_writer(dir: &File, seams: &mut dyn Seams) -> Result<File, Error> {
        if let Some(errno) = seams.point(Point::OpenWriter) {
            return Err(writer_error(errno));
        }
        let writer: File = openat(
            dir,
            ".",
            OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(writer_error)?
        .into();
        seams.point(Point::WriterOpened(writer.as_fd()));
        Ok(writer)
    }

    fn writer_error(errno: Errno) -> Error {
        match errno {
            Errno::OPNOTSUPP | Errno::ISDIR | Errno::INVAL => refuse(
                "inbox_tmpfile",
                &format!("this kernel or file system cannot make an unnamed file; {MANUAL_ROUTE}"),
            ),
            Errno::ACCESS | Errno::PERM | Errno::ROFS => refuse(
                "inbox_writable",
                "you cannot write to the inbox; are you a member of the group reyin-control?",
            ),
            other => internal(format!(
                "cannot create a file in the inbox: {}",
                io::Error::from(other)
            )),
        }
    }

    /// The new inode must be ours and of the control group (it takes the group from the setgid
    /// inbox): checked before one byte is written.
    fn check_writer(writer: &File, policy: &Policy, seams: &mut dyn Seams) -> Result<(), Error> {
        let meta = writer
            .metadata()
            .map_err(|error| internal(format!("cannot inspect the new file: {error}")))?;
        let seen = seams.observe_writer(Ident::of(&meta));
        if !seen.is_file || seen.uid != policy.file_uid {
            return Err(refuse(
                "inbox_writer_owner",
                "the new file is not a regular file of your user; nothing was written",
            ));
        }
        if seen.gid != policy.gid {
            return Err(refuse(
                "inbox_writer_group",
                "the new file did not take the control group from the inbox; nothing was written",
            ));
        }
        Ok(())
    }

    /// Copy the source into the writer through the two descriptors, reading at most
    /// `max + 1` bytes, so a source that grew after the check is still cut off.
    fn copy_into(
        source: &File,
        writer: &File,
        policy: &Policy,
        seams: &mut dyn Seams,
    ) -> Result<u64, Error> {
        if let Some(errno) = seams.point(Point::BeforeCopy) {
            return Err(internal(format!(
                "cannot write the copy: {}",
                io::Error::from(errno)
            )));
        }
        let mut limited = source.take(policy.max_bytes + 1);
        let mut sink: &File = writer;
        let copied = io::copy(&mut limited, &mut sink)
            .map_err(|error| internal(format!("cannot copy the file: {error}")))?;
        if copied > policy.max_bytes {
            return Err(too_large("being copied", policy));
        }
        Ok(copied)
    }

    /// Link the writer's inode to a random name: `linkat` of `/proc/self/fd/N` with
    /// `AT_SYMLINK_FOLLOW`. A name that exists is a clash (`EEXIST`), never a replace; the
    /// command tries a new name, at most `policy.max_tries` times.
    fn link_into(
        dir: &File,
        writer: &File,
        ext: Option<&str>,
        policy: &Policy,
        seams: &mut dyn Seams,
    ) -> Result<String, Error> {
        let through_proc = format!("/proc/self/fd/{}", writer.as_raw_fd());
        for attempt in 0..policy.max_tries {
            let mut name = seams.name(attempt);
            if let Some(ext) = ext {
                name.push('.');
                name.push_str(ext);
            }
            let outcome = match seams.point(Point::Link {
                writer: writer.as_fd(),
                attempt,
            }) {
                Some(errno) => Err(errno),
                None => linkat(
                    CWD,
                    through_proc.as_str(),
                    dir,
                    name.as_str(),
                    AtFlags::SYMLINK_FOLLOW,
                ),
            };
            match outcome {
                Ok(()) => return Ok(name),
                Err(Errno::EXIST) => {}
                Err(errno) => return Err(link_error(errno)),
            }
        }
        Err(internal(format!(
            "no unused name in the inbox after {} tries; nothing was published",
            policy.max_tries
        )))
    }

    fn link_error(errno: Errno) -> Error {
        match errno {
            // These three can mean that /proc is not mounted, or that the kernel or a security
            // policy refuses the link; the error text is shown so the person can tell.
            Errno::NOENT | Errno::PERM | Errno::ACCESS => refuse(
                "inbox_publish",
                &format!(
                    "the new file could not be linked into the inbox ({}); this can happen when /proc is not mounted or when a policy refuses the link; {MANUAL_ROUTE}",
                    io::Error::from(errno)
                ),
            ),
            other => internal(format!(
                "cannot publish the file in the inbox: {}",
                io::Error::from(other)
            )),
        }
    }

    /// After the link: the name must still be the writer's inode and look as the command made
    /// it. A mismatch is reported and **nothing is removed**: in a group-writable directory the
    /// entry may no longer be ours.
    fn verify(
        dir: &File,
        writer: &File,
        name: &str,
        bytes: u64,
        policy: &Policy,
    ) -> Result<(), Error> {
        let fail = |what: &str| {
            internal(format!(
                "the inbox entry {name} did not verify ({what}); another member of the control group may have changed it. It was left in place and nothing was removed: check it before you use it"
            ))
        };
        let named = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map(|stat| Ident::of_stat(&stat))
            .map_err(|_| fail("it cannot be read back by name"))?;
        let mine = writer
            .metadata()
            .map(|meta| Ident::of(&meta))
            .map_err(|_| fail("the written file cannot be inspected"))?;
        mismatch(&named, &mine, bytes, policy).map_err(fail)
    }

    /// What differs between the entry found by name and what the command made, if anything.
    pub(super) fn mismatch(
        named: &Ident,
        mine: &Ident,
        bytes: u64,
        policy: &Policy,
    ) -> Result<(), &'static str> {
        if !named.is_file {
            Err("it is not a regular file")
        } else if (named.dev, named.ino) != (mine.dev, mine.ino) {
            Err("it is not the file that was written")
        } else if named.nlink != 1 {
            Err("it has another name")
        } else if named.uid != policy.file_uid {
            Err("it has another owner")
        } else if named.gid != policy.gid {
            Err("it has another group")
        } else if named.mode != FILE_MODE {
            Err("it is not mode 0660")
        } else if named.size != bytes {
            Err("it has another size")
        } else {
            Ok(())
        }
    }

    /// A fresh random name: the ULID of `JobId` (the generator `new_idempotency_key` uses),
    /// reduced to letters and digits so it can never hold a path part.
    pub(super) fn random_stem() -> String {
        reyin::JobId::new()
            .to_string()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect()
    }

    /// The extension of the source, kept only when it is 1 to 8 lowercase ASCII letters or
    /// digits (anything else is dropped, never cleaned up into a name).
    pub(super) fn extension_of(source: &Path) -> Option<&str> {
        source
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| {
                (1..=8).contains(&ext.len())
                    && ext
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
    }

    #[cfg(test)]
    mod tests {
        //! These tests need Linux and a file system that has `O_TMPFILE` (ext4, xfs, btrfs, tmpfs
        //! and overlayfs of a recent kernel do). Point `TMPDIR` at one if the default does
        //! not. Run them as an ordinary user: that is the claim being proved, and
        //! `proc_link_works_for_an_ordinary_user` fails loudly under root. The inbox is a
        //! temporary directory of the test user, in the test user's group, mode 2770. Changes by
        //! other members are scripted at seams in the same thread. Because the directory's group is
        //! the user's own, they do not prove that a new file takes a group different from the
        //! user's primary one from the setgid bit; that, and the full service setup, are the
        //! owner's lab check.
        #![allow(clippy::unwrap_used)]

        use std::cell::{Cell, RefCell};
        use std::os::unix::fs::PermissionsExt as _;

        use super::*;

        /// A directory standing in for the inbox, a source file next to it and the policy that
        /// matches the directory.
        struct Fx {
            _base: tempfile::TempDir,
            inbox: PathBuf,
            src: PathBuf,
            policy: Policy,
        }

        impl Fx {
            fn new(content: &[u8]) -> Self {
                let base = tempfile::tempdir().unwrap();
                let inbox = base.path().join("inbox");
                std::fs::create_dir(&inbox).unwrap();
                set_mode(&inbox, DIR_MODE);
                let meta = std::fs::metadata(&inbox).unwrap();
                assert_eq!(
                    meta.mode() & 0o7777,
                    DIR_MODE,
                    "this file system or user cannot hold a mode 2770 directory"
                );
                let src = base.path().join("order.csv");
                std::fs::write(&src, content).unwrap();
                let policy = Policy {
                    dir_uid: meta.uid(),
                    gid: meta.gid(),
                    file_uid: rustix::process::geteuid().as_raw(),
                    max_bytes: MAX_BYTES,
                    max_tries: MAX_NAME_TRIES,
                };
                Self {
                    _base: base,
                    inbox,
                    src,
                    policy,
                }
            }

            fn names(&self) -> Vec<String> {
                names_in(&self.inbox)
            }

            fn put(&self, seams: &mut dyn Seams) -> Result<Published, Error> {
                put_file(&self.inbox, &self.src, &self.policy, seams)
            }

            fn put_with(&self, policy: &Policy, seams: &mut dyn Seams) -> Result<Published, Error> {
                put_file(&self.inbox, &self.src, policy, seams)
            }

            fn path(&self, name: &str) -> PathBuf {
                self.inbox.join(name)
            }
        }

        fn set_mode(path: &Path, mode: u32) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        fn names_in(dir: &Path) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn exit_of(error: &Error) -> u8 {
            output::code_for(&error.code)
        }

        type TestHook<'a> = dyn FnMut(&Point<'_>) -> Option<Errno> + 'a;

        /// A seam script: names to hand out, one callback for the points, and a group id to
        /// show for the writer.
        #[derive(Default)]
        struct Script<'a> {
            names: Vec<String>,
            name_calls: usize,
            writer_gid: Option<u32>,
            on: Option<Box<TestHook<'a>>>,
        }

        impl<'a> Script<'a> {
            fn on(f: impl FnMut(&Point<'_>) -> Option<Errno> + 'a) -> Self {
                Self {
                    on: Some(Box::new(f)),
                    ..Self::default()
                }
            }

            fn names(names: &[&str]) -> Self {
                Self {
                    names: names.iter().map(|n| (*n).to_owned()).collect(),
                    ..Self::default()
                }
            }
        }

        impl Seams for Script<'_> {
            fn name(&mut self, attempt: usize) -> String {
                self.name_calls += 1;
                self.names.get(attempt).cloned().unwrap_or_else(random_stem)
            }

            fn point(&mut self, point: Point<'_>) -> Option<Errno> {
                self.on.as_mut().and_then(|f| f(&point))
            }

            fn observe_writer(&mut self, mut real: Ident) -> Ident {
                if let Some(gid) = self.writer_gid {
                    real.gid = gid;
                }
                real
            }
        }

        /// The process umask is global: the tests that change it take turns and restore it.
        struct Umask {
            old: Mode,
            _turn: std::sync::MutexGuard<'static, ()>,
        }

        impl Umask {
            fn set(mask: u32) -> Self {
                static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let turn = TURN
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Self {
                    old: rustix::process::umask(Mode::from_bits_truncate(mask)),
                    _turn: turn,
                }
            }
        }

        impl Drop for Umask {
            fn drop(&mut self) {
                rustix::process::umask(self.old);
            }
        }

        // ---- the spec ids of CA-33 ------------------------------------------------------

        mod inbox {

            use super::*;

            #[test]
            fn put_mode_0660() {
                for mask in [0o077, 0o022, 0o000] {
                    let fx = Fx::new(b"label,qty\nA,1\n");
                    let _umask = Umask::set(mask);
                    let done = fx.put(&mut Real).unwrap();
                    let meta = std::fs::metadata(fx.path(&done.name)).unwrap();
                    assert_eq!(meta.mode() & 0o7777, 0o660, "umask {mask:03o}");
                    assert_eq!(meta.nlink(), 1);
                    assert_eq!(meta.uid(), fx.policy.file_uid);
                    assert_eq!(meta.gid(), fx.policy.gid);
                    assert_eq!(
                        std::fs::read(fx.path(&done.name)).unwrap(),
                        b"label,qty\nA,1\n"
                    );
                    assert_eq!(done.bytes, 14);
                    assert_eq!(fx.names(), vec![done.name]);
                }
            }

            #[test]
            fn put_never_overwrites() {
                let fx = Fx::new(b"new data");
                // Two clashes, then a free name: the entries that were there stay as they were.
                std::fs::write(fx.path("taken.csv"), b"orig").unwrap();
                let mut script = Script::names(&["taken", "taken", "fresh"]);
                let done = fx.put(&mut script).unwrap();
                assert_eq!(done.name, "fresh.csv");
                assert_eq!(script.name_calls, 3);
                assert_eq!(std::fs::read(fx.path("taken.csv")).unwrap(), b"orig");
                assert_eq!(std::fs::read(fx.path("fresh.csv")).unwrap(), b"new data");

                // Every name clashes: the command gives up after the eighth try, replaces
                // nothing, and leaves the directory as it found it.
                let fx = Fx::new(b"new data");
                let taken: Vec<String> = (0..MAX_NAME_TRIES).map(|n| format!("t{n}")).collect();
                for name in &taken {
                    std::fs::write(fx.path(&format!("{name}.csv")), name).unwrap();
                }
                let before = fx.names();
                let refs: Vec<&str> = taken.iter().map(String::as_str).collect();
                let mut script = Script::names(&refs);
                let error = fx.put(&mut script).unwrap_err();
                assert_eq!(error.code, ErrorCode::EInternal);
                assert!(error.message.contains("after 8 tries"), "{}", error.message);
                assert_eq!(script.name_calls, MAX_NAME_TRIES);
                assert_eq!(fx.names(), before);
                for name in &taken {
                    assert_eq!(
                        std::fs::read(fx.path(&format!("{name}.csv"))).unwrap(),
                        name.as_bytes()
                    );
                }
            }
        }

        // ---- publication: no staging name, same inode -------------------------------------

        #[test]
        fn no_partial_file_is_visible_under_any_name() {
            let fx = Fx::new(&vec![b'x'; 1 << 20]);
            let seen: RefCell<Vec<(&'static str, Vec<String>)>> = RefCell::new(Vec::new());
            let mut script = Script::on(|point| {
                let label = match point {
                    Point::WriterOpened(_) => "writer opened",
                    Point::AfterCopy => "copied",
                    Point::Link { .. } => "before link",
                    _ => return None,
                };
                seen.borrow_mut().push((label, names_in(&fx.inbox)));
                None
            });
            let done = fx.put(&mut script).unwrap();
            drop(script);
            let seen = seen.into_inner();
            assert_eq!(seen.len(), 3, "{seen:?}");
            for (label, names) in &seen {
                assert!(names.is_empty(), "an entry was visible {label}: {names:?}");
            }
            assert_eq!(fx.names(), vec![done.name]);
        }

        #[test]
        fn the_published_entry_is_the_writers_inode_under_scripted_changes() {
            let fx = Fx::new(b"payload");
            let writer_id: Cell<Option<(u64, u64)>> = Cell::new(None);
            let mut script = Script::on(|point| {
                if let Point::Link { writer, .. } = point {
                    let id = Ident::of_stat(&rustix::fs::fstat(writer).unwrap());
                    writer_id.set(Some((id.dev, id.ino)));
                    // A script, run in the same thread at the seam, stands in for other
                    // members: it creates, renames and replaces entries while the writer waits.
                    // It is not a test of true parallel changes.
                    std::fs::write(fx.path("a.csv"), b"a").unwrap();
                    std::fs::rename(fx.path("a.csv"), fx.path("b.csv")).unwrap();
                    std::fs::write(fx.path("c.csv"), b"c").unwrap();
                    std::fs::rename(fx.path("c.csv"), fx.path("b.csv")).unwrap();
                    std::fs::write(fx.path(".reyin-put-guess.part"), b"guess").unwrap();
                }
                None
            });
            let done = fx.put(&mut script).unwrap();
            drop(script);
            let meta = std::fs::metadata(fx.path(&done.name)).unwrap();
            assert_eq!(Some((meta.dev(), meta.ino())), writer_id.get());
            assert_eq!(std::fs::read(fx.path(&done.name)).unwrap(), b"payload");
            // The other members' entries are exactly what they made.
            assert_eq!(std::fs::read(fx.path("b.csv")).unwrap(), b"c");
            assert_eq!(
                std::fs::read(fx.path(".reyin-put-guess.part")).unwrap(),
                b"guess"
            );
        }

        #[test]
        fn a_swapped_name_after_the_link_is_reported_and_nothing_is_deleted() {
            let fx = Fx::new(b"payload");
            let mut script = Script::on(|point| {
                if let Point::Linked(name) = point {
                    std::fs::remove_file(fx.path(name)).unwrap();
                    std::fs::write(fx.path(name), b"other").unwrap();
                }
                None
            });
            let error = fx.put(&mut script).unwrap_err();
            drop(script);
            assert_eq!(error.code, ErrorCode::EInternal);
            let names = fx.names();
            assert_eq!(names.len(), 1, "{names:?}");
            assert!(error.message.contains(&names[0]), "{}", error.message);
            assert!(
                error.message.contains("nothing was removed"),
                "{}",
                error.message
            );
            assert_eq!(std::fs::read(fx.path(&names[0])).unwrap(), b"other");

            // Another name for the same file (a hard link made by a member) is a mismatch too.
            let fx = Fx::new(b"payload");
            let mut script = Script::on(|point| {
                if let Point::Linked(name) = point {
                    std::fs::hard_link(fx.path(name), fx.path("alias.csv")).unwrap();
                }
                None
            });
            let error = fx.put(&mut script).unwrap_err();
            drop(script);
            assert!(error.message.contains("another name"), "{}", error.message);
            assert_eq!(fx.names().len(), 2);
        }

        #[test]
        fn the_check_after_the_link_names_what_differs() {
            let policy = Policy::service(10, 20);
            let mine = Ident {
                dev: 1,
                ino: 2,
                nlink: 1,
                uid: policy.file_uid,
                gid: 20,
                mode: FILE_MODE,
                size: 5,
                is_file: true,
                is_dir: false,
            };
            assert_eq!(mismatch(&mine, &mine, 5, &policy), Ok(()));
            let cases: [(Ident, &str); 7] = [
                (
                    Ident {
                        is_file: false,
                        is_dir: true,
                        ..mine
                    },
                    "not a regular file",
                ),
                (Ident { ino: 3, ..mine }, "not the file that was written"),
                (Ident { nlink: 2, ..mine }, "another name"),
                (
                    Ident {
                        uid: policy.file_uid + 1,
                        ..mine
                    },
                    "another owner",
                ),
                (Ident { gid: 21, ..mine }, "another group"),
                (
                    Ident {
                        mode: 0o600,
                        ..mine
                    },
                    "not mode 0660",
                ),
                (Ident { size: 6, ..mine }, "another size"),
            ];
            for (named, why) in cases {
                let found = mismatch(&named, &mine, 5, &policy).unwrap_err();
                assert!(found.contains(why), "{found} for {why}");
            }
        }

        // ---- cleanup: a handled failure leaves the directory as it was -------------------

        #[test]
        fn after_every_handled_failure_the_directory_is_unchanged() {
            fn append(path: &Path, bytes: &[u8]) {
                use std::io::Write as _;
                let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
                file.write_all(bytes).unwrap();
            }

            // Each case runs one failing put on a fresh inbox that already holds an entry.
            // None of the closures captures anything, so they are plain function pointers.
            type Case = (&'static str, fn(&Fx) -> Error);
            let cases: Vec<Case> = vec![
                ("write error", |fx: &Fx| {
                    let mut s = Script::on(|p| matches!(p, Point::BeforeCopy).then_some(Errno::IO));
                    fx.put(&mut s).unwrap_err()
                }),
                (
                    "the source grows past the limit while it is read",
                    |fx: &Fx| {
                        let policy = Policy {
                            max_bytes: 7,
                            ..fx.policy.clone()
                        };
                        let mut s = Script::on(|p| {
                            if matches!(p, Point::BeforeCopy) {
                                append(&fx.src, b"more");
                            }
                            None
                        });
                        fx.put_with(&policy, &mut s).unwrap_err()
                    },
                ),
                ("the source is over the limit", |fx: &Fx| {
                    let policy = Policy {
                        max_bytes: 3,
                        ..fx.policy.clone()
                    };
                    fx.put_with(&policy, &mut Real).unwrap_err()
                }),
                ("the source changes during the copy", |fx: &Fx| {
                    let mut s = Script::on(|p| {
                        if matches!(p, Point::AfterCopy) {
                            append(&fx.src, b"!");
                        }
                        None
                    });
                    fx.put(&mut s).unwrap_err()
                }),
                ("the writer has another group", |fx: &Fx| {
                    let mut s = Script {
                        writer_gid: Some(fx.policy.gid + 1),
                        ..Script::default()
                    };
                    fx.put(&mut s).unwrap_err()
                }),
                ("the link is refused", |fx: &Fx| {
                    let mut s =
                        Script::on(|p| matches!(p, Point::Link { .. }).then_some(Errno::PERM));
                    fx.put(&mut s).unwrap_err()
                }),
                ("the kernel reports an I/O error on the link", |fx: &Fx| {
                    let mut s =
                        Script::on(|p| matches!(p, Point::Link { .. }).then_some(Errno::IO));
                    fx.put(&mut s).unwrap_err()
                }),
            ];
            for (what, run) in cases {
                let fx = Fx::new(b"payload");
                std::fs::write(fx.path("keep.csv"), b"keep").unwrap();
                let before = fx.names();
                let error = run(&fx);
                assert_eq!(fx.names(), before, "{what}: {}", error.message);
                assert_eq!(
                    std::fs::read(fx.path("keep.csv")).unwrap(),
                    b"keep",
                    "{what}"
                );
            }
        }

        // ---- the capability facts the design relies on -----------------------------------

        /// The design assumes that an ordinary user can link an unnamed file of their own into a
        /// directory through `/proc/self/fd` with `AT_SYMLINK_FOLLOW`. This proves it on the
        /// test host and fails loudly when it does not hold: there is no skip path.
        #[test]
        fn proc_link_works_for_an_ordinary_user() {
            assert_ne!(
                rustix::process::geteuid().as_raw(),
                0,
                "run this test as an ordinary user: it proves that no privilege is needed"
            );
            let fx = Fx::new(b"x");
            let dir = File::open(&fx.inbox).unwrap();
            let writer: File = openat(
                &dir,
                ".",
                OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .expect(
                "this host has no O_TMPFILE for the test directory: `inbox put` cannot work here",
            )
            .into();
            io::Write::write_all(&mut &writer, b"data").unwrap();
            linkat(
                CWD,
                format!("/proc/self/fd/{}", writer.as_raw_fd()).as_str(),
                &dir,
                "linked",
                AtFlags::SYMLINK_FOLLOW,
            )
            .expect("linkat through /proc/self/fd with AT_SYMLINK_FOLLOW failed for an ordinary user: the assumption of `inbox put` does not hold on this host");
            assert_eq!(std::fs::read(fx.path("linked")).unwrap(), b"data");
            assert_eq!(std::fs::metadata(fx.path("linked")).unwrap().nlink(), 1);
            // A second link of the same name is an `EEXIST`, never a replace.
            let again = linkat(
                CWD,
                format!("/proc/self/fd/{}", writer.as_raw_fd()).as_str(),
                &dir,
                "linked",
                AtFlags::SYMLINK_FOLLOW,
            );
            assert_eq!(again, Err(Errno::EXIST));
        }

        // ---- refusals ------------------------------------------------------------------

        #[test]
        fn sources_that_are_not_plain_files_are_refused_and_nothing_is_written() {
            let fx = Fx::new(b"payload");
            let base = fx.src.parent().unwrap().to_owned();
            let link = base.join("link.csv");
            std::os::unix::fs::symlink(&fx.src, &link).unwrap();
            let fifo = base.join("pipe.csv");
            rustix::fs::mknodat(
                CWD,
                fifo.as_path(),
                FileType::Fifo,
                Mode::RUSR | Mode::WUSR,
                0,
            )
            .unwrap();
            let sources = [
                (link, "symbolic link"),
                (fifo, "named pipe"),
                (base.clone(), "directory"),
                (PathBuf::from("/dev/null"), "device"),
                (base.join("missing.csv"), "missing file"),
            ];
            for (path, what) in sources {
                let error = put_file(&fx.inbox, &path, &fx.policy, &mut Real).unwrap_err();
                assert_eq!(exit_of(&error), 1, "{what}: {}", error.message);
                assert!(fx.names().is_empty(), "{what}");
            }
            // An oversize source is refused before a writer exists.
            let policy = Policy {
                max_bytes: 3,
                ..fx.policy.clone()
            };
            let error = fx.put_with(&policy, &mut Real).unwrap_err();
            assert_eq!(error.code, ErrorCode::EDocumentTooLarge);
            assert_eq!(exit_of(&error), 1);
            assert!(error.message.contains("nothing was published"));
            assert!(fx.names().is_empty());
        }

        #[test]
        fn an_inbox_that_is_not_the_services_is_refused_before_any_write() {
            let refused = |fx: &Fx, inbox: &Path, policy: &Policy, check: &str| {
                let error = put_file(inbox, &fx.src, policy, &mut Real).unwrap_err();
                assert_eq!(exit_of(&error), 5, "{check}: {}", error.message);
                assert!(
                    error.message.contains(&format!("(check {check}")),
                    "{check}: {}",
                    error.message
                );
                assert!(fx.names().is_empty(), "{check}");
            };
            let fx = Fx::new(b"payload");
            // Another owner and another group than the service's.
            let policy = Policy {
                dir_uid: fx.policy.dir_uid + 1,
                ..fx.policy.clone()
            };
            refused(&fx, &fx.inbox, &policy, "inbox_owner");
            // The control group of the service is not the directory's group (CA-33 binding).
            let policy = Policy {
                gid: fx.policy.gid + 1,
                ..fx.policy.clone()
            };
            refused(&fx, &fx.inbox, &policy, "inbox_group");
            // Any other mode than exactly 2770: no setgid bit, others can use it, a sticky bit.
            for mode in [0o770, 0o2775, 0o2777, 0o3770, 0o2750, 0o2700] {
                set_mode(&fx.inbox, mode);
                refused(&fx, &fx.inbox, &fx.policy, "inbox_mode");
            }
            set_mode(&fx.inbox, DIR_MODE);
            // A link to a good inbox, a file, and no directory at all.
            let base = fx.src.parent().unwrap();
            let link = base.join("inbox-link");
            std::os::unix::fs::symlink(&fx.inbox, &link).unwrap();
            let error = put_file(&link, &fx.src, &fx.policy, &mut Real).unwrap_err();
            assert_eq!(exit_of(&error), 5, "{}", error.message);
            // A link in the last part of the path: `ELOOP` and `ENOTDIR` share one check.
            assert!(
                error.message.contains("(check inbox_kind)"),
                "{}",
                error.message
            );
            let error = put_file(&fx.src, &fx.src, &fx.policy, &mut Real).unwrap_err();
            assert!(
                error.message.contains("(check inbox_kind"),
                "{}",
                error.message
            );
            let error = put_file(&base.join("none"), &fx.src, &fx.policy, &mut Real).unwrap_err();
            assert!(
                error.message.contains("(check inbox_missing"),
                "{}",
                error.message
            );
            assert!(fx.names().is_empty());
        }

        #[test]
        fn without_o_tmpfile_or_proc_the_command_refuses_and_names_the_manual_route() {
            let fx = Fx::new(b"payload");
            for errno in [Errno::OPNOTSUPP, Errno::ISDIR, Errno::INVAL] {
                let mut script = Script::on(|p| matches!(p, Point::OpenWriter).then_some(errno));
                let error = fx.put(&mut script).unwrap_err();
                assert_eq!(exit_of(&error), 5, "{}", error.message);
                assert!(
                    error.message.contains("(check inbox_tmpfile"),
                    "{}",
                    error.message
                );
                assert!(error.message.contains("cp"), "{}", error.message);
                assert!(error.message.contains("chmod 660"), "{}", error.message);
                assert!(fx.names().is_empty());
            }
            for errno in [Errno::NOENT, Errno::PERM, Errno::ACCESS] {
                let mut script = Script::on(|p| matches!(p, Point::Link { .. }).then_some(errno));
                let error = fx.put(&mut script).unwrap_err();
                assert_eq!(exit_of(&error), 5, "{}", error.message);
                assert!(
                    error.message.contains("(check inbox_publish"),
                    "{}",
                    error.message
                );
                assert!(error.message.contains("chmod 660"), "{}", error.message);
                assert!(fx.names().is_empty());
            }
            // No named staging file is ever tried instead: nothing was made at any point.
        }

        // ---- names ---------------------------------------------------------------------

        #[test]
        fn names_are_random_letters_and_digits_and_the_extension_is_filtered() {
            let one = random_stem();
            let two = random_stem();
            assert_ne!(one, two);
            assert!(!one.is_empty() && one.chars().all(|c| c.is_ascii_alphanumeric()));
            for (path, want) in [
                ("a/order.csv", Some("csv")),
                ("order.jpeg", Some("jpeg")),
                ("order.7z", Some("7z")),
                ("order.CSV", None),
                ("order.tar.gz", Some("gz")),
                ("order.toolongext", None),
                ("order.", None),
                ("order", None),
                (".hidden", None),
                ("order.c-v", None),
                ("order.cs v", None),
            ] {
                assert_eq!(extension_of(Path::new(path)), want, "{path}");
            }
            let fx = Fx::new(b"payload");
            let done = fx.put(&mut Real).unwrap();
            let (stem, ext) = done.name.split_once('.').unwrap();
            assert_eq!(ext, "csv");
            assert!(!stem.is_empty() && stem.chars().all(|c| c.is_ascii_alphanumeric()));
        }
    }
}
