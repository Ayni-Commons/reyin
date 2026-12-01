//! The render context: everything resolution needs beyond the template and records.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time_tz::Tz;

use crate::Locale;

/// Everything `Engine::resolve` needs that is not in the template or the records.
///
/// `now` is pinned per job by `reyin-core` (the job's render time) so that dates are
/// deterministic across reprints.
#[derive(Clone, Debug)]
pub struct RenderContext {
    /// The pinned "current" time for this resolution.
    pub now: OffsetDateTime,
    /// The time zone dates and `today` rules are evaluated in.
    ///
    /// Held by reference because `time_tz::Tz` is not `Clone`; every zone in the IANA
    /// database is available as a `&'static Tz` via `time_tz::timezones::get_by_name`.
    pub timezone: &'static Tz,
    /// The locale for TR35 date formatting and (in future) locale-aware functions.
    pub locale: Locale,
    /// Where counter values come from.
    pub counters: CounterSource,
    /// The record values come from an untrusted source (a data file, a webhook, a
    /// poll or control API input; `SubmitRequest::untrusted_values` in `reyin-core`).
    ///
    /// When `true`, resolution refuses any raw printer-command element
    /// ([`TemplateError::RawElementUntrusted`](crate::TemplateError::RawElementUntrusted)),
    /// whatever it contains, because raw data reaches the printer as bytes. Defaults to
    /// `false` (data typed by the editor's own user). Callers never lower it for
    /// external data.
    pub untrusted_values: bool,
}

/// The machine's IANA zone, read once per run (cached), or UTC when the platform
/// cannot name one. The shared helper keeps the editor preview and the print path
/// on the same zone; it reads the OS zone (`/etc/localtime`, the Windows registry
/// or the browser's `Intl`), never the `TZ` environment variable.
pub fn local_timezone() -> &'static Tz {
    static LOCAL: std::sync::OnceLock<&'static Tz> = std::sync::OnceLock::new();
    LOCAL.get_or_init(|| local_timezone_with(|| time_tz::system::get_timezone().ok()))
}

/// `lookup`'s zone, or UTC when it cannot name one. Separated so the fallback is
/// testable without a platform that fails.
fn local_timezone_with(lookup: impl FnOnce() -> Option<&'static Tz>) -> &'static Tz {
    lookup().unwrap_or_else(utc_timezone)
}

/// UTC as a `Tz`.
pub fn utc_timezone() -> &'static Tz {
    static UTC: std::sync::OnceLock<&'static Tz> = std::sync::OnceLock::new();
    UTC.get_or_init(|| time_tz::timezones::get_by_name("UTC").expect("UTC is in the IANA database"))
}

impl RenderContext {
    /// A context with a fixed time (2024-01-01T00:00:00Z), UTC, locale `en` and empty
    /// local counters. Useful in tests and examples; production callers pin the job's
    /// render time and the device's time zone.
    pub fn fixed() -> Self {
        Self {
            now: OffsetDateTime::from_unix_timestamp(1_704_067_200)
                .expect("2024-01-01T00:00:00Z is in range"),
            timezone: utc_timezone(),
            locale: "en".parse().expect("`en` is a valid locale"),
            counters: CounterSource::default(),
            untrusted_values: false,
        }
    }

    /// Mark the record values as coming from an untrusted source (see
    /// [`RenderContext::untrusted_values`]).
    #[must_use]
    pub fn with_untrusted_values(mut self, untrusted: bool) -> Self {
        self.untrusted_values = untrusted;
        self
    }

    /// Look up an IANA time zone by name (`Europe/Lisbon`, `UTC`, …).
    pub fn timezone(name: &str) -> Option<&'static Tz> {
        time_tz::timezones::get_by_name(name)
    }
}

/// Where counter values come from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "kebab-case")]
pub enum CounterSource {
    /// Counters continue from locally journaled values: counter name → next value.
    Local(BTreeMap<String, i64>),
    /// `reyin-core` allocated a block from the sync hub: counter name → block.
    ///
    /// A block holds `count` values starting at `start`, incrementing by `step`.
    /// Resolving more records than the block holds is an error (the values would not
    /// be unique across devices).
    Allocated(BTreeMap<String, CounterBlock>),
}

impl Default for CounterSource {
    fn default() -> Self {
        CounterSource::Local(BTreeMap::new())
    }
}

/// A block of counter values allocated from the sync hub.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CounterBlock {
    /// First value of the block.
    pub start: i64,
    /// Increment between consecutive values.
    pub step: i64,
    /// How many values the block holds.
    pub count: u64,
}

impl CounterBlock {
    /// The value for the `index`-th use (0-based); `None` past `count`.
    pub(crate) fn value_at(&self, index: u64) -> Option<i64> {
        if index >= self.count {
            return None;
        }
        let delta = i64::try_from(index).ok()?.checked_mul(self.step)?;
        self.start.checked_add(delta)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_zone_that_cannot_be_named_falls_back_to_utc() {
        assert!(std::ptr::eq(local_timezone_with(|| None), utc_timezone()));
        let lisbon = RenderContext::timezone("Europe/Lisbon").expect("Lisbon is in the database");
        assert!(std::ptr::eq(local_timezone_with(|| Some(lisbon)), lisbon));
    }

    #[test]
    fn block_values() {
        let block = CounterBlock {
            start: 1000,
            step: 7,
            count: 3,
        };
        assert_eq!(block.value_at(0), Some(1000));
        assert_eq!(block.value_at(2), Some(1014));
        assert_eq!(block.value_at(3), None);
        let neg = CounterBlock {
            start: i64::MAX - 1,
            step: 10,
            count: 2,
        };
        assert_eq!(neg.value_at(0), Some(i64::MAX - 1));
        assert_eq!(neg.value_at(1), None); // overflow: fail closed
    }
}
