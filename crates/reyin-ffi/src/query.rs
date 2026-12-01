//! Fixed-storage job filters; arbitrary JSON collections never reach this DTO.
#![deny(unsafe_code)]
use reyin_model::{
    Error, ErrorCode,
    event::JobState,
    ids::{JobId, PrinterId},
};
use serde::{
    Deserialize, Deserializer,
    de::{SeqAccess, Visitor},
};
#[derive(Default)]
struct States([Option<JobState>; 16]);
impl<'de> Deserialize<'de> for States {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fixed;
        impl<'de> Visitor<'de> for Fixed {
            type Value = States;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("at most16job states")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<States, A::Error> {
                let mut result = States::default();
                for slot in &mut result.0 {
                    match seq.next_element::<JobState>()? {
                        Some(state) => *slot = Some(state),
                        None => return Ok(result),
                    }
                }
                if seq.next_element::<JobState>()?.is_some() {
                    return Err(serde::de::Error::custom("too many FFI filter states"));
                }
                Ok(result)
            }
        }
        deserializer.deserialize_seq(Fixed)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Filter {
    printer: Option<PrinterId>,
    #[serde(default)]
    states: States,
    limit: u32,
    before: Option<JobId>,
}
impl crate::wire::FixedInput for Filter {}
impl Filter {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if !(1..=256).contains(&self.limit)
            || self
                .printer
                .as_ref()
                .is_some_and(|id| id.0.len() > 4096 || id.0.contains('\0'))
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "invalid FFI job filter",
            ));
        }
        Ok(())
    }
    #[cfg(feature = "runtime")]
    pub(crate) fn core(&self) -> reyin::JobFilter {
        reyin::JobFilter {
            printer: self.printer.clone(),
            states: self.states.0.iter().flatten().copied().collect(),
            limit: self.limit,
            before: self.before,
        }
    }
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn filter_storage_and_limits_are_fixed_before_core_queries() {
        let parse = |text: &str| serde_json::from_str::<Filter>(text);
        assert!(
            parse(
                r#"{"limit":256,"states":["held","paused"],"before":"00000000000000000000000000"}"#
            )
            .unwrap()
            .validate()
            .is_ok()
        );
        for text in [
            r#"{"limit":0}"#,
            r#"{"limit":257}"#,
            r#"{"limit":1,"printer":"bad\u0000id"}"#,
        ] {
            assert!(parse(text).unwrap().validate().is_err());
        }
        for text in [
            r#"{"limit":1,"unknown":0}"#,
            r#"{"limit":1,"states":["unknown"]}"#,
            r#"{"limit":1,"before":"invalid"}"#,
        ] {
            assert!(parse(text).is_err());
        }
        let repeated = std::iter::repeat_n("\"held\"", 16)
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse(&format!("{{\"limit\":1,\"states\":[{repeated}]}}")).is_ok());
        assert!(parse(&format!("{{\"limit\":1,\"states\":[{repeated},\"held\"]}}")).is_err());
    }
}
