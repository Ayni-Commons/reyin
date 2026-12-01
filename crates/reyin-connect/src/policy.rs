//! Local connector policy and effective permissions.

use ciborium::Value;
use serde::{Deserialize, Serialize};

use crate::codec::{as_array, as_bool, as_text, as_u32, field, map_entries};
use crate::message::MessageError;

/// Quiet hours in local time. The window is start inclusive and end exclusive;
/// when start equals end there is no quiet window. Hours wrap at midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietHours {
    /// Start hour (0-23).
    pub start: u8,
    /// End hour (0-23).
    pub end: u8,
}

/// Policy configured on the connector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalPolicy {
    /// Locally exposed printer ids.
    pub exposed: Vec<String>,
    /// Allow raw jobs.
    pub allow_raw: bool,
    /// Allow native jobs.
    pub allow_native: bool,
    /// Allow remote settings changes.
    pub allow_remote_settings: bool,
    /// Maximum payload size in MiB.
    pub max_payload_mib: u32,
    /// Require a local confirmation before reprinting.
    pub require_local_confirm_reprint: bool,
    /// Optional quiet hours.
    pub quiet_hours: Option<QuietHours>,
    /// Offset from UTC in minutes used to evaluate quiet hours.
    #[serde(default)]
    pub utc_offset_minutes: i32,
}

impl Default for LocalPolicy {
    fn default() -> Self {
        Self {
            exposed: Vec::new(),
            allow_raw: false,
            allow_native: false,
            allow_remote_settings: false,
            max_payload_mib: 64,
            require_local_confirm_reprint: false,
            quiet_hours: None,
            utc_offset_minutes: 0,
        }
    }
}

impl LocalPolicy {
    /// Reject a configuration the connector cannot enforce.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(quiet) = self.quiet_hours
            && (quiet.start > 23 || quiet.end > 23)
        {
            return Err("quiet hours must be within 0..=23".into());
        }
        if !(-48 * 60..=48 * 60).contains(&self.utc_offset_minutes) {
            return Err("utc offset must be within -48 h..=48 h".into());
        }
        if self.exposed.iter().any(|printer| printer.is_empty()) {
            return Err("exposed printer ids must not be empty".into());
        }
        Ok(())
    }
}

/// Policy delivered by the relay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPolicy {
    /// Server-exposed printer ids.
    pub exposed: Vec<String>,
    /// Server-side raw permission.
    pub allow_raw: bool,
    /// Server-side native permission.
    pub allow_native: bool,
    /// Server-side settings permission.
    pub allow_remote_settings: bool,
    /// Server-side payload cap.
    pub max_payload_mib: u32,
    /// Server-side confirmation requirement.
    pub require_confirm_reprint: bool,
}

impl ServerPolicy {
    /// Parse a policy map from a welcome or a policy push, with bounds.
    pub fn parse(value: &Value) -> Result<Self, MessageError> {
        let map = map_entries(value).ok_or(MessageError::Malformed)?;
        let boolean = |key: &str| {
            field(map, key)
                .and_then(as_bool)
                .ok_or(MessageError::Malformed)
        };
        let exposed = as_array(field(map, "exposed").ok_or(MessageError::Malformed)?)
            .ok_or(MessageError::Malformed)?
            .iter()
            .map(|item| {
                let printer = as_text(item).ok_or(MessageError::Malformed)?;
                if printer.is_empty() || printer.len() > crate::message::MAX_ID_LEN {
                    return Err(MessageError::Bounds("exposed printer id"));
                }
                Ok(printer.to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if exposed.len() > crate::message::MAX_INVENTORY_PRINTERS {
            return Err(MessageError::Bounds("exposed printer count"));
        }
        let max_payload_mib = field(map, "max_payload_mib")
            .and_then(as_u32)
            .ok_or(MessageError::Malformed)?;
        Ok(Self {
            exposed,
            allow_raw: boolean("allow_raw")?,
            allow_native: boolean("allow_native")?,
            allow_remote_settings: boolean("allow_remote_settings")?,
            max_payload_mib,
            require_confirm_reprint: boolean("require_confirm_reprint")?,
        })
    }

    /// The wire value.
    pub fn value(&self) -> Value {
        Value::Map(vec![
            (
                Value::Text("exposed".into()),
                Value::Array(self.exposed.iter().cloned().map(Value::Text).collect()),
            ),
            (Value::Text("allow_raw".into()), Value::Bool(self.allow_raw)),
            (
                Value::Text("allow_native".into()),
                Value::Bool(self.allow_native),
            ),
            (
                Value::Text("allow_remote_settings".into()),
                Value::Bool(self.allow_remote_settings),
            ),
            (
                Value::Text("max_payload_mib".into()),
                Value::Integer(self.max_payload_mib.into()),
            ),
            (
                Value::Text("require_confirm_reprint".into()),
                Value::Bool(self.require_confirm_reprint),
            ),
        ])
    }
}

/// Effective permissions: printer ids are intersected, booleans are AND,
/// limits are min and confirmation requirements are OR.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectivePolicy {
    /// Exposed printers.
    pub exposed: Vec<String>,
    /// Raw allowed.
    pub allow_raw: bool,
    /// Native allowed.
    pub allow_native: bool,
    /// Settings allowed.
    pub allow_remote_settings: bool,
    /// Payload cap.
    pub max_payload_mib: u32,
    /// Confirmation required.
    pub require_confirm_reprint: bool,
    /// Quiet hours, local only.
    pub quiet_hours: Option<QuietHours>,
    /// Offset from UTC in minutes used to evaluate quiet hours.
    pub utc_offset_minutes: i32,
}

impl LocalPolicy {
    /// Combine with the server policy.
    pub fn effective(&self, server: &ServerPolicy) -> EffectivePolicy {
        let exposed = self
            .exposed
            .iter()
            .filter(|printer| server.exposed.contains(printer))
            .cloned()
            .collect();
        EffectivePolicy {
            exposed,
            allow_raw: self.allow_raw && server.allow_raw,
            allow_native: self.allow_native && server.allow_native,
            allow_remote_settings: self.allow_remote_settings && server.allow_remote_settings,
            max_payload_mib: self.max_payload_mib.min(server.max_payload_mib),
            require_confirm_reprint: self.require_local_confirm_reprint
                || server.require_confirm_reprint,
            quiet_hours: self.quiet_hours,
            utc_offset_minutes: self.utc_offset_minutes,
        }
    }
}

impl EffectivePolicy {
    /// Whether a printer may be used.
    pub fn allows_printer(&self, printer: &str) -> bool {
        self.exposed.iter().any(|candidate| candidate == printer)
    }

    /// Whether a payload of this size may be accepted.
    pub fn allows_size(&self, bytes: u64) -> bool {
        bytes <= u64::from(self.max_payload_mib) * 1024 * 1024
    }

    /// Whether the local clock falls inside the quiet window.
    ///
    /// Quiet hours are a local restriction: the relay cannot lift them, so
    /// they are evaluated from the wall clock plus the configured UTC offset.
    pub fn in_quiet_hours(&self, now: i64) -> bool {
        let Some(quiet) = self.quiet_hours else {
            return false;
        };
        let start = i64::from(quiet.start % 24);
        let end = i64::from(quiet.end % 24);
        if start == end {
            return false;
        }
        let local = now.saturating_add(i64::from(self.utc_offset_minutes) * 60);
        let hour = local.div_euclid(3600).rem_euclid(24);
        if start < end {
            hour >= start && hour < end
        } else {
            hour >= start || hour < end
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn policy() -> (LocalPolicy, ServerPolicy) {
        (
            LocalPolicy {
                exposed: vec!["a".into(), "b".into()],
                allow_raw: true,
                allow_native: false,
                allow_remote_settings: true,
                max_payload_mib: 32,
                require_local_confirm_reprint: false,
                quiet_hours: Some(QuietHours { start: 22, end: 6 }),
                utc_offset_minutes: 0,
            },
            ServerPolicy {
                exposed: vec!["b".into(), "c".into()],
                allow_raw: false,
                allow_native: true,
                allow_remote_settings: true,
                max_payload_mib: 64,
                require_confirm_reprint: true,
            },
        )
    }

    #[test]
    fn effective_policy_uses_intersection_and_and_min_or() {
        let (local, server) = policy();
        let effective = local.effective(&server);
        assert_eq!(effective.exposed, vec!["b"]);
        assert!(!effective.allow_raw);
        assert!(!effective.allow_native);
        assert!(effective.allow_remote_settings);
        assert_eq!(effective.max_payload_mib, 32);
        assert!(effective.require_confirm_reprint);
        assert_eq!(
            effective.quiet_hours,
            Some(QuietHours { start: 22, end: 6 })
        );
        assert!(effective.allows_printer("b"));
        assert!(!effective.allows_printer("a"));
        assert!(effective.allows_size(32 * 1024 * 1024));
        assert!(!effective.allows_size(32 * 1024 * 1024 + 1));
    }

    #[test]
    fn quiet_hours_wrap_midnight_and_respect_the_offset() {
        let (local, server) = policy();
        let effective = local.effective(&server);
        // 23:00 UTC and 02:00 UTC are inside 22:00-06:00.
        assert!(effective.in_quiet_hours(23 * 3600));
        assert!(effective.in_quiet_hours(2 * 3600));
        assert!(!effective.in_quiet_hours(12 * 3600));
        // Offset +120 minutes moves 21:30 UTC to 23:30 local.
        let mut shifted = local.clone();
        shifted.utc_offset_minutes = 120;
        let effective = shifted.effective(&server);
        assert!(effective.in_quiet_hours(21 * 3600 + 1800));
        // No quiet hours configured means never quiet.
        let mut open = local;
        open.quiet_hours = None;
        assert!(!open.effective(&server).in_quiet_hours(2 * 3600));
    }

    #[test]
    fn server_policy_parses_bounded_wire_maps() {
        let (_, server) = policy();
        let parsed = ServerPolicy::parse(&server.value()).unwrap();
        assert_eq!(parsed, server);

        let mut bad = server.value();
        if let Value::Map(entries) = &mut bad {
            entries.retain(|(key, _)| !matches!(key, Value::Text(text) if text == "exposed"));
        }
        assert!(ServerPolicy::parse(&bad).is_err());
        assert!(LocalPolicy::default().validate().is_ok());
        let invalid = LocalPolicy {
            quiet_hours: Some(QuietHours { start: 24, end: 6 }),
            ..LocalPolicy::default()
        };
        assert!(invalid.validate().is_err());
    }
}
