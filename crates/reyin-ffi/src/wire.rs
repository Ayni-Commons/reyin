//! Capped serialization and parsing for fixed-size boundary DTOs.
#![deny(unsafe_code)]
use crate::{
    budget::{Budget, Reservation},
    input::{self, Input},
};
use reyin_model::{Error, ErrorCode};
use serde::{Serialize, de::DeserializeOwned};
use std::io::Write;
pub(crate) const MAX_JSON: usize = 1024 * 1024;
/// Closed-to-consumers marker for DTOs with bounded scalar or fixed-array storage only.
/// Value, arbitrary collections and label documents require separate admission.
pub(crate) trait FixedInput: DeserializeOwned {}
impl FixedInput for reyin_model::options::PrintOptions {}
pub(crate) struct Parsed<T> {
    pub(crate) value: T,
    _bytes: Reservation,
}
/// For fixed DTOs with bounded scalar strings, never generic Value/collections.
/// Retain scratch/decoded-string admission through the typed handoff.
pub(crate) fn parse_fixed<T: FixedInput>(
    input: &Input,
    budget: &Budget,
) -> Result<Parsed<T>, Error> {
    input::check_json_depth(input.bytes(), MAX_JSON, 32)?;
    let charge = input
        .bytes()
        .len()
        .checked_mul(8)
        .and_then(|n| n.checked_add(4096))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::EDocumentTooLarge,
                "FFI JSON admission exceeds limit",
            )
        })?;
    let bytes = budget.reserve(charge)?;
    let value = serde_json::from_slice(input.bytes())
        .map_err(|_| Error::new(ErrorCode::EInvalidDocument, "invalid FFI JSON argument"))?;
    Ok(Parsed {
        value,
        _bytes: bytes,
    })
}
struct Writer {
    data: Vec<u8>,
    exceeded: bool,
}
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .data
            .len()
            .checked_add(bytes.len())
            .is_none_or(|n| n > MAX_JSON)
        {
            self.exceeded = true;
            return Err(std::io::Error::other("FFI JSON output exceeds limit"));
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub(crate) struct Json {
    data: Vec<u8>,
    _bytes: Reservation,
}
impl Json {
    pub(crate) fn text(&self) -> Result<&str, Error> {
        std::str::from_utf8(&self.data)
            .map_err(|_| Error::new(ErrorCode::EInternal, "FFI output UTF8 failed"))
    }
}
/// Preallocated callback buffer: admitted before queueing any operation.
/// Serialization cannot grow past its reservation or require an owned C string.
pub(crate) struct Output {
    writer: Writer,
    _bytes: Reservation,
}
impl Output {
    pub(crate) fn new(budget: &Budget) -> Result<Self, Error> {
        let bytes = budget.reserve(MAX_JSON + 1)?;
        let mut data = Vec::new();
        data.try_reserve_exact(MAX_JSON + 1).map_err(|_| {
            Error::new(
                ErrorCode::EDocumentTooLarge,
                "FFI completion allocation failed",
            )
        })?;
        data.extend_from_slice(b"{}");
        Ok(Self {
            writer: Writer {
                data,
                exceeded: false,
            },
            _bytes: bytes,
        })
    }
    pub(crate) fn reset(&mut self) {
        self.writer.data.clear();
        self.writer.data.extend_from_slice(b"{}");
        self.writer.exceeded = false;
    }
    pub(crate) fn write<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.writer.data.clear();
        self.writer.exceeded = false;
        serde_json::to_writer(&mut self.writer, value).map_err(|_| {
            if self.writer.exceeded {
                Error::new(
                    ErrorCode::EDocumentTooLarge,
                    "FFI completion JSON exceeds limit",
                )
            } else {
                Error::new(ErrorCode::EInternal, "FFI completion serialization failed")
            }
        })
    }
    pub(crate) fn error(&mut self, error: &Error, number: i32) -> Result<(), Error> {
        #[derive(Serialize)]
        struct View<'a> {
            code: &'a str,
            message: &'a str,
            retryable: bool,
        }
        let mut end = error.message.len().min(1024);
        while !error.message.is_char_boundary(end) {
            end -= 1;
        }
        self.write(&View {
            code: if number == 23 {
                "E_INTERNAL"
            } else {
                error.code.as_str()
            },
            message: &error.message[..end],
            retryable: number != 23 && error.retryable,
        })
    }
    pub(crate) fn into_owned(mut self) -> Result<(std::ffi::CString, Reservation), Error> {
        self.writer.data.push(0);
        let text = std::ffi::CString::from_vec_with_nul(self.writer.data)
            .map_err(|_| Error::new(ErrorCode::EInternal, "invalid FFI owned response"))?;
        Ok((text, self._bytes))
    }
    pub(crate) fn c_str(&mut self) -> Result<&std::ffi::CStr, Error> {
        self.writer.data.push(0);
        std::ffi::CStr::from_bytes_with_nul(&self.writer.data)
            .map_err(|_| Error::new(ErrorCode::EInternal, "invalid FFI completion JSON"))
    }
}
pub(crate) fn encode<T: Serialize + ?Sized>(value: &T, budget: &Budget) -> Result<Json, Error> {
    let bytes = budget.reserve(MAX_JSON + 1)?;
    let mut writer = Writer {
        data: Vec::new(),
        exceeded: false,
    };
    writer
        .data
        .try_reserve_exact(MAX_JSON + 1)
        .map_err(|_| Error::new(ErrorCode::EDocumentTooLarge, "FFI output allocation failed"))?;
    if serde_json::to_writer(&mut writer, value).is_err() {
        return Err(if writer.exceeded {
            Error::new(
                ErrorCode::EDocumentTooLarge,
                "FFI output JSON exceeds limit",
            )
        } else {
            Error::new(ErrorCode::EInternal, "FFI output serialization failed")
        });
    }
    Ok(Json {
        data: writer.data,
        _bytes: bytes,
    })
}
#[cfg(feature = "runtime")]
pub(crate) struct PrinterView<'a>(pub(crate) &'a reyin::PrinterInfo);
#[cfg(feature = "runtime")]
impl Serialize for PrinterView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let p = self.0;
        let mut out = serializer.serialize_struct("PrinterInfo", 7)?;
        out.serialize_field("id", &p.id)?;
        out.serialize_field("name", &p.name)?;
        out.serialize_field("profileId", &p.profile_id)?;
        out.serialize_field("address", &p.address)?;
        out.serialize_field("state", &p.state)?;
        out.serialize_field("needsSetup", &p.needs_setup)?;
        out.serialize_field("lastSeen", &p.last_seen.map(Timestamp))?;
        out.end()
    }
}
#[cfg(feature = "runtime")]
pub(crate) struct Printers<'a>(pub(crate) &'a [reyin::PrinterInfo]);
#[cfg(feature = "runtime")]
impl Serialize for Printers<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut out = serializer.serialize_seq(Some(self.0.len()))?;
        for p in self.0 {
            out.serialize_element(&PrinterView(p))?;
        }
        out.end()
    }
}
#[cfg(feature = "runtime")]
pub(crate) struct Jobs<'a>(pub(crate) &'a [reyin::JobInfo]);
#[cfg(feature = "runtime")]
impl Serialize for Jobs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut out = serializer.serialize_seq(Some(self.0.len()))?;
        for job in self.0 {
            out.serialize_element(&JobView(job))?;
        }
        out.end()
    }
}
#[cfg(feature = "runtime")]
struct Timestamp(time::OffsetDateTime);
#[cfg(feature = "runtime")]
impl Serialize for Timestamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut buffer = [0_u8; 64];
        let mut output = std::io::Cursor::new(buffer.as_mut_slice());
        let len = self
            .0
            .format_into(&mut output, &time::format_description::well_known::Rfc3339)
            .map_err(|_| serde::ser::Error::custom("invalid FFI timestamp"))?;
        let text = std::str::from_utf8(&buffer[..len])
            .map_err(|_| serde::ser::Error::custom("invalid FFI timestamp UTF8"))?;
        serializer.serialize_str(text)
    }
}
#[cfg(feature = "runtime")]
pub(crate) struct JobView<'a>(pub(crate) &'a reyin::JobInfo);
#[cfg(feature = "runtime")]
impl Serialize for JobView<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let p = self.0;
        let mut out = serializer.serialize_struct("JobInfo", 12)?;
        out.serialize_field("id", &p.id)?;
        out.serialize_field("printer", &p.printer)?;
        out.serialize_field("state", &p.state)?;
        out.serialize_field("pauseReason", &p.pause_reason)?;
        out.serialize_field("title", &p.title)?;
        out.serialize_field("origin", &p.origin)?;
        out.serialize_field("labelsTotal", &p.labels_total)?;
        out.serialize_field("labelsSent", &p.labels_sent)?;
        out.serialize_field("labelsConfirmed", &p.labels_confirmed)?;
        out.serialize_field("error", &p.error)?;
        out.serialize_field("created", &Timestamp(p.created))?;
        out.serialize_field("updated", &Timestamp(p.updated))?;
        out.end()
    }
}
#[cfg(test)]
#[allow(unsafe_code, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::budget::Counter;
    #[test]
    fn capped_output_rejects_growth_and_releases_its_reservation() {
        let budget = Budget::new(Counter::new(MAX_JSON + 1), MAX_JSON + 1);
        assert_eq!(
            encode(&"x".repeat(MAX_JSON), &budget).err().unwrap().code,
            ErrorCode::EDocumentTooLarge
        );
        assert!(budget.reserve(MAX_JSON + 1).is_ok());
        let result = encode(&"a\0é", &budget).unwrap();
        assert_eq!(
            serde_json::from_str::<String>(result.text().unwrap()).unwrap(),
            "a\0é"
        );
        drop(result);
        assert!(budget.reserve(MAX_JSON + 1).is_ok());
    }
    #[test]
    fn parse_errors_are_fixed_and_reservations_roll_back() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Scalar {
            value: String,
        }
        impl FixedInput for Scalar {}
        let budget = Budget::new(Counter::new(8192), 8192);
        let source = br#"{"value":1,"private-marker":"x"}"#;
        // SAFETY: immutable byte slice supplies the exact accepted range.
        let input =
            unsafe { crate::input::copy_bytes(source.as_ptr(), source.len(), 128, &budget) }
                .unwrap();
        let error = parse_fixed::<Scalar>(&input, &budget).err().unwrap();
        assert_eq!(error.message, "invalid FFI JSON argument");
        drop(input);
        assert!(budget.reserve(8192).is_ok());
        let source = br#"{"value":"ok"}"#;
        // SAFETY: immutable slice supplies the exact accepted input range.
        let input =
            unsafe { crate::input::copy_bytes(source.as_ptr(), source.len(), 128, &budget) }
                .unwrap();
        assert_eq!(
            parse_fixed::<Scalar>(&input, &budget).unwrap().value.value,
            "ok"
        );
    }
}
