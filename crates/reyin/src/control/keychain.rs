//! The macOS login keychain as the home of the default-mode control token (T142).
//!
//! With `[control] token_store = "keychain"` (the default of the `reyind` binary on macOS),
//! `reyind` writes no `control.token` file. It keeps the token of each start as one generic
//! password item of the person's login keychain, service [`SERVICE`] and account
//! [`account`]`(data_dir)`, and leaves the empty file [`MARKER`] in the data directory so a
//! host knows to look there. The daemon's token store (`reyind`'s `token_store.rs`) is the
//! one writer; hosts read the item only through this module, into a [`ControlToken`].
//!
//! What it reduces: a program that reads the person's files (a backup, a file-stealing
//! tool) no longer finds the token on disk, and a program other than the one that wrote the
//! item gets the system's prompt before it reads it. What stays open (T142): a program the
//! person allows (it can then also stand in for the daemon), a same-user process that stands
//! in for the daemon on its socket, and the rest of the data directory.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::Path;

use reyin_model::Error;

use super::error::{transport, usage};
use super::token::{ControlToken, token_from_bytes};

/// The keychain service name of every control token item.
pub const SERVICE: &str = "com.reyin.reyind.control-token";

/// The file in the data directory that says "the token is in the keychain". It holds
/// nothing; its presence only tells a host where to read.
pub const MARKER: &str = "control.keychain";

/// The keychain account of the daemon whose data directory is `data_dir`: its canonical
/// path, so a daemon and a host that spell the directory differently name the same item.
///
/// # Errors
/// When the directory cannot be resolved or its path is not UTF-8.
pub fn account(data_dir: &Path) -> std::io::Result<String> {
    std::fs::canonicalize(data_dir)?
        .into_os_string()
        .into_string()
        .map_err(|_| std::io::Error::other("the data directory path is not UTF-8"))
}

/// A keychain that can be read: the login keychain, or a fake in tests (which must never
/// touch the person's keychain).
pub(crate) trait KeychainRead {
    /// The secret of the item (`SERVICE`, `account`); `Ok(None)` when there is none.
    fn get(&self, account: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, String>;
}

/// The person's login keychain.
#[cfg(target_os = "macos")]
pub struct LoginKeychain;

/// errSecItemNotFound.
#[cfg(target_os = "macos")]
const NOT_FOUND: i32 = -25300;

#[cfg(target_os = "macos")]
impl LoginKeychain {
    /// Delete every item of `account`, then add a new one (the daemon's write at each start).
    ///
    /// `reyind` is then always the item's creator, and the item has the default access list:
    /// only the creating program reads it without the system's prompt. An item that a
    /// same-user program planted with a wider access list is never reused, because nothing
    /// here updates an item in place. If one is planted between the delete and the add, the
    /// add fails (duplicate item) and the daemon does not start. The cost: the person's
    /// "Always Allow" for the `reyin` command and the editor does not survive a restart.
    ///
    /// # Errors
    /// The keychain's own error: a delete it refuses, or an add that fails.
    pub fn replace(&self, account: &str, secret: &[u8]) -> std::io::Result<()> {
        use security_framework::item::{ItemAddOptions, ItemAddValue, ItemClass};
        // Bounded: a match the keychain keeps finding must not loop forever; the add below
        // then fails on the duplicate.
        for _ in 0..8 {
            match security_framework::passwords::delete_generic_password(SERVICE, account) {
                Ok(()) => {}
                Err(e) if e.code() == NOT_FOUND => break,
                Err(e) => return Err(std::io::Error::other(e)),
            }
        }
        let data = core_foundation::data::CFData::from_buffer(secret);
        let class = ItemClass::generic_password();
        ItemAddOptions::new(ItemAddValue::Data { class, data })
            .set_service(SERVICE)
            .set_account_name(account)
            .add()
            .map_err(std::io::Error::other)
    }

    /// The token text of the daemon of `data_dir`, checked under the same content rules as
    /// [`ControlClient::connect`](super::ControlClient::connect) applies: for the `reyin`
    /// command, which has its own client. Any other host connects with `ControlClient`, which
    /// never hands the text out. The person's keychain may ask them first.
    #[doc(hidden)]
    #[must_use]
    pub fn token_text_for_cli(&self, data_dir: &Path) -> Option<zeroize::Zeroizing<String>> {
        let token = read_token(data_dir, self).ok()?;
        Some(zeroize::Zeroizing::new(token.as_str().to_owned()))
    }
}

#[cfg(target_os = "macos")]
impl KeychainRead for LoginKeychain {
    fn get(&self, account: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, String> {
        // The framework copies the secret out of a CFData it then releases without clearing;
        // that copy is outside this crate's reach.
        match security_framework::passwords::get_generic_password(SERVICE, account) {
            Ok(bytes) => Ok(Some(zeroize::Zeroizing::new(bytes))),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Read the token of the daemon of `data_dir` from `keychain`, under the same content rules
/// as the file.
pub(crate) fn read_token(
    data_dir: &Path,
    keychain: &dyn KeychainRead,
) -> Result<ControlToken, Error> {
    let account = account(data_dir).map_err(|_| usage("the data directory cannot be read"))?;
    let refuse = |why: &str| {
        transport(format!(
            "refusing to use the control token in the login keychain: {why}"
        ))
    };
    match keychain.get(&account) {
        Ok(Some(bytes)) => token_from_bytes(&bytes).map_err(refuse),
        Ok(None) => Err(usage(
            "the control token is not in the login keychain; is reyind running with this data directory?",
        )),
        Err(e) => Err(refuse(&format!("it cannot be read ({e})"))),
    }
}

/// The token of a default-mode daemon: from the login keychain when the daemon left
/// [`MARKER`] (macOS), otherwise from `control.token` under [`super::token::read_token`].
/// A token file from a daemon of an earlier version is read as before; `reyind` removes it
/// when it moves the token into the keychain.
pub(crate) fn read_default_token(data_dir: &Path, euid: u32) -> Result<ControlToken, Error> {
    #[cfg(target_os = "macos")]
    if std::fs::symlink_metadata(data_dir.join(MARKER)).is_ok_and(|m| m.is_file()) {
        return read_token(data_dir, &LoginKeychain);
    }
    super::token::read_token(&data_dir.join("control.token"), euid)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A keychain in memory that records which account was asked for.
    struct Fake {
        item: Option<Vec<u8>>,
        asked: Mutex<Vec<String>>,
        broken: bool,
    }

    impl Fake {
        fn with(item: Option<&[u8]>) -> Self {
            Self {
                item: item.map(<[u8]>::to_vec),
                asked: Mutex::new(Vec::new()),
                broken: false,
            }
        }
    }

    impl KeychainRead for Fake {
        fn get(&self, account: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, String> {
            self.asked.lock().unwrap().push(account.to_owned());
            if self.broken {
                return Err("denied".into());
            }
            Ok(self.item.clone().map(zeroize::Zeroizing::new))
        }
    }

    #[test]
    fn reads_the_item_of_the_canonical_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::with(Some(b"abc123\n"));
        let token = read_token(&dir.path().join("."), &fake).unwrap();
        assert_eq!(token.as_str(), "abc123");
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(*fake.asked.lock().unwrap(), [canonical.to_str().unwrap()]);
    }

    #[test]
    fn a_missing_item_is_a_usage_error_and_a_bad_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let missing = read_token(dir.path(), &Fake::with(None)).unwrap_err();
        assert_eq!(missing.code, reyin_model::ErrorCode::EUnsupportedOption);
        assert!(missing.message.contains("login keychain"));
        for bad in [&b""[..], b"a b", b"\xff", &[b'a'; 1025]] {
            let e = read_token(dir.path(), &Fake::with(Some(bad))).unwrap_err();
            assert_eq!(e.code, reyin_model::ErrorCode::ETransportPipe, "{bad:?}");
        }
        let broken = Fake {
            broken: true,
            ..Fake::with(None)
        };
        let e = read_token(dir.path(), &broken).unwrap_err();
        assert!(e.message.contains("cannot be read (denied)"));
    }

    #[test]
    fn without_the_marker_the_token_file_is_read() {
        use std::os::unix::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let euid = super::super::token::current_euid();
        assert!(read_default_token(dir.path(), euid).is_err());
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join("control.token"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, b"abc123"))
            .unwrap();
        let token = read_default_token(dir.path(), euid).unwrap();
        assert_eq!(token.as_str(), "abc123");
    }
}
