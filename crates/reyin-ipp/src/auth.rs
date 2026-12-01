//! HTTP Basic authentication and the IPP access policy.
#![forbid(unsafe_code)]

use base64::Engine as _;
use subtle::ConstantTimeEq;

/// client-error-not-authenticated.
pub const STATUS_NOT_AUTHENTICATED: u16 = 0x0402;

/// The access decision for one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    /// No credentials were presented.
    Anonymous,
    /// Valid credentials for this user.
    Authenticated(String),
    /// Credentials were presented but are invalid.
    Invalid,
    /// A plaintext connection where TLS is required.
    Insecure,
}

/// Basic-authentication and transport policy.
#[derive(Clone, Debug)]
pub struct AuthPolicy {
    /// Reject plaintext connections.
    pub require_tls: bool,
    /// Accept unauthenticated job requests (sharing enabled).
    pub allow_anonymous: bool,
    /// Allow raw printer-command documents (opt-in).
    pub allow_raw_jobs: bool,
    /// Accepted user/password pairs.
    pub users: Vec<(String, String)>,
}
impl Default for AuthPolicy {
    fn default() -> Self {
        Self {
            require_tls: true,
            allow_anonymous: false,
            allow_raw_jobs: false,
            users: Vec::new(),
        }
    }
}

impl AuthPolicy {
    /// Decide access for a connection and its Authorization header.
    ///
    /// A client-supplied requesting-user-name is never consulted: only HTTP
    /// Basic credentials authorize, and a plaintext connection is rejected when
    /// TLS is required.
    pub fn authorize(&self, secure: bool, authorization: Option<&str>) -> Access {
        if self.require_tls && !secure {
            return Access::Insecure;
        }
        let Some(header) = authorization else {
            return Access::Anonymous;
        };
        let scheme = header.get(..6).unwrap_or("");
        if !scheme.eq_ignore_ascii_case("Basic ") {
            return Access::Invalid;
        }
        let Some(encoded) = header.get(6..) else {
            return Access::Invalid;
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
            return Access::Invalid;
        };
        let Ok(text) = String::from_utf8(decoded) else {
            return Access::Invalid;
        };
        let Some((user, password)) = text.split_once(':') else {
            return Access::Invalid;
        };
        let matched = self.users.iter().any(|(known_user, known_password)| {
            bool::from(known_user.as_bytes().ct_eq(user.as_bytes()))
                & bool::from(known_password.as_bytes().ct_eq(password.as_bytes()))
        });
        if matched {
            Access::Authenticated(user.to_string())
        } else {
            Access::Invalid
        }
    }

    /// The IPP status to return when a job operation is denied, if any.
    pub fn denied(&self, access: &Access) -> Option<u16> {
        match access {
            Access::Authenticated(_) => None,
            Access::Insecure | Access::Invalid => Some(STATUS_NOT_AUTHENTICATED),
            Access::Anonymous if self.allow_anonymous => None,
            Access::Anonymous => Some(STATUS_NOT_AUTHENTICATED),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn policy() -> AuthPolicy {
        AuthPolicy {
            require_tls: true,
            allow_anonymous: false,
            allow_raw_jobs: false,
            users: vec![("alice".into(), "s3cret".into())],
        }
    }

    fn basic(user: &str, password: &str) -> String {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
        )
    }

    #[test]
    fn accepts_valid_basic_credentials_only_over_tls() {
        let policy = policy();
        assert_eq!(
            policy.authorize(true, Some(&basic("alice", "s3cret"))),
            Access::Authenticated("alice".into())
        );
        assert_eq!(
            policy.authorize(true, Some(&basic("alice", "wrong"))),
            Access::Invalid
        );
        assert_eq!(
            policy.authorize(true, Some("Bearer token")),
            Access::Invalid
        );
        assert_eq!(policy.authorize(true, None), Access::Anonymous);
        assert_eq!(
            policy.authorize(false, Some(&basic("alice", "s3cret"))),
            Access::Insecure
        );
    }

    #[test]
    fn anonymous_and_denial_follow_the_policy() {
        let mut policy = policy();
        assert_eq!(
            policy.denied(&policy.authorize(true, None)),
            Some(STATUS_NOT_AUTHENTICATED)
        );
        assert_eq!(policy.denied(&Access::Authenticated("alice".into())), None);
        policy.allow_anonymous = true;
        assert_eq!(policy.denied(&Access::Anonymous), None);
        policy.require_tls = false;
        assert_eq!(
            policy.denied(&Access::Insecure),
            Some(STATUS_NOT_AUTHENTICATED)
        );
    }

    #[test]
    fn malformed_authorization_is_invalid() {
        let policy = policy();
        assert_eq!(policy.authorize(true, Some("Basic")), Access::Invalid);
        assert_eq!(policy.authorize(true, Some("Basic !!!")), Access::Invalid);
        assert_eq!(
            policy.authorize(true, Some("Basic bm9jb2xvbg==")),
            Access::Invalid
        );
        assert_eq!(policy.authorize(true, Some("Basic OnB3")), Access::Invalid);
    }
}
