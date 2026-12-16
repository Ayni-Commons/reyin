//! The one writer of the default-mode control token (T142).
//!
//! `[control] token_store` picks where it goes: the owner-only file `<data_dir>/control.token`,
//! or (macOS, the binary's default there) the person's login keychain plus the empty marker
//! file `control.keychain`, which tells a host to read the keychain. Hosts read it through
//! `reyin::control` (its `keychain` module); the service mode writes its own token
//! (`channel.rs`). Moving between the two stores is the migration: each start removes what the
//! other store left in the data directory, so a token file from an earlier version is deleted
//! the first time the daemon starts with the keychain.

use std::io;
use std::path::{Path, PathBuf};

use reyin::control::keychain::{MARKER, account};
use zeroize::Zeroizing;

use crate::config::{Config, TokenStore, control_token};

/// A keychain the daemon can write: the login keychain, or a fake in tests (a test must never
/// touch the person's keychain).
pub trait KeychainWrite: Send + Sync {
    /// Delete every token item of `account` and add a new one, never updating an item in
    /// place: an item a same-user program planted with a wider access list must not be
    /// reused (see `LoginKeychain::replace`).
    ///
    /// # Errors
    /// The keychain's error, a duplicate at the add included.
    fn replace(&self, account: &str, secret: &[u8]) -> io::Result<()>;
}

#[cfg(target_os = "macos")]
impl KeychainWrite for reyin::control::keychain::LoginKeychain {
    fn replace(&self, account: &str, secret: &[u8]) -> io::Result<()> {
        reyin::control::keychain::LoginKeychain::replace(self, account, secret)
    }
}

/// The file this start owns and removes when it stops: the token file, or the marker. The
/// keychain item stays until the next start deletes it and adds a new one; a stopped
/// daemon's token opens nothing.
#[must_use]
pub fn owned_path(config: &Config) -> PathBuf {
    match config.control.token_store() {
        TokenStore::File => control_token(config),
        TokenStore::Keychain => config.data_dir.join(MARKER),
    }
}

/// Write the token of this start where the configuration says (default mode).
///
/// # Errors
/// When the file, the keychain item or the marker cannot be written, or an earlier store's
/// leftover cannot be removed.
pub async fn write(config: &Config, token: &str) -> io::Result<()> {
    let data_dir = config.data_dir.clone();
    match config.control.token_store() {
        TokenStore::File => {
            remove_if_present(&data_dir.join(MARKER))?;
            crate::daemon::write_private(&control_token(config), token.as_bytes()).await
        }
        TokenStore::Keychain => {
            let token = Zeroizing::new(token.to_owned());
            // The keychain call can wait for the person to unlock the keychain.
            tokio::task::spawn_blocking(move || {
                write_keychain(&data_dir, &token, login()?.as_ref())
            })
            .await
            .map_err(|e| io::Error::other(e.to_string()))?
        }
    }
}

/// The person's login keychain; config validation keeps the keychain store to macOS.
fn login() -> io::Result<Box<dyn KeychainWrite>> {
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(reyin::control::keychain::LoginKeychain))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(io::Error::other(
            "the keychain token store is available on macOS only",
        ))
    }
}

/// The keychain store: the item first, then the marker, then the token file of an earlier
/// start or version is removed (it must not stay readable next to the keychain item).
///
/// # Errors
/// As [`write()`].
pub fn write_keychain(
    data_dir: &Path,
    token: &str,
    keychain: &dyn KeychainWrite,
) -> io::Result<()> {
    keychain.replace(&account(data_dir)?, token.as_bytes())?;
    write_marker(&data_dir.join(MARKER))?;
    if remove_if_present(&data_dir.join("control.token"))? {
        tracing::info!(
            "the control token is now kept in the login keychain; the earlier token file was removed"
        );
    }
    Ok(())
}

/// The empty, owner-only marker. Created anew, never through a link.
fn write_marker(path: &Path) -> io::Result<()> {
    remove_if_present(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map(drop)
}

/// Remove `path`; `Ok(false)` when it was not there.
fn remove_if_present(path: &Path) -> io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// One item: account, secret, and who created it (its access list follows its creator).
    type Item = (String, Vec<u8>, &'static str);

    /// A keychain in memory. `replant` puts a planted item back right after each delete (a
    /// program racing the daemon), so the add then meets a duplicate as the real one does.
    #[derive(Default)]
    struct Fake {
        items: Mutex<Vec<Item>>,
        replant: bool,
    }

    impl Fake {
        fn planted(account: &str, replant: bool) -> Self {
            let planted = (
                account.to_owned(),
                b"planted".to_vec(),
                "planter, open list",
            );
            Self {
                items: Mutex::new(vec![planted]),
                replant,
            }
        }
    }

    impl KeychainWrite for Fake {
        fn replace(&self, account: &str, secret: &[u8]) -> io::Result<()> {
            let mut items = self.items.lock().unwrap();
            items.retain(|(a, _, _)| a != account);
            if self.replant {
                items.push((
                    account.to_owned(),
                    b"planted".to_vec(),
                    "planter, open list",
                ));
            }
            if items.iter().any(|(a, _, _)| a == account) {
                return Err(io::Error::other("duplicate item"));
            }
            items.push((account.to_owned(), secret.to_vec(), "reyind"));
            Ok(())
        }
    }

    struct Refusing;

    impl KeychainWrite for Refusing {
        fn replace(&self, _: &str, _: &[u8]) -> io::Result<()> {
            Err(io::Error::other("locked"))
        }
    }

    fn canonical(dir: &Path) -> String {
        std::fs::canonicalize(dir)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn config(dir: &Path, store: Option<TokenStore>) -> Config {
        Config {
            data_dir: dir.to_path_buf(),
            control: crate::config::ControlSection {
                token_store: store,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn the_keychain_store_writes_the_item_and_the_marker_and_no_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        write_keychain(dir.path(), "abc123", &fake).unwrap();
        write_keychain(dir.path(), "def456", &fake).unwrap();
        assert_eq!(
            *fake.items.lock().unwrap(),
            [(canonical(dir.path()), b"def456".to_vec(), "reyind")],
            "one item per data directory, made anew at each start"
        );
        let marker = std::fs::read(dir.path().join(MARKER)).unwrap();
        assert!(marker.is_empty(), "the marker holds no secret");
        assert!(!dir.path().join("control.token").exists());
    }

    /// Review M1: a planted item (open access list) is deleted and replaced, never updated.
    #[test]
    fn a_planted_item_is_replaced_not_updated() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::planted(&canonical(dir.path()), false);
        write_keychain(dir.path(), "abc123", &fake).unwrap();
        assert_eq!(
            *fake.items.lock().unwrap(),
            [(canonical(dir.path()), b"abc123".to_vec(), "reyind")]
        );
        // One planted between the delete and the add: the start fails, nothing is pointed at it.
        let racing = Fake::planted(&canonical(dir.path()), true);
        std::fs::remove_file(dir.path().join(MARKER)).unwrap();
        assert!(write_keychain(dir.path(), "abc123", &racing).is_err());
        assert!(!dir.path().join(MARKER).exists());
    }

    #[test]
    fn moving_to_the_keychain_removes_the_earlier_token_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("control.token"), "old").unwrap();
        write_keychain(dir.path(), "abc123", &Fake::default()).unwrap();
        assert!(!dir.path().join("control.token").exists());
    }

    #[test]
    fn a_keychain_failure_leaves_no_marker() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write_keychain(dir.path(), "abc123", &Refusing).is_err());
        assert!(!dir.path().join(MARKER).exists());
    }

    #[tokio::test]
    async fn the_file_store_removes_a_leftover_marker() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MARKER), "").unwrap();
        let config = config(dir.path(), Some(TokenStore::File));
        write(&config, "abc123").await.unwrap();
        assert!(!dir.path().join(MARKER).exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("control.token")).unwrap(),
            "abc123"
        );
        assert_eq!(owned_path(&config), dir.path().join("control.token"));
    }

    #[test]
    fn the_owned_path_follows_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let keychain = config(dir.path(), Some(TokenStore::Keychain));
        assert_eq!(owned_path(&keychain), dir.path().join(MARKER));
        // A configuration built in code without the key uses the file.
        assert_eq!(
            owned_path(&config(dir.path(), None)),
            dir.path().join("control.token")
        );
    }
}
