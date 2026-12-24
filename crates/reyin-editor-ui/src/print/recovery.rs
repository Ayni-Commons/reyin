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
    /// The request to the print server provably never left this device.
    ServerNotSent,
    /// The print server turned the request away and gave no reason about the address (a sign-in,
    /// a proxy, a firewall), so the address is not the thing to check.
    ServerRefused,
    /// The label provably never left this device, and no print server is involved: the
    /// printer's address could not be used or the printer could not be reached.
    PrinterNotSent,
    /// The phone refused this app access to the local network, so nothing was dialled: the fix is
    /// a permission in the Settings app, not the printer or its address.
    LocalAccessRefused,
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
    pub(crate) const ALL: [ErrorKind; 14] = [
        Self::PaperOrCover,
        Self::NoAnswer,
        Self::ConnectionLost,
        Self::Busy,
        Self::ServerUnreachable,
        Self::ServerNotSent,
        Self::ServerRefused,
        Self::PrinterNotSent,
        Self::LocalAccessRefused,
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
    // Only the app's own reasons count: the text of a server's reply proves nothing.
    if origin == SendOrigin::Server && !text.starts_with("server replied") {
        // The refusal that names no cause (`mobile_net::REFUSED`) is checked first: it also says
        // "this copy was not sent", but its advice is not about the address.
        if has(&["refused this request"]) {
            return ErrorKind::ServerRefused;
        }
        if has(&["this copy was not sent"]) {
            return ErrorKind::ServerNotSent;
        }
    }
    // The phone's network printer says so when the label never left (before the words about
    // answers and networks below, which these sentences also hold).
    if origin == SendOrigin::Printer && has(&["this label was not sent"]) {
        // The refused permission also says "not sent", but the printer is not the thing to check.
        if has(&["not allowed to reach devices"]) {
            return ErrorKind::LocalAccessRefused;
        }
        return ErrorKind::PrinterNotSent;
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

/// The recovery list for a kind of result, in the words of this build.
pub(crate) fn recovery_for(kind: ErrorKind) -> Recovery {
    recovery_on(kind, cfg!(kind_mobile))
}

/// What to check and try when the print server is the problem. A phone or tablet has no
/// browser tabs and no USB printers, so it gets its own words.
fn server_steps(phone: bool) -> (Vec<&'static str>, Vec<&'static str>) {
    if phone {
        (
            vec![
                "The print server is running and the address is right.",
                "This device and the print server are on the same network.",
            ],
            vec![
                "Choose the printer again and check the server address: it names the computer that runs the print server.",
            ],
        )
    } else {
        (
            vec![
                "The print server is running and the address is right.",
                "The server allows this page's address, and the network is up.",
            ],
            vec![
                "Open the server address in a new tab to see whether it answers.",
                "Or choose a USB printer on the first step instead.",
            ],
        )
    }
}

/// [`recovery_for`] for a phone or tablet (`phone`) or anything else.
fn recovery_on(kind: ErrorKind, phone: bool) -> Recovery {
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
        ErrorKind::ServerUnreachable => {
            let (check, try_next) = server_steps(phone);
            Recovery {
                check,
                try_next,
                send: "The server did not confirm the job. Check the printer output before you send again.",
            }
        }
        ErrorKind::ServerNotSent => {
            let (check, try_next) = server_steps(phone);
            Recovery {
                check,
                try_next,
                send: "This copy was not sent, so it did not print.",
            }
        }
        // The server answered, so the address reached something. What turned the request away is
        // on the server's side, and only whoever runs it can say.
        ErrorKind::ServerRefused => Recovery {
            check: vec![
                "Whether the print server asks for a sign-in, or something between this device and it (a firewall or a proxy) turns requests away.",
            ],
            try_next: vec![
                "Ask whoever runs the print server why it refuses requests from this device, then try again.",
            ],
            send: "This copy was not sent, so it did not print.",
        },
        ErrorKind::PrinterNotSent => Recovery {
            check: vec![
                "The printer is on and on the same network as this device.",
                "The address and port saved for the printer are the ones on its display or settings page.",
            ],
            try_next: vec!["Choose the printer again, typing its address as the printer shows it."],
            send: "This label was not sent, so it did not print.",
        },
        ErrorKind::LocalAccessRefused => Recovery {
            check: vec!["That Reyin is allowed to use the local network."],
            try_next: vec![
                "Open the Settings app, allow Reyin to use the local network, then try again.",
            ],
            send: "This label was not sent, so it did not print.",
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

    /// A server's reply and a lost connection prove nothing about what was sent.
    #[test]
    fn a_reply_or_a_lost_connection_is_never_called_not_sent() {
        for reason in [
            "The connection to the print server was lost before it answered.",
            "server replied 500: this copy was not sent",
            "reply interrupted",
        ] {
            let kind = classify_failure(SendOrigin::Server, reason);
            assert_eq!(kind, ErrorKind::ServerUnreachable, "{reason}");
        }
    }

    /// A later copy can fail after others were sent, so "not sent" is said of that copy only.
    #[cfg(kind_mobile)]
    #[test]
    fn a_failure_after_sent_copies_claims_only_the_failed_copy() {
        use crate::mobile_net::{
            NOT_CONNECTED, NOT_LOCAL, PLAIN_ONLY, PORT_NOT_ALLOWED, REFUSED, REFUSED_ADDRESS,
        };
        let refused = recovery_for(ErrorKind::ServerRefused).send;
        assert!(refused.starts_with("This copy "), "{refused}");
        let mut run = crate::print::one::CopyRun::new(5, 0);
        run.copy_sent();
        run.copy_sent();
        run.copy_failed();
        assert!(
            run.summary().contains("2 already sent"),
            "{}",
            run.summary()
        );
        let send = recovery_for(ErrorKind::ServerNotSent).send;
        assert!(send.starts_with("This copy "), "{send}");
        for reason in [
            NOT_CONNECTED,
            NOT_LOCAL,
            PLAIN_ONLY,
            PORT_NOT_ALLOWED,
            REFUSED,
            REFUSED_ADDRESS,
        ] {
            let status = PrintStatus::failed(reason, false, SendOrigin::Server);
            let wanted = if reason == REFUSED {
                ErrorKind::ServerRefused
            } else {
                ErrorKind::ServerNotSent
            };
            assert_eq!(kind_of(&status), Some(wanted), "{reason}");
            assert!(reason.contains("this copy was not sent"), "{reason}");
            assert!(!reason.contains("nothing"), "{reason}");
        }
    }

    /// A network printer that was never reached is "not sent", with advice about the printer and
    /// its address; a link lost part way is not, because part of the label may be there.
    #[cfg(kind_mobile)]
    #[test]
    fn a_network_printer_that_was_not_reached_is_not_sent_and_one_lost_midway_is_not_called_that() {
        use crate::mobile_tcp::{
            LOST, NO_ANSWER, NO_CONNECTION, NOT_ALLOWED, NOT_LOCAL, PORT_NOT_ALLOWED, STALLED,
        };
        for reason in [NOT_LOCAL, PORT_NOT_ALLOWED, NO_CONNECTION, NO_ANSWER] {
            let status = PrintStatus::failed(reason, false, SendOrigin::Printer);
            assert_eq!(
                kind_of(&status),
                Some(ErrorKind::PrinterNotSent),
                "{reason}"
            );
        }
        let advice = recovery_for(ErrorKind::PrinterNotSent);
        assert!(advice.send.contains("did not print"), "{advice:?}");
        // A refused permission is fixed in the Settings app: the advice is about that, and says
        // nothing of the printer or its address.
        let refused = PrintStatus::failed(NOT_ALLOWED, false, SendOrigin::Printer);
        assert_eq!(kind_of(&refused), Some(ErrorKind::LocalAccessRefused));
        let advice = recovery_for(ErrorKind::LocalAccessRefused);
        let all = format!("{:?} {:?}", advice.check, advice.try_next).to_lowercase();
        assert!(all.contains("settings app"), "{all}");
        assert!(
            !all.contains("address") && !all.contains("printer"),
            "{all}"
        );
        assert!(advice.send.contains("did not print"), "{advice:?}");
        for reason in [LOST, STALLED] {
            let kind = classify_failure(SendOrigin::Printer, reason);
            assert_ne!(kind, ErrorKind::PrinterNotSent, "{reason}");
            assert!(
                recovery_for(kind)
                    .send
                    .contains("Look at the printer first"),
                "{reason}"
            );
        }
    }

    /// A refusal that names no cause is not about the address, so its advice does not send the
    /// person to check the address; the refusal that does name the address keeps that advice.
    #[cfg(kind_mobile)]
    #[test]
    fn a_general_refusal_does_not_point_at_the_address() {
        use crate::mobile_net::{REFUSED, REFUSED_ADDRESS};
        let general = PrintStatus::failed(REFUSED, false, SendOrigin::Server);
        assert_eq!(kind_of(&general), Some(ErrorKind::ServerRefused));
        for phone in [true, false] {
            let advice = recovery_on(ErrorKind::ServerRefused, phone);
            let all = format!("{:?} {:?}", advice.check, advice.try_next).to_lowercase();
            assert!(!all.contains("address"), "{all}");
        }
        let named = PrintStatus::failed(REFUSED_ADDRESS, false, SendOrigin::Server);
        assert_eq!(kind_of(&named), Some(ErrorKind::ServerNotSent));
        let advice = recovery_on(ErrorKind::ServerNotSent, true);
        assert!(advice.try_next.join(" ").contains("address"), "{advice:?}");
        // The server's own words never pick the advice: a reply that only looks like the
        // refusal is the server's reply.
        let echoed = PrintStatus::failed(
            "server replied 403: The print server refused this request",
            false,
            SendOrigin::Server,
        );
        assert_eq!(kind_of(&echoed), Some(ErrorKind::ServerUnreachable));
    }

    /// The same advice follows a request that never left and one the server refused, so it
    /// must not claim the copy failed to reach the server.
    #[test]
    fn the_not_sent_advice_fits_a_refusal_too() {
        let send = recovery_for(ErrorKind::ServerNotSent).send;
        for word in ["reach", "accepted"] {
            assert!(!send.contains(word), "{send}");
        }
        assert!(send.contains("did not print"), "{send}");
    }

    #[test]
    fn a_phone_is_not_told_about_tabs_pages_or_usb() {
        for kind in [ErrorKind::ServerUnreachable, ErrorKind::ServerNotSent] {
            let r = recovery_on(kind, true);
            let all = format!("{:?} {:?} {}", r.check, r.try_next, r.send);
            for word in ["tab to", "page's", "USB", "first step"] {
                assert!(!all.contains(word), "{kind:?}: {word}");
            }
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
