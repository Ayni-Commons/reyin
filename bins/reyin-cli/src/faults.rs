//! Parsing for the `--sim-fault` developer helper.
//!
//! `--sim` runs against the in-process simulator; `--sim-fault` scripts faults so
//! pause (exit 4), reconnect and timeout (exit 10) paths can be demonstrated and
//! tested without hardware. The syntax mirrors the `reyin-sim` fault script:
//!
//! ```text
//! paper-out-after-labels=0
//! cover-open-at-bytes=1024,duration-ms=500
//! unplug-at-bytes=0[,replug-after-ms=250][,new-port]
//! power-cycle-at-bytes=0,off-for-ms=250
//! stall-at-bytes=0
//! slow-link=1000
//! drop-replies=0.25
//! ble-disconnect-at-bytes=0
//! ```

use std::time::Duration;

use crate::parse::usage;

/// A parsed specification: a fault plus the bare first value, if any.
struct Spec<'a> {
    first: Option<&'a str>,
    options: Vec<(&'a str, Option<&'a str>)>,
}

impl<'a> Spec<'a> {
    fn parse(spec: &'a str) -> Result<(String, Self), reyin::Error> {
        let mut parts = spec.split(',');
        let head = parts
            .next()
            .ok_or_else(|| usage("--sim-fault needs a fault name"))?;
        let (name, first) = match head.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (head, None),
        };
        let mut options = Vec::new();
        if let Some(value) = first {
            options.push(("", Some(value)));
        }
        for part in parts {
            if part.is_empty() {
                continue;
            }
            match part.split_once('=') {
                Some((key, value)) => options.push((key, Some(value))),
                None => options.push((part, None)),
            }
        }
        Ok((name.to_string(), Self { first, options }))
    }

    fn number(&self, what: &str) -> Result<u64, reyin::Error> {
        let text = self
            .first
            .ok_or_else(|| usage(format!("{what} needs a value")))?;
        text.parse()
            .map_err(|_| usage(format!("{what} must be a number")))
    }

    fn option_bytes(&self, key: &str) -> Result<u64, reyin::Error> {
        let value = self
            .options
            .iter()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| *value)
            .ok_or_else(|| usage(format!("--sim-fault is missing a value for {key:?}")))?;
        value
            .parse()
            .map_err(|_| usage(format!("--sim-fault {key} must be a number")))
    }

    fn option_u64(&self, key: &str) -> Result<Option<u64>, reyin::Error> {
        let Some((_, Some(value))) = self.options.iter().find(|(name, _)| *name == key) else {
            return Ok(None);
        };
        value
            .parse()
            .map(Some)
            .map_err(|_| usage(format!("--sim-fault {key} must be a number")))
    }

    fn flag(&self, key: &str) -> Result<bool, reyin::Error> {
        match self.options.iter().find(|(name, _)| *name == key) {
            None => Ok(false),
            Some((_, None)) => Ok(true),
            Some((_, Some(_))) => Err(usage(format!(
                "--sim-fault {key} is a flag and takes no value"
            ))),
        }
    }
}

/// Parse one `--sim-fault` specification into a simulator fault.
pub(crate) fn parse(spec: &str) -> Result<reyin::sim::Fault, reyin::Error> {
    let (name, spec) = Spec::parse(spec)?;
    match name.as_str() {
        "paper-out-after-labels" => Ok(reyin::sim::Fault::PaperOutAfterLabels(
            u32::try_from(spec.number("--sim-fault paper-out-after-labels")?)
                .map_err(|_| usage("--sim-fault paper-out-after-labels is too large"))?,
        )),
        "ribbon-out-after-labels" => Ok(reyin::sim::Fault::RibbonOutAfterLabels(
            u32::try_from(spec.number("--sim-fault ribbon-out-after-labels")?)
                .map_err(|_| usage("--sim-fault ribbon-out-after-labels is too large"))?,
        )),
        "cover-open-at-bytes" => Ok(reyin::sim::Fault::CoverOpenAt {
            after_bytes: spec.number("--sim-fault cover-open-at-bytes")?,
            duration: Duration::from_millis(spec.option_bytes("duration-ms")?),
        }),
        "unplug-at-bytes" => Ok(reyin::sim::Fault::UnplugAt {
            after_bytes: spec.option_bytes("")?,
            replug_after: spec
                .option_u64("replug-after-ms")?
                .map(Duration::from_millis),
            new_port: spec.flag("new-port")?,
        }),
        "power-cycle-at-bytes" => Ok(reyin::sim::Fault::PowerCycleAt {
            after_bytes: spec.option_bytes("")?,
            off_for: Duration::from_millis(spec.option_bytes("off-for-ms")?),
        }),
        "stall-at-bytes" => Ok(reyin::sim::Fault::StallAt {
            after_bytes: spec.option_bytes("")?,
        }),
        "ble-disconnect-at-bytes" => Ok(reyin::sim::Fault::BleDisconnectAt {
            after_bytes: spec.option_bytes("")?,
        }),
        "slow-link" => {
            let rate = u32::try_from(spec.number("--sim-fault slow-link")?)
                .map_err(|_| usage("--sim-fault slow-link is too large"))?;
            if rate == 0 {
                return Err(usage("--sim-fault slow-link needs a positive rate"));
            }
            Ok(reyin::sim::Fault::SlowLink {
                bytes_per_sec: rate,
            })
        }
        "drop-replies" => {
            let probability: f32 = spec
                .first
                .unwrap_or_default()
                .parse()
                .map_err(|_| usage("--sim-fault drop-replies needs a probability 0.0..=1.0"))?;
            if !probability.is_finite() || !(0.0..=1.0).contains(&probability) {
                return Err(usage(
                    "--sim-fault drop-replies needs a probability 0.0..=1.0",
                ));
            }
            Ok(reyin::sim::Fault::DropReplies { probability })
        }
        _ => Err(usage(format!(
            "unknown --sim-fault {name:?}; allowed: paper-out-after-labels, ribbon-out-after-labels, cover-open-at-bytes, unplug-at-bytes, power-cycle-at-bytes, stall-at-bytes, ble-disconnect-at-bytes, slow-link, drop-replies"
        ))),
    }
}

/// Build the simulator faults for a set of specifications.
pub(crate) fn parse_all(specs: &[String]) -> Result<Vec<reyin::sim::Fault>, reyin::Error> {
    if specs.len() > 16 {
        return Err(usage("too many --sim-fault entries (at most 16)"));
    }
    specs.iter().map(|spec| parse(spec)).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_syntax() {
        assert!(matches!(
            parse("paper-out-after-labels=0").unwrap(),
            reyin::sim::Fault::PaperOutAfterLabels(0)
        ));
        assert!(matches!(
            parse("stall-at-bytes=1024").unwrap(),
            reyin::sim::Fault::StallAt { after_bytes: 1024 }
        ));
        assert!(matches!(
            parse("unplug-at-bytes=0,replug-after-ms=250,new-port").unwrap(),
            reyin::sim::Fault::UnplugAt {
                after_bytes: 0,
                replug_after: Some(_),
                new_port: true
            }
        ));
        assert!(matches!(
            parse("cover-open-at-bytes=10,duration-ms=500").unwrap(),
            reyin::sim::Fault::CoverOpenAt {
                after_bytes: 10,
                ..
            }
        ));
        assert!(matches!(
            parse("drop-replies=0.25").unwrap(),
            reyin::sim::Fault::DropReplies { .. }
        ));
        assert!(matches!(
            parse("slow-link=1000").unwrap(),
            reyin::sim::Fault::SlowLink {
                bytes_per_sec: 1000
            }
        ));
    }

    #[test]
    fn rejects_invalid_specifications() {
        for spec in [
            "nope=1",
            "paper-out-after-labels=x",
            "stall-at-bytes",
            "slow-link=0",
            "drop-replies=2.0",
            "unplug-at-bytes=0,new-port=yes",
        ] {
            assert!(parse(spec).is_err(), "{spec} must be rejected");
        }
    }

    #[test]
    fn parses_remaining_fault_types() {
        assert!(matches!(
            parse("ribbon-out-after-labels=3").unwrap(),
            reyin::sim::Fault::RibbonOutAfterLabels(3)
        ));
        assert!(matches!(
            parse("power-cycle-at-bytes=0,off-for-ms=250").unwrap(),
            reyin::sim::Fault::PowerCycleAt { after_bytes: 0, .. }
        ));
        assert!(matches!(
            parse("ble-disconnect-at-bytes=0").unwrap(),
            reyin::sim::Fault::BleDisconnectAt { after_bytes: 0 }
        ));
    }

    #[test]
    fn rejects_missing_options_and_bad_ranges() {
        for spec in [
            "cover-open-at-bytes=10",
            "power-cycle-at-bytes=0",
            "slow-link=4294967296",
            "ribbon-out-after-labels=4294967296",
            "drop-replies=NaN",
            "unplug-at-bytes=0,replug-after-ms=x",
        ] {
            assert!(parse(spec).is_err(), "{spec} must be rejected");
        }
    }

    #[test]
    fn parse_all_caps_at_sixteen() {
        let mut specs: Vec<String> = (0..16).map(|i| format!("stall-at-bytes={i}")).collect();
        assert!(parse_all(&specs).is_ok());
        specs.push("stall-at-bytes=16".to_string());
        assert!(parse_all(&specs).is_err());
    }
}
