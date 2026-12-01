//! Channel policy of the control socket (CH-8, CA-25, CA-26, CA-28).
//!
//! Two jobs live here, both Unix-only (the crate refuses a non-Unix build, CH-9):
//!
//! - **Safe creation.** [`bind_control_socket`] checks the socket directory and,
//!   inside the data directory, every directory from the data directory down to the
//!   socket's parent with `lstat`; refuses abstract names; removes an existing socket
//!   file only when it is a socket of the daemon user that no listener answers; and
//!   creates the socket so that no moment exists in which it is reachable with a
//!   mode wider than 0600.
//! - **Peer credentials.** [`check_peer`] and [`admit`] decide, from the credentials
//!   the kernel recorded for a connection, whether it may talk to the daemon: the
//!   peer user id must equal the daemon's effective user id, and credentials that
//!   cannot be read refuse the connection.
//!
//! - **Service-user mode (T142, CA-30).** [`ServiceChannel`], [`bind_service_socket`],
//!   [`check_service_directory`], [`write_service_token`] and [`check_peer_listed`] are the
//!   service-mode counterparts: a 0750 control directory with a named group, a 0660 socket
//!   and a 0640 token that are never wider (nor of another group) at any moment, and a peer
//!   check against an explicit user-id list resolved once at start.
//!
//! # How the creation window is closed (deviation from "umask 0177")
//!
//! A process-wide `umask(0177)` around `bind` would also turn a concurrent
//! `mkdir(.., 0700)` of any other thread into a 0600 directory (unusable), and the
//! daemon is multi-threaded. The socket is therefore created inside a **fresh staging
//! directory made with mode 0700** next to the final path, set to 0600 and then moved
//! into place with one atomic `rename`. The final path never exists with a mode wider
//! than 0600, and the staging directory is unreachable for other users from the
//! moment it exists. No process-global state changes.

use std::fmt;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use tokio::net::{UnixListener, UnixStream};

/// The longest socket path in bytes (`sun_path` less the terminating NUL): 103 on
/// macOS and the BSDs, 107 elsewhere.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub const MAX_SOCKET_PATH: usize = 103;
/// The longest socket path in bytes (`sun_path` less the terminating NUL).
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
pub const MAX_SOCKET_PATH: usize = 107;

/// How long an existing socket gets to answer the liveness probe.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// A typed refusal or failure while creating the control socket.
#[derive(Debug)]
pub enum SocketError {
    /// A directory on the way to the socket is not safe (CA-25).
    UnsafeDirectory {
        /// The directory.
        path: PathBuf,
        /// Why it was refused.
        reason: &'static str,
    },
    /// The socket path itself is unsafe: a symlink, a file of another kind or user.
    UnsafeSocketPath {
        /// The path.
        path: PathBuf,
        /// Why it was refused.
        reason: &'static str,
    },
    /// An abstract-namespace name (leading NUL or `@`) or a path with `..`.
    AbstractName,
    /// The path does not fit in a socket address of this platform.
    PathTooLong {
        /// Bytes in the path.
        len: usize,
        /// The longest accepted path in bytes.
        max: usize,
    },
    /// A live listener already answers on the path.
    InUse(PathBuf),
    /// An operating-system call failed.
    Io {
        /// What was being done.
        context: &'static str,
        /// The error.
        source: io::Error,
    },
}

impl fmt::Display for SocketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsafeDirectory { path, reason } => {
                write!(
                    f,
                    "control socket directory {} refused: {reason}",
                    path.display()
                )
            }
            Self::UnsafeSocketPath { path, reason } => {
                write!(
                    f,
                    "control socket path {} refused: {reason}",
                    path.display()
                )
            }
            Self::AbstractName => {
                write!(
                    f,
                    "control socket path refused: abstract names and `..` are never used"
                )
            }
            Self::PathTooLong { len, max } => {
                write!(
                    f,
                    "control socket path is {len} bytes; this platform allows {max}"
                )
            }
            Self::InUse(path) => {
                write!(
                    f,
                    "control socket {} is in use by another listener",
                    path.display()
                )
            }
            Self::Io { context, source } => write!(f, "control socket {context}: {source}"),
        }
    }
}

impl std::error::Error for SocketError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(context: &'static str) -> impl FnOnce(io::Error) -> SocketError {
    move |source| SocketError::Io { context, source }
}

/// The daemon's effective user id.
pub fn daemon_euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// A connection whose peer credentials the kernel recorded.
pub trait PeerCredentials {
    /// The peer's user id, or an error when the credentials cannot be read.
    fn peer_uid(&self) -> io::Result<u32>;
}

impl PeerCredentials for UnixStream {
    fn peer_uid(&self) -> io::Result<u32> {
        // tokio reads SO_PEERCRED on Linux and LOCAL_PEERCRED / getpeereid on macOS
        // through its own safe API; this crate stays free of unsafe code.
        self.peer_cred().map(|credentials| credentials.uid())
    }
}

/// Why a connection was refused before any byte was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerRefusal {
    /// The credentials could not be read.
    Unreadable,
    /// The peer is another user.
    OtherUser {
        /// The peer's user id (not a secret).
        peer_uid: u32,
    },
}

/// Decide whether a connection may be served: the peer user id must equal
/// `daemon_uid` (CA-26). No group access exists in this package.
pub fn check_peer<S: PeerCredentials + ?Sized>(
    source: &S,
    daemon_uid: u32,
) -> Result<(), PeerRefusal> {
    match source.peer_uid() {
        Ok(uid) if uid == daemon_uid => Ok(()),
        Ok(peer_uid) => Err(PeerRefusal::OtherUser { peer_uid }),
        Err(_) => Err(PeerRefusal::Unreadable),
    }
}

/// The service-mode peer decision (CA-26): the peer user id must equal the daemon's
/// effective user id or be in `allowed`, resolved once at start. The credential carries
/// no supplementary groups, so group membership is the kernel's gate on the 0660 socket,
/// an independent second gate. No process-id or group lookup is made here.
pub fn check_peer_listed<S: PeerCredentials + ?Sized>(
    source: &S,
    daemon_uid: u32,
    allowed: &[u32],
) -> Result<(), PeerRefusal> {
    match source.peer_uid() {
        Ok(uid) if uid == daemon_uid || allowed.contains(&uid) => Ok(()),
        Ok(peer_uid) => Err(PeerRefusal::OtherUser { peer_uid }),
        Err(_) => Err(PeerRefusal::Unreadable),
    }
}

/// Admit a freshly accepted connection or drop it unread. The refusal is logged
/// without any request content (nothing was read).
pub fn admit<S: PeerCredentials>(stream: S, daemon_uid: u32) -> Option<S> {
    admit_listed(stream, daemon_uid, &[])
}

/// [`admit`] with the service-mode list of allowed user ids (empty: the daemon user only).
pub fn admit_listed<S: PeerCredentials>(stream: S, daemon_uid: u32, allowed: &[u32]) -> Option<S> {
    match check_peer_listed(&stream, daemon_uid, allowed) {
        Ok(()) => Some(stream),
        Err(PeerRefusal::Unreadable) => {
            tracing::warn!(
                reason = "peer_credentials_unreadable",
                "control connection refused"
            );
            None
        }
        Err(PeerRefusal::OtherUser { peer_uid }) => {
            tracing::warn!(
                reason = "other_user",
                peer_uid,
                "control connection refused"
            );
            None
        }
    }
}

/// Create the control socket safely and return its listener (CA-25).
///
/// `euid` is the daemon's effective user id ([`daemon_euid`] in production; tests
/// inject another value to exercise the ownership refusals).
#[doc(hidden)]
pub async fn bind_control_socket(
    socket: &Path,
    data_dir: &Path,
    euid: u32,
) -> Result<UnixListener, SocketError> {
    bind_inner(socket, BindMode::User { data_dir, euid }).await
}

/// Create the service-mode control socket (CA-25 with CA-30): 0660, owned by the
/// effective user with the control group, in a 0750 directory that already exists.
///
/// # Errors
/// A [`SocketError`] naming the failed check.
#[doc(hidden)]
pub async fn bind_service_socket(
    socket: &Path,
    channel: &ServiceChannel,
) -> Result<UnixListener, SocketError> {
    bind_inner(socket, BindMode::Service(channel)).await
}

/// Which policy [`bind_inner`] applies.
enum BindMode<'a> {
    User { data_dir: &'a Path, euid: u32 },
    Service(&'a ServiceChannel),
}

async fn bind_inner(socket: &Path, mode: BindMode<'_>) -> Result<UnixListener, SocketError> {
    let euid = match &mode {
        BindMode::User { euid, .. } => *euid,
        BindMode::Service(channel) => channel.euid,
    };
    let bytes = socket.as_os_str().as_bytes();
    if matches!(bytes.first(), None | Some(0 | b'@'))
        || socket
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(SocketError::AbstractName);
    }
    let socket = std::path::absolute(socket).map_err(io_err("resolve path"))?;
    let parent = socket
        .parent()
        .ok_or_else(|| SocketError::UnsafeSocketPath {
            path: socket.clone(),
            reason: "has no parent directory",
        })?;
    if socket.file_name().is_none() {
        return Err(SocketError::UnsafeSocketPath {
            path: socket.clone(),
            reason: "has no file name",
        });
    }

    if socket.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(SocketError::PathTooLong {
            len: socket.as_os_str().len(),
            max: MAX_SOCKET_PATH,
        });
    }

    match &mode {
        BindMode::User { data_dir, .. } => {
            let data_dir =
                std::path::absolute(data_dir).map_err(io_err("resolve data directory"))?;
            create_missing_directories(parent)?;
            check_directories(parent, &data_dir, euid)?;
        }
        // The directory is made by the installer (tmpfiles.d), never by the daemon.
        BindMode::Service(channel) => check_service_directory(parent, channel)?,
    }
    sweep_staging_leftovers(parent, euid);
    check_existing_socket(&socket, euid).await?;

    let staging = Staging::create(parent, euid)?;
    let staged = staging.socket_path();
    if staged.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(SocketError::PathTooLong {
            len: staged.as_os_str().len(),
            max: MAX_SOCKET_PATH,
        });
    }
    let listener = UnixListener::bind(&staged).map_err(io_err("bind"))?;
    // The staging directory is 0700 and ours, so nobody else can reach the socket
    // while its group and mode are set: group first, then the mode (CA-25).
    let (want_mode, want_gid) = match &mode {
        BindMode::User { .. } => (0o600, None),
        BindMode::Service(channel) => {
            std::os::unix::fs::lchown(&staged, Some(euid), Some(channel.gid))
                .map_err(io_err("set control group"))?;
            (0o660, Some(channel.gid))
        }
    };
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(want_mode))
        .map_err(io_err("set socket mode"))?;
    let metadata = std::fs::symlink_metadata(&staged).map_err(io_err("inspect new socket"))?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != euid
        || metadata.mode() & 0o777 != want_mode
        || want_gid.is_some_and(|gid| metadata.gid() != gid)
    {
        return Err(SocketError::UnsafeSocketPath {
            path: staged,
            reason: if want_gid.is_some() {
                "the new socket is not a 0660 socket of the daemon user and the control group"
            } else {
                "the new socket is not a 0600 socket of the daemon user"
            },
        });
    }
    // Look again right before the move: a listener may have appeared meanwhile.
    check_existing_socket(&socket, euid).await?;
    std::fs::rename(&staged, &socket).map_err(io_err("move into place"))?;
    staging.finish();
    Ok(listener)
}

/// What the service-user mode (T142, CA-30) needs to create and serve the control
/// channel. Built once at start by `config::service_plan`; tests inject every field.
#[derive(Clone, Debug)]
pub struct ServiceChannel {
    /// The daemon's effective user id (never 0).
    pub euid: u32,
    /// The control group id the directory, socket and token belong to (never 0).
    pub gid: u32,
    /// The user ids of `allowed_users`, resolved once at start (never 0).
    pub allowed_uids: Vec<u32>,
    /// The user id that counts as "root" for the directory chain: 0 in production.
    pub root_uid: u32,
    /// The topmost directory of the ancestor walk, inclusive: `/` in production.
    pub chain_floor: PathBuf,
}

/// The directory rules of CA-25 and CA-30 for the control directory of the service mode.
///
/// The leaf is a real directory (no link), owned by the effective user, of the control
/// group and exactly mode 0750. Every ancestor up to `chain_floor` is a real directory
/// (checked with `lstat`, so a link anywhere in the chain is refused) owned by root or the
/// effective user, with no group or other write bit (no sticky exemption: `/run` is
/// root-owned and lies outside the data directory).
///
/// # Errors
/// [`SocketError::UnsafeDirectory`] with the reason.
pub fn check_service_directory(leaf: &Path, channel: &ServiceChannel) -> Result<(), SocketError> {
    let metadata = std::fs::symlink_metadata(leaf).map_err(io_err("inspect directory"))?;
    if metadata.file_type().is_symlink() {
        return refuse_directory(leaf, "is a symlink");
    }
    if !metadata.is_dir() {
        return refuse_directory(leaf, "is not a directory");
    }
    if metadata.uid() != channel.euid {
        return refuse_directory(leaf, "is not owned by the daemon user");
    }
    if metadata.gid() != channel.gid {
        return refuse_directory(leaf, "does not belong to the configured control group");
    }
    if metadata.mode() & 0o7777 != 0o750 {
        return refuse_directory(
            leaf,
            "is not mode 0750 (the service-mode control directory)",
        );
    }
    check_service_ancestors(leaf, channel)
}

/// The ancestor rule of [`check_service_directory`], also applied to the inbox: every
/// directory above `leaf` up to `chain_floor` is a real directory (`lstat`, no link) owned
/// by root or the effective user with no group or other write bit.
///
/// # Errors
/// [`SocketError::UnsafeDirectory`] with the reason.
pub fn check_service_ancestors(leaf: &Path, channel: &ServiceChannel) -> Result<(), SocketError> {
    for ancestor in leaf.ancestors().skip(1) {
        if !ancestor.starts_with(&channel.chain_floor) {
            break;
        }
        let metadata = std::fs::symlink_metadata(ancestor).map_err(io_err("inspect ancestor"))?;
        if metadata.file_type().is_symlink() {
            return refuse_directory(ancestor, "is a symlink");
        }
        if !metadata.is_dir() {
            return refuse_directory(ancestor, "is not a directory");
        }
        if metadata.uid() != channel.root_uid && metadata.uid() != channel.euid {
            return refuse_directory(ancestor, "is owned by neither root nor the daemon user");
        }
        if metadata.mode() & 0o022 != 0 {
            return refuse_directory(ancestor, "is writable by group or others");
        }
    }
    Ok(())
}

/// Write the control token for the service mode: 0640, owned by the effective user with
/// the control group, never wider and never of another group, not even briefly (CA-30).
///
/// The file is created `O_EXCL` with mode 0600 in the control directory under a random
/// name, given its group and then its mode while still empty, filled, flushed and moved
/// into place with one atomic `rename`. The token is written only after the group and
/// the mode are final.
///
/// # Errors
/// An I/O error. The message never carries the token.
pub fn write_service_token(path: &Path, token: &str, channel: &ServiceChannel) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("the token path has no directory"))?;
    sweep_token_leftovers(parent, channel.euid);
    for _ in 0..16 {
        let mut random = [0u8; 4];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let name = format!(
            "{TOKEN_STAGING_PREFIX}{:02x}{:02x}{:02x}{:02x}",
            random[0], random[1], random[2], random[3]
        );
        let staged = parent.join(name);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let outcome = (|| -> io::Result<()> {
            std::os::unix::fs::fchown(&file, Some(channel.euid), Some(channel.gid))?;
            file.set_permissions(std::fs::Permissions::from_mode(0o640))?;
            file.write_all(token.as_bytes())?;
            file.sync_all()?;
            let written = file.metadata()?;
            if written.uid() != channel.euid
                || written.gid() != channel.gid
                || written.mode() & 0o7777 != 0o640
                || written.len() != token.len() as u64
            {
                return Err(io::Error::other(
                    "the new token file is not a 0640 file of the daemon user and the control group",
                ));
            }
            std::fs::rename(&staged, path)
        })();
        if outcome.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        return outcome;
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// Remove staged token files a killed start left behind: regular files (no link) named
/// `.token-` plus eight hex digits and owned by the daemon user. Best effort.
fn sweep_token_leftovers(parent: &Path, euid: u32) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(rest) = name
            .to_str()
            .and_then(|name| name.strip_prefix(TOKEN_STAGING_PREFIX))
        else {
            continue;
        };
        if rest.len() != 8 || !rest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        let path = entry.path();
        if let Ok(metadata) = std::fs::symlink_metadata(&path)
            && metadata.file_type().is_file()
            && metadata.uid() == euid
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Staged token files are `.token-` plus eight hex digits.
const TOKEN_STAGING_PREFIX: &str = ".token-";

/// Create a missing socket directory (and parents) with mode 0700.
fn create_missing_directories(parent: &Path) -> Result<(), SocketError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(parent).map_err(io_err("create directory"))
}

/// The directory rules of CA-25.
///
/// Inside the data directory every directory from the data directory down to the
/// socket's parent is checked strictly with `lstat`. A socket outside the data
/// directory gets the strict check on its parent and the relaxed check (owner
/// daemon user or root, no group or world write without the sticky bit) on every
/// ancestor up to the root, following symlinks of system directories such as
/// `/var` on macOS.
fn check_directories(parent: &Path, data_dir: &Path, euid: u32) -> Result<(), SocketError> {
    let inside = parent.starts_with(data_dir);
    let strict_root = if inside { data_dir } else { parent };
    let mut chain = vec![strict_root.to_path_buf()];
    if let Ok(rest) = parent.strip_prefix(strict_root) {
        let mut current = strict_root.to_path_buf();
        for component in rest.components() {
            current.push(component);
            chain.push(current.clone());
        }
    }
    let last = chain.len() - 1;
    for (index, directory) in chain.iter().enumerate() {
        check_strict_directory(directory, euid, index == last)?;
    }
    if !inside {
        // Walk the ancestors of the *real* directory: a symlinked intermediate
        // component must not hide the directories above its target.
        let real = std::fs::canonicalize(strict_root).map_err(io_err("resolve directory"))?;
        let mut ancestor = real.parent();
        while let Some(directory) = ancestor {
            check_relaxed_ancestor(directory, euid)?;
            ancestor = directory.parent();
        }
    }
    Ok(())
}

fn refuse_directory<T>(path: &Path, reason: &'static str) -> Result<T, SocketError> {
    Err(SocketError::UnsafeDirectory {
        path: path.to_path_buf(),
        reason,
    })
}

fn check_strict_directory(path: &Path, euid: u32, leaf: bool) -> Result<(), SocketError> {
    let metadata = std::fs::symlink_metadata(path).map_err(io_err("inspect directory"))?;
    if metadata.file_type().is_symlink() {
        return refuse_directory(path, "is a symlink");
    }
    if !metadata.is_dir() {
        return refuse_directory(path, "is not a directory");
    }
    if metadata.uid() != euid {
        return refuse_directory(path, "is not owned by the daemon user");
    }
    let mode = metadata.mode();
    if leaf {
        if mode & 0o077 != 0 || mode & 0o700 != 0o700 {
            return refuse_directory(path, "is not user-only (mode 0700 required)");
        }
    } else if mode & 0o022 != 0 && mode & 0o1000 == 0 {
        return refuse_directory(
            path,
            "is writable by group or others without the sticky bit",
        );
    }
    Ok(())
}

fn check_relaxed_ancestor(path: &Path, euid: u32) -> Result<(), SocketError> {
    let metadata = std::fs::metadata(path).map_err(io_err("inspect ancestor"))?;
    if !metadata.is_dir() {
        return refuse_directory(path, "is not a directory");
    }
    if metadata.uid() != euid && metadata.uid() != 0 {
        return refuse_directory(path, "is owned by neither the daemon user nor root");
    }
    if metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0 {
        return refuse_directory(
            path,
            "is writable by group or others without the sticky bit",
        );
    }
    Ok(())
}

/// An existing file at the socket path is acceptable only when it is a socket of
/// the daemon user that no listener answers; a later rename replaces it.
async fn check_existing_socket(path: &Path, euid: u32) -> Result<(), SocketError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_err("inspect existing path")(error)),
    };
    let refuse = |reason| {
        Err(SocketError::UnsafeSocketPath {
            path: path.to_path_buf(),
            reason,
        })
    };
    if metadata.file_type().is_symlink() {
        return refuse("is a symlink");
    }
    if !metadata.file_type().is_socket() {
        return refuse("exists and is not a socket");
    }
    if metadata.uid() != euid {
        return refuse("is a socket of another user");
    }
    match tokio::time::timeout(PROBE_TIMEOUT, UnixStream::connect(path)).await {
        // Someone answers, or the probe hung on a full queue: a live listener.
        Ok(Ok(_)) | Err(_) => Err(SocketError::InUse(path.to_path_buf())),
        Ok(Err(error))
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) =>
        {
            Ok(())
        }
        Ok(Err(_)) => refuse("cannot tell whether a listener answers"),
    }
}

/// Staging directories are `.r` plus two hex digits: short, so the staged path is
/// never longer than the final path for a name of 7 bytes or more.
const STAGING_PREFIX: &str = ".r";

/// Remove staging directories a killed start left behind: `.rXX` directories of
/// the daemon user (no symlink) holding nothing but a socket named `s`.
/// Best effort; only the control directory of the daemon is swept.
fn sweep_staging_leftovers(parent: &Path, euid: u32) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_staging = name.len() == STAGING_PREFIX.len() + 2
            && name.starts_with(STAGING_PREFIX)
            && name[STAGING_PREFIX.len()..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit());
        if !is_staging {
            continue;
        }
        let directory = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&directory) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() || metadata.uid() != euid {
            continue;
        }
        let Ok(inner) = std::fs::read_dir(&directory) else {
            continue;
        };
        let names: Vec<_> = inner.flatten().map(|inner| inner.file_name()).collect();
        if names.iter().any(|inner| inner != "s") {
            continue;
        }
        if !names.is_empty() {
            let socket = directory.join("s");
            match std::fs::symlink_metadata(&socket) {
                Ok(meta) if meta.file_type().is_socket() && meta.uid() == euid => {
                    let _ = std::fs::remove_file(&socket);
                }
                _ => continue,
            }
        }
        let _ = std::fs::remove_dir(&directory);
    }
}

/// The private directory the socket is created in before it moves into place.
struct Staging {
    directory: PathBuf,
    done: bool,
}

impl Staging {
    fn create(parent: &Path, euid: u32) -> Result<Self, SocketError> {
        for _ in 0..64 {
            let mut random = [0u8; 1];
            getrandom::fill(&mut random).map_err(|error| SocketError::Io {
                context: "random name",
                source: io::Error::other(error.to_string()),
            })?;
            let name = format!("{STAGING_PREFIX}{:02x}", random[0]);
            let directory = parent.join(name);
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&directory) {
                Ok(()) => {
                    let staging = Self {
                        directory,
                        done: false,
                    };
                    // A restrictive umask may have narrowed the mode further; the
                    // directory is ours (mkdir fails on an existing name), so widen
                    // it to exactly 0700 and verify it.
                    std::fs::set_permissions(
                        &staging.directory,
                        std::fs::Permissions::from_mode(0o700),
                    )
                    .map_err(io_err("set staging mode"))?;
                    let metadata = std::fs::symlink_metadata(&staging.directory)
                        .map_err(io_err("inspect staging directory"))?;
                    if !metadata.is_dir()
                        || metadata.uid() != euid
                        || metadata.mode() & 0o777 != 0o700
                    {
                        return refuse_directory(
                            &staging.directory,
                            "the staging directory is not a 0700 directory of the daemon user",
                        );
                    }
                    return Ok(staging);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(io_err("create staging directory")(error)),
            }
        }
        Err(SocketError::Io {
            context: "create staging directory",
            source: io::Error::from(io::ErrorKind::AlreadyExists),
        })
    }

    fn socket_path(&self) -> PathBuf {
        self.directory.join("s")
    }

    fn finish(mut self) {
        self.done = true;
        let _ = std::fs::remove_dir(&self.directory);
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(self.socket_path());
            let _ = std::fs::remove_dir(&self.directory);
        }
    }
}

/// The channel kinds of the daemon's listeners, by registry id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListenerAddress {
    /// A Unix socket path.
    Unix(PathBuf),
    /// A TCP address (loopback, except a webhook listener with TLS 1.3, HK-I14).
    Tcp(std::net::SocketAddr),
}

/// One listening socket of the daemon and the registry row that covers it (CA-28).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    /// The id of the row in the channel registry.
    pub registry_id: &'static str,
    /// Where it listens.
    pub address: ListenerAddress,
}

/// The registry ids of every listener the daemon can start. No configuration key,
/// flag, environment variable or feature adds a control listener on TCP (CH-10).
pub const REGISTERED_LISTENERS: [&str; 5] = [
    "control-socket",
    "hub-admin-socket",
    "ipp-listener",
    "sync-hub-listener",
    "webhook-listener",
];
