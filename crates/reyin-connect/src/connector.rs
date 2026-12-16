//! Public connector facade: configuration, session handling and job execution.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ciborium::Value;
use ed25519_dalek::VerifyingKey;
use futures_util::{Sink, SinkExt, StreamExt};
use reyin_channel::tls::{Trust, client_config};
use reyin_channel::{ChannelError, EndpointPolicy};
use rustls_pki_types::CertificateDer;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use url::Url;

use crate::clock::ClockFloor;
use crate::codec::{CodecError, json_to_value};
use crate::keys::{DeviceKeys, fingerprint};
use crate::message::{
    Control, CrlPush, InventoryPrinter, JobUpdate, MessageError, Ping, PrinterQuery,
    PrinterSettings, RelayError, StatusMedia, StatusReport, SyncTicket, inventory_frame,
    job_accept_frame, job_reject_frame, job_update_frame, pong_frame, status_error_frame,
    status_frame, sync_ticket_request_frame,
};
use crate::offer::{JobKind, JobOffer, OfferError, OfferPayload};
use crate::payload::PayloadError;
use crate::policy::{EffectivePolicy, LocalPolicy, ServerPolicy};
use crate::session::{Envelope, Session, SessionError, Welcome, auth_value};
use crate::state::{ConnectorState, StateError};
use crate::wire::{
    WireError, auth_frame, decode_frame, encode_frame, parse_hello, parse_message, parse_welcome,
};

/// Maximum WebSocket binary frame size accepted or sent, in bytes.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// Local callback that decides whether a reprint may run.
pub type Confirmer = Arc<dyn Fn(&JobOffer) -> bool + Send + Sync>;
/// Discovery window used to resolve a printer before a job or a query.
const DISCOVERY_TIMEOUT: Duration = Duration::from_millis(50);

/// Validate the relay WebSocket URL with the shared endpoint policy (DMN-9, CH-2).
///
/// A relay is reached over `wss`; `ws` is accepted only for a literal loopback
/// address (`127.0.0.0/8`, `::1`) used by local relays and tests. The name
/// `localhost` is never accepted (a name is not resolved to decide), user
/// information is refused, and so is any other scheme. A refusal carries the
/// registry code `E_INSECURE_CHANNEL`. Trust anchors are the bundled public
/// roots and the session is TLS 1.3 only (see [`Connector::run_once`]).
pub fn validate_relay_url(url: &Url) -> Result<(), String> {
    EndpointPolicy::check_websocket(url.as_str(), false)
        .map(|_| ())
        .map_err(refusal_text)
}

/// Parse the relay URL text of a flag or a configuration file: the strict
/// grammar of the endpoint policy runs on the text first (legacy numeric host
/// spellings, percent escapes and the like are refused), and the connector gets
/// the policy's canonical URL, never the caller's text.
pub fn parse_relay_url(text: &str) -> Result<Url, String> {
    let endpoint = EndpointPolicy::check_websocket(text, false).map_err(refusal_text)?;
    Url::parse(&endpoint.url()).map_err(|_| "relay URL is not a valid URL".to_string())
}

fn refusal_text(error: ChannelError) -> String {
    format!("{}: {error}", error.code())
}

/// Connector configuration.
#[derive(Clone, Debug)]
pub struct ConnectorConfig {
    /// Relay WebSocket URL.
    pub relay_url: Url,
    /// Pinned relay root key.
    pub root_key: VerifyingKey,
    /// State directory.
    pub state_dir: PathBuf,
    /// Local policy.
    pub policy: LocalPolicy,
}

/// A job this connector accepted from the relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRecord {
    /// Relay job id.
    pub job_id: String,
    /// Target printer uid.
    pub printer_uid: String,
    /// Local reyin job.
    pub job: reyin::JobId,
    /// Last known state.
    pub state: reyin::JobState,
}

/// The result of executing one offer.
#[derive(Clone, Debug, PartialEq)]
pub struct JobOutcome {
    /// Terminal job state.
    pub state: reyin::JobState,
    /// Labels written to the printer.
    pub labels_sent: u32,
    /// Labels confirmed by the printer.
    pub labels_confirmed: u32,
    /// Pause reason, using the reyin-model serde shape.
    pub pause_reason: Option<Value>,
}

/// Connector failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    /// Session failure.
    #[error("session: {0}")]
    Session(#[from] SessionError),
    /// Wire failure.
    #[error("wire: {0}")]
    Wire(#[from] WireError),
    /// Offer failure.
    #[error("offer: {0}")]
    Offer(#[from] OfferError),
    /// Payload failure.
    #[error("payload: {0}")]
    Payload(#[from] PayloadError),
    /// State failure.
    #[error("state: {0}")]
    State(#[from] StateError),
    /// Codec failure.
    #[error("codec: {0}")]
    Codec(#[from] CodecError),
    /// Message body failure.
    #[error("message: {0}")]
    Message(#[from] MessageError),
    /// Transport failure.
    #[error("transport: {0}")]
    Transport(String),
    /// Printer or manager failure with a stable reyin error code.
    #[error("device {code}: {message}")]
    Device {
        /// Stable reyin error code.
        code: &'static str,
        /// Human-readable message; never contains document contents.
        message: String,
    },
    /// Local policy rejected the operation.
    #[error("policy rejected the operation: {0}")]
    Policy(String),
    /// The operation is not implemented for this build.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Session not established.
    #[error("session is not established")]
    NoSession,
    /// End-to-end job replay.
    #[error("job has already been seen")]
    Replay,
}

impl ConnectError {
    /// The protocol error code sent to the relay when this operation fails.
    pub fn protocol_code(&self) -> &'static str {
        match self {
            Self::Policy(_) => "E_POLICY",
            Self::Unsupported(_) => "E_UNSUPPORTED",
            Self::Replay => "E_REPLAY",
            Self::Payload(PayloadError::Hash) => "E_HASH",
            Self::Payload(PayloadError::Signature | PayloadError::KeyExchange) => "E_SIG",
            Self::Payload(PayloadError::Expired) => "E_EXPIRED",
            Self::Payload(PayloadError::Replay) => "E_REPLAY",
            Self::Offer(OfferError::Policy(_)) => "E_POLICY",
            Self::Offer(OfferError::Unsupported(_)) => "E_UNSUPPORTED",
            Self::Offer(OfferError::Payload(PayloadError::Hash)) => "E_HASH",
            Self::Offer(OfferError::Payload(
                PayloadError::Signature | PayloadError::KeyExchange,
            )) => "E_SIG",
            Self::Offer(OfferError::Payload(PayloadError::Expired)) => "E_EXPIRED",
            Self::Offer(OfferError::Payload(PayloadError::Replay)) => "E_REPLAY",
            Self::Session(SessionError::StaleStatus) => "E_STALE_STATUS",
            Self::Session(SessionError::Expired) => "E_EXPIRED",
            Self::Session(SessionError::Replay | SessionError::SequenceJump) => "E_REPLAY",
            Self::Session(SessionError::Identity | SessionError::Signature) => "E_SIG",
            Self::Device { code, .. } => code,
            _ => "E_INTERNAL",
        }
    }
}

/// A connector with pinned relay root and durable state.
pub struct Connector {
    config: ConnectorConfig,
    keys: DeviceKeys,
    state: ConnectorState,
    session: Option<Session>,
    clock: ClockFloor,
    started: Instant,
    jobs: BTreeMap<String, JobRecord>,
    sync_ticket: Option<SyncTicket>,
    e2e_senders: BTreeMap<String, VerifyingKey>,
    confirmer: Option<Confirmer>,
    relay_roots: Option<Vec<CertificateDer<'static>>>,
    // Held for the lifetime of the connector; releases the state-dir lock.
    _state_lock: std::fs::File,
}

impl Connector {
    /// Open a connector, loading durable state.
    pub async fn open(config: ConnectorConfig, keys: DeviceKeys) -> Result<Self, ConnectError> {
        config.policy.validate().map_err(ConnectError::Policy)?;
        validate_relay_url(&config.relay_url).map_err(ConnectError::Policy)?;
        let state_lock = ConnectorState::lock(&config.state_dir)?;
        let state = ConnectorState::load(&config.state_dir).await?;
        let clock = ClockFloor::new(state.clock_high_water);
        Ok(Self {
            config,
            keys,
            state,
            session: None,
            clock,
            started: Instant::now(),
            jobs: BTreeMap::new(),
            sync_ticket: None,
            e2e_senders: BTreeMap::new(),
            confirmer: None,
            relay_roots: None,
            _state_lock: state_lock,
        })
    }

    /// Trust exactly these certificates (DER) for the relay instead of the bundled
    /// public roots: a private certificate authority the application owns, passed
    /// in code. The environment never adds trust (`SSL_CERT_FILE` and
    /// `SSL_CERT_DIR` have no effect), and chain, validity, host name and TLS 1.3
    /// are verified as for the bundled roots; there is no way to turn
    /// verification off (CH-5, CH-6).
    ///
    /// The list is validated here: an empty list or a certificate that cannot be
    /// parsed is refused with `ConnectError::Policy` and nothing changes. The
    /// daemon (`reyind connect`) offers no flag for this and trusts the bundled
    /// public roots only.
    pub fn trust_relay_roots(&mut self, roots_der: Vec<Vec<u8>>) -> Result<(), ConnectError> {
        if roots_der.is_empty() {
            return Err(ConnectError::Policy(
                "an empty root list would trust nothing".into(),
            ));
        }
        let roots: Vec<CertificateDer<'static>> =
            roots_der.into_iter().map(CertificateDer::from).collect();
        client_config(Trust::Roots(roots.clone()))
            .map_err(|error| ConnectError::Policy(refusal_text(error)))?;
        self.relay_roots = Some(roots);
        Ok(())
    }

    /// The configured connector fingerprint.
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.keys)
    }

    /// The connector identity keys.
    pub fn keys(&self) -> &DeviceKeys {
        &self.keys
    }

    /// The current effective policy, once a welcome has been applied.
    pub fn effective_policy(&self) -> Option<EffectivePolicy> {
        self.session
            .as_ref()
            .map(|session| self.config.policy.effective(&session.policy))
    }

    /// The durable state.
    pub fn state(&self) -> &ConnectorState {
        &self.state
    }

    /// Jobs accepted by this connector process, keyed by relay job id.
    pub fn jobs(&self) -> &BTreeMap<String, JobRecord> {
        &self.jobs
    }

    /// The newest sync ticket pushed by the relay, while it is still valid.
    pub fn sync_ticket(&self) -> Option<&SyncTicket> {
        self.sync_ticket.as_ref()
    }

    /// Take the sync ticket, for the sync client to present to the hub.
    pub fn take_sync_ticket(&mut self) -> Option<SyncTicket> {
        self.sync_ticket.take()
    }

    /// Store a sync ticket pushed by the relay.
    pub fn apply_sync_ticket(&mut self, ticket: SyncTicket) {
        self.sync_ticket = Some(ticket);
    }

    /// Trust an end-to-end sender key from the verified sync roster.
    ///
    /// Roster freshness is owned by the sync integration; this crate verifies
    /// the signature, expiry, connector id and replay rules for every job.
    pub fn trust_e2e_sender(&mut self, key_id: impl Into<String>, key: VerifyingKey) {
        self.e2e_senders.insert(key_id.into(), key);
    }

    /// Install a local confirmation callback for reprints.
    pub fn set_confirmer(&mut self, confirmer: Confirmer) {
        self.confirmer = Some(confirmer);
    }

    /// Observe the wall clock and persist the high-water mark.
    fn guard(&mut self, wall: i64) -> i64 {
        let elapsed = self.started.elapsed();
        let now = self.clock.observe(wall, elapsed);
        self.state.clock_high_water = now;
        now
    }

    /// Apply a welcome (also used by the fake relay tests).
    pub async fn apply_welcome(
        &mut self,
        welcome: &Welcome,
        signature: &[u8; 64],
        expected_nonce: &[u8; 32],
        now: i64,
    ) -> Result<(), ConnectError> {
        let now = self.guard(now);
        let mut session = Session::new(
            self.config.root_key,
            &fingerprint(&self.keys),
            self.state.clone(),
        );
        session.apply_welcome(welcome, signature, expected_nonce, now)?;
        self.state = session.state.clone();
        self.session = Some(session);
        self.state.save(&self.config.state_dir).await?;
        Ok(())
    }

    /// Apply a signed policy push.
    pub fn apply_policy_push(&mut self, policy: ServerPolicy) -> Result<(), ConnectError> {
        let session = self.session.as_mut().ok_or(ConnectError::NoSession)?;
        session.set_policy(policy);
        Ok(())
    }

    /// Apply a signed revocation-list push and persist the state.
    pub async fn apply_crl_push(&mut self, push: &CrlPush, now: i64) -> Result<(), ConnectError> {
        let now = self.guard(now);
        let session = self.session.as_mut().ok_or(ConnectError::NoSession)?;
        // The session keeps a working copy; refresh it from the canonical state
        // so earlier job bookkeeping is never discarded.
        session.state = self.state.clone();
        session.apply_crl_push(push, now)?;
        self.state = session.state.clone();
        self.state.save(&self.config.state_dir).await?;
        Ok(())
    }

    async fn accept_body(&mut self, envelope: &Envelope, now: i64) -> Result<Value, ConnectError> {
        let now = self.guard(now);
        let session = self.session.as_mut().ok_or(ConnectError::NoSession)?;
        // The session keeps a working copy; refresh it from the canonical state
        // so earlier job bookkeeping is never discarded.
        session.state = self.state.clone();
        let body = session.accept(envelope, now).map_err(|error| match error {
            SessionError::Replay => ConnectError::Replay,
            other => ConnectError::Session(other),
        })?;
        self.state = session.state.clone();
        self.state.save(&self.config.state_dir).await?;
        Ok(body)
    }

    /// Accept a signed message and return a job offer.
    pub async fn accept_offer(
        &mut self,
        envelope: &Envelope,
        now: i64,
    ) -> Result<JobOffer, ConnectError> {
        let body = self.accept_body(envelope, now).await?;
        Ok(JobOffer::parse(&body)?)
    }

    /// Accept a signed control message.
    pub async fn accept_control(
        &mut self,
        envelope: &Envelope,
        now: i64,
    ) -> Result<Control, ConnectError> {
        let body = self.accept_body(envelope, now).await?;
        Ok(Control::parse(&envelope.kind, &body)?)
    }

    /// Check an offer against policy, confirmation and replay rules.
    pub fn check_offer(&mut self, offer: &JobOffer, now: i64) -> Result<(), ConnectError> {
        let now = self.guard(now);
        let policy = self.effective_policy().ok_or(ConnectError::NoSession)?;
        offer.check_policy(&policy, now)?;
        if offer.requires_confirmation(&policy) {
            let confirmed = self
                .confirmer
                .as_ref()
                .is_some_and(|confirm| confirm(offer));
            if !confirmed {
                return Err(ConnectError::Policy(
                    "reprint requires local confirmation".into(),
                ));
            }
        }
        if self.state.seen_jobs.contains_key(&offer.job_id) {
            return Err(ConnectError::Replay);
        }
        Ok(())
    }

    /// Execute an offer: check policy, confirmation and replay, then run it.
    ///
    /// The confirmation callback runs exactly once per call.
    pub async fn execute_offer(
        &mut self,
        manager: &reyin::Manager,
        offer: &JobOffer,
        now: i64,
    ) -> Result<JobOutcome, ConnectError> {
        self.check_offer(offer, now)?;
        self.execute_prepared(manager, offer, now).await
    }

    /// Execute an offer that already passed Connector::check_offer.
    ///
    /// This is the second half of the session loop's accept path: it must not
    /// re-run policy, confirmation or replay checks, so a stateful confirmer
    /// is asked at most once per offer.
    pub async fn execute_prepared(
        &mut self,
        manager: &reyin::Manager,
        offer: &JobOffer,
        now: i64,
    ) -> Result<JobOutcome, ConnectError> {
        let now = self.guard(now);
        let connector_id = self
            .session
            .as_ref()
            .ok_or(ConnectError::NoSession)?
            .connector_id
            .clone();
        // A raw job is screened with the filter of the printer it will run on (its real
        // profile and driver, from the engine), so the printer is resolved first. An
        // unknown printer, profile or driver has no filter: raw is refused.
        let mut resolved: Option<reyin::Printer> = None;
        let document = match &offer.payload {
            OfferPayload::Sealed { .. } => {
                let payload = offer.decrypt(&self.keys, &connector_id)?;
                match offer.kind {
                    JobKind::Raw => {
                        let printer = self.printer_for(manager, &offer.printer_uid).await?;
                        let filter = printer.raw_filter().await.ok().flatten();
                        offer.filter_raw_payload(filter, &payload)?;
                        resolved = Some(printer);
                    }
                    JobKind::E2e => {
                        return Err(ConnectError::Unsupported("sealed end-to-end job".into()));
                    }
                    JobKind::Raster | JobKind::Native => {}
                }
                payload
            }
            OfferPayload::E2e { sender_key_id, .. } => {
                let sender = *self
                    .e2e_senders
                    .get(sender_key_id)
                    .ok_or_else(|| ConnectError::Policy("unknown end-to-end sender".into()))?;
                offer.open_e2e(&self.keys, &connector_id, &sender, now)?
            }
        };
        let document = payload_for(offer.kind, document)?;
        let format = match offer.kind {
            JobKind::Raster | JobKind::E2e => reyin::DocumentFormat::Png,
            JobKind::Native | JobKind::Raw => {
                let language = offer
                    .language
                    .clone()
                    .ok_or_else(|| ConnectError::Policy("language is missing".into()))?;
                reyin::DocumentFormat::Raw(language)
            }
        };
        // The raster payload is a PNG stand-in for now; when the offer
        // carries no media metadata the connector uses the historical 50x40 mm
        // stand-in so a job can always be rendered.
        let media_size = match &offer.media {
            None => Some(reyin::MediaSize {
                width: reyin::Um::from_mm(50),
                length: Some(reyin::Um::from_mm(40)),
            }),
            Some(media) => Some(reyin::MediaSize {
                width: reyin::Um(
                    i32::try_from(media.width_um)
                        .map_err(|_| ConnectError::Policy("media width out of range".into()))?,
                ),
                length: media
                    .length_um
                    .map(|length| {
                        i32::try_from(length)
                            .map(reyin::Um)
                            .map_err(|_| ConnectError::Policy("media length out of range".into()))
                    })
                    .transpose()?,
            }),
        };
        let printer = match resolved {
            Some(printer) => printer,
            None => self.printer_for(manager, &offer.printer_uid).await?,
        };
        let job = printer
            .submit_with(reyin::SubmitRequest {
                document: reyin::Document::Bytes {
                    format,
                    data: document.into(),
                },
                options: reyin::PrintOptions {
                    media_size,
                    ..reyin::PrintOptions::default()
                },
                title: format!("relay {}", truncate(&offer.job_id, 64)),
                origin: reyin::JobOrigin::Sync {
                    device: truncate(&connector_id, 64),
                },
                hold: false,
                reprint_safe: offer.reprint,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .map_err(device_error)?;
        let info = job.wait().await.map_err(device_error)?;
        self.jobs.insert(
            offer.job_id.clone(),
            JobRecord {
                job_id: offer.job_id.clone(),
                printer_uid: offer.printer_uid.clone(),
                job: job.id(),
                state: info.state,
            },
        );
        if info.state == reyin::JobState::Completed {
            self.state
                .remember_job(&offer.job_id, offer.expires_at, now);
            self.state.save(&self.config.state_dir).await?;
        }
        Ok(JobOutcome {
            state: info.state,
            labels_sent: info.labels_sent,
            labels_confirmed: info.labels_confirmed,
            pause_reason: info
                .pause_reason
                .as_ref()
                .and_then(|reason| serde_json::to_value(reason).ok())
                .and_then(|json| json_to_value(&json).ok()),
        })
    }

    /// Check and execute an offer, then submit it to the manager.
    pub async fn print_offer(
        &mut self,
        manager: &reyin::Manager,
        offer: &JobOffer,
        now: i64,
    ) -> Result<(), ConnectError> {
        self.execute_offer(manager, offer, now).await.map(|_| ())
    }

    /// Cancel a job this connector accepted in the current process.
    pub async fn cancel_job(
        &mut self,
        manager: &reyin::Manager,
        cancel: &crate::message::JobCancel,
        now: i64,
    ) -> Result<(), ConnectError> {
        self.guard(now);
        let record = self
            .jobs
            .get(&cancel.job_id)
            .cloned()
            .ok_or_else(|| ConnectError::Policy("unknown job".into()))?;
        self.check_printer_exposed(&record.printer_uid)?;
        let job = manager.job(&record.job).await.map_err(device_error)?;
        job.cancel().await.map_err(device_error)?;
        let info = job.info().await.map_err(device_error)?;
        if let Some(record) = self.jobs.get_mut(&cancel.job_id) {
            record.state = info.state;
        }
        self.state.save(&self.config.state_dir).await?;
        Ok(())
    }

    /// Answer a printer query with a status frame.
    pub async fn printer_status(
        &mut self,
        manager: &reyin::Manager,
        query: &PrinterQuery,
    ) -> Value {
        if let Err(error) = self.check_printer_exposed(&query.printer_uid) {
            return status_error_frame(&query.request, error.protocol_code());
        }
        let printer = match self.printer_for(manager, &query.printer_uid).await {
            Ok(printer) => printer,
            Err(error) => return status_error_frame(&query.request, error.protocol_code()),
        };
        let status = match printer.status().await {
            Ok(status) => status,
            Err(error) => return status_error_frame(&query.request, error.code.as_str()),
        };
        let capabilities = if query.probe {
            printer
                .capabilities()
                .await
                .ok()
                .and_then(|capabilities| serde_json::to_value(&capabilities).ok())
                .and_then(|json| json_to_value(&json).ok())
        } else {
            None
        };
        status_frame(&status_report(
            query.request.clone(),
            query.printer_uid.clone(),
            &status,
            capabilities,
        ))
    }

    /// Apply remotely requested settings when the effective policy allows it.
    pub async fn apply_settings(
        &mut self,
        manager: &reyin::Manager,
        settings: &PrinterSettings,
        now: i64,
    ) -> Value {
        self.guard(now);
        let Some(policy) = self.effective_policy() else {
            return status_error_frame(&settings.request, "E_INTERNAL");
        };
        if !policy.allow_remote_settings {
            return status_error_frame(&settings.request, "E_POLICY");
        }
        if !policy.allows_printer(&settings.printer_uid) {
            return status_error_frame(&settings.request, "E_POLICY");
        }
        let printer = match self.printer_for(manager, &settings.printer_uid).await {
            Ok(printer) => printer,
            Err(error) => return status_error_frame(&settings.request, error.protocol_code()),
        };
        let remote = &settings.settings;
        let media_size = match remote.width_um {
            Some(width) => {
                let width = match i32::try_from(width) {
                    Ok(width) => reyin::Um(width),
                    Err(_) => return status_error_frame(&settings.request, "E_POLICY"),
                };
                let length = match remote.length_um {
                    Some(length) => match i32::try_from(length) {
                        Ok(length) => Some(reyin::Um(length)),
                        Err(_) => return status_error_frame(&settings.request, "E_POLICY"),
                    },
                    None => None,
                };
                Some(reyin::MediaSize { width, length })
            }
            None => None,
        };
        let options = reyin::PrintOptions {
            media_size,
            darkness_pct: remote
                .darkness_pct
                .and_then(|darkness| u8::try_from(darkness).ok()),
            speed_ips_x10: remote
                .speed_ips_x10
                .and_then(|speed| u16::try_from(speed).ok()),
            copies: remote.copies.and_then(|copies| u32::try_from(copies).ok()),
            ..reyin::PrintOptions::default()
        };
        if let Err(error) = printer.apply_settings(&options).await {
            return status_error_frame(&settings.request, error.code.as_str());
        }
        let status = match printer.status().await {
            Ok(status) => status,
            Err(error) => return status_error_frame(&settings.request, error.code.as_str()),
        };
        self.state.save(&self.config.state_dir).await.ok();
        status_frame(&status_report(
            settings.request.clone(),
            settings.printer_uid.clone(),
            &status,
            None,
        ))
    }

    /// Build the inventory announced after a welcome.
    pub async fn inventory(&mut self, manager: &reyin::Manager) -> Vec<InventoryPrinter> {
        let Some(policy) = self.effective_policy() else {
            return Vec::new();
        };
        let printers = manager
            .discover(DISCOVERY_TIMEOUT)
            .await
            .unwrap_or_default();
        printers
            .into_iter()
            .filter(|printer| policy.allows_printer(&printer.id.to_string()))
            .map(|printer| InventoryPrinter {
                printer_uid: printer.id.to_string(),
                name: printer.name,
                profile_id: printer.profile_id,
                state: printer_state_name(printer.state).to_string(),
            })
            .collect()
    }

    fn check_printer_exposed(&self, printer_uid: &str) -> Result<(), ConnectError> {
        let policy = self.effective_policy().ok_or(ConnectError::NoSession)?;
        if !policy.allows_printer(printer_uid) {
            return Err(ConnectError::Policy("printer is not exposed".into()));
        }
        Ok(())
    }

    async fn printer_for(
        &self,
        manager: &reyin::Manager,
        printer_uid: &str,
    ) -> Result<reyin::Printer, ConnectError> {
        let printers = manager
            .discover(DISCOVERY_TIMEOUT)
            .await
            .map_err(device_error)?;
        let info = printers
            .into_iter()
            .find(|printer| printer.id.to_string() == printer_uid)
            .ok_or(ConnectError::Device {
                code: "E_PRINTER_NOT_FOUND",
                message: "printer is not available".into(),
            })?;
        manager.printer(&info.id).await.map_err(device_error)
    }

    /// Open one relay session and process it until the socket closes.
    pub async fn run_once(
        &mut self,
        manager: &reyin::Manager,
        now: i64,
    ) -> Result<(), ConnectError> {
        self.run_once_with_clock(manager, &|| now).await
    }

    /// Open one relay session using a per-frame clock.
    pub async fn run_once_with_clock(
        &mut self,
        manager: &reyin::Manager,
        clock: &dyn Fn() -> i64,
    ) -> Result<(), ConnectError> {
        // The URL goes through the endpoint policy before any socket call, and the
        // connector gets the policy's canonical URL (DMN-9, CH-2). TLS is the shared
        // TLS 1.3-only builder with the bundled public roots, passed explicitly:
        // never the library default, never the operating-system store (CH-4, CH-6).
        let endpoint = EndpointPolicy::check_websocket(self.config.relay_url.as_str(), false)
            .map_err(|error| ConnectError::Policy(refusal_text(error)))?;
        let tls = if endpoint.is_tls() {
            let trust = match &self.relay_roots {
                Some(roots) => Trust::Roots(roots.clone()),
                None => Trust::PublicRoots,
            };
            let config =
                client_config(trust).map_err(|error| ConnectError::Policy(refusal_text(error)))?;
            tokio_tungstenite::Connector::Rustls(config)
        } else {
            // a plaintext endpoint is a literal loopback address here (checked above)
            tokio_tungstenite::Connector::Plain
        };
        let request = endpoint
            .url()
            .into_client_request()
            .map_err(|e| ConnectError::Transport(e.to_string()))?;
        let (socket, _) =
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(tls))
                .await
                .map_err(|e| ConnectError::Transport(e.to_string()))?;
        let (mut sink, mut stream) = socket.split();
        let connector_id = fingerprint(&self.keys);
        let nonce_s = loop {
            let Some(message) = stream.next().await else {
                return Err(ConnectError::Transport("relay closed before hello".into()));
            };
            let message = message.map_err(|e| ConnectError::Transport(e.to_string()))?;
            let Message::Binary(bytes) = message else {
                continue;
            };
            if bytes.len() > MAX_FRAME_BYTES {
                return Err(ConnectError::Transport("relay frame exceeds 64 KiB".into()));
            }
            let (kind, frame) = decode_frame(&bytes)?;
            if kind == "hello" {
                break parse_hello(&frame)?;
            }
        };
        let mut nonce_c = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce_c);
        let last_seq = self.state.last_sequence();
        let now = self.guard(clock());
        let (value, signature) =
            auth_value(&self.keys, &connector_id, &nonce_s, &nonce_c, now, last_seq);
        send_frame(&mut sink, auth_frame(value, &signature)).await?;

        let mut welcome: Option<Welcome> = None;
        while let Some(message) = stream.next().await {
            let message = message.map_err(|e| ConnectError::Transport(e.to_string()))?;
            let Message::Binary(bytes) = message else {
                continue;
            };
            if bytes.len() > MAX_FRAME_BYTES {
                return Err(ConnectError::Transport("relay frame exceeds 64 KiB".into()));
            }
            let (kind, frame) = decode_frame(&bytes)?;
            match kind.as_str() {
                "welcome" => {
                    let (parsed, sig) = parse_welcome(&frame)?;
                    self.apply_welcome(&parsed, &sig, &nonce_c, clock()).await?;
                    welcome = Some(parsed);
                    break;
                }
                "error" => {
                    let error = RelayError::parse(&frame)?;
                    return Err(ConnectError::Transport(format!(
                        "relay refused auth: {}",
                        error.code
                    )));
                }
                _ => {}
            }
        }
        let Some(welcome) = welcome else {
            return Err(ConnectError::Transport(
                "relay closed before welcome".into(),
            ));
        };
        let inventory = self.inventory(manager).await;
        send_frame(&mut sink, inventory_frame(&inventory)).await?;
        send_frame(
            &mut sink,
            sync_ticket_request_frame(&truncate(&welcome.session, 128)),
        )
        .await?;

        while let Some(message) = stream.next().await {
            let message = message.map_err(|e| ConnectError::Transport(e.to_string()))?;
            let Message::Binary(bytes) = message else {
                continue;
            };
            if bytes.len() > MAX_FRAME_BYTES {
                return Err(ConnectError::Transport("relay frame exceeds 64 KiB".into()));
            }
            let (kind, frame) = decode_frame(&bytes)?;
            let wall = clock();
            match kind.as_str() {
                "ping" => {
                    let ping = Ping::parse(&frame)?;
                    send_frame(&mut sink, pong_frame(ping.nonce.as_deref())).await?;
                }
                "error" => {
                    let error = RelayError::parse(&frame)?;
                    if error.code == "E_AUTH" {
                        return Err(ConnectError::Transport(
                            "relay reported an authentication failure".into(),
                        ));
                    }
                }
                "job.offer" => {
                    let envelope = parse_message(&frame)?;
                    let offer = self.accept_offer(&envelope, wall).await?;
                    if let Err(error) = self.check_offer(&offer, wall) {
                        send_frame(
                            &mut sink,
                            job_reject_frame(&offer.job_id, error.protocol_code()),
                        )
                        .await?;
                        continue;
                    }
                    send_frame(&mut sink, job_accept_frame(&offer.job_id)).await?;
                    match self.execute_prepared(manager, &offer, wall).await {
                        Ok(outcome) => {
                            let update = JobUpdate {
                                job_id: offer.job_id.clone(),
                                state: job_state_name(outcome.state).to_string(),
                                pause_reason: outcome.pause_reason,
                                labels_sent: outcome.labels_sent,
                                labels_confirmed: outcome.labels_confirmed,
                            };
                            send_frame(&mut sink, job_update_frame(&update)).await?;
                        }
                        Err(_error) => {
                            // The offer was accepted, so the terminal state is
                            // reported as a failed update rather than a reject.
                            let update = JobUpdate {
                                job_id: offer.job_id.clone(),
                                state: "failed".into(),
                                pause_reason: None,
                                labels_sent: 0,
                                labels_confirmed: 0,
                            };
                            send_frame(&mut sink, job_update_frame(&update)).await?;
                        }
                    }
                }
                "job.cancel" | "printer.query" | "printer.settings" | "policy" | "status.crl"
                | "sync.ticket" => {
                    let envelope = parse_message(&frame)?;
                    let control = self.accept_control(&envelope, wall).await?;
                    match control {
                        Control::Cancel(cancel) => {
                            let state = match self.cancel_job(manager, &cancel, wall).await {
                                Ok(()) => self
                                    .jobs
                                    .get(&cancel.job_id)
                                    .map_or("canceled".to_string(), |record| {
                                        job_state_name(record.state).to_string()
                                    }),
                                Err(_error) => "failed".to_string(),
                            };
                            let update = JobUpdate {
                                job_id: cancel.job_id.clone(),
                                state,
                                pause_reason: None,
                                labels_sent: 0,
                                labels_confirmed: 0,
                            };
                            send_frame(&mut sink, job_update_frame(&update)).await?;
                        }
                        Control::Query(query) => {
                            let reply = self.printer_status(manager, &query).await;
                            send_frame(&mut sink, reply).await?;
                        }
                        Control::Settings(settings) => {
                            let reply = self.apply_settings(manager, &settings, wall).await;
                            send_frame(&mut sink, reply).await?;
                        }
                        Control::Policy(push) => {
                            self.apply_policy_push(push.policy)?;
                        }
                        Control::Crl(push) => {
                            self.apply_crl_push(&push, wall).await?;
                        }
                        Control::Ticket(ticket) => {
                            self.apply_sync_ticket(ticket);
                        }
                    }
                }
                _ => {
                    // Unknown signed type: verify the envelope so the sequence
                    // advances, then ignore the body.
                    let envelope = parse_message(&frame)?;
                    let _ = self.accept_body(&envelope, wall).await;
                }
            }
        }
        self.state.save(&self.config.state_dir).await?;
        Ok(())
    }

    /// Reconnect with backoff until the process is stopped.
    pub async fn run(
        mut self,
        manager: reyin::Manager,
        now: impl Fn() -> i64 + Send + Sync + 'static,
    ) -> Result<(), ConnectError> {
        let mut backoff = Duration::from_secs(1);
        loop {
            match self.run_once_with_clock(&manager, &now).await {
                Ok(()) => backoff = Duration::from_secs(1),
                Err(_) => backoff = (backoff * 2).min(Duration::from_secs(60)),
            }
            let _ = self.state.save(&self.config.state_dir).await;
            tokio::time::sleep(backoff).await;
        }
    }
}

fn status_report(
    request: String,
    printer_uid: String,
    status: &reyin::PrinterStatus,
    capabilities: Option<Value>,
) -> StatusReport {
    let media = status.media.as_ref().map(|media| StatusMedia {
        width_um: media.width.map(|width| i64::from(width.0)),
        length_um: media.length.map(|length| i64::from(length.0)),
        kind: media
            .kind
            .as_ref()
            .and_then(|kind| serde_json::to_value(kind).ok())
            .and_then(|json| json.as_str().map(str::to_string)),
        tracking: media
            .tracking
            .as_ref()
            .and_then(|tracking| serde_json::to_value(tracking).ok())
            .and_then(|json| json.as_str().map(str::to_string)),
        vendor_code: media.vendor_code.clone(),
    });
    StatusReport {
        request,
        printer_uid,
        state: printer_state_name(status.state).to_string(),
        reasons: status
            .reasons
            .iter()
            .map(|reason| reason.as_str().to_string())
            .collect(),
        media,
        labels_printed: status.labels_printed,
        batch_remaining: status.batch_remaining,
        capabilities,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn device_error(error: reyin::Error) -> ConnectError {
    ConnectError::Device {
        code: error.code.as_str(),
        message: error.message,
    }
}

fn printer_state_name(state: reyin::PrinterState) -> &'static str {
    match state {
        reyin::PrinterState::Idle => "idle",
        reyin::PrinterState::Processing => "processing",
        reyin::PrinterState::Stopped => "stopped",
    }
}

fn job_state_name(state: reyin::JobState) -> &'static str {
    match state {
        reyin::JobState::Pending => "pending",
        reyin::JobState::Processing => "processing",
        reyin::JobState::Paused => "paused",
        reyin::JobState::Reconnecting => "reconnecting",
        reyin::JobState::Held => "held",
        reyin::JobState::Completed => "completed",
        reyin::JobState::Canceled => "canceled",
        reyin::JobState::Failed => "failed",
        // JobState is non_exhaustive: an unknown state is not a success.
        _ => "failed",
    }
}

async fn send_frame<S>(sink: &mut S, frame: Value) -> Result<(), ConnectError>
where
    S: Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let bytes = encode_frame(frame)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(ConnectError::Transport(
            "connector frame exceeds 64 KiB".into(),
        ));
    }
    sink.send(Message::Binary(bytes))
        .await
        .map_err(|error| ConnectError::Transport(error.to_string()))
}

/// Convert a raster payload for the print pipeline.
///
/// A `reyin-raster.v1` payload becomes the 1-bit PNG the pipeline accepts; the
/// historical PNG stand-in passes through unchanged.
fn payload_for(kind: JobKind, data: Vec<u8>) -> Result<Vec<u8>, ConnectError> {
    if matches!(kind, JobKind::Raster) && data.starts_with(b"RYRA") {
        // A raster-magic payload must decode; a corrupt one is a typed error, not
        // a PNG that fails later with a generic document error.
        let raster = reyin_raster::Raster::decode(&data)
            .map_err(|error| ConnectError::Unsupported(format!("raster payload: {error}")))?;
        return raster
            .to_png()
            .map_err(|error| ConnectError::Unsupported(format!("raster payload: {error}")));
    }
    Ok(data)
}

#[cfg(test)]
mod payload_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_raster_payload_is_converted_to_png() {
        let raster = reyin_raster::Raster::new(8, 2, 203, vec![0b1010_1010, 0xFF]).unwrap();
        let encoded = raster.encode().unwrap();
        let converted = payload_for(JobKind::Raster, encoded.clone()).unwrap();
        assert!(
            converted.starts_with(&[0x89, b'P', b'N', b'G']),
            "a PNG is produced"
        );
        // A non-raster kind passes the payload through untouched.
        assert_eq!(
            payload_for(JobKind::Native, encoded.clone()).unwrap(),
            encoded
        );
    }

    #[test]
    fn a_corrupt_raster_payload_is_rejected() {
        let mut corrupt = b"RYRA".to_vec();
        corrupt.extend_from_slice(&[1, 0, 2, 0xFF]);
        assert!(matches!(
            payload_for(JobKind::Raster, corrupt),
            Err(ConnectError::Unsupported(_))
        ));
    }

    #[test]
    fn a_png_stand_in_passes_through() {
        let png = reyin_raster::Raster::new(8, 2, 203, vec![0, 0])
            .unwrap()
            .to_png()
            .unwrap();
        assert_eq!(payload_for(JobKind::Raster, png.clone()).unwrap(), png);
    }
}
