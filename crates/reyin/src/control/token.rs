//! The control token: read once, kept in zeroizing memory, never shown. The read buffer is
//! sized for the largest token file up front, so it never grows and frees a block with the
//! token in it.
#![cfg_attr(not(unix), allow(dead_code))]

use std::fmt;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use reyin_model::Error;
use zeroize::Zeroizing;

#[cfg(unix)]
use super::error::{transport, usage};

/// The largest token file that is read, in bytes.
#[cfg(unix)]
pub(crate) const MAX_TOKEN_BYTES: u64 = 1024;

/// The control token of one running daemon.
///
/// It has no `Clone`, no `Serialize` and a `Debug` that shows nothing, so a host cannot
/// copy it into a log line, a diagnostic or a script-facing view model. The bytes are
/// overwritten when it is dropped. The only ways to make one are to read the owner-only
/// `control.token` file of the data directory, or (macOS) the daemon's login keychain item.
pub struct ControlToken(Zeroizing<String>);

impl fmt::Debug for ControlToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ControlToken(..)")
    }
}

impl ControlToken {
    /// The token text, for the one `auth` line. Crate-private on purpose.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// The `auth` request line for request `id`, newline included: the only form in which the
    /// token leaves this type. Crate-private on purpose: no other crate can name it (the
    /// compile-fail test in `control/mod.rs` and the scan in the tests keep it so). The line is built in one buffer sized before the token goes in
    /// (so it never grows, and a growth never frees a block that still holds the token) and is
    /// zeroized on drop; the caller writes it to the socket and drops it.
    #[must_use]
    pub(crate) fn auth_line(&self, id: u64) -> Zeroizing<String> {
        let text = self.as_str();
        // Prefix 21, id at most 20 digits, middle 36, token, suffix 4.
        let capacity = text.len() + 96;
        let mut line = Zeroizing::new(String::with_capacity(capacity));
        line.push_str("{\"jsonrpc\":\"2.0\",\"id\":");
        line.push_str(&id.to_string());
        line.push_str(",\"method\":\"auth\",\"params\":{\"token\":\"");
        line.push_str(text);
        line.push_str("\"}}\n");
        debug_assert_eq!(
            line.capacity(),
            capacity,
            "the auth line must not reallocate"
        );
        line
    }
}

/// The characters a token may hold. The daemon writes lowercase hex; the wider set only
/// keeps the `auth` line free of JSON escapes.
#[cfg(unix)]
fn token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

/// What a token file must look like: whose it is and which permission bits it carries.
#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum TokenRule {
    /// The default mode: owned by the user of this process, no group or other bit.
    OwnerOnly {
        /// The user id of this process.
        euid: u32,
    },
    /// The service mode (CA-31): owned by the service account, of the control group, mode
    /// exactly 0640.
    Service {
        /// The user id of the service account.
        uid: u32,
        /// The group id of the control group.
        gid: u32,
    },
}

/// Read `path` once. The file must belong to `euid`, the user of this process.
///
/// Refused (without reading beyond [`MAX_TOKEN_BYTES`]): a missing file, a link, anything that
/// is not a regular file, a file over 1 KiB, any group or other permission bit, an empty
/// token, a token with characters outside [`token_char`]. The file is checked before and
/// after it is opened and the two must be the same file.
#[cfg(unix)]
pub(crate) fn read_token(path: &Path, euid: u32) -> Result<ControlToken, Error> {
    read_token_with(path, TokenRule::OwnerOnly { euid })
}

/// [`read_token`] for any [`TokenRule`]; the two-stat rule, the size bound and the content
/// rules are the same for every rule.
#[cfg(unix)]
pub(crate) fn read_token_with(path: &Path, rule: TokenRule) -> Result<ControlToken, Error> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let refuse = |why: &str| {
        transport(format!(
            "refusing to use the control token file {}: {why}",
            path.display()
        ))
    };
    let before = std::fs::symlink_metadata(path).map_err(|_| {
        usage("the control token file cannot be read; is reyind running with this data directory?")
    })?;
    if !before.file_type().is_file() {
        return Err(refuse("it is not a regular file (a link is not followed)"));
    }
    // No link is followed and a FIFO or device cannot block the open.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| refuse("it cannot be opened (or is a link)"))?;
    let meta = file
        .metadata()
        .map_err(|_| refuse("it cannot be inspected"))?;
    if !meta.is_file() || meta.dev() != before.dev() || meta.ino() != before.ino() {
        return Err(refuse("the file changed while it was opened"));
    }
    if meta.len() > MAX_TOKEN_BYTES {
        return Err(refuse("it is larger than 1 KiB"));
    }
    match rule {
        TokenRule::OwnerOnly { euid } => {
            if meta.uid() != euid {
                return Err(refuse("it does not belong to the user of this process"));
            }
            if meta.mode() & 0o077 != 0 {
                return Err(refuse("group or other users have access to it"));
            }
        }
        TokenRule::Service { uid, gid } => {
            if meta.uid() != uid {
                return Err(refuse("it does not belong to the service account"));
            }
            if meta.gid() != gid {
                return Err(refuse("it does not belong to the control group"));
            }
            if meta.mode() & 0o7777 != 0o640 {
                return Err(refuse("it is not mode 0640"));
            }
        }
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_TOKEN_BYTES as usize + 1));
    file.take(MAX_TOKEN_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refuse("it cannot be read"))?;
    token_from_bytes(&bytes).map_err(refuse)
}

/// The content rules every token source shares (the file above, the keychain item of
/// `keychain.rs`): text, at most [`MAX_TOKEN_BYTES`], trimmed, not empty, only
/// [`token_char`]s. The reason is for the caller's own message.
#[cfg(unix)]
pub(crate) fn token_from_bytes(bytes: &[u8]) -> Result<ControlToken, &'static str> {
    if bytes.len() as u64 > MAX_TOKEN_BYTES {
        return Err("it is larger than 1 KiB");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "it is not text")?;
    let text = text.trim_matches(|c: char| c.is_ascii_whitespace());
    if text.is_empty() || !text.bytes().all(token_char) {
        return Err("it does not hold a token");
    }
    Ok(ControlToken(Zeroizing::new(text.to_owned())))
}

/// The effective user id of this process.
#[cfg(unix)]
pub(crate) fn current_euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Check the data directory before anything in it is trusted: not a link, owned by `euid`,
/// not writable by group or other (a writer could replace the socket and the token).
#[cfg(unix)]
pub(crate) fn check_data_dir(path: &Path, euid: u32) -> Result<(), Error> {
    use std::os::unix::fs::MetadataExt as _;
    let refuse = |why: &str| {
        transport(format!(
            "refusing to use the data directory {}: {why}",
            path.display()
        ))
    };
    let meta =
        std::fs::symlink_metadata(path).map_err(|_| usage("the data directory cannot be read"))?;
    if !meta.file_type().is_dir() {
        return Err(refuse("it is not a directory (a link is not followed)"));
    }
    if meta.uid() != euid {
        return Err(refuse("it does not belong to the user of this process"));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(refuse("group or other users can write to it"));
    }
    Ok(())
}
