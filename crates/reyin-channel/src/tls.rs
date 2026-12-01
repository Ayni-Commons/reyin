//! The shared TLS builders: TLS 1.3 only, one trust-anchor policy per channel kind.
//!
//! Every first-party TLS client and server configuration is built here
//! (CH-1, CH-4, CH-6). The protocol list is set explicitly to
//! TLS 1.3 and never taken from a library default; the crypto provider is the
//! `ring` provider passed explicitly, never the process default. There is no
//! option, parameter or environment variable that disables certificate or name
//! verification, adds trust from the environment, or logs keys:
//!
//! - trust anchors are the bundled public roots (`webpki-roots`) or roots the
//!   caller passes in code ([`Trust::Roots`]); `SSL_CERT_FILE` and
//!   `SSL_CERT_DIR` are never read;
//! - key logging stays at rustls' default (off); `SSLKEYLOGFILE` is never read;
//! - a certificate pin is a separate, host-bound trust mode ([`Trust::Pinned`])
//!   built in [`crate::pin`].

use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConfig, RootCertStore, ServerConfig};

use crate::error::ChannelError;
use crate::pin::{Pin, pinned_client_config};

/// The channel kinds that have a trust-anchor policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelKind {
    /// The sync client (`wss`) of a self-hosted or hosted hub.
    Sync,
    /// The relay client of `reyind connect`.
    Relay,
    /// The JWKS fetch.
    Jwks,
    /// Automation egress (the guarded outbound client of the hooks package).
    AutomationEgress,
}

/// Every channel kind, for tables and tests.
pub const CHANNEL_KINDS: [ChannelKind; 4] = [
    ChannelKind::Sync,
    ChannelKind::Relay,
    ChannelKind::Jwks,
    ChannelKind::AutomationEgress,
];

impl ChannelKind {
    /// The name used in the channel registry.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sync => "sync",
            Self::Relay => "relay",
            Self::Jwks => "jwks",
            Self::AutomationEgress => "automation-egress",
        }
    }
}

/// Where trust anchors come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootsPolicy {
    /// The public roots bundled in the binary (MD-62).
    BundledPublicRoots,
}

impl RootsPolicy {
    /// The name used in the channel registry.
    pub const fn name(self) -> &'static str {
        match self {
            Self::BundledPublicRoots => "bundled public roots",
        }
    }
}

/// The trust-anchor policy of a channel kind (the same table is in the
/// channel registry and a test keeps both equal).
pub const fn roots_policy(kind: ChannelKind) -> RootsPolicy {
    match kind {
        ChannelKind::Sync
        | ChannelKind::Relay
        | ChannelKind::Jwks
        | ChannelKind::AutomationEgress => RootsPolicy::BundledPublicRoots,
    }
}

/// How a client decides whom to trust.
#[derive(Clone, Debug)]
pub enum Trust {
    /// The bundled public roots. Chain, validity and host name are verified.
    PublicRoots,
    /// Exactly the roots the caller supplies in code (tests, a private CA the
    /// application owns). Chain, validity and host name are verified.
    Roots(Vec<CertificateDer<'static>>),
    /// One pinned leaf certificate for one host ([`Pin`]).
    Pinned(Pin),
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Build the TLS 1.3 client configuration for `trust`. ALPN offers `http/1.1`
/// (WebSocket upgrade and the JWKS GET both start as HTTP/1.1).
pub fn client_config(trust: Trust) -> Result<Arc<ClientConfig>, ChannelError> {
    let provider = provider();
    let mut config = match trust {
        Trust::Pinned(pin) => pinned_client_config(provider, pin)?,
        Trust::PublicRoots => {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            rooted_config(provider, roots)?
        }
        Trust::Roots(certificates) => {
            let mut roots = RootCertStore::empty();
            for certificate in certificates {
                roots
                    .add(certificate)
                    .map_err(|error| ChannelError::Tls(format!("root certificate: {error}")))?;
            }
            rooted_config(provider, roots)?
        }
    };
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn rooted_config(
    provider: Arc<CryptoProvider>,
    roots: RootCertStore,
) -> Result<ClientConfig, ChannelError> {
    Ok(ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| ChannelError::Tls(error.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// Build the TLS 1.3-only server configuration for a certificate chain and key.
pub fn server_config(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<ServerConfig>, ChannelError> {
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| ChannelError::Tls(error.to_string()))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|error| ChannelError::Tls(format!("server certificate: {error}")))?;
    Ok(Arc::new(config))
}
