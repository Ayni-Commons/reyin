//! `~HS` host-status and `~HI` host-identification reply parsers.

use reyin_model::driver::StatusParse;
use reyin_model::status::{PrinterState, PrinterStatus, StateReason};
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

/// Field positions in the three `~HS` strings (docs/standards/zpl.md).
mod hs {
    pub(crate) const S1_PAPER_OUT: usize = 1;
    pub(crate) const S1_PAUSE: usize = 2;
    pub(crate) const S1_FORMATS_IN_BUFFER: usize = 4;
    pub(crate) const S1_BUFFER_FULL: usize = 5;
    pub(crate) const S1_PARTIAL_FORMAT: usize = 7;
    pub(crate) const S1_OVER_TEMP: usize = 11;
    pub(crate) const S2_HEAD_UP: usize = 2;
    pub(crate) const S2_RIBBON_OUT: usize = 3;
    pub(crate) const S2_LABELS_REMAINING: usize = 8;
}

/// Parse a `~HS` reply: three lines, each `STX … ETX CR LF` (the STX/ETX are
/// stripped here; clones that omit them are accepted too).
pub(crate) fn parse_hs(reply: &[u8]) -> Result<StatusParse, Error> {
    let text = String::from_utf8_lossy(reply);
    let mut lines = text.split('\n').filter(|l| !l.trim().is_empty());
    let (Some(l1), Some(l2), Some(l3)) = (lines.next(), lines.next(), lines.next()) else {
        return Ok(StatusParse::NeedMore);
    };
    if !reply.ends_with(b"\n") {
        return Ok(StatusParse::NeedMore);
    }
    let s1: Vec<&str> = strip_framing(l1).split(',').collect();
    let s2: Vec<&str> = strip_framing(l2).split(',').collect();
    let s3: Vec<&str> = strip_framing(l3).split(',').collect();
    if s1.len() < 12 || s2.len() < 11 || s3.len() < 2 {
        return Err(Error::new(
            ErrorCode::ETransportPipe,
            format!(
                "~HS reply has {},{},{} fields, expected 12,11,2",
                s1.len(),
                s2.len(),
                s3.len()
            ),
        ));
    }
    let flag = |fields: &[&str], i: usize| fields.get(i).is_some_and(|v| v.trim() == "1");

    let mut status = PrinterStatus::idle();
    let mut stopped = false;
    if flag(&s1, hs::S1_PAPER_OUT) {
        status.reasons.insert(StateReason::MediaEmpty);
        status.reasons.insert(StateReason::MediaNeeded);
        stopped = true;
    }
    if flag(&s1, hs::S1_PAUSE) {
        status.reasons.insert(StateReason::Paused);
    }
    if flag(&s2, hs::S2_HEAD_UP) {
        status.reasons.insert(StateReason::CoverOpen);
        stopped = true;
    }
    if flag(&s2, hs::S2_RIBBON_OUT) {
        status.reasons.insert(StateReason::MarkerSupplyEmpty);
        stopped = true;
    }
    if flag(&s1, hs::S1_OVER_TEMP) {
        status.reasons.insert(StateReason::HeadTooHot);
        stopped = true;
    }
    let busy = flag(&s1, hs::S1_BUFFER_FULL)
        || flag(&s1, hs::S1_PARTIAL_FORMAT)
        || s1
            .get(hs::S1_FORMATS_IN_BUFFER)
            .and_then(|v| v.trim().parse::<u32>().ok())
            .is_some_and(|n| n > 0);
    status.state = if stopped {
        PrinterState::Stopped
    } else if busy {
        PrinterState::Processing
    } else {
        PrinterState::Idle
    };
    status.batch_remaining = s2
        .get(hs::S2_LABELS_REMAINING)
        .and_then(|v| v.trim().parse::<u32>().ok());
    status.raw = Some(bytes::Bytes::copy_from_slice(reply));
    Ok(StatusParse::Complete(status))
}

/// Remove the `STX … ETX` framing and trailing CR from one reply line.
fn strip_framing(line: &str) -> &str {
    line.trim()
        .trim_start_matches('\u{2}')
        .trim_end_matches('\u{3}')
        .trim_end_matches('\r')
}

/// Parse a `~HI` reply: `STX model,version,dots/mm,memory,options ETX`.
pub(crate) fn parse_hi(reply: &[u8]) -> Option<reyin_model::driver::Identity> {
    let text = String::from_utf8_lossy(reply);
    let line = text.lines().next()?;
    let stripped = strip_framing(line);
    if stripped.is_empty() {
        return None;
    }
    let mut fields = stripped.splitn(5, ',');
    let model = fields.next().map(str::trim).filter(|s| !s.is_empty());
    let firmware = fields.next().map(str::trim).filter(|s| !s.is_empty());
    // A real `~HI` reply has at least model and firmware; a lone token is
    // garbage, not an identification.
    firmware.as_ref()?;
    let dpmm = fields.next().and_then(|v| v.trim().parse::<u16>().ok());
    let dpi = dpmm.and_then(|d| {
        match d {
            6 => Some(152),
            8 => Some(203),
            12 => Some(300),
            24 => Some(600),
            _ => None,
        }
        .map(Dpi::square)
    });
    Some(reyin_model::driver::Identity {
        model: model.map(str::to_string),
        firmware: firmware.map(str::to_string),
        serial: None,
        dpi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::unwrap_used)]
    fn parses_the_simulators_reply() {
        let reply = reyin_sim::zpl::HostStatus {
            paper_out: true,
            labels_remaining: 3,
            ..Default::default()
        }
        .reply();
        let StatusParse::Complete(s) = parse_hs(&reply).unwrap() else {
            panic!("expected complete status");
        };
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::MediaEmpty));
        assert!(s.reasons.contains(&StateReason::MediaNeeded));
        assert_eq!(s.batch_remaining, Some(3));
    }

    #[test]
    fn incomplete_replies_need_more() {
        assert_eq!(parse_hs(b"").ok(), Some(StatusParse::NeedMore));
        assert_eq!(
            parse_hs(b"\x02030,0,0,0000,000,0,0,0,000,0,0,0\x03\r\n").ok(),
            Some(StatusParse::NeedMore)
        );
    }

    #[test]
    fn short_replies_are_rejected() {
        assert!(parse_hs(b"\x021,2\x03\r\n\x021,2\x03\r\n\x021\x03\r\n").is_err());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn busy_and_reasons() {
        // Head up + formats in the buffer: stopped wins over processing.
        let reply = b"\x02030,0,0,0600,002,0,0,0,000,0,0,1\x03\r\n\x02001,0,1,0,0,2,4,0,00000000,1,000\x03\r\n\x021234,0\x03\r\n";
        let StatusParse::Complete(s) = parse_hs(reply).unwrap() else {
            panic!("expected complete status");
        };
        assert_eq!(s.state, PrinterState::Stopped);
        assert!(s.reasons.contains(&StateReason::CoverOpen));
        assert!(s.reasons.contains(&StateReason::HeadTooHot));
        assert_eq!(s.batch_remaining, Some(0));
    }

    #[test]
    fn parse_probe_reply() {
        let id = parse_hi(b"\x02ZD421,1.0.5,8,512MB,opts\x03\r\n");
        assert_eq!(id.as_ref().and_then(|i| i.model.as_deref()), Some("ZD421"));
        assert_eq!(
            id.as_ref().and_then(|i| i.firmware.as_deref()),
            Some("1.0.5")
        );
        assert_eq!(id.and_then(|i| i.dpi), Some(Dpi::square(203)));
        assert_eq!(parse_hi(b""), None);
        assert_eq!(parse_hi(b"\x02\x03\r\n"), None);
    }
}
