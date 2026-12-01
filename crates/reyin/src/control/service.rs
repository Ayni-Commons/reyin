//! The service-user mode, client side (CA-31): the checks that must hold before the client
//! sends one token byte to a daemon that runs as the account `reyin`.
//!
//! * **Explicit.** The control directory comes from `--control-dir` or `REYIN_CONTROL_DIR`
//!   and from nowhere else. Nothing here looks for it, and nothing falls back to the default
//!   mode (or the reverse): a fall back would send the token to a same-user fake.
//! * **Who the service is.** The account `reyin` and the group `reyin-control` are looked up by
//!   name in the system `passwd` and `group` files (never from the environment, never from a
//!   path). An unknown name, a user id or group id of 0, a malformed line or a database file
//!   that is not root-owned and tamper-proof refuses. Only the local files are read: a
//!   directory service (NSS) is not consulted, and an account that exists only there is
//!   refused, because the service account is made by `sysusers.d` on the machine.
//! * **The layout.** The control directory is a real directory (no link) owned by the service
//!   account, of the control group, exactly mode 0750; every ancestor up to `/` is a real
//!   directory owned by root with no group or other write bit (the daemon accepts the service
//!   account as well; the client does not). The socket is a socket (no link) owned by the
//!   service account. The token is a regular file of the same owner and group, exactly mode
//!   0640, at most 1 KiB, read once with the two-stat rule of the default mode.
//! * **The peer.** After `connect`, and before the first byte is written, the server's user id
//!   must be the service account's (it replaces "equals my own user id").
//! * **Errors** are transport-class [`Error`]s that name the check (`control_dir_mode`, ...),
//!   the path and the reason; none holds a token. The daemon's replies stay untrusted input.
//!
//! * **Same-user residual.** The mode is chosen by the environment: a process of the same user
//!   that edits the person's shell profile can unset `REYIN_CONTROL_DIR`, and the command then
//!   runs in the default mode against whatever answers there. No service token is sent (the
//!   default token is the person's own), but the data of that command goes to the same-user
//!   process. This is inside the same-user residual of T142 and is recorded, not closed: the
//!   mode is explicit by decision, never detected.
//!
//! The effect is that a process of the person cannot stand in for the daemon unless it can
//! create files owned by the service account or by root, which it cannot. What the client
//! cannot stop is the other direction: any process of an allowed person can read the
//! group-readable token (T142-S2, documented residual).

use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use reyin_model::Error;

use super::error::transport;
use super::setting::clean_absolute;
use super::token::{self, ControlToken, TokenRule};

/// The name of the service account.
pub const SERVICE_ACCOUNT: &str = "reyin";

/// The name of the control group.
pub const CONTROL_GROUP: &str = "reyin-control";

/// The mode of the control directory, exactly.
const DIR_MODE: u32 = 0o750;

/// The most bytes read from the `passwd` or `group` file.
const MAX_DATABASE_BYTES: u64 = 4 * 1024 * 1024;

/// Where the checks look things up. Production uses [`ServiceEnv::default`]; tests inject.
#[derive(Clone, Debug)]
pub(crate) struct ServiceEnv {
    /// The user database (`/etc/passwd`).
    pub(crate) passwd: PathBuf,
    /// The group database (`/etc/group`).
    pub(crate) group_file: PathBuf,
    /// The user id that counts as "root" for the databases and the directory chain.
    pub(crate) root_uid: u32,
    /// The topmost directory of the ancestor walk, inclusive: `/` in production.
    pub(crate) chain_floor: PathBuf,
}

impl Default for ServiceEnv {
    fn default() -> Self {
        Self {
            passwd: PathBuf::from("/etc/passwd"),
            group_file: PathBuf::from("/etc/group"),
            root_uid: 0,
            chain_floor: PathBuf::from("/"),
        }
    }
}

/// A control directory that passed the checks of CA-31 (everything except the token file,
/// which `ServiceEndpoint::read_token` checks as it reads it, and the peer, which
/// [`ServiceEndpoint::check_peer`] checks after `connect`).
///
/// The result is a snapshot: the layout can change after the check, which is why the peer
/// check after `connect` and the two-stat read of the token exist. It holds no secret.
#[derive(Clone, Debug)]
pub struct ServiceEndpoint {
    dir: PathBuf,
    owner_uid: u32,
    group_gid: u32,
}

/// A check failed: transport class, naming the check.
fn refuse(check: &'static str, path: &Path, why: &str) -> Error {
    transport(format!(
        "service mode refused (check {check}) for {}: {why}",
        path.display()
    ))
}

/// The refusal for a failed look-up of the socket: permission denied (the caller cannot
/// enter the control directory, usually because it is not in the control group in this
/// session) is named as such, not as a missing socket.
pub(crate) fn socket_lookup_refusal(error: &std::io::Error, path: &Path) -> Error {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        refuse(
            "socket_denied",
            path,
            "permission denied; is this account in the control group (a new membership needs a new login)?",
        )
    } else {
        refuse(
            "socket_missing",
            path,
            "there is no control socket; is the daemon running?",
        )
    }
}

impl ServiceEndpoint {
    /// Check the control directory `control_dir` and the socket in it against the real
    /// system databases.
    ///
    /// # Errors
    /// Usage class for a path that is not absolute and clean; transport class naming the
    /// failed check otherwise.
    pub fn check(control_dir: &Path) -> Result<Self, Error> {
        Self::check_with(control_dir, &ServiceEnv::default())
    }

    /// [`ServiceEndpoint::check`] with the databases and the root id given.
    pub(crate) fn check_with(control_dir: &Path, env: &ServiceEnv) -> Result<Self, Error> {
        clean_absolute(control_dir)?;
        let owner_uid = lookup_id(env, &env.passwd, SERVICE_ACCOUNT, "service_account")?;
        let group_gid = lookup_id(env, &env.group_file, CONTROL_GROUP, "control_group")?;

        let meta = std::fs::symlink_metadata(control_dir).map_err(|_| {
            refuse(
                "control_dir_missing",
                control_dir,
                "it cannot be read; is the service installed and running?",
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(refuse("control_dir_link", control_dir, "it is a link"));
        }
        if !meta.is_dir() {
            return Err(refuse(
                "control_dir_kind",
                control_dir,
                "it is not a directory",
            ));
        }
        if meta.uid() != owner_uid {
            return Err(refuse(
                "control_dir_owner",
                control_dir,
                "it is not owned by the service account",
            ));
        }
        if meta.gid() != group_gid {
            return Err(refuse(
                "control_dir_group",
                control_dir,
                "it does not belong to the control group",
            ));
        }
        if meta.mode() & 0o7777 != DIR_MODE {
            return Err(refuse(
                "control_dir_mode",
                control_dir,
                "it is not mode 0750",
            ));
        }
        check_chain(control_dir, env)?;

        let endpoint = Self {
            dir: control_dir.to_path_buf(),
            owner_uid,
            group_gid,
        };
        endpoint.check_socket()?;
        Ok(endpoint)
    }

    /// The socket: not a link, a socket, owned by the service account.
    fn check_socket(&self) -> Result<(), Error> {
        let path = self.socket_path();
        let meta =
            std::fs::symlink_metadata(&path).map_err(|e| socket_lookup_refusal(&e, &path))?;
        if meta.file_type().is_symlink() {
            return Err(refuse("socket_link", &path, "it is a link"));
        }
        if !meta.file_type().is_socket() {
            return Err(refuse("socket_kind", &path, "it is not a socket"));
        }
        if meta.uid() != self.owner_uid {
            return Err(refuse(
                "socket_owner",
                &path,
                "it is not owned by the service account",
            ));
        }
        Ok(())
    }

    /// The control socket, `<control dir>/reyind.sock`.
    #[must_use]
    pub fn socket_path(&self) -> PathBuf {
        self.dir.join("reyind.sock")
    }

    /// The user id of the service account, as the system database gives it.
    #[must_use]
    pub fn owner_uid(&self) -> u32 {
        self.owner_uid
    }

    /// The group id of the control group `reyin-control`, as the system database gives it.
    /// The check already required the control directory to belong to this group; the value is
    /// exposed so a client can hold other directories of the install (the inbox, CA-33) to the
    /// same group.
    #[must_use]
    pub fn group_gid(&self) -> u32 {
        self.group_gid
    }

    /// Read `<control dir>/control.token` once (crate-private: the token never leaves the
    /// library; callers connect through [`ControlClient`](super::ControlClient)): a regular file of the service account and
    /// the control group, exactly mode 0640, at most 1 KiB, no link, the same file before and
    /// after the open.
    ///
    /// # Errors
    /// Transport class naming what is wrong; usage class when the file is missing.
    pub(crate) fn read_token(&self) -> Result<ControlToken, Error> {
        token::read_token_with(
            &self.dir.join("control.token"),
            TokenRule::Service {
                uid: self.owner_uid,
                gid: self.group_gid,
            },
        )
    }

    /// The peer check, after `connect` and before any byte is written: the server's user id
    /// must be the service account's. `None` (the credential cannot be read) refuses.
    ///
    /// # Errors
    /// Transport class when the server is anyone else.
    pub fn check_peer(&self, peer_uid: Option<u32>) -> Result<(), Error> {
        if peer_uid == Some(self.owner_uid) {
            Ok(())
        } else {
            Err(transport(
                "service mode refused (check peer_uid): refusing to send the token, the control socket's server is not run by the service account",
            ))
        }
    }
}

/// Every ancestor of `leaf` up to the floor: a real directory (`lstat`, so a link anywhere in
/// the chain is refused) owned by root with no group or other write bit.
fn check_chain(leaf: &Path, env: &ServiceEnv) -> Result<(), Error> {
    for ancestor in leaf.ancestors().skip(1) {
        if !ancestor.starts_with(&env.chain_floor) {
            break;
        }
        let meta = std::fs::symlink_metadata(ancestor)
            .map_err(|_| refuse("ancestor_unreadable", ancestor, "it cannot be inspected"))?;
        if meta.file_type().is_symlink() {
            return Err(refuse(
                "ancestor_link",
                ancestor,
                "it is a link (name the real path, for example /run/reyin)",
            ));
        }
        if !meta.is_dir() {
            return Err(refuse("ancestor_kind", ancestor, "it is not a directory"));
        }
        if meta.uid() != env.root_uid {
            return Err(refuse(
                "ancestor_owner",
                ancestor,
                "it is not owned by root",
            ));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(refuse(
                "ancestor_writable",
                ancestor,
                "group or others can write to it",
            ));
        }
    }
    Ok(())
}

/// Look `name` up in a `passwd` or `group` style file and return its numeric id.
///
/// The file must be a regular file owned by root with no group or other write bit (checked on
/// the opened file). The first line whose name field is exactly `name` decides; its id must
/// be plain decimal and neither 0 nor `u32::MAX`. A missing name refuses.
fn lookup_id(env: &ServiceEnv, file: &Path, name: &str, check: &'static str) -> Result<u32, Error> {
    use std::io::Read as _;
    let mut handle = std::fs::File::open(file)
        .map_err(|_| refuse(check, file, "the system database cannot be read"))?;
    let meta = handle
        .metadata()
        .map_err(|_| refuse(check, file, "the system database cannot be inspected"))?;
    if !meta.is_file() {
        return Err(refuse(
            check,
            file,
            "the system database is not a regular file",
        ));
    }
    if meta.uid() != env.root_uid || meta.mode() & 0o022 != 0 {
        return Err(refuse(
            check,
            file,
            "the system database is not owned by root or can be written by others",
        ));
    }
    // The directory that holds the database (`/etc`) must be root's too, or another user could
    // swap the file between the open and the next lookup.
    if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        let dir = std::fs::symlink_metadata(parent)
            .map_err(|_| refuse(check, parent, "the database directory cannot be inspected"))?;
        if !dir.is_dir() || dir.uid() != env.root_uid || dir.mode() & 0o022 != 0 {
            return Err(refuse(
                check,
                parent,
                "the directory of the system database is not owned by root or can be written by others",
            ));
        }
    }
    if meta.len() > MAX_DATABASE_BYTES {
        return Err(refuse(
            check,
            file,
            "the system database is larger than 4 MiB",
        ));
    }
    let mut text = String::new();
    (&mut handle)
        .take(MAX_DATABASE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| refuse(check, file, "the system database cannot be read as text"))?;
    for line in text.lines() {
        let mut fields = line.split(':');
        if fields.next() != Some(name) {
            continue;
        }
        // The line of the name decides; a later duplicate never wins over a bad first one.
        return fields
            .nth(1)
            .filter(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|f| f.parse::<u32>().ok())
            .filter(|id| *id != 0 && *id != u32::MAX)
            .ok_or_else(|| {
                refuse(
                    check,
                    file,
                    "the entry has no usable id (it must be a plain decimal other than 0)",
                )
            });
    }
    Err(refuse(
        check,
        file,
        &format!("there is no entry named {name} (is the service installed?)"),
    ))
}
