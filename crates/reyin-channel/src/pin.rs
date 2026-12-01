//! The one certificate pin module.
//!
//! This is the only place in the workspace that installs a custom certificate
//! verifier (`dangerous()` in rustls terms); the gate `scripts/check-channels`
//! fails if the word appears anywhere else (CH-1).
//!
//! A pin is the SHA-256 of the exact leaf certificate. It
//! comes from an explicit user action (the fingerprint of a pairing URI or a
//! configuration entry) and is bound to one host. A pinned connection still
//! requires:
//!
//! - the pin to be built for the very name the connection uses (a pin never
//!   applies to another host);
//! - the leaf to be inside its validity period at the verifier's clock;
//! - a TLS 1.3 handshake signature made by the key of that leaf.
//!
//! A host without a pin never reaches this module: it is verified against the
//! bundled roots by the chain verifier of rustls (see [`crate::tls`]).

use std::sync::Arc;

use der::asn1::{AnyRef, GeneralizedTime, UtcTime};
use der::{Decode, Reader, SliceReader, Tag};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, PeerIncompatible, SignatureScheme,
};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::endpoint::Endpoint;
use crate::error::ChannelError;

/// A leaf-certificate pin bound to one host.
#[derive(Clone, Debug)]
pub struct Pin {
    host: ServerName<'static>,
    sha256: [u8; 32],
}

impl Pin {
    /// Pin `sha256` (the SHA-256 of the DER leaf certificate) for the host of a
    /// checked TLS endpoint.
    ///
    /// A plaintext endpoint has no TLS name to bind: the pin is refused, never
    /// dropped.
    pub fn new(endpoint: &Endpoint, sha256: [u8; 32]) -> Result<Self, ChannelError> {
        if !endpoint.is_tls() {
            return Err(ChannelError::PinWithPlaintext);
        }
        Ok(Self {
            host: endpoint.server_name()?,
            sha256,
        })
    }

    /// The host this pin applies to.
    pub fn host(&self) -> &ServerName<'static> {
        &self.host
    }
}

/// Build a TLS 1.3 client configuration that accepts exactly the pinned leaf.
pub(crate) fn pinned_client_config(
    provider: Arc<CryptoProvider>,
    pin: Pin,
) -> Result<ClientConfig, ChannelError> {
    let verifier = PinnedLeaf {
        host: pin.host,
        sha256: pin.sha256,
        schemes: provider
            .signature_verification_algorithms
            .supported_schemes(),
        provider: Arc::clone(&provider),
    };
    let builder = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| ChannelError::Tls(error.to_string()))?;
    Ok(builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

#[derive(Debug)]
struct PinnedLeaf {
    host: ServerName<'static>,
    sha256: [u8; 32],
    schemes: Vec<SignatureScheme>,
    provider: Arc<CryptoProvider>,
}

impl PinnedLeaf {
    /// The pure decision, with the clock as an argument so tests can inject one.
    fn check(
        &self,
        end_entity: &CertificateDer<'_>,
        server_name: &ServerName<'_>,
        now_secs: u64,
    ) -> Result<(), rustls::Error> {
        if *server_name != self.host {
            return Err(rustls::Error::General(
                "the certificate pin does not apply to this host".to_string(),
            ));
        }
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if !bool::from(digest.ct_eq(&self.sha256)) {
            return Err(rustls::Error::General(
                "hub certificate does not match the pinned fingerprint".to_string(),
            ));
        }
        let (not_before, not_after) = validity(end_entity.as_ref())
            .map_err(|()| rustls::Error::InvalidCertificate(CertificateError::BadEncoding))?;
        if now_secs < not_before {
            return Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidYet,
            ));
        }
        if now_secs > not_after {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Expired));
        }
        Ok(())
    }
}

impl ServerCertVerifier for PinnedLeaf {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.check(end_entity, server_name, now.as_secs())?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // TLS 1.3 only: the TLS 1.2 signature path is closed.
        Err(rustls::Error::PeerIncompatible(
            PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes.clone()
    }
}

/// Read `notBefore` and `notAfter` (seconds since the Unix epoch) from a DER
/// certificate. Strict DER: any trailing or malformed data is an error.
fn validity(certificate: &[u8]) -> Result<(u64, u64), ()> {
    let mut outer = SliceReader::new(certificate).map_err(|_| ())?;
    let times = outer
        .sequence(|certificate| {
            let times = certificate.sequence(|tbs| {
                // version [0] EXPLICIT is optional
                if tbs.peek_tag()?
                    == (Tag::ContextSpecific {
                        constructed: true,
                        number: der::TagNumber::N0,
                    })
                {
                    tbs.decode::<AnyRef<'_>>()?;
                }
                let _serial = tbs.decode::<AnyRef<'_>>()?;
                let _signature = tbs.decode::<AnyRef<'_>>()?;
                let _issuer = tbs.decode::<AnyRef<'_>>()?;
                let validity = tbs.decode::<AnyRef<'_>>()?;
                // consume the rest of the TBSCertificate (strict DER: no leftovers)
                while !tbs.is_finished() {
                    tbs.decode::<AnyRef<'_>>()?;
                }
                Ok(validity.value().to_vec())
            })?;
            // signatureAlgorithm and signatureValue
            while !certificate.is_finished() {
                certificate.decode::<AnyRef<'_>>()?;
            }
            Ok(times)
        })
        .map_err(|_| ())?;
    outer.finish(()).map_err(|_| ())?;
    let mut reader = SliceReader::new(&times).map_err(|_| ())?;
    let not_before = read_time(&mut reader)?;
    let not_after = read_time(&mut reader)?;
    reader.finish(()).map_err(|_| ())?;
    Ok((not_before, not_after))
}

fn read_time<'a>(reader: &mut SliceReader<'a>) -> Result<u64, ()> {
    match reader.peek_tag().map_err(|_| ())? {
        Tag::UtcTime => {
            let time = UtcTime::decode(reader).map_err(|_| ())?;
            Ok(time.to_unix_duration().as_secs())
        }
        Tag::GeneralizedTime => {
            let time = GeneralizedTime::decode(reader).map_err(|_| ())?;
            Ok(time.to_unix_duration().as_secs())
        }
        _ => Err(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::endpoint::EndpointPolicy;
    use rcgen::{CertificateParams, KeyPair};

    fn cert_with_validity(not_before_year: i32, not_after_year: i32) -> CertificateDer<'static> {
        let mut params = CertificateParams::new(vec!["hub.example".to_string()]).unwrap();
        params.not_before = rcgen::date_time_ymd(not_before_year, 1, 1);
        params.not_after = rcgen::date_time_ymd(not_after_year, 1, 1);
        let key = KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().der().clone()
    }

    fn verifier(cert: &CertificateDer<'_>, host: &str) -> PinnedLeaf {
        let endpoint = EndpointPolicy::check_websocket(&format!("wss://{host}/"), true).unwrap();
        let pin = Pin::new(&endpoint, Sha256::digest(cert.as_ref()).into()).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        PinnedLeaf {
            host: pin.host,
            sha256: pin.sha256,
            schemes: provider
                .signature_verification_algorithms
                .supported_schemes(),
            provider,
        }
    }

    // 2030-06-01, 1990-06-01 and 2100-06-01 as Unix seconds
    const MID_2030: u64 = 1_906_502_400;
    const EARLY_1990: u64 = 644_198_400;
    const LATE_2100: u64 = 4_117_219_200;

    #[test]
    fn validity_is_read_from_the_certificate() {
        let cert = cert_with_validity(2020, 2040);
        let (not_before, not_after) = validity(cert.as_ref()).unwrap();
        assert!(not_before < MID_2030 && MID_2030 < not_after);
    }

    #[test]
    fn pinned_expired_refused() {
        let cert = cert_with_validity(2020, 2040);
        let verifier = verifier(&cert, "hub.example");
        let name = ServerName::try_from("hub.example").unwrap();
        assert!(verifier.check(&cert, &name, MID_2030).is_ok());
        // fake clock: after notAfter and before notBefore
        assert!(matches!(
            verifier.check(&cert, &name, LATE_2100),
            Err(rustls::Error::InvalidCertificate(CertificateError::Expired))
        ));
        assert!(matches!(
            verifier.check(&cert, &name, EARLY_1990),
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidYet
            ))
        ));
    }

    #[test]
    fn pin_mismatch_refused() {
        let cert = cert_with_validity(2020, 2040);
        let other = cert_with_validity(2020, 2040);
        let verifier = verifier(&cert, "hub.example");
        let name = ServerName::try_from("hub.example").unwrap();
        assert!(verifier.check(&other, &name, MID_2030).is_err());
    }

    #[test]
    fn pin_never_applies_to_other_host() {
        let cert = cert_with_validity(2020, 2040);
        let verifier = verifier(&cert, "hub.example");
        for other in ["evil.example", "hub.example.evil", "sub.hub.example"] {
            let name = ServerName::try_from(other).unwrap();
            assert!(verifier.check(&cert, &name, MID_2030).is_err(), "{other}");
        }
        let ip = ServerName::try_from("127.0.0.1").unwrap();
        assert!(verifier.check(&cert, &ip, MID_2030).is_err());
    }

    #[test]
    fn malformed_certificate_is_refused() {
        for bytes in [
            &b""[..],
            &[0x30, 0x00][..],
            &[0xff; 16][..],
            &b"not a certificate"[..],
        ] {
            assert!(validity(bytes).is_err());
        }
        // truncation and trailing data
        let cert = cert_with_validity(2020, 2040);
        let der = cert.as_ref();
        assert!(validity(&der[..der.len() - 1]).is_err());
        let mut longer = der.to_vec();
        longer.push(0);
        assert!(validity(&longer).is_err());
    }

    #[test]
    fn plaintext_url_cannot_make_a_pin() {
        let endpoint = EndpointPolicy::check_websocket("ws://127.0.0.1:1/", false).unwrap();
        assert_eq!(
            Pin::new(&endpoint, [0; 32]).unwrap_err(),
            ChannelError::PinWithPlaintext
        );
    }
}
