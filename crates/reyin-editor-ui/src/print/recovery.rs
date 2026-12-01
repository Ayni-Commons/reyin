//! Recovery lists for print results: for each kind of error, what
//! to check, what to try and what to send. The wording never claims a label was
//! printed: "sent" is not "printed", and a failure may still have produced a
//! label, so retrying is advised only after looking at the printer.

use crate::print::status::{PrintStatus, SendOrigin};

/// The kinds of result that get a recovery list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    /// The printer stopped for paper, labels or the cover.
    PaperOrCover,
    /// The printer did not answer in time.
    NoAnswer,
    /// The cable, Bluetooth link or network connection was lost.
    ConnectionLost,
    /// Another program holds the printer, or the browser refused access.
    Busy,
    /// The print server could not be reached or refused the job.
    ServerUnreachable,
    /// The simulator failed (development builds only).
    Simulator,
    /// Anything else the printer or the app reported.
    Other,
    /// The label could not be drawn, so nothing was sent.
    CannotDraw,
    /// The built-in test label could not be drawn, so nothing was sent.
    CannotDrawTest,
    /// The job was sent but the printer did not report a result.
    NotConfirmed,
}

impl ErrorKind {
    /// Every kind, so a test can check each has a full list.
    #[cfg(test)]
    pub(crate) const ALL: [ErrorKind; 10] = [
        Self::PaperOrCover,
        Self::NoAnswer,
        Self::ConnectionLost,
        Self::Busy,
        Self::ServerUnreachable,
        Self::Simulator,
        Self::Other,
        Self::CannotDraw,
        Self::CannotDrawTest,
        Self::NotConfirmed,
    ];
}

/// What the user can do about a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Recovery {
    /// What to check first.
    pub(crate) check: Vec<&'static str>,
    /// What to try.
    pub(crate) try_next: Vec<&'static str>,
    /// What happens to the job and whether to send again.
    pub(crate) send: &'static str,
}

/// The sentence that keeps the status honest on every result screen.
pub(crate) const SENT_IS_NOT_PRINTED: &str = "Sent is not printed. Reyin shows a printer result only when the printer reports one, and it never claims a label was scanned.";

/// The kind of a failure from the reason text and where the job went.
pub(crate) fn classify_failure(origin: SendOrigin, reason: &str) -> ErrorKind {
    let text = reason.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if origin == SendOrigin::Simulator {
        return ErrorKind::Simulator;
    }
    if has(&["no answer", "timed out", "timeout", "did not answer"]) {
        return ErrorKind::NoAnswer;
    }
    if origin == SendOrigin::Server
        || has(&[
            "server replied",
            "print server",
            "failed to fetch",
            "network",
        ])
    {
        return ErrorKind::ServerUnreachable;
    }
    if has(&[
        "paper",
        "media",
        "label stock",
        "ribbon",
        "cover",
        "head open",
        "out of labels",
    ]) {
        return ErrorKind::PaperOrCover;
    }
    if has(&[
        "disconnect",
        "unplug",
        "connection",
        "no device",
        "lost",
        "closed",
    ]) {
        return ErrorKind::ConnectionLost;
    }
    if has(&["busy", "claim", "denied", "permission", "access", "in use"]) {
        return ErrorKind::Busy;
    }
    ErrorKind::Other
}

/// The kind a result belongs to; None while idle, sending or when the printer
/// reported a result.
pub(crate) fn kind_of(status: &PrintStatus) -> Option<ErrorKind> {
    match status {
        PrintStatus::Failed { origin, reason, .. } => Some(classify_failure(*origin, reason)),
        PrintStatus::CannotDraw { test: false, .. } => Some(ErrorKind::CannotDraw),
        PrintStatus::CannotDraw { test: true, .. } => Some(ErrorKind::CannotDrawTest),
        PrintStatus::Sent { .. } => Some(ErrorKind::NotConfirmed),
        _ => None,
    }
}

/// The recovery list for a kind of result.
pub(crate) fn recovery_for(kind: ErrorKind) -> Recovery {
    match kind {
        ErrorKind::PaperOrCover => Recovery {
            check: vec![
                "The printer has labels or paper loaded and the roll is not jammed.",
                "The cover is closed and the print head is latched.",
            ],
            try_next: vec![
                "Load a new roll, then press the feed button once so the printer finds the gap.",
            ],
            send: "If the printer cancelled the job, send it again once the printer is ready.",
        },
        ErrorKind::NoAnswer => Recovery {
            check: vec![
                "The printer is on and not showing an error light.",
                "The cable is firmly plugged in, or the printer is on the same network.",
            ],
            try_next: vec!["Turn the printer off and on, then choose it again on the first step."],
            send: "The app cannot tell whether a label came out. Look at the printer first; if a label is there, do not send again.",
        },
        ErrorKind::ConnectionLost => Recovery {
            check: vec![
                "The cable and the printer's power.",
                "For Bluetooth or a network printer, that it is still in range and connected.",
            ],
            try_next: vec![
                "Choose the printer again on the first step (the browser asks permission each time it reconnects).",
                "Close other programs that use the printer.",
            ],
            send: "The app cannot tell whether a label came out. Look at the printer first; if a label is there, do not send again.",
        },
        ErrorKind::Busy => Recovery {
            check: vec![
                "No other program, browser tab or print queue is using the printer.",
                "The browser or system allowed this app to use the printer.",
            ],
            try_next: vec![
                "Close the other program, then choose the printer again on the first step.",
            ],
            send: "The job was not accepted, so nothing should have printed. Check the printer before you send again.",
        },
        ErrorKind::ServerUnreachable => Recovery {
            check: vec![
                "The print server is running and the address is right.",
                "The server allows this page's address, and the network is up.",
            ],
            try_next: vec![
                "Open the server address in a new tab to see whether it answers.",
                "Or choose a USB printer on the first step instead.",
            ],
            send: "The server did not confirm the job. Check the printer output before you send again.",
        },
        ErrorKind::Simulator => Recovery {
            check: vec!["The app log for the simulator's error."],
            try_next: vec!["Print again, or choose a real printer on the first step."],
            send: "The simulator prints no paper, so nothing was lost.",
        },
        ErrorKind::Other => Recovery {
            check: vec![
                "The printer's light or display for an error.",
                "The cable or network connection.",
            ],
            try_next: vec![
                "Turn the printer off and on, then choose it again on the first step.",
                "Print the built-in test label to see whether the printer works.",
            ],
            send: "The app cannot tell whether a label came out. Look at the printer first; if a label is there, do not send again.",
        },
        ErrorKind::CannotDraw => Recovery {
            check: vec!["The message above names the element or setting the engine rejected."],
            try_next: vec![
                "Fix that in Design (for example a QR that is too big for the label, or a missing image).",
                "Print the built-in test label to confirm the printer works.",
            ],
            send: "Nothing was sent, so no label was used.",
        },
        ErrorKind::CannotDrawTest => Recovery {
            check: vec!["The label size and the printer's resolution."],
            try_next: vec![
                "Change the label size or resolution in Design, or print your own label.",
            ],
            send: "Nothing was sent, so no label was used.",
        },
        ErrorKind::NotConfirmed => Recovery {
            check: vec![
                "The printer: whether a label came out.",
                "The printer's light or display for an error.",
            ],
            try_next: vec![
                "If nothing came out, check paper, cover and connection, then choose Print again.",
            ],
            send: "Only send again if nothing came out, or you will print twice.",
        },
    }
}

/// The recovery list for a result, if it has one.
pub(crate) fn for_status(status: &PrintStatus) -> Option<Recovery> {
    kind_of(status).map(recovery_for)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::status::{SendOutcome, SendResult};

    #[test]
    fn every_kind_has_something_to_check_try_and_say_about_sending() {
        for kind in ErrorKind::ALL {
            let r = recovery_for(kind);
            assert!(!r.check.is_empty(), "{kind:?}");
            assert!(!r.try_next.is_empty(), "{kind:?}");
            assert!(!r.send.is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn no_recovery_claims_a_label_was_printed() {
        for kind in ErrorKind::ALL {
            let r = recovery_for(kind);
            let all = format!("{:?} {:?} {}", r.check, r.try_next, r.send).to_lowercase();
            assert!(
                !all.contains("was printed") && !all.contains("scanned ok"),
                "{kind:?}"
            );
        }
        assert!(SENT_IS_NOT_PRINTED.starts_with("Sent is not printed."));
    }

    #[test]
    fn failures_are_sorted_by_their_reason() {
        use SendOrigin::*;
        let cases = [
            (
                Printer,
                "The printer stopped (cover open). The job was cancelled.",
                ErrorKind::PaperOrCover,
            ),
            (
                Printer,
                "The printer stopped (no answer from the printer). The job was cancelled.",
                ErrorKind::NoAnswer,
            ),
            (
                Printer,
                "The USB device was disconnected",
                ErrorKind::ConnectionLost,
            ),
            (
                Printer,
                "Access denied: the device is busy",
                ErrorKind::Busy,
            ),
            (
                Server,
                "server replied 500: boom",
                ErrorKind::ServerUnreachable,
            ),
            (Simulator, "anything", ErrorKind::Simulator),
            (Printer, "something odd", ErrorKind::Other),
        ];
        for (origin, reason, want) in cases {
            assert_eq!(classify_failure(origin, reason), want, "{reason}");
        }
    }

    #[test]
    fn each_result_status_maps_to_a_kind() {
        let failed = PrintStatus::failed("cover open", false, SendOrigin::Printer);
        assert_eq!(kind_of(&failed), Some(ErrorKind::PaperOrCover));
        assert_eq!(
            kind_of(&PrintStatus::cannot_draw("x", false)),
            Some(ErrorKind::CannotDraw)
        );
        assert_eq!(
            kind_of(&PrintStatus::cannot_draw("x", true)),
            Some(ErrorKind::CannotDrawTest)
        );
        let sent = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Sent { detail: "d".into() },
            },
            false,
        );
        assert_eq!(kind_of(&sent), Some(ErrorKind::NotConfirmed));
        let reported = PrintStatus::from_send(
            SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Reported { detail: "d".into() },
            },
            false,
        );
        assert_eq!(kind_of(&reported), None);
        assert_eq!(kind_of(&PrintStatus::idle()), None);
        assert!(for_status(&failed).is_some());
    }
}
