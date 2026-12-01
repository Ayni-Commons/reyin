//! TR35 date/time formatting through `icu_datetime` patterns.
//!
//! Pattern formatting loads exactly the name data the pattern needs
//! (`FixedCalendarDateTimeNames::load_for_pattern`). Its provider bound spans datetime
//! and decimal data, so [`ComboBaked`] delegates datetime markers to
//! `icu_datetime`'s baked provider and decimal markers to `icu_decimal`'s. Both
//! provider modules are explicitly unstable in ICU4X; this module is the single place
//! the crate touches them.

use icu_calendar::Date as IcuDate;
use icu_calendar::Gregorian;
use icu_datetime::fieldsets::YMDET;
use icu_datetime::input::{DateTime as IcuDateTime, Time as IcuTime};
use icu_datetime::pattern::{DateTimePattern, FixedCalendarDateTimeNames};
use icu_datetime::provider::names::DatetimeNamesDayperiodV1;
use icu_datetime::provider::names::DatetimeNamesMonthGregorianV1;
use icu_datetime::provider::names::DatetimeNamesWeekdayV1;
use icu_datetime::provider::names::DatetimeNamesYearGregorianV1;
use icu_datetime::provider::time_zones::TimezoneNamesCitiesOverrideV1;
use icu_datetime::provider::time_zones::TimezoneNamesCitiesRootV1;
use icu_datetime::provider::time_zones::TimezoneNamesEssentialsV1;
use icu_datetime::provider::time_zones::TimezoneNamesGenericLongV1;
use icu_datetime::provider::time_zones::TimezoneNamesGenericShortV1;
use icu_datetime::provider::time_zones::TimezoneNamesLocationsOverrideV1;
use icu_datetime::provider::time_zones::TimezoneNamesLocationsRootV1;
use icu_datetime::provider::time_zones::TimezoneNamesSpecificLongV1;
use icu_datetime::provider::time_zones::TimezoneNamesSpecificShortV1;
use icu_datetime::provider::time_zones::TimezoneNamesStandardLongV1;
use icu_decimal::provider::DecimalDigitsV1;
use icu_decimal::provider::DecimalSymbolsV1;
use icu_locale_core::Locale;
use icu_provider::DataProvider;
use icu_provider::DataRequest;
use icu_provider::DataResponse;
use icu_time::provider::TimezonePeriodsV1;
use time::OffsetDateTime;
use writeable::TryWriteable as _;

/// A provider that satisfies `load_for_pattern` by delegating datetime markers to
/// `icu_datetime`'s baked data and decimal markers to `icu_decimal`'s.
struct ComboBaked;

macro_rules! delegate_datetime {
    ($($marker:ty),* $(,)?) => {
        $(
            impl DataProvider<$marker> for ComboBaked {
                fn load(
                    &self,
                    req: DataRequest,
                ) -> Result<DataResponse<$marker>, icu_provider::DataError> {
                    DataProvider::load(&icu_datetime::provider::Baked, req)
                }
            }
        )*
    };
}

macro_rules! delegate_decimal {
    ($($marker:ty),* $(,)?) => {
        $(
            impl DataProvider<$marker> for ComboBaked {
                fn load(
                    &self,
                    req: DataRequest,
                ) -> Result<DataResponse<$marker>, icu_provider::DataError> {
                    DataProvider::load(&icu_decimal::provider::Baked, req)
                }
            }
        )*
    };
}

delegate_datetime!(
    DatetimeNamesYearGregorianV1,
    DatetimeNamesMonthGregorianV1,
    DatetimeNamesWeekdayV1,
    DatetimeNamesDayperiodV1,
    TimezoneNamesEssentialsV1,
    TimezoneNamesLocationsOverrideV1,
    TimezoneNamesLocationsRootV1,
    TimezoneNamesCitiesOverrideV1,
    TimezoneNamesCitiesRootV1,
    TimezoneNamesGenericLongV1,
    TimezoneNamesGenericShortV1,
    TimezoneNamesStandardLongV1,
    TimezoneNamesSpecificLongV1,
    TimezoneNamesSpecificShortV1,
    TimezonePeriodsV1,
);
delegate_decimal!(DecimalSymbolsV1, DecimalDigitsV1);

/// Format `dt` with a Unicode TR35 pattern (for example `dd/MM/y`, `EEE dd/MM`),
/// localized for `locale`. Gregorian calendar; the wall time and offset of `dt` are
/// used as-is (the caller pins the time zone).
pub(crate) fn format_date(
    pattern: &str,
    dt: OffsetDateTime,
    locale: &Locale,
) -> Result<String, String> {
    if pattern.trim().is_empty() {
        return Err("date pattern is empty".into());
    }
    let pattern = DateTimePattern::try_from_pattern_str(pattern).map_err(|e| format!("{e}"))?;
    let mut names: FixedCalendarDateTimeNames<Gregorian, YMDET> =
        FixedCalendarDateTimeNames::try_new(locale.clone().into())
            .map_err(|e| format!("could not load date names data: {e}"))?;
    let formatter = names
        .load_for_pattern(&ComboBaked, &pattern)
        .map_err(|e| format!("invalid date pattern `{pattern}`: {e}"))?;
    let date = IcuDate::try_new_gregorian(dt.year(), u8::from(dt.month()), dt.day())
        .map_err(|e| format!("date is out of range: {e}"))?;
    let time = IcuTime::try_new(dt.hour(), dt.minute(), dt.second(), dt.nanosecond())
        .map_err(|e| format!("time is out of range: {e}"))?;
    let formatted = formatter.format(&IcuDateTime { date, time });
    formatted
        .try_write_to_string()
        .map(|cow| cow.into_owned())
        .map_err(|(e, _)| friendly_error(&e.to_string()))
}

/// Reword ICU's formatter errors into actionable messages.
fn friendly_error(raw: &str) -> String {
    if raw.contains("does not support the field") {
        return "date pattern uses an unsupported field (only year, month, day, weekday and                 time fields are supported; eras, weeks, quarters, fractional seconds and time                 zones are not)"
            .to_string();
    }
    format!("could not format date: {raw}")
}

/// Validate a TR35 pattern without formatting anything.
pub(crate) fn check_date_pattern(pattern: &str) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("date pattern is empty".into());
    }
    // Dry-run the format with a fixed date so unsupported fields (eras, weeks, time
    // zones, …) are rejected here rather than at resolve time.
    let probe = time::macros::datetime!(2024-01-02 15:04:05 UTC);
    let locale: crate::Locale = "en".parse().map_err(|e| format!("{e}"))?;
    format_date(pattern, probe, &locale).map(|_| ())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn formats_day_month_year() {
        let dt = datetime!(2026-11-01 15:04:05 UTC);
        let locale: Locale = "en-US".parse().unwrap();
        assert_eq!(format_date("dd/MM/y", dt, &locale).unwrap(), "01/11/2026");
        assert_eq!(
            format_date("yyyy-MM-dd", dt, &locale).unwrap(),
            "2026-11-01"
        );
    }

    #[test]
    fn formats_weekday_and_time() {
        let dt = datetime!(2026-11-01 15:04:05 UTC); // a Sunday
        let en: Locale = "en-US".parse().unwrap();
        assert_eq!(format_date("EEE", dt, &en).unwrap(), "Sun");
        assert_eq!(format_date("HH:mm", dt, &en).unwrap(), "15:04");
        let pt: Locale = "pt-BR".parse().unwrap();
        assert_eq!(format_date("EEE", dt, &pt).unwrap(), "dom.");
    }

    #[test]
    fn month_names_are_localized() {
        let dt = datetime!(2026-11-01 15:04:05 UTC);
        let en: Locale = "en-US".parse().unwrap();
        let pt: Locale = "pt-BR".parse().unwrap();
        assert_eq!(format_date("MMM", dt, &en).unwrap(), "Nov");
        assert_eq!(format_date("MMMM", dt, &pt).unwrap(), "novembro");
    }

    #[test]
    fn invalid_pattern_errors() {
        let dt = datetime!(2026-11-01 15:04:05 UTC);
        let locale: Locale = "en-US".parse().unwrap();
        assert!(format_date("", dt, &locale).is_err());
        assert!(format_date("not a pattern qqqq", dt, &locale).is_err());
    }
}
