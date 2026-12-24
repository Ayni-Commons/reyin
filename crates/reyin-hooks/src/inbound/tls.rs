//! Loading the TLS identity of the listener (HK-I14, CH-11).
//!
//! The configuration is built by the shared builder of `reyin-channel` (TLS 1.3 only); this
//! module only reads the files. Both files are opened without blocking (a FIFO or a device at
//! the path must not stop the start) and must be regular files; the key file must also be
//! owned by the running user and not readable by anyone else. The checks run on the open
//! handle. Where that cannot be checked (a platform without Unix modes) loading fails closed.
//! The key text is read into a buffer that is wiped when dropped.
//!
//! The leaf certificate's validity is read (a small DER walk, no new dependency): a leaf that
//! is expired or not yet valid is refused, and `not_after` is kept so the host can warn.

use std::fs;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use zeroize::Zeroizing;

use super::config::TlsPaths;

/// A key or certificate file larger than this is not one.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Why the identity could not be loaded. Fixed sentence; the caller maps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("TLS identity not usable")]
pub(crate) struct TlsLoadError;

/// The loaded identity: the server configuration and the end of the leaf's validity.
pub(crate) struct Identity {
    pub config: Arc<ServerConfig>,
    /// Seconds since the Unix epoch.
    pub not_after: i64,
}

fn open_nonblocking(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // `O_NONBLOCK` makes `open` of a FIFO return at once and does not affect reading a
        // regular file; `std` already sets `O_CLOEXEC`. Symlinks are followed on purpose
        // (certbot's `live/` directory links to `archive/`): the checks below are on the
        // handle, so they apply to the target.
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    options.open(path)
}

fn read_checked(path: &Path, private: bool) -> Result<Zeroizing<Vec<u8>>, TlsLoadError> {
    let file = open_nonblocking(path).map_err(|_| TlsLoadError)?;
    let meta = file.metadata().map_err(|_| TlsLoadError)?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(TlsLoadError);
    }
    if private {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if meta.mode() & 0o077 != 0 || meta.uid() != rustix::process::geteuid().as_raw() {
                return Err(TlsLoadError);
            }
        }
        #[cfg(not(unix))]
        {
            return Err(TlsLoadError);
        }
    }
    // Sized from the file so that reading never reallocates (a reallocation would leave an
    // unwiped copy of the key in freed memory).
    let mut bytes = Zeroizing::new(Vec::with_capacity(meta.len() as usize + 1));
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| TlsLoadError)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(TlsLoadError);
    }
    Ok(bytes)
}

/// Reads the key (checked) and the chain and builds the TLS 1.3-only server configuration
/// with ALPN `http/1.1`. `now` is the wall clock in seconds since the Unix epoch: a leaf not
/// valid at `now` is refused.
pub(crate) fn load(paths: &TlsPaths, now: i64) -> Result<Identity, TlsLoadError> {
    let key_pem = read_checked(&paths.key, true)?;
    let cert_pem = read_checked(&paths.cert, false)?;
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<Result<_, _>>()
        .map_err(|_| TlsLoadError)?;
    let leaf = chain.first().ok_or(TlsLoadError)?;
    let (not_before, not_after) = validity(leaf).ok_or(TlsLoadError)?;
    if now < not_before || now >= not_after {
        return Err(TlsLoadError);
    }
    let key = PrivateKeyDer::from_pem_slice(&key_pem).map_err(|_| TlsLoadError)?;
    let mut config = reyin_channel::tls::server_config(chain, key).map_err(|_| TlsLoadError)?;
    // Not shared yet: this does not copy.
    Arc::make_mut(&mut config).alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Identity { config, not_after })
}

// ---- the validity of a certificate (DER) ---------------------------------------------------

/// One DER element: its tag, its content and what follows it. Definite lengths only, at most
/// four length bytes, never past the input.
fn tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0_usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

/// `notBefore` and `notAfter` of the certificate, in seconds since the Unix epoch.
fn validity(cert: &CertificateDer<'_>) -> Option<(i64, i64)> {
    let (tag, cert, _) = tlv(cert.as_ref())?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = tlv(cert)?;
    if tag != 0x30 {
        return None;
    }
    let (mut tag, mut item, mut rest) = tlv(tbs)?;
    if tag == 0xa0 {
        // The optional version.
        (tag, item, rest) = tlv(rest)?;
    }
    // serialNumber, signature, issuer, then the validity.
    if tag != 0x02 {
        return None;
    }
    let _ = item;
    let (tag, _, rest) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, _, rest) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, valid, _) = tlv(rest)?;
    if tag != 0x30 {
        return None;
    }
    let (t1, a, rest) = tlv(valid)?;
    let (t2, b, _) = tlv(rest)?;
    Some((time(t1, a)?, time(t2, b)?))
}

fn digits(text: &[u8]) -> Option<i64> {
    if text.is_empty() || !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(text.iter().fold(0_i64, |a, d| a * 10 + i64::from(d - b'0')))
}

/// A `UTCTime` (`YYMMDDHHMMSSZ`) or `GeneralizedTime` (`YYYYMMDDHHMMSSZ`) as Unix seconds.
fn time(tag: u8, text: &[u8]) -> Option<i64> {
    let (year, rest) = match (tag, text.len()) {
        (0x17, 13) => {
            let yy = digits(&text[..2])?;
            (if yy < 50 { 2000 + yy } else { 1900 + yy }, &text[2..])
        }
        (0x18, 15) => (digits(&text[..4])?, &text[4..]),
        _ => return None,
    };
    if rest.last() != Some(&b'Z') {
        return None;
    }
    let month = digits(&rest[0..2])?;
    let day = digits(&rest[2..4])?;
    let hour = digits(&rest[4..6])?;
    let minute = digits(&rest[6..8])?;
    let second = digits(&rest[8..10])?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    // Days from the civil date (the proleptic Gregorian calendar).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn der_of(not_before: (i32, u8, u8), not_after: (i32, u8, u8)) -> CertificateDer<'static> {
        let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        params.not_before = rcgen::date_time_ymd(not_before.0, not_before.1, not_before.2);
        params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
        let key = rcgen::KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().clone()
    }

    #[test]
    fn validity_is_read_from_a_real_certificate() {
        // 2001-01-01 and 2002-02-03 UTC; 2049 is a UTCTime, 2050 and later a GeneralizedTime.
        let (a, b) = validity(&der_of((2001, 1, 1), (2002, 2, 3))).unwrap();
        assert_eq!(a, 978_307_200);
        assert_eq!(b, 1_012_694_400);
        let (_, b) = validity(&der_of((2001, 1, 1), (2060, 6, 7))).unwrap();
        assert_eq!(b, 2_853_792_000);
        // Leap day.
        let (_, b) = validity(&der_of((2001, 1, 1), (2024, 2, 29))).unwrap();
        assert_eq!(b, 1_709_164_800);
    }

    #[test]
    fn hostile_der_never_panics() {
        let real = der_of((2001, 1, 1), (2002, 2, 3));
        let bytes = real.as_ref().to_vec();
        // Every truncation and every single-byte change gives a value or `None`, never a panic.
        for cut in 0..bytes.len() {
            let _ = validity(&CertificateDer::from(bytes[..cut].to_vec()));
        }
        for i in 0..bytes.len().min(200) {
            let mut b = bytes.clone();
            b[i] ^= 0xff;
            let _ = validity(&CertificateDer::from(b));
        }
        // Lengths past the input, indefinite lengths and huge length-of-length.
        for junk in [
            vec![0x30, 0x84, 0xff, 0xff, 0xff, 0xff, 0],
            vec![0x30, 0x80, 0, 0],
            vec![0x30, 0x85, 1, 1, 1, 1, 1],
            vec![],
            vec![0x30],
        ] {
            assert!(validity(&CertificateDer::from(junk)).is_none());
        }
    }

    // Unix only: Windows refuses every private key file until its access list can be checked,
    // so the current certificate cannot load there, and the refusals would prove nothing.
    #[cfg(unix)]
    #[test]
    fn expired_and_future_certificates_are_refused_and_a_current_one_loads() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let write = |nb: (i32, u8, u8), na: (i32, u8, u8)| {
            let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
            params.not_before = rcgen::date_time_ymd(nb.0, nb.1, nb.2);
            params.not_after = rcgen::date_time_ymd(na.0, na.1, na.2);
            let cert = params.self_signed(&key).unwrap();
            std::fs::write(dir.path().join("c.pem"), cert.pem()).unwrap();
            std::fs::write(dir.path().join("k.pem"), key.serialize_pem()).unwrap();
            std::fs::set_permissions(
                dir.path().join("k.pem"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        };
        let paths = TlsPaths {
            cert: dir.path().join("c.pem"),
            key: dir.path().join("k.pem"),
        };
        let now = 1_700_000_000; // 2023-11-14
        write((2001, 1, 1), (2002, 2, 3));
        assert!(load(&paths, now).is_err(), "an expired certificate loaded");
        write((2030, 1, 1), (2040, 1, 1));
        assert!(
            load(&paths, now).is_err(),
            "a not-yet-valid certificate loaded"
        );
        write((2020, 1, 1), (2040, 1, 1));
        let id = load(&paths, now).unwrap();
        assert_eq!(id.not_after, 2_208_988_800);
    }

    // Where the key file's owner and access cannot be read (Windows for now), a good key and a
    // current certificate are still refused: the check fails closed. The Unix test above is
    // its positive control.
    #[cfg(not(unix))]
    #[test]
    fn a_good_key_file_is_refused_where_its_access_cannot_be_checked() {
        let dir = tempfile::tempdir().unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        params.not_after = rcgen::date_time_ymd(2040, 1, 1);
        let cert = params.self_signed(&key).unwrap();
        std::fs::write(dir.path().join("c.pem"), cert.pem()).unwrap();
        std::fs::write(dir.path().join("k.pem"), key.serialize_pem()).unwrap();
        let paths = TlsPaths {
            cert: dir.path().join("c.pem"),
            key: dir.path().join("k.pem"),
        };
        // The key reads when it is not asked to be private and is refused only when it is, so
        // the key check is the cause (not the certificate, its dates or the clock).
        assert!(read_checked(&paths.key, false).is_ok());
        assert!(read_checked(&paths.key, true).is_err());
        assert!(load(&paths, 1_700_000_000).is_err());
    }

    // Unix only: a FIFO is made with `mkfifo`, and there is no such file on Windows.
    #[cfg(unix)]
    #[test]
    fn a_fifo_at_the_key_or_certificate_path_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let fifo = |name: &str| {
            let p = dir.path().join(name);
            let made = std::process::Command::new("mkfifo").arg(&p).status();
            assert!(
                made.is_ok_and(|s| s.success()),
                "mkfifo is needed for this test"
            );
            p
        };
        let good_cert = dir.path().join("good.pem");
        std::fs::write(&good_cert, cert.pem()).unwrap();
        let good_key = dir.path().join("good-key.pem");
        std::fs::write(&good_key, key.serialize_pem()).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&good_key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let started = std::time::Instant::now();
        let fifo_key = TlsPaths {
            cert: good_cert.clone(),
            key: fifo("fifo-key"),
        };
        assert!(load(&fifo_key, 1_800_000_000).is_err());
        let fifo_cert = TlsPaths {
            cert: fifo("fifo-cert"),
            key: good_key.clone(),
        };
        assert!(load(&fifo_cert, 1_800_000_000).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // The positive control: the regular files load.
        let ok = TlsPaths {
            cert: good_cert,
            key: good_key,
        };
        assert!(load(&ok, 1_800_000_000).is_ok());
    }
}
