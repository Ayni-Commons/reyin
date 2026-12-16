//! Public request/response types and the [`Printer`] and [`Job`] handles.

use std::sync::Arc;

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use reyin_model::event::PauseReason;
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::status::{PrinterState, PrinterStatus};
use reyin_model::transport::DeviceAddress;
use reyin_model::units::Um;
use reyin_model::{Error, ErrorCode};

use reyin_model::document::Document;
use reyin_model::options::{MediaTracking, PrintOptions};

use crate::actor;
use crate::manager::Inner;
use crate::value_source::ValueSource;

/// One print job submission.
#[derive(Clone, Debug)]
pub struct SubmitRequest {
    /// The document to print.
    pub document: Document,
    /// Job-level print options (merged over media profile and printer defaults).
    pub options: PrintOptions,
    /// Human-readable title; never contains secrets. For a job with secrets it
    /// must not be derived from any value either: it is stored and listed as given.
    pub title: String,
    /// Where the job came from.
    pub origin: JobOrigin,
    /// Queue the job held; release it to print.
    pub hold: bool,
    /// The template marked duplicates of this job as harmless.
    pub reprint_safe: bool,
    /// Set by templates when a Secret variable is bound: the document is kept
    /// in memory only and the job cannot survive a host restart. Core stores no
    /// digest or other value-derived bytes for such a job (`jobs.source_sha256`
    /// holds a fixed marker) and zeroes the in-memory document when its last
    /// handle drops.
    pub contains_secrets: bool,
    /// Pinned "now" for date elements; defaults to submit time.
    pub render_time: Option<OffsetDateTime>,
    /// The values in this job come from an untrusted source: a data file, a
    /// webhook, a poll or control API input. Set by batch for every external
    /// data source and by flow for every event; callers never lower it for
    /// such data. Core refuses the job with `E_UNSUPPORTED_OPTION` when the
    /// printer's driver is not [`Printer::automation_safe`], and does so before
    /// any counter, spool file or journal row is written. It also refuses, with the
    /// same code, a raw job (`DocumentFormat::Raw`) and a label with a raw
    /// printer-command element, and it refuses a [`JobOrigin::Batch`] job whose flag is
    /// `false` (batch values are always external). Defaults to `false`.
    pub untrusted_values: bool,
    /// Where the values came from (spec CORE-9). The default, and the value of every
    /// request that is not built by a person's start action, is
    /// [`ValueSource::unattended`]: such a job is refused on a driver that is not
    /// `automation_safe`. A job started by hand from a local file of the person's own may
    /// use [`ValueSource::local_user`] and then also prints on such a driver. Raw elements
    /// and raw jobs are refused for either value. Never deserialized.
    pub value_source: ValueSource,
}

/// Where a job came from.
///
/// The enum is `#[non_exhaustive]`: new origins are additive, and a `match`
/// over it needs a wildcard arm.
///
/// ```compile_fail,E0004
/// use reyin_core::JobOrigin;
/// fn name(origin: &JobOrigin) -> &'static str {
///     // Every variant named and no wildcard: refused outside this crate.
///     match origin {
///         JobOrigin::Api => "api",
///         JobOrigin::Ipp { .. } => "ipp",
///         JobOrigin::Cli => "cli",
///         JobOrigin::Sync { .. } => "sync",
///         JobOrigin::Batch { .. } => "batch",
///     }
/// }
/// ```
///
/// ```
/// use reyin_core::JobOrigin;
/// fn name(origin: &JobOrigin) -> &'static str {
///     match origin {
///         JobOrigin::Batch { .. } => "batch",
///         _ => "other",
///     }
/// }
/// assert_eq!(name(&JobOrigin::Cli), "other");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
#[non_exhaustive]
pub enum JobOrigin {
    /// The Rust API.
    Api,
    /// An IPP client.
    Ipp {
        /// The IPP job id.
        job_id: i32,
        /// The requesting user, if known.
        user: Option<String>,
    },
    /// The CLI.
    Cli,
    /// A sync peer.
    Sync {
        /// The peer device.
        device: String,
    },
    /// One chunk of a batch. Stored as `{"kind":"batch","batch":..,"chunk":..}`;
    /// the journal derives its `origin_batch` and `origin_chunk` columns from
    /// that JSON.
    Batch {
        /// The batch id (a ULID).
        batch: String,
        /// The chunk number within the batch, from 1.
        chunk: u32,
    },
}

impl JobOrigin {
    /// Refuse an origin that cannot be journaled faithfully: a batch id that is
    /// not a ULID or chunk number `0`.
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if let JobOrigin::Batch { batch, chunk } = self {
            let canonical = batch
                .parse::<ulid::Ulid>()
                .is_ok_and(|u| u.to_string() == *batch);
            if !canonical {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    "batch origin: the batch id must be a canonical ULID",
                ));
            }
            if *chunk == 0 {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    "batch origin: chunk numbers start at 1",
                ));
            }
        }
        Ok(())
    }
}

/// What to reprint when resuming a paused job.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ResumeFrom {
    /// Restart at the first label that was never confirmed.
    FirstUnconfirmed,
    /// Restart at 1-based label `n` (the user saw "Label n may have printed").
    Label(u32),
    /// Continue after the doubtful range.
    Skip,
}

/// A known printer, from the journal or discovery.
#[derive(Clone, Debug, PartialEq)]
pub struct PrinterInfo {
    /// Stable id.
    pub id: PrinterId,
    /// Display name.
    pub name: String,
    /// Device profile id.
    pub profile_id: String,
    /// Last known address.
    pub address: DeviceAddress,
    /// Last known state.
    pub state: PrinterState,
    /// Identification failed; the user must pick a profile.
    pub needs_setup: bool,
    /// When the device was last seen.
    pub last_seen: Option<OffsetDateTime>,
}

/// One discovery result with owned, ephemeral identification hints.
///
/// Raw IDs are the provider's observation, not proof of model or compatibility.
/// Candidates describe those observations, not probe outcomes, and do not choose
/// a profile. Ordinary printer fields (including identification serial/name)
/// retain their existing journal behavior. The full IDs snapshot and candidate
/// list are ephemeral; this API adds no journal fields.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveryResult {
    /// Printer record produced by the existing identification path.
    pub printer: PrinterInfo,
    /// Provider-observed identifiers; callers should avoid logging personal data.
    pub ids: reyin_model::transport::DeviceIds,
    /// Ranked profile choices and their owned evidence.
    pub candidates: Vec<reyin_model::device::IdentificationCandidate>,
}

/// A job's public snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct JobInfo {
    /// Job id.
    pub id: JobId,
    /// Owning printer.
    pub printer: PrinterId,
    /// Current state.
    pub state: reyin_model::event::JobState,
    /// Why the job is paused, if it is.
    pub pause_reason: Option<PauseReason>,
    /// Human-readable title.
    pub title: String,
    /// Where the job came from.
    pub origin: JobOrigin,
    /// Total labels, if known.
    pub labels_total: Option<u32>,
    /// Labels written to the printer.
    pub labels_sent: u32,
    /// Labels confirmed printed.
    pub labels_confirmed: u32,
    /// Error code, if the job failed.
    pub error: Option<ErrorCode>,
    /// Creation time.
    pub created: OffsetDateTime,
    /// Last update.
    pub updated: OffsetDateTime,
}

/// Filter for [`crate::Manager::jobs`].
#[derive(Clone, Debug, Default)]
pub struct JobFilter {
    /// Only this printer.
    pub printer: Option<PrinterId>,
    /// Only these states (empty = all).
    pub states: Vec<reyin_model::event::JobState>,
    /// At most this many rows.
    pub limit: u32,
    /// Rows before this id in descending `(created_at, id)` order (pagination).
    pub before: Option<JobId>,
}

/// A handle to one printer's actor; cheap to clone.
#[derive(Clone)]
pub struct Printer {
    pub(crate) id: PrinterId,
    pub(crate) inner: Arc<Inner>,
}

impl Printer {
    /// The stable printer id.
    pub fn id(&self) -> &PrinterId {
        &self.id
    }

    /// Name, profile, address and state (from the journal).
    pub async fn info(&self) -> Result<PrinterInfo, Error> {
        self.inner.shared.journal.printer(&self.id).await
    }

    /// What this printer can do, from the driver and profile.
    pub async fn capabilities(&self) -> Result<reyin_model::capabilities::Capabilities, Error> {
        let (profile, driver) = self.inner.profile_and_driver(&self.id).await?;
        Ok(driver.capabilities(&profile))
    }

    /// The raw-payload allow-list of this printer's driver for this printer's profile
    /// (spec DRV-10): the filter the engine itself runs before a raw job is queued, so a
    /// caller that screens a payload earlier (the connector) uses one list, not its own.
    /// `Ok(None)` when the driver takes no raw payloads; an error when the profile or the
    /// driver is unknown. A caller treats both as "raw refused".
    pub async fn raw_filter(&self) -> Result<Option<reyin_model::driver::RawFilter>, Error> {
        let (profile, driver) = self.inner.profile_and_driver(&self.id).await?;
        Ok(driver.raw_filter(&profile))
    }

    /// Whether this printer's driver is safe for values from untrusted
    /// sources (spec DRV-6): `true` only when it passed the shared
    /// hostile-value corpus. Read-only; batch checks it before planning and
    /// core refuses [`SubmitRequest::untrusted_values`] jobs when it is `false`.
    pub async fn automation_safe(&self) -> Result<bool, Error> {
        let (_, driver) = self.inner.profile_and_driver(&self.id).await?;
        Ok(driver.automation_safe())
    }

    /// The physical labels this printer's driver prints for `pages` pages with `copies`
    /// copies each (spec DRV-9), before anything is rendered or encoded. The count
    /// comes from the driver's encoder, so a copy count carried inside the printer
    /// language is included. [`reyin_model::driver::PhysicalLabels::Unknown`] means the driver cannot say; a
    /// caller that enforces a cap must then refuse. Read-only.
    ///
    /// # Errors
    /// The printer or its profile is unknown, the stored settings do not resolve, or
    /// the driver refuses the copy count.
    ///
    /// The caller supplies `pages`: this cannot know that a job is raw or a PDF, so a cap
    /// check must refuse raw jobs itself and pass the real page count.
    ///
    /// `options` are the job's print options and `label` the label document of a label job
    /// (its print defaults count, as in a submit); they are layered over the active media
    /// and the printer's stored settings exactly as a submit does. Only the encoder setup
    /// depends on them, never the count.
    pub async fn physical_labels(
        &self,
        options: &PrintOptions,
        label: Option<&reyin_model::label::LabelDocument>,
        pages: u32,
        copies: u32,
    ) -> Result<reyin_model::driver::PhysicalLabels, Error> {
        let (profile, driver) = self.inner.profile_and_driver(&self.id).await?;
        let row = self.inner.shared.journal.printer_row(&self.id).await?;
        let caps = driver.capabilities(&profile);
        let media = self
            .active_media(options.roll.unwrap_or(reyin_model::options::Roll::Main))
            .await;
        #[cfg(feature = "render")]
        let template = label.map(crate::labels::defaults_of);
        #[cfg(not(feature = "render"))]
        let template = {
            let _ = label;
            None
        };
        let layered = actor::layered_options(options, template, media.as_ref(), &row.settings);
        let resolved = layered.resolve(&caps).map_err(|_| {
            Error::new(
                ErrorCode::EUnsupportedOption,
                "the print options do not resolve for this printer",
            )
        })?;
        crate::pipeline::expected_physical_labels(&*driver, &profile, &resolved, pages, copies)
    }

    /// Live status, or the last known one if the link is down.
    /// While a page-reply driver is printing, return the attempt's latest
    /// observed status so this request cannot consume its completion signals.
    pub async fn status(&self) -> Result<PrinterStatus, Error> {
        actor::command(&self.inner, &self.id, |reply| actor::Command::Status {
            reply,
        })
        .await
    }

    /// The media assigned to `roll`, if any.
    pub async fn active_media(
        &self,
        roll: reyin_model::options::Roll,
    ) -> Option<reyin_model::media::MediaProfile> {
        self.inner
            .shared
            .journal
            .media(&self.id, roll)
            .await
            .ok()
            .flatten()
    }

    /// Assign media to a roll (persisted in the journal).
    pub async fn set_media(
        &self,
        roll: reyin_model::options::Roll,
        media: reyin_model::media::MediaProfile,
    ) -> Result<(), Error> {
        actor::command(&self.inner, &self.id, |reply| actor::Command::SetMedia {
            roll,
            media,
            reply,
        })
        .await
    }

    /// Resolve options, write the driver's settings commands, persist them. Refused with a
    /// retryable `E_TRANSPORT_BUSY` while a job prints, never run between its pages.
    pub async fn apply_settings(&self, opts: &PrintOptions) -> Result<(), Error> {
        actor::command(&self.inner, &self.id, |reply| {
            actor::Command::ApplySettings {
                opts: opts.clone(),
                reply,
            }
        })
        .await
    }

    /// Calibrate media sensors; returns the measured label length when the
    /// language can report one. Refused with a retryable `E_TRANSPORT_BUSY` while a job
    /// prints, never run between its pages.
    pub async fn calibrate(&self) -> Result<Option<Um>, Error> {
        actor::command(&self.inner, &self.id, |reply| actor::Command::Calibrate {
            tracking: None,
            reply,
        })
        .await
    }

    /// Calibrate the sensor for `tracking` stock (TSPL: `GAPDETECT` or `BLINEDETECT`).
    /// Refused as unsupported when the profile has no sensor for it or the driver no
    /// command ([`reyin_model::driver::calibration_commands`]), and with a retryable
    /// `E_TRANSPORT_BUSY` while a job prints (never between its pages). Feeds labels; returns the measured label length when the language reports it.
    pub async fn calibrate_for(&self, tracking: MediaTracking) -> Result<Option<Um>, Error> {
        actor::command(&self.inner, &self.id, |reply| actor::Command::Calibrate {
            tracking: Some(tracking),
            reply,
        })
        .await
    }

    /// Print an identify/self-test label or flash a light. Refused with a retryable
    /// `E_TRANSPORT_BUSY` while a job prints, never run between its pages.
    pub async fn identify(&self) -> Result<(), Error> {
        actor::command(&self.inner, &self.id, |reply| actor::Command::Identify {
            reply,
        })
        .await
    }

    /// Submit a document with default metadata.
    pub async fn submit(&self, doc: Document, opts: PrintOptions) -> Result<Job, Error> {
        self.submit_with(SubmitRequest {
            document: doc,
            options: opts,
            title: String::new(),
            origin: JobOrigin::Api,
            hold: false,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: false,
            value_source: Default::default(),
        })
        .await
    }

    /// Submit a fully described job; returns once it is journaled and queued.
    pub async fn submit_with(&self, req: SubmitRequest) -> Result<Job, Error> {
        let id = actor::command(&self.inner, &self.id, |reply| actor::Command::Submit {
            req,
            reply,
        })
        .await?;
        Ok(Job {
            id,
            inner: Arc::clone(&self.inner),
        })
    }
}

/// A handle to one job; cheap to clone.
#[derive(Clone)]
pub struct Job {
    pub(crate) id: JobId,
    pub(crate) inner: Arc<Inner>,
}

impl Job {
    /// The job id.
    pub fn id(&self) -> JobId {
        self.id
    }

    /// The current snapshot.
    pub async fn info(&self) -> Result<JobInfo, Error> {
        self.inner.shared.journal.job(&self.id).await
    }

    /// Events for this job only, from the bus (live stream).
    pub fn events(&self) -> impl Stream<Item = Event> {
        let id = self.id;
        let rx = self.inner.bus.subscribe();
        futures_util::stream::unfold(rx, move |mut rx| async move {
            loop {
                match rx.recv().await {
                    Ok(event) if event_job(&event) == Some(id) => return Some((event, rx)),
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
    }

    /// Cancel the job (writes the driver's cancel commands if it has any).
    pub async fn cancel(&self) -> Result<(), Error> {
        self.command(|job, reply| actor::Command::CancelJob { job, reply })
            .await
    }

    /// Hold the job (pending → held).
    pub async fn hold(&self) -> Result<(), Error> {
        self.command(|job, reply| actor::Command::HoldJob { job, reply })
            .await
    }

    /// Release a held job back to pending.
    pub async fn release(&self) -> Result<(), Error> {
        self.command(|job, reply| actor::Command::ReleaseJob { job, reply })
            .await
    }

    /// Resume a paused job from `from`.
    pub async fn resume(&self, from: ResumeFrom) -> Result<(), Error> {
        self.command(|job, reply| actor::Command::ResumeJob { job, from, reply })
            .await
    }

    /// Wait until the job reaches a terminal state; returns the snapshot.
    pub async fn wait(&self) -> Result<JobInfo, Error> {
        let mut rx = self.inner.bus.subscribe();
        loop {
            let info = self.info().await?;
            if info.state.is_terminal() {
                return Ok(info);
            }
            // Wait for the next event that could change state.
            match rx.recv().await {
                Ok(Event::JobCompleted { .. })
                | Ok(Event::JobFailed { .. })
                | Ok(Event::JobCanceled { .. })
                | Ok(Event::JobPaused { .. })
                | Ok(Event::JobProgress { .. })
                | Ok(Event::JobQueued { .. })
                | Ok(Event::JobResumed { .. })
                | Ok(Event::JobReconnecting { .. }) => {}
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    return self.info().await;
                }
            }
        }
    }

    async fn command(
        &self,
        make: impl FnOnce(JobId, tokio::sync::oneshot::Sender<Result<(), Error>>) -> actor::Command,
    ) -> Result<(), Error> {
        let row = self.inner.shared.journal.job(&self.id).await?;
        actor::command(&self.inner, &row.printer, |reply| make(self.id, reply)).await
    }
}

/// The job id an event refers to, if any.
fn event_job(event: &Event) -> Option<JobId> {
    match event {
        Event::JobQueued { job, .. }
        | Event::JobProgress { job, .. }
        | Event::JobPaused { job, .. }
        | Event::JobResumed { job, .. }
        | Event::JobReconnecting { job, .. }
        | Event::JobCompleted { job, .. }
        | Event::JobFailed { job, .. }
        | Event::JobCanceled { job, .. } => Some(*job),
        _ => None,
    }
}

/// A bus event (re-exported for stream consumers).
pub use reyin_model::event::Event;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const BATCH: &str = "01HZX5Q7M9T3V8N2K4B6D0F1GA";

    #[test]
    fn origin_batch_serde_round_trip() {
        let origin = JobOrigin::Batch {
            batch: BATCH.into(),
            chunk: 7,
        };
        let json = serde_json::to_value(&origin).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"kind": "batch", "batch": BATCH, "chunk": 7})
        );
        assert_eq!(serde_json::from_value::<JobOrigin>(json).unwrap(), origin);
        // The existing origins keep their wire form.
        assert_eq!(
            serde_json::to_string(&JobOrigin::Api).unwrap(),
            r#"{"kind":"api"}"#
        );
        assert_eq!(
            serde_json::to_string(&JobOrigin::Ipp {
                job_id: 3,
                user: None
            })
            .unwrap(),
            r#"{"kind":"ipp","jobId":3,"user":null}"#
        );
        // Unknown kinds and missing fields are errors, never a silent default.
        assert!(serde_json::from_str::<JobOrigin>(r#"{"kind":"batch","batch":"x"}"#).is_err());
        assert!(serde_json::from_str::<JobOrigin>(r#"{"kind":"nope"}"#).is_err());
    }

    #[test]
    fn origin_validation() {
        assert!(JobOrigin::Api.validate().is_ok());
        let ok = JobOrigin::Batch {
            batch: BATCH.into(),
            chunk: 1,
        };
        assert!(ok.validate().is_ok());
        for bad in [
            JobOrigin::Batch {
                batch: BATCH.to_lowercase(),
                chunk: 1,
            },
            JobOrigin::Batch {
                batch: "../x".into(),
                chunk: 1,
            },
            JobOrigin::Batch {
                batch: String::new(),
                chunk: 1,
            },
            JobOrigin::Batch {
                batch: BATCH.into(),
                chunk: 0,
            },
        ] {
            assert_eq!(
                bad.validate().unwrap_err().code,
                ErrorCode::EUnsupportedOption
            );
        }
    }
}
