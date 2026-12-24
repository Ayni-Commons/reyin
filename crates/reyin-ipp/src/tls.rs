//! Self-signed TLS identity and server configuration for IPPS.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

/// Certificate file name inside the data directory.
pub const CERT_FILE: &str = "ipp-tls-cert.pem";
/// Private-key file name inside the data directory.
pub const KEY_FILE: &str = "ipp-tls-key.pem";

/// TLS setup failure, mapped to E_INTERNAL/E_UNSUPPORTED_OPTION by the caller.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// File or permission failure.
    #[error("tls io: {0}")]
    Io(#[from] std::io::Error),
    /// Certificate generation failure.
    #[error("tls certificate generation failed")]
    Generate,
    /// Certificate/key parsing or rustls configuration failure.
    #[error("tls configuration failed")]
    Config,
    /// The private key file can be read by other users (or cannot be checked).
    #[error("tls private key file must be readable by its owner only")]
    KeyFileNotPrivate,
}

/// PEM certificate chain and private key for the IPPS listener.
pub struct Identity {
    /// PEM certificate chain (leaf first).
    pub cert_pem: String,
    /// PEM private key.
    pub key_pem: String,
}

/// The first byte of a TLS ClientHello; plaintext HTTP starts with a method byte.
pub fn is_tls_client_hello(first: u8) -> bool {
    first == 0x16
}

/// Load the persisted self-signed identity, or generate and persist one.
///
/// The certificate is ECDSA P-256, valid for ten years, with the hostname and
/// the given IP addresses as SANs. The private key is written with mode 0600 on
/// Unix. A user-provided pair at the same paths is used as-is.
pub fn load_or_generate(
    data_dir: &Path,
    hostname: &str,
    ips: &[IpAddr],
) -> Result<Identity, TlsError> {
    ensure_private_dir(data_dir)?;
    let cert_path = data_dir.join(CERT_FILE);
    let key_path = data_dir.join(KEY_FILE);
    if cert_path.exists() && key_path.exists() {
        let identity = Identity {
            cert_pem: fs::read_to_string(&cert_path)?,
            key_pem: fs::read_to_string(&key_path)?,
        };
        if server_config(&identity).is_ok() {
            return Ok(identity);
        }
        // A corrupt or mismatched pair is regenerated below.
    }
    let (cert_pem, key_pem) = generate(hostname, ips)?;
    // Write both files atomically (temp + fsync + rename), key first so a crash
    // never leaves a key without a certificate: the pair is validated on the
    // next start and regenerated when incomplete.
    write_atomic(&key_path, key_pem.as_bytes(), true)?;
    write_atomic(&cert_path, cert_pem.as_bytes(), false)?;
    Ok(Identity { cert_pem, key_pem })
}

fn generate(hostname: &str, ips: &[IpAddr]) -> Result<(String, String), TlsError> {
    let key =
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|_| TlsError::Generate)?;
    let mut params =
        CertificateParams::new(vec![hostname.to_string()]).map_err(|_| TlsError::Generate)?;
    params.distinguished_name.push(DnType::CommonName, hostname);
    for ip in ips {
        params.subject_alt_names.push(SanType::IpAddress(*ip));
    }
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(3650);
    let cert = params.self_signed(&key).map_err(|_| TlsError::Generate)?;
    Ok((cert.pem(), key.serialize_pem()))
}

/// Make `dir` (one level, its parent must exist) with mode 0700 on Unix when it is missing.
/// A link in its place, or anything that is not a directory, is refused. On Unix an existing
/// directory must be owned by the effective user and have no group or other bit (0o077).
/// Links are never followed.
fn ensure_private_dir(dir: &Path) -> Result<(), TlsError> {
    let refuse = || {
        TlsError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a directory (a link is refused)", dir.display()),
        ))
    };
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => return check_private_dir(dir, &meta),
        Ok(_) => return Err(refuse()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Windows: the folder gets the default (inherited) access list; no owner or access check
    // is made on it (see `check_private_dir`).
    #[cfg_attr(not(unix), allow(unused_mut, reason = "the mode is set on Unix only"))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => {}
        // Made concurrently: checked below like any existing entry.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_dir() {
        check_private_dir(dir, &meta)
    } else {
        Err(refuse())
    }
}

/// An existing TLS folder: owned by the effective user, no group or other bit (Unix).
#[cfg(unix)]
fn check_private_dir(dir: &Path, meta: &fs::Metadata) -> Result<(), TlsError> {
    use std::os::unix::fs::MetadataExt as _;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(TlsError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} must be owned by this user with no group or other access (mode 0700)",
                dir.display()
            ),
        )));
    }
    Ok(())
}

// Windows does not check the folder's owner or access list yet: it only has the default access
// of its parent. A key is still never read there (`read_private_key_file` fails closed).
#[cfg(not(unix))]
fn check_private_dir(_: &Path, _: &fs::Metadata) -> Result<(), TlsError> {
    Ok(())
}

fn write_atomic(
    path: &Path,
    bytes: &[u8],
    #[cfg_attr(
        not(unix),
        allow(unused_variables, reason = "the file mode is set on Unix only")
    )]
    private: bool,
) -> Result<(), TlsError> {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ipp-tls".into());
    let temp = path.with_file_name(format!("{file_name}.tmp-{unique}"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(if private { 0o600 } else { 0o644 });
    }
    let mut file = options.open(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path).or_else(|_| {
        // Windows cannot rename over an existing file.
        let _ = fs::remove_file(path);
        fs::rename(&temp, path)
    })?;
    // `File::open` cannot open a folder on Windows, so the rename is not flushed there yet.
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(directory) = fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// Build the rustls server configuration from the PEM identity: TLS 1.3 only
/// (the shared builder of `reyin-channel`, protocol list explicit, IPP-2 and
/// CH-4) with ALPN `http/1.1`.
pub fn server_config(identity: &Identity) -> Result<Arc<ServerConfig>, TlsError> {
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(identity.cert_pem.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|_| TlsError::Config)?;
    if certs.is_empty() {
        return Err(TlsError::Config);
    }
    let key =
        PrivateKeyDer::from_pem_slice(identity.key_pem.as_bytes()).map_err(|_| TlsError::Config)?;
    let mut config = reyin_channel::tls::server_config(certs, key).map_err(|_| TlsError::Config)?;
    // the configuration was just built and is not shared yet: this does not copy it
    Arc::make_mut(&mut config).alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Read a private key file for a listener that is reachable from another host (CH-11).
///
/// The file is opened once; the checks run on the open handle (`fstat`, so no path
/// race between the check and the read) and the text is read from that same handle.
/// It must be a regular file, readable by its owner only (no group or world bits)
/// and owned by the effective user of the process. Where the permission bits or the
/// owner cannot be read (a platform without Unix modes) the check fails closed.
pub fn read_private_key_file(path: &Path) -> Result<String, TlsError> {
    #[cfg(unix)]
    {
        use std::io::Read as _;
        use std::os::unix::fs::MetadataExt as _;
        let file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(TlsError::KeyFileNotPrivate);
        }
        let mut text = String::new();
        file.take(MAX_KEY_FILE_BYTES).read_to_string(&mut text)?;
        Ok(text)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(TlsError::KeyFileNotPrivate)
    }
}

/// A key file larger than this is not a key.
#[cfg(unix)]
const MAX_KEY_FILE_BYTES: u64 = 1024 * 1024;

/// A temporary directory with mode 0700 (the platform default may be wider), for tests
/// that use it as the TLS folder.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) fn private_tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn sniff_detects_tls_handshakes() {
        assert!(is_tls_client_hello(0x16));
        for plain in [b'G', b'P', b'\r', b'\n', 0x00, 0xff] {
            assert!(!is_tls_client_hello(plain));
        }
    }

    #[test]
    fn generates_persists_and_reloads_identity() {
        let dir = crate::tls::private_tempdir();
        let ips = [
            IpAddr::from([127, 0, 0, 1]),
            IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        ];
        let first = load_or_generate(dir.path(), "reyin-test.local", &ips).unwrap();
        assert!(first.cert_pem.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(first.key_pem.starts_with("-----BEGIN PRIVATE KEY-----"));
        assert!(dir.path().join(CERT_FILE).exists());
        assert!(dir.path().join(KEY_FILE).exists());
        let config = server_config(&first).unwrap();
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);

        let again = load_or_generate(dir.path(), "reyin-test.local", &ips).unwrap();
        assert_eq!(again.cert_pem, first.cert_pem);
        assert_eq!(again.key_pem, first.key_pem);
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_listener_reads_only_a_private_regular_file_it_owns() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::tls::private_tempdir();
        let key = dir.path().join("key.pem");
        std::fs::write(&key, "KEY").unwrap();
        for mode in [0o644, 0o640, 0o604, 0o660] {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                matches!(
                    read_private_key_file(&key),
                    Err(TlsError::KeyFileNotPrivate)
                ),
                "{mode:o}"
            );
        }
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_private_key_file(&key).unwrap(), "KEY");
        // a directory is not a key file
        assert!(read_private_key_file(dir.path()).is_err());
        // a missing file is an I/O error, never a pass
        assert!(read_private_key_file(&dir.path().join("none")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_key_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::tls::private_tempdir();
        load_or_generate(dir.path(), "reyin-test.local", &[]).unwrap();
        let mode = fs::metadata(dir.path().join(KEY_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "key must not be group/world accessible");
    }

    #[test]
    fn creates_a_missing_tls_directory_owner_only() {
        let dir = crate::tls::private_tempdir();
        let tls_dir = dir.path().join("tls");
        load_or_generate(&tls_dir, "localhost", &[]).unwrap();
        assert!(tls_dir.join(KEY_FILE).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::symlink_metadata(&tls_dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_link_in_place_of_the_tls_directory() {
        let dir = crate::tls::private_tempdir();
        let target = dir.path().join("elsewhere");
        fs::create_dir(&target).unwrap();
        let link = dir.path().join("tls");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(load_or_generate(&link, "localhost", &[]).is_err());
        assert!(fs::read_dir(&target).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_an_existing_tls_directory_open_to_others() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::tls::private_tempdir();
        let tls_dir = dir.path().join("tls");
        fs::create_dir(&tls_dir).unwrap();
        fs::set_permissions(&tls_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(load_or_generate(&tls_dir, "localhost", &[]).is_err());
        assert!(fs::read_dir(&tls_dir).unwrap().next().is_none());
        fs::set_permissions(&tls_dir, fs::Permissions::from_mode(0o700)).unwrap();
        load_or_generate(&tls_dir, "localhost", &[]).unwrap();
    }

    #[test]
    fn refuses_a_file_in_place_of_the_tls_directory() {
        let dir = crate::tls::private_tempdir();
        let file = dir.path().join("tls");
        fs::write(&file, b"x").unwrap();
        assert!(load_or_generate(&file, "localhost", &[]).is_err());
    }

    #[test]
    fn rejects_a_missing_key() {
        let dir = crate::tls::private_tempdir();
        load_or_generate(dir.path(), "reyin-test.local", &[]).unwrap();
        fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
        assert!(matches!(
            server_config(&Identity {
                cert_pem: fs::read_to_string(dir.path().join(CERT_FILE)).unwrap(),
                key_pem: String::new(),
            }),
            Err(TlsError::Config)
        ));
    }
}
