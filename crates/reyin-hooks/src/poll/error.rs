//! Poll errors and configuration errors: fixed sentences, no URL, host, id or cursor.

use std::time::Duration;

use crate::client::HttpError;
use crate::fetch_limit::FetchDenied;
use crate::inbound::StoreError;

/// Why a poll run failed. Every variant but [`PollError::CredentialRejected`] is transient: the
/// poller tries again after a backoff and never gives up.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PollError {
    /// The guarded client refused or failed the call.
    #[error("http: {0}")]
    Http(Box<HttpError>),
    /// The response is not the document the preset describes (size, type, shape, link target).
    #[error("the response is malformed")]
    Decode,
    /// The platform answered 401 or 403: the trigger pauses until the credential is replaced.
    #[error("the credential was rejected")]
    CredentialRejected,
    /// A store call failed.
    #[error("store: {0}")]
    Store(StoreError),
    /// The fetch rate limit of the connection holds the call back.
    #[error("fetch rate limited")]
    Throttled(FetchDenied),
}

/// The class of an error, for health and counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PollErrorKind {
    /// Network, timeout, TLS, upstream status.
    Http,
    /// The egress policy refused the request.
    Policy,
    /// Malformed response.
    Decode,
    /// 401 or 403.
    CredentialRejected,
    /// A store failed.
    Store,
    /// The fetch rate limit.
    Throttled,
}

impl PollError {
    /// The class.
    #[must_use]
    pub fn kind(&self) -> PollErrorKind {
        match self {
            Self::Http(e) if matches!(**e, HttpError::Policy(_)) => PollErrorKind::Policy,
            Self::Http(_) => PollErrorKind::Http,
            Self::Decode => PollErrorKind::Decode,
            Self::CredentialRejected => PollErrorKind::CredentialRejected,
            Self::Store(_) => PollErrorKind::Store,
            Self::Throttled(_) => PollErrorKind::Throttled,
        }
    }

    /// The wait the failure asks for (`Retry-After`, the rate limit window).
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Http(e) => e.retry_after(),
            Self::Throttled(
                FetchDenied::RateLimited { retry_after } | FetchDenied::Cooldown { retry_after },
            ) => Some(*retry_after),
            _ => None,
        }
    }
}

impl From<HttpError> for PollError {
    fn from(e: HttpError) -> Self {
        Self::Http(Box::new(e))
    }
}

impl From<StoreError> for PollError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

/// A configuration the poller refuses. Fixed sentences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PollConfigError {
    /// `every_secs` is outside 60 to 86,400.
    #[error("poll interval must be 60 to 86400 seconds")]
    Interval,
    /// `reconcile_secs` is outside 300 to 86,400.
    #[error("reconcile_secs must be 300 to 86400 seconds")]
    Reconcile,
    /// The hint floor is outside 60 to 86,400.
    #[error("poll floor must be 60 to 86400 seconds")]
    Floor,
    /// The coalescing interval is outside 5 to 300.
    #[error("coalescing interval must be 5 to 300 seconds")]
    Coalesce,
    /// A cap or window is outside its range.
    #[error("poll limit out of range")]
    Limit,
    /// The preset has no `poll` section.
    #[error("the preset has no poll section")]
    NoPoll,
    /// The host or the API version is not acceptable.
    #[error("invalid poll endpoint")]
    Endpoint,
    /// Too many hint handles are registered.
    #[error("too many hint handles")]
    TooMany,
}
