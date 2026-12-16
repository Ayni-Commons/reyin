//! The ticket verifier interface of the single-workspace hub.
//!
//! A verifier only vouches for a ticket's signature and returns its claims. The
//! hub keeps every decision about who may join to itself: it re-checks the
//! purpose, workspace, subject, expiry and ticket id of the returned claims, and
//! it owns the single-use ledger. A verifier can therefore narrow the set of
//! devices that may join, never widen it.

use crate::error::SyncError;
use crate::ids::WorkspaceId;

/// Largest compact ticket accepted (16 KiB). The hub refuses a longer ticket
/// before calling the verifier.
pub const MAX_TICKET_BYTES: usize = 16 * 1024;
/// Longest ticket lifetime the hub accepts (24 hours), counted from the
/// verification time. A verifier may enforce a shorter one.
pub const MAX_TICKET_LIFETIME_SECS: i64 = 24 * 60 * 60;
/// Longest ticket id the hub accepts, in bytes.
pub const MAX_JTI_BYTES: usize = 256;

/// Why a ticket was issued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketPurpose {
    /// A normal member connection.
    Member,
    /// A one-time workspace creation ticket.
    Create,
}

/// Claims of a ticket whose signature a verifier accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketClaims {
    /// Why the ticket was issued.
    pub purpose: TicketPurpose,
    /// The single-use ticket id.
    pub jti: String,
    /// Unix seconds when the ticket expires.
    pub expires_at: i64,
    /// The workspace the ticket names (`None` for a creation ticket).
    pub workspace: Option<WorkspaceId>,
    /// SHA-256 of the Ed25519 key of the device the ticket was issued to,
    /// decoded from the ticket's `sub` claim.
    pub subject: [u8; 32],
}

/// Checks the signature of a hub access ticket and returns its claims.
///
/// `device_ed25519` is the roster key of the device the hub authenticated,
/// `now` the verification time in Unix seconds, and `expected_workspace` the
/// workspace the connection targets. An implementation refuses a ticket whose
/// signature, algorithm, audience or validity window does not match its own
/// keys and configuration, with an [`SyncError::Auth`] error. Whatever it
/// returns, the hub re-checks the claims before admitting the device.
/// Ed25519 signatures must be checked with `verify_strict`, which refuses a
/// small-order key or `R` (SE-15); plain `verify` does not.
pub trait VerifyTicket: Send + Sync + std::fmt::Debug {
    /// Verify one ticket and return its claims.
    ///
    /// # Errors
    /// [`SyncError::Auth`] when the ticket is not genuine or not valid for this
    /// device, time or workspace.
    fn verify(
        &self,
        ticket: &str,
        device_ed25519: &[u8; 32],
        now: i64,
        expected_workspace: Option<WorkspaceId>,
    ) -> Result<TicketClaims, SyncError>;
}

/// Whether a ticket id is 1 to [`MAX_JTI_BYTES`] bytes of printable ASCII
/// (`0x21..=0x7e`).
#[must_use]
pub(crate) fn is_valid_jti(jti: &str) -> bool {
    !jti.is_empty()
        && jti.len() <= MAX_JTI_BYTES
        && jti.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jti_rules() {
        assert!(is_valid_jti("01J0000000000000000000000Z"));
        assert!(is_valid_jti(&"a".repeat(MAX_JTI_BYTES)));
        assert!(!is_valid_jti(""));
        assert!(!is_valid_jti(&"a".repeat(MAX_JTI_BYTES + 1)));
        assert!(!is_valid_jti("has space"));
        assert!(!is_valid_jti("tab\there"));
        assert!(!is_valid_jti("del\u{7f}"));
        assert!(!is_valid_jti("caf\u{e9}"));
    }
}
