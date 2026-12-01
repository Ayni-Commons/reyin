//! The listener gate (DMN-8, CH-11).
//!
//! One function checks every listener address of the daemon, whichever way it
//! was set: the configuration file, a `REYIN_*` variable or a flag all end in
//! the same [`Config`](crate::config::Config), which is checked once when it is
//! loaded and again before any socket is bound (a configuration built in code
//! takes the second check). The check is [`EndpointPolicy::check_bind`] of the
//! shared channel crate, which treats IPv4-mapped forms by what they unmap to
//! and refuses wildcards and every non-loopback address that has no TLS 1.3.
//!
//! The daemon keeps its older and stricter rule as well: for now it offers
//! no non-loopback IPP or hub listener at all, with or without TLS (the IPP
//! administration is local-only, and the hub has no ticket authentication on a
//! routable address). Both rules are applied and both are tested; the stricter
//! one wins. The webhook listener is the one listener that may leave loopback (HK-I14): it
//! has no stricter rule of its own, and its address runs through the same
//! [`EndpointPolicy::check_bind`] in `automation::inbound_base` (at the configuration) and in the
//! listener itself (at the bind), with its `allow_non_loopback` flag and TLS 1.3 identity.

use std::fmt;
use std::net::SocketAddr;

use reyin_channel::EndpointPolicy;

/// Which daemon listener an address belongs to (named in the refusal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// The IPP server.
    Ipp,
    /// The sync hub.
    Hub,
}

impl fmt::Display for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ipp => "IPP",
            Self::Hub => "hub",
        })
    }
}

/// Check every address of one listener before any socket is bound.
///
/// `tls_configured` states that a TLS 1.3 server configuration is set for this
/// listener. The error text carries the registry code `E_INSECURE_CHANNEL` and
/// never anything but the address, which is not a secret.
pub fn check_listeners(
    surface: Surface,
    addresses: &[SocketAddr],
    tls_configured: bool,
) -> Result<(), String> {
    for address in addresses {
        // the shared rule (CH-11): non-loopback needs TLS 1.3
        if let Err(error) = EndpointPolicy::check_bind(*address, tls_configured) {
            return Err(format!(
                "{}: {surface} listener {address}: {error}",
                error.code()
            ));
        }
        // the daemon's own rule, which stays: loopback only for now
        if let Err(error) = EndpointPolicy::check_bind(*address, false) {
            return Err(format!(
                "{}: a non-loopback {surface} listener ({address}) is not offered yet, \
                 with or without TLS: {error}",
                error.code()
            ));
        }
    }
    Ok(())
}
