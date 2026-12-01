//! Server job offers, payload dispatch checks and local execution rules.

use ed25519_dalek::VerifyingKey;

use crate::codec::{
    as_bool, as_bytes, as_i64, as_text, bounded_text, field, fixed_bytes, map_entries,
};
use crate::keys::DeviceKeys;
use crate::message::{MAX_ID_LEN, MediaMeta, MessageError};
use crate::payload::{E2eJob, PayloadError, open_payload};
use crate::policy::EffectivePolicy;

/// Job kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    /// Raster payload.
    Raster,
    /// Native printer language.
    Native,
    /// Raw commands.
    Raw,
    /// End-to-end job.
    E2e,
}

impl JobKind {
    fn parse(text: &str) -> Result<Self, OfferError> {
        match text {
            "raster" => Ok(Self::Raster),
            "native" => Ok(Self::Native),
            "raw" => Ok(Self::Raw),
            "e2e" => Ok(Self::E2e),
            _ => Err(OfferError::Unsupported("job kind".into())),
        }
    }
}

/// A printer language named by an offer.
pub type Language = reyin::Language;

/// Maximum offer lifetime from the connector's current time, in seconds (24 h).
///
/// The envelope itself expires within five minutes; this bound keeps a relay
/// from pushing an offer whose job-expiry replay window or seen-job retention
/// reaches arbitrarily far into the future.
pub const MAX_OFFER_LIFETIME_S: i64 = 24 * 3600;

/// How the job document travels.
#[derive(Clone, Debug, PartialEq)]
pub enum OfferPayload {
    /// Relay-sealed payload with its dispatch and ephemeral keys.
    Sealed {
        /// Per-dispatch identifier.
        dispatch: [u8; 16],
        /// Ephemeral X25519 public key.
        ephemeral: [u8; 32],
        /// Wrapped dispatch key.
        sealed_key: Vec<u8>,
        /// Sealed payload.
        sealed_payload: Vec<u8>,
        /// SHA-256 of the plaintext.
        payload_sha256: [u8; 32],
    },
    /// End-to-end job sealed by a client device.
    E2e {
        /// Roster key id of the signing device.
        sender_key_id: String,
        /// The sealed job.
        job: E2eJob,
    },
}

/// A decoded job offer.
#[derive(Clone, Debug, PartialEq)]
pub struct JobOffer {
    /// Target printer uid.
    pub printer_uid: String,
    /// Kind.
    pub kind: JobKind,
    /// Job id.
    pub job_id: String,
    /// Expiry.
    pub expires_at: i64,
    /// Media metadata, when the relay supplies it.
    pub media: Option<MediaMeta>,
    /// Printer language for native and raw jobs.
    pub language: Option<Language>,
    /// Whether this offer is a reprint.
    pub reprint: bool,
    /// How the document travels.
    pub payload: OfferPayload,
}

/// Offer failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OfferError {
    /// Malformed map.
    #[error("malformed offer")]
    Malformed,
    /// Policy rejected the job.
    #[error("policy rejected the job: {0}")]
    Policy(String),
    /// The job asks for something this build does not implement.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Payload failure.
    #[error("payload: {0}")]
    Payload(#[from] PayloadError),
}

impl From<MessageError> for OfferError {
    fn from(_: MessageError) -> Self {
        Self::Malformed
    }
}

impl JobOffer {
    /// Parse from an envelope body.
    pub fn parse(body: &ciborium::Value) -> Result<Self, OfferError> {
        let map = map_entries(body).ok_or(OfferError::Malformed)?;
        let text = |key: &str| {
            bounded_text(field(map, key).ok_or(OfferError::Malformed)?, MAX_ID_LEN)
                .ok_or(OfferError::Malformed)
        };
        let kind_text = text("kind")?;
        let kind = JobKind::parse(&kind_text)?;
        let media = match field(map, "media") {
            None | Some(ciborium::Value::Null) => None,
            Some(value) => Some(MediaMeta::parse(value)?),
        };
        let language = match field(map, "language") {
            None | Some(ciborium::Value::Null) => None,
            Some(value) => Some(parse_language(value)?),
        };
        let reprint = match field(map, "reprint") {
            None | Some(ciborium::Value::Null) => false,
            Some(value) => as_bool(value).ok_or(OfferError::Malformed)?,
        };
        let payload = match kind {
            JobKind::E2e => {
                let sender_key_id = bounded_text(
                    field(map, "sender_key_id").ok_or(OfferError::Malformed)?,
                    MAX_ID_LEN,
                )
                .ok_or(OfferError::Malformed)?;
                let job = E2eJob::parse(field(map, "e2e").ok_or(OfferError::Malformed)?)
                    .map_err(|_| OfferError::Malformed)?;
                OfferPayload::E2e { sender_key_id, job }
            }
            _ => OfferPayload::Sealed {
                dispatch: fixed_bytes::<16>(field(map, "dispatch").ok_or(OfferError::Malformed)?)
                    .ok_or(OfferError::Malformed)?,
                ephemeral: fixed_bytes::<32>(field(map, "ephemeral").ok_or(OfferError::Malformed)?)
                    .ok_or(OfferError::Malformed)?,
                sealed_key: as_bytes(field(map, "sealed_key").ok_or(OfferError::Malformed)?)
                    .ok_or(OfferError::Malformed)?
                    .to_vec(),
                sealed_payload: as_bytes(
                    field(map, "sealed_payload").ok_or(OfferError::Malformed)?,
                )
                .ok_or(OfferError::Malformed)?
                .to_vec(),
                payload_sha256: fixed_bytes::<32>(
                    field(map, "payload_sha256").ok_or(OfferError::Malformed)?,
                )
                .ok_or(OfferError::Malformed)?,
            },
        };
        let printer_uid = text("printer_uid")?;
        let job_id = text("job_id")?;
        let expires_at = field(map, "expires_at")
            .and_then(as_i64)
            .ok_or(OfferError::Malformed)?;
        // The end-to-end job is signed by the client device over its own
        // fields. The relay-supplied envelope must repeat them exactly, so a
        // hostile relay cannot redirect the sealed job to another printer or
        // replay the ciphertext under a new outer id or expiry.
        if let OfferPayload::E2e { job, .. } = &payload
            && (job.job_id != job_id
                || job.printer_uid != printer_uid
                || job.expires_at != expires_at)
        {
            return Err(OfferError::Malformed);
        }
        Ok(Self {
            printer_uid,
            kind,
            job_id,
            expires_at,
            media,
            language,
            reprint,
            payload,
        })
    }

    /// The sealed payload length, for policy checks before decryption.
    pub fn payload_len(&self) -> u64 {
        match &self.payload {
            OfferPayload::Sealed { sealed_payload, .. } => sealed_payload.len() as u64,
            OfferPayload::E2e { job, .. } => job.ciphertext.len() as u64,
        }
    }

    /// Apply local and server policy before decryption.
    pub fn check_policy(&self, policy: &EffectivePolicy, now: i64) -> Result<(), OfferError> {
        if !policy.allows_printer(&self.printer_uid) {
            return Err(OfferError::Policy("printer is not exposed".into()));
        }
        if self.expires_at <= now {
            return Err(OfferError::Policy("offer expired".into()));
        }
        if self.expires_at > now.saturating_add(MAX_OFFER_LIFETIME_S) {
            return Err(OfferError::Policy(
                "offer expiry is too far in the future".into(),
            ));
        }
        if policy.in_quiet_hours(now) {
            return Err(OfferError::Policy("quiet hours".into()));
        }
        match self.kind {
            JobKind::Raw if !policy.allow_raw => {
                return Err(OfferError::Policy("raw is disabled".into()));
            }
            JobKind::Native if !policy.allow_native => {
                return Err(OfferError::Policy("native is disabled".into()));
            }
            JobKind::Raw | JobKind::Native if self.language.is_none() => {
                return Err(OfferError::Policy("language is missing".into()));
            }
            JobKind::E2e if policy.require_confirm_reprint && self.reprint => {}
            _ => {}
        }
        if !policy.allows_size(self.payload_len()) {
            return Err(OfferError::Policy("payload is too large".into()));
        }
        Ok(())
    }

    /// Whether local confirmation is required before executing this offer.
    pub fn requires_confirmation(&self, policy: &EffectivePolicy) -> bool {
        self.reprint && policy.require_confirm_reprint
    }

    /// Decrypt the relay-sealed payload after policy checks.
    pub fn decrypt(&self, keys: &DeviceKeys, connector_id: &str) -> Result<Vec<u8>, OfferError> {
        let OfferPayload::Sealed {
            dispatch,
            ephemeral,
            sealed_key,
            sealed_payload,
            payload_sha256,
        } = &self.payload
        else {
            return Err(OfferError::Unsupported(
                "e2e jobs are not relay-sealed".into(),
            ));
        };
        open_payload(
            keys,
            connector_id,
            dispatch,
            ephemeral,
            sealed_key,
            sealed_payload,
            payload_sha256,
        )
        .map_err(OfferError::Payload)
    }

    /// Verify and decrypt an end-to-end job after policy checks.
    pub fn open_e2e(
        &self,
        keys: &DeviceKeys,
        connector_id: &str,
        sender: &VerifyingKey,
        now: i64,
    ) -> Result<Vec<u8>, OfferError> {
        let OfferPayload::E2e { job, .. } = &self.payload else {
            return Err(OfferError::Unsupported("not an end-to-end job".into()));
        };
        crate::payload::open_e2e(keys, connector_id, job, sender, now).map_err(OfferError::Payload)
    }

    /// Apply the raw-payload filter of the printer this offer is for.
    ///
    /// Raw commands can change stored printer settings, copy counts or files. The filter
    /// is the driver's own allow-list for the printer's real profile (spec DRV-10), taken
    /// from the engine by the caller: the connector holds no list and no profile of its
    /// own, so a payload it passes is one the engine would pass. A whole raw document is
    /// checked in `Job` scope. `None` (the printer, its profile or its driver is unknown,
    /// or the driver takes no raw payloads) is refused; a refusal names the kind and byte
    /// offset, never a payload byte. Which languages pass follows the drivers that have a
    /// filter (ZPL, Dymo, EPL, CPCL, TSPL and ESC/POS), not a list here.
    pub fn filter_raw_payload(
        &self,
        filter: Option<reyin::RawFilter>,
        payload: &[u8],
    ) -> Result<(), OfferError> {
        let Some(language) = &self.language else {
            return Err(OfferError::Policy("language is missing".into()));
        };
        let Some(filter) = filter else {
            return Err(OfferError::Unsupported(format!(
                "raw payload filter for language {}",
                language_name(language)
            )));
        };
        filter(reyin::RawScope::Job, payload)
            .map_err(|refusal| OfferError::Policy(reyin::Error::from(refusal).message))
    }
}

fn parse_language(value: &ciborium::Value) -> Result<Language, OfferError> {
    let text = as_text(value).ok_or(OfferError::Malformed)?;
    if text.len() > MAX_ID_LEN {
        return Err(OfferError::Malformed);
    }
    Ok(match text {
        "zpl" => Language::Zpl,
        "epl" => Language::Epl,
        "tspl" => Language::Tspl,
        "cpcl" => Language::Cpcl,
        "escpos" => Language::EscPos,
        "brother-raster" => Language::BrotherRaster,
        "dymo-lw" => Language::DymoLw,
        "niimbot" => Language::Niimbot,
        "cat-printer" => Language::CatPrinter,
        other => Language::Other(other.to_string()),
    })
}

fn language_name(language: &Language) -> String {
    match language {
        Language::Zpl => "zpl".into(),
        Language::Epl => "epl".into(),
        Language::Tspl => "tspl".into(),
        Language::Cpcl => "cpcl".into(),
        Language::EscPos => "escpos".into(),
        Language::BrotherRaster => "brother-raster".into(),
        Language::DymoLw => "dymo-lw".into(),
        Language::Niimbot => "niimbot".into(),
        Language::CatPrinter => "cat-printer".into(),
        Language::Other(name) => name.clone(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::payload::seal_payload;

    fn policy() -> EffectivePolicy {
        EffectivePolicy {
            exposed: vec!["printer".into()],
            allow_raw: false,
            allow_native: false,
            allow_remote_settings: false,
            max_payload_mib: 1,
            require_confirm_reprint: false,
            quiet_hours: None,
            utc_offset_minutes: 0,
        }
    }

    fn raster_body(keys: &DeviceKeys) -> ciborium::Value {
        let dispatch = [7u8; 16];
        let (eph, sealed_key, sealed_payload, sha) =
            seal_payload(&keys.x25519_public(), "conn", &dispatch, b"png-bytes").unwrap();
        ciborium::Value::Map(vec![
            (
                ciborium::Value::Text("printer_uid".into()),
                ciborium::Value::Text("printer".into()),
            ),
            (
                ciborium::Value::Text("kind".into()),
                ciborium::Value::Text("raster".into()),
            ),
            (
                ciborium::Value::Text("job_id".into()),
                ciborium::Value::Text("job".into()),
            ),
            (
                ciborium::Value::Text("dispatch".into()),
                ciborium::Value::Bytes(dispatch.to_vec()),
            ),
            (
                ciborium::Value::Text("ephemeral".into()),
                ciborium::Value::Bytes(eph.to_vec()),
            ),
            (
                ciborium::Value::Text("sealed_key".into()),
                ciborium::Value::Bytes(sealed_key),
            ),
            (
                ciborium::Value::Text("sealed_payload".into()),
                ciborium::Value::Bytes(sealed_payload),
            ),
            (
                ciborium::Value::Text("payload_sha256".into()),
                ciborium::Value::Bytes(sha.to_vec()),
            ),
            (
                ciborium::Value::Text("expires_at".into()),
                ciborium::Value::Integer(2_000.into()),
            ),
            (
                ciborium::Value::Text("media".into()),
                ciborium::Value::Map(vec![
                    (
                        ciborium::Value::Text("width_um".into()),
                        ciborium::Value::Integer(50_000.into()),
                    ),
                    (
                        ciborium::Value::Text("length_um".into()),
                        ciborium::Value::Integer(40_000.into()),
                    ),
                ]),
            ),
        ])
    }

    #[test]
    fn offer_policy_and_decryption() {
        let keys = DeviceKeys::random();
        let offer = JobOffer::parse(&raster_body(&keys)).unwrap();
        let mut effective = policy();
        offer.check_policy(&effective, 1_000).unwrap();
        assert!(offer.check_policy(&effective, 3_000).is_err());
        assert_eq!(offer.media.as_ref().unwrap().width_um, 50_000);
        let decrypted = offer.decrypt(&keys, "conn").unwrap();
        assert_eq!(decrypted, b"png-bytes");

        effective.allow_raw = false;
        let mut raw = raster_body(&keys);
        if let ciborium::Value::Map(entries) = &mut raw {
            entries
                .retain(|(key, _)| !matches!(key, ciborium::Value::Text(text) if text == "kind"));
            entries.push((
                ciborium::Value::Text("kind".into()),
                ciborium::Value::Text("raw".into()),
            ));
        }
        let raw = JobOffer::parse(&raw).unwrap();
        assert!(matches!(
            raw.check_policy(&effective, 1_000),
            Err(OfferError::Policy(_))
        ));
        effective.allow_raw = true;
        assert!(
            matches!(
                raw.check_policy(&effective, 1_000),
                Err(OfferError::Policy(_))
            ),
            "raw without a language is rejected"
        );
    }

    #[test]
    fn quiet_hours_and_confirmation_are_enforced() {
        let keys = DeviceKeys::random();
        let mut body = raster_body(&keys);
        if let ciborium::Value::Map(entries) = &mut body {
            entries.push((
                ciborium::Value::Text("reprint".into()),
                ciborium::Value::Bool(true),
            ));
        }
        let offer = JobOffer::parse(&body).unwrap();
        assert!(offer.reprint);
        let mut effective = policy();
        effective.quiet_hours = Some(crate::policy::QuietHours {
            start: 0,
            end: 24 % 24,
        });
        assert!(
            !effective.in_quiet_hours(1_000),
            "start == end means no quiet window"
        );
        effective.quiet_hours = Some(crate::policy::QuietHours { start: 0, end: 12 });
        assert!(matches!(
            offer.check_policy(&effective, 1_000),
            Err(OfferError::Policy(_))
        ));
        effective.quiet_hours = None;
        assert!(!offer.requires_confirmation(&effective));
        effective.require_confirm_reprint = true;
        assert!(offer.requires_confirmation(&effective));
    }

    /// The ZPL driver's filter for a test profile, as the engine would hand it over.
    fn zpl_filter() -> Option<reyin::RawFilter> {
        use reyin_model::driver::Driver;
        reyin_driver_zpl::ZplDriver.raw_filter(&reyin_model::testing::test_profile())
    }

    #[test]
    fn raw_filter_rejects_zpl_tilde_commands_and_unknown_languages() {
        let keys = DeviceKeys::random();
        let mut body = raster_body(&keys);
        if let ciborium::Value::Map(entries) = &mut body {
            entries.push((
                ciborium::Value::Text("kind".into()),
                ciborium::Value::Text("raw".into()),
            ));
            entries.push((
                ciborium::Value::Text("language".into()),
                ciborium::Value::Text("zpl".into()),
            ));
        }
        let offer = JobOffer::parse(&body).unwrap();
        let zpl = zpl_filter();
        offer
            .filter_raw_payload(zpl, b"^XA^FO10,10^FDhi^FS^XZ")
            .unwrap();
        assert!(matches!(
            offer.filter_raw_payload(zpl, b"~HS"),
            Err(OfferError::Policy(_))
        ));
        assert!(matches!(
            offer.filter_raw_payload(zpl, b"^XA^JU^XZ"),
            Err(OfferError::Policy(_))
        ));
        assert!(matches!(
            offer.filter_raw_payload(zpl, b"^XA^IDR:FILE^XZ"),
            Err(OfferError::Policy(_))
        ));
        // The driver's allow-list refuses what the old denylist let through.
        for payload in [
            &b"^XA^PQ5^XZ"[..],
            b"^XA^DFE:X.ZPL^XZ",
            b"^XA^MD30^XZ",
            b"^XA^NPA^XZ",
            b"^FO10,10^FDno frame^FS",
        ] {
            assert!(
                matches!(
                    offer.filter_raw_payload(zpl, payload),
                    Err(OfferError::Policy(_))
                ),
                "{payload:?}"
            );
        }

        let with_language = |name: &str| {
            let mut doc = body.clone();
            if let ciborium::Value::Map(entries) = &mut doc {
                entries.retain(
                    |(key, _)| !matches!(key, ciborium::Value::Text(text) if text == "language"),
                );
                entries.push((
                    ciborium::Value::Text("language".into()),
                    ciborium::Value::Text(name.into()),
                ));
            }
            JobOffer::parse(&doc).unwrap()
        };
        // No filter (the printer, its profile or its driver is unknown, or the driver takes
        // no raw payloads) refuses raw, whatever the payload: fail closed.
        for language in ["zpl", "brother-raster"] {
            assert!(
                matches!(
                    with_language(language).filter_raw_payload(None, b"^XA^FO10,10^FDhi^FS^XZ"),
                    Err(OfferError::Unsupported(_))
                ),
                "{language}"
            );
        }
    }

    #[test]
    fn raw_filter_uses_driver_allow_list() {
        use reyin_model::driver::RawScope;
        let keys = DeviceKeys::random();
        let mut body = raster_body(&keys);
        if let ciborium::Value::Map(entries) = &mut body {
            entries.push((
                ciborium::Value::Text("kind".into()),
                ciborium::Value::Text("raw".into()),
            ));
            entries.push((
                ciborium::Value::Text("language".into()),
                ciborium::Value::Text("zpl".into()),
            ));
        }
        let offer = JobOffer::parse(&body).unwrap();
        // One list: the connector's verdict is the driver's verdict, and a refusal
        // names the kind and offset but not a payload byte.
        let driver_filter = zpl_filter().unwrap();
        for payload in [
            &b"^XA^FO10,10^FDsecret-sentinel^FS^XZ"[..],
            b"^XA^FDsecret-sentinel^FS^PQ9^XZ",
            b"~HS secret-sentinel",
            b"^XA^FO1,1^FDsecret-sentinel^FS",
            b"",
        ] {
            let driver = driver_filter(RawScope::Job, payload);
            let connector = offer.filter_raw_payload(Some(driver_filter), payload);
            assert_eq!(driver.is_ok(), connector.is_ok(), "{payload:?}");
            if let Err(OfferError::Policy(message)) = connector {
                assert!(message.contains("raw payload refused"), "{message}");
                assert!(!message.contains("secret-sentinel"), "{message}");
            }
        }
    }

    #[test]
    fn e2e_offer_parses_and_opens() {
        let keys = DeviceKeys::random();
        let client = ed25519_dalek::SigningKey::from_bytes(&[4u8; 32]);
        let job = crate::payload::seal_e2e(
            &client,
            &keys.x25519_public(),
            "conn",
            "printer",
            "job-1",
            b"document",
            2_000,
        )
        .unwrap();
        let body = ciborium::Value::Map(vec![
            (
                ciborium::Value::Text("printer_uid".into()),
                ciborium::Value::Text("printer".into()),
            ),
            (
                ciborium::Value::Text("kind".into()),
                ciborium::Value::Text("e2e".into()),
            ),
            (
                ciborium::Value::Text("job_id".into()),
                ciborium::Value::Text("job-1".into()),
            ),
            (
                ciborium::Value::Text("expires_at".into()),
                ciborium::Value::Integer(2_000.into()),
            ),
            (
                ciborium::Value::Text("sender_key_id".into()),
                ciborium::Value::Text("sha256:client".into()),
            ),
            (ciborium::Value::Text("e2e".into()), job.value()),
        ]);
        let offer = JobOffer::parse(&body).unwrap();
        assert_eq!(offer.kind, JobKind::E2e);
        assert!(matches!(offer.payload, OfferPayload::E2e { .. }));
        let opened = offer
            .open_e2e(&keys, "conn", &client.verifying_key(), 1_000)
            .unwrap();
        assert_eq!(opened, b"document");
        assert!(offer.decrypt(&keys, "conn").is_err());
    }
}
