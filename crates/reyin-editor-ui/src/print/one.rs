//! The one-screen Print model (mockup P-18, part 1): the chosen printer's state
//! word, the copies counter, the printable-area check and the single rule that
//! decides whether Print is enabled and, when it is not, why.
//!
//! Everything here is pure, so the screen's decisions are tested on the host.

use reyin_model::label::LabelDocument;

use crate::print::options::OptionsSupport;
use crate::print::realsize::ModuleReadout;

/// The fewest and the most copies one press of Print sends.
pub(crate) const MIN_COPIES: u32 = 1;
/// See [`MIN_COPIES`].
pub(crate) const MAX_COPIES: u32 = 99;

/// How far past the label edge an element may reach before the check reports
/// it (µm): about one printer dot, so rounding never raises a false alarm.
pub(crate) const EDGE_TOLERANCE_UM: i32 = 130;

/// The copies a text box asks for, kept inside 1 to 99; anything else is 1.
pub(crate) fn copies_from_text(text: &str) -> u32 {
    text.trim()
        .parse::<i64>()
        .ok()
        .map(|n| n.clamp(i64::from(MIN_COPIES), i64::from(MAX_COPIES)) as u32)
        .unwrap_or(MIN_COPIES)
}

/// What the copies box says when it does not hold a usable number.
pub(crate) const COPIES_ERROR: &str = "Copies must be a whole number from 1 to 99.";

/// Whether the copies box holds a whole number from 1 to 99, so what is shown
/// is what is sent.
pub(crate) fn copies_valid(text: &str) -> bool {
    text.trim()
        .parse::<u32>()
        .is_ok_and(|n| (MIN_COPIES..=MAX_COPIES).contains(&n))
}

/// The copies after one press of minus (`-1`) or plus (`1`).
pub(crate) fn step_copies(copies: u32, delta: i32) -> u32 {
    let next = i64::from(copies) + i64::from(delta);
    next.clamp(i64::from(MIN_COPIES), i64::from(MAX_COPIES)) as u32
}

/// The state word shown beside the chosen printer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrinterState {
    /// No printer is chosen yet.
    NotChosen,
    /// A search is running.
    Checking,
    /// The printer was seen by the last search (or needs no search).
    Ready,
    /// The last search did not see this printer; printing looks for it again.
    NotSeen,
    /// A print server or a network printer: the app cannot tell whether it is ready.
    NotChecked,
}

impl PrinterState {
    /// The word to show.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::NotChosen => "Not chosen",
            Self::Checking => "Checking…",
            Self::Ready => "Ready",
            Self::NotSeen => "Not found in the last search",
            Self::NotChecked => "Not checked",
        }
    }

    /// The style of the word.
    pub(crate) fn class(self) -> &'static str {
        match self {
            Self::Ready => "printer-state ok",
            Self::NotSeen => "printer-state warn",
            _ => "printer-state",
        }
    }
}

/// What the screen knows about the chosen printer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrinterFacts {
    /// A printer is chosen.
    pub(crate) chosen: bool,
    /// The choice is the Simulator.
    pub(crate) simulator: bool,
    /// The choice is a web print server or a network printer: nothing can ask it if it is ready.
    pub(crate) cannot_ask: bool,
    /// A search is running.
    pub(crate) scanning: bool,
    /// Whether the last finished search listed the printer; `None` when no
    /// search has finished or the build has no search (the browser).
    pub(crate) seen: Option<bool>,
}

/// The state word for the chosen printer.
pub(crate) fn printer_state(facts: PrinterFacts) -> PrinterState {
    if !facts.chosen {
        return PrinterState::NotChosen;
    }
    if facts.simulator {
        return PrinterState::Ready;
    }
    if facts.cannot_ask {
        return PrinterState::NotChecked;
    }
    if facts.scanning {
        return PrinterState::Checking;
    }
    match facts.seen {
        Some(false) => PrinterState::NotSeen,
        Some(true) | None => PrinterState::Ready,
    }
}

/// The result of the printable-area check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AreaCheck {
    /// Every printed element is inside the label and inside the safe margin.
    Inside,
    /// This many elements are inside the label (so they print) but past the safe margin
    /// of this size (`"3 mm"`, or `"safe"` when the sides differ).
    PastMargin(usize, String),
    /// These elements would be cut off: they reach past the label edge, or some of
    /// their text does not fit its box.
    Outside(Vec<String>),
}

impl AreaCheck {
    /// Whether the check passed.
    pub(crate) fn ok(&self) -> bool {
        !matches!(self, Self::Outside(_))
    }

    /// Whether nothing is wrong at all: inside the label and inside the safe margin.
    pub(crate) fn clean(&self) -> bool {
        matches!(self, Self::Inside)
    }

    /// The sentence shown beside the tick or the warning mark.
    pub(crate) fn sentence(&self) -> String {
        match self {
            Self::Inside => "Everything is inside the printable area.".to_string(),
            Self::PastMargin(1, margin) => format!(
                "1 item reaches past the {margin} safe margin. It is inside the printable area, so it will print, but some printers may trim it."
            ),
            Self::PastMargin(n, margin) => format!(
                "{n} items reach past the {margin} safe margin. They are inside the printable area, so they will print, but some printers may trim them."
            ),
            Self::Outside(names) => {
                let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
                let more = names.len().saturating_sub(shown.len());
                let list = if more > 0 {
                    format!("{} and {more} more", shown.join(", "))
                } else {
                    shown.join(", ")
                };
                if names.len() == 1 {
                    format!(
                        "{list} would be cut off. In Design, move it inside the label, or make its text fit its box: shorter, smaller or with more line spacing."
                    )
                } else {
                    format!(
                        "{} elements would be cut off: {list}. In Design, move them inside the label, or make their text fit its box: shorter, smaller or with more line spacing.",
                        names.len()
                    )
                }
            }
        }
    }
}

/// Check that every printed element's footprint lies inside the label, and that no
/// text is cut off (`cut_off`, from drawing the copies). A continuous label has no
/// length, so only its width is checked for footprints.
pub(crate) fn area_check(doc: &LabelDocument, cut_off: Vec<String>) -> AreaCheck {
    let width = doc.media.size.width.0;
    let length = doc.media.size.length.map(|l| l.0);
    let mut outside = Vec::new();
    for element in &doc.elements {
        let common = element.common();
        if common.hidden {
            continue;
        }
        let honors = crate::canvas::geometry::honors_rotation(element);
        let foot = crate::canvas::geometry::footprint_of(common.frame, common.rotation, honors);
        let right = foot.x.0.saturating_add(foot.w.0);
        let bottom = foot.y.0.saturating_add(foot.h.0);
        let past_width = foot.x.0 < -EDGE_TOLERANCE_UM || right > width + EDGE_TOLERANCE_UM;
        let past_length = foot.y.0 < -EDGE_TOLERANCE_UM
            || length.is_some_and(|length| bottom > length + EDGE_TOLERANCE_UM);
        if past_width || past_length {
            outside.push(common.id.clone());
        }
    }
    for id in cut_off {
        if !outside.contains(&id) {
            outside.push(id);
        }
    }
    if outside.is_empty() {
        // The same rule the designer keeps: what reaches past the safe margin still prints.
        let past = crate::safe_area::outside(doc).len();
        let guard = crate::print::realsize::guard_of(doc);
        if past == 0 {
            AreaCheck::Inside
        } else {
            AreaCheck::PastMargin(past, crate::print::realsize::margin_text(guard))
        }
    } else {
        AreaCheck::Outside(outside)
    }
}

/// A warning (never a block) when the label is wider than the chosen printer
/// can print: the profile's width is a catalogue value, so the app says what it
/// knows and leaves the decision to the user.
pub(crate) fn width_warning(label_width_um: i32, printer_width_um: Option<i32>) -> Option<String> {
    let printer = printer_width_um.filter(|w| *w > 0)?;
    if label_width_um <= printer + EDGE_TOLERANCE_UM {
        return None;
    }
    let mm = |um: i32| crate::print::realsize::fmt_mm(f64::from(um) / 1000.0);
    Some(format!(
        "The label is {} mm wide but this printer prints up to {} mm. The right side may be cut off.",
        mm(label_width_um),
        mm(printer)
    ))
}

/// What the screen says when text had to shrink a lot to fit. A notice: it prints.
pub(crate) fn small_text_notice(small: &[(String, f32)]) -> Option<String> {
    if small.is_empty() {
        return None;
    }
    // One decimal, and none for a whole size.
    let shown: Vec<String> = small
        .iter()
        .take(3)
        .map(|(name, pt)| format!("{name} ({} pt)", (pt * 10.0).round() / 10.0))
        .collect();
    let mut list = shown.join(", ");
    let more = small.len() - shown.len();
    if more > 0 {
        list.push_str(&format!(" and {more} more"));
    }
    Some(format!(
        "Text shrinks to fit and may be too small to read: {list}. Check the preview."
    ))
}

/// What Print needs to know.
#[derive(Clone, Debug)]
pub(crate) struct PrintInputs<'a> {
    /// A printer is chosen.
    pub(crate) printer_chosen: bool,
    /// Why the label cannot be drawn, when it cannot.
    pub(crate) draw_error: Option<&'a str>,
    /// The QR module readouts of the label.
    pub(crate) qr: &'a [ModuleReadout],
    /// The printable-area check.
    pub(crate) area: &'a AreaCheck,
    /// The copies box holds a whole number from 1 to 99.
    pub(crate) copies_ok: bool,
    /// A search for printers is running.
    pub(crate) searching: bool,
    /// A job is being sent from this screen.
    pub(crate) sending: bool,
    /// The print queue is running.
    pub(crate) queue_running: bool,
}

/// Why Print is disabled, or `None` when it can send. The first reason wins,
/// in the order the user has to deal with them.
pub(crate) fn print_block(i: &PrintInputs<'_>) -> Option<String> {
    if i.sending {
        return Some("The label is being sent. The result appears here.".to_string());
    }
    if i.queue_running {
        return Some("The print queue is running. Wait for it, or pause it first.".to_string());
    }
    if i.searching {
        return Some(
            "Looking for printers. Print is ready when the search ends; Stop in the printer list ends it now."
                .to_string(),
        );
    }
    if !i.printer_chosen {
        return Some("Choose a printer first.".to_string());
    }
    if !i.copies_ok {
        return Some(COPIES_ERROR.to_string());
    }
    if let Some(error) = i.draw_error {
        return Some(format!(
            "This label cannot be drawn: {error}. Fix it in Design."
        ));
    }
    if let Some(bad) = i.qr.iter().find(|r| !r.meets()) {
        return Some(format!("{} Fix it in Design.", bad.sentence()));
    }
    if !i.area.ok() {
        return Some(i.area.sentence());
    }
    None
}

/// One field of the Printer settings panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingField {
    /// Extra feed after the label.
    ExtraFeed,
    /// Move the image right.
    ShiftRight,
    /// Move the image down.
    ShiftDown,
}

/// The fields the Printer settings panel shows for a printer: only the ones its
/// profile supports.
pub(crate) fn setting_fields(support: OptionsSupport) -> Vec<SettingField> {
    let mut fields = Vec::new();
    if support.extra_feed {
        fields.push(SettingField::ExtraFeed);
    }
    if support.shift_right {
        fields.push(SettingField::ShiftRight);
    }
    if support.shift_down {
        fields.push(SettingField::ShiftDown);
    }
    fields
}

/// How one press of Print with several copies ended (or has not yet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyOutcome {
    /// Copies are still being sent.
    Running,
    /// Every copy was sent.
    Done,
    /// A copy failed; the copies after it were not sent.
    Failed,
    /// The user stopped between copies.
    Stopped,
}

/// One press of Print: the same one-label job sent `total` times, one after
/// another. A failure or a stop ends it; the copies already sent are counted,
/// so trying again sends only what is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopyRun {
    /// How many copies were asked for.
    pub(crate) total: u32,
    /// How many were sent so far (including by an earlier, failed press).
    pub(crate) sent: u32,
    /// Where the run stands.
    pub(crate) outcome: CopyOutcome,
}

/// The bookkeeping of one press of Print once its copies are over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunEnd {
    /// The copies this press sent: the Counter moves on by this many.
    pub(crate) advance: u32,
    /// The copies a retry of the rest continues after (0 when nothing is left to retry).
    pub(crate) resume_sent: u32,
}

/// How many pictures a run draws: one for a label without a Counter, whatever the copies;
/// one per copy still to send for a Counter.
pub(crate) fn pictures_to_draw(has_counter: bool, copies_left: u32) -> u32 {
    if has_counter { copies_left.max(1) } else { 1 }
}

impl CopyRun {
    /// A run of `total` copies of which `already_sent` left the app before (a
    /// retry). When that many or more were already sent (the copies were
    /// lowered before the retry) there is nothing left to send.
    pub(crate) fn new(total: u32, already_sent: u32) -> Self {
        let total = total.clamp(MIN_COPIES, MAX_COPIES);
        let sent = already_sent.min(total);
        Self {
            total,
            sent,
            outcome: if sent >= total {
                CopyOutcome::Done
            } else {
                CopyOutcome::Running
            },
        }
    }

    /// Whether another copy should be sent now.
    pub(crate) fn wants_more(&self) -> bool {
        self.outcome == CopyOutcome::Running && self.sent < self.total
    }

    /// One copy left the app.
    pub(crate) fn copy_sent(&mut self) {
        self.sent = self.sent.saturating_add(1).min(self.total);
        if self.sent >= self.total {
            self.outcome = CopyOutcome::Done;
        }
    }

    /// The copy being sent failed: nothing after it is sent.
    pub(crate) fn copy_failed(&mut self) {
        self.outcome = CopyOutcome::Failed;
    }

    /// The user asked to stop; takes effect between copies.
    pub(crate) fn stop(&mut self) {
        if self.wants_more() {
            self.outcome = CopyOutcome::Stopped;
        }
    }

    /// Which of the run's pictures the next copy sends. A label without a Counter has one
    /// picture, sent again for every copy; a Counter's copies each have their own, in order.
    pub(crate) fn picture_index(&self, already_sent: u32, pictures: usize) -> usize {
        ((self.sent - already_sent) as usize).min(pictures.saturating_sub(1))
    }

    /// What a finished (or stopped, or failed) run leaves behind.
    pub(crate) fn end(&self, already_sent: u32) -> RunEnd {
        RunEnd {
            advance: self.sent - already_sent,
            resume_sent: self.resume_from(),
        }
    }

    /// How many copies a retry must not send again.
    pub(crate) fn resume_from(&self) -> u32 {
        match self.outcome {
            CopyOutcome::Failed => self.sent,
            _ => 0,
        }
    }

    /// The line shown while copies are being sent (empty for a single copy).
    pub(crate) fn progress(&self) -> String {
        if self.total <= 1 {
            return String::new();
        }
        format!(
            "Sending copy {} of {}…",
            self.sent.saturating_add(1).min(self.total),
            self.total
        )
    }

    /// The line shown under the result (empty for a single copy).
    pub(crate) fn summary(&self) -> String {
        if self.total <= 1 {
            return String::new();
        }
        let (sent, total) = (self.sent, self.total);
        match self.outcome {
            CopyOutcome::Running => self.progress(),
            CopyOutcome::Done => format!("{total} of {total} copies sent."),
            CopyOutcome::Failed => format!(
                "Stopped at copy {} of {total}. {sent} already sent, {} still unsent.",
                sent + 1,
                total - sent,
            ),
            CopyOutcome::Stopped => format!("Stopped: {sent} of {total} copies sent."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::realsize::readout_of_dots;

    fn label(elements: &str) -> LabelDocument {
        let json = format!(
            r#"{{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH9K","name":"t",
                "media":{{"size":{{"width":50000,"length":30000}},"kind":"die-cut","dpi":"use-printer"}},
                "elements":[{elements}],
                "meta":{{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}}}"#
        );
        LabelDocument::from_json_slice(json.as_bytes()).expect("label parses")
    }

    fn rect(id: &str, x: i32, y: i32, w: i32, h: i32) -> String {
        format!(
            r#"{{"type":"rect","id":"{id}","frame":{{"x":{x},"y":{y},"w":{w},"h":{h}}},"strokeUm":200}}"#
        )
    }

    #[test]
    fn a_plain_label_is_drawn_once_and_a_counter_once_per_copy() {
        assert_eq!(pictures_to_draw(false, 99), 1);
        assert_eq!(pictures_to_draw(true, 5), 5);
        assert_eq!(pictures_to_draw(true, 0), 1);
        // One picture serves every copy of a plain label.
        let run = CopyRun::new(5, 0);
        assert_eq!(run.picture_index(0, 1), 0);
    }

    #[test]
    fn a_failure_after_two_of_five_advances_two_and_the_retry_continues_at_copy_three() {
        let mut run = CopyRun::new(5, 0);
        for expect in 0..2 {
            assert_eq!(run.picture_index(0, 5), expect);
            run.copy_sent();
        }
        assert_eq!(run.picture_index(0, 5), 2);
        run.copy_failed();
        assert_eq!(
            run.end(0),
            RunEnd {
                advance: 2,
                resume_sent: 2
            }
        );
        // The retry draws the 3 copies left, from the Counter as advanced.
        let mut retry = CopyRun::new(5, 2);
        assert_eq!(retry.picture_index(2, 3), 0);
        retry.copy_sent();
        retry.copy_sent();
        assert_eq!(retry.picture_index(2, 3), 2);
        retry.copy_sent();
        assert!(!retry.wants_more());
        assert_eq!(
            retry.end(2),
            RunEnd {
                advance: 3,
                resume_sent: 0
            }
        );
    }

    #[test]
    fn a_stop_after_two_advances_two_and_leaves_nothing_to_retry() {
        let mut run = CopyRun::new(5, 0);
        run.copy_sent();
        run.copy_sent();
        run.stop();
        assert_eq!(
            run.end(0),
            RunEnd {
                advance: 2,
                resume_sent: 0
            }
        );
    }

    #[test]
    fn copies_stay_between_one_and_ninety_nine() {
        assert_eq!(copies_from_text("4"), 4);
        assert_eq!(copies_from_text(" 12 "), 12);
        assert_eq!(copies_from_text("0"), 1);
        assert_eq!(copies_from_text("-3"), 1);
        assert_eq!(copies_from_text("500"), 99);
        assert_eq!(copies_from_text(""), 1);
        assert_eq!(copies_from_text("abc"), 1);
        assert_eq!(step_copies(1, -1), 1);
        assert_eq!(step_copies(1, 1), 2);
        assert_eq!(step_copies(99, 1), 99);
    }

    #[test]
    fn the_printer_state_is_honest() {
        let base = PrinterFacts {
            chosen: true,
            simulator: false,
            cannot_ask: false,
            scanning: false,
            seen: Some(true),
        };
        assert_eq!(printer_state(base), PrinterState::Ready);
        assert_eq!(
            printer_state(PrinterFacts {
                chosen: false,
                ..base
            }),
            PrinterState::NotChosen
        );
        assert_eq!(
            printer_state(PrinterFacts {
                scanning: true,
                ..base
            }),
            PrinterState::Checking
        );
        assert_eq!(
            printer_state(PrinterFacts {
                seen: Some(false),
                ..base
            }),
            PrinterState::NotSeen
        );
        // A print server is never called ready: the app cannot see its printer.
        assert_eq!(
            printer_state(PrinterFacts {
                cannot_ask: true,
                ..base
            }),
            PrinterState::NotChecked
        );
        assert_eq!(
            printer_state(PrinterFacts {
                simulator: true,
                seen: None,
                ..base
            }),
            PrinterState::Ready
        );
        assert_eq!(PrinterState::Ready.word(), "Ready");
    }

    /// The area check as the Print screen runs it for one copy.
    fn checked(doc: &LabelDocument) -> AreaCheck {
        let text = crate::preview::text_check(std::slice::from_ref(doc));
        area_check(doc, text.cut_off)
    }

    #[test]
    fn elements_inside_the_safe_margin_pass_the_area_check() {
        let doc = label(&rect("box", 3000, 3000, 44_000, 24_000));
        assert_eq!(checked(&doc), AreaCheck::Inside);
        assert_eq!(
            checked(&doc).sentence(),
            "Everything is inside the printable area."
        );
    }

    #[test]
    fn content_past_the_safe_margin_is_said_plainly_never_called_inside() {
        // Touching the label edge exactly, or by less than a dot, still prints.
        let edge = label(&rect("box", 0, 0, 50_100, 30_000));
        let check = checked(&edge);
        assert_eq!(check, AreaCheck::PastMargin(1, "3 mm".to_string()));
        assert!(
            check.ok() && !check.clean(),
            "it prints, but it is not clean"
        );
        assert_eq!(
            check.sentence(),
            "1 item reaches past the 3 mm safe margin. It is inside the printable area, so it will print, but some printers may trim it."
        );
        let two = label(&format!(
            "{},{}",
            rect("a", 1000, 3000, 10_000, 5000),
            rect("b", 20_000, 1000, 10_000, 5000)
        ));
        assert_eq!(
            checked(&two).sentence(),
            "2 items reach past the 3 mm safe margin. They are inside the printable area, so they will print, but some printers may trim them."
        );
    }

    #[test]
    fn an_element_past_the_edge_fails_the_area_check_by_name() {
        let doc = label(&format!(
            "{},{}",
            rect("inside", 3000, 3000, 10_000, 10_000),
            rect("wide", 45_000, 1000, 10_000, 10_000)
        ));
        let check = checked(&doc);
        assert_eq!(check, AreaCheck::Outside(vec!["wide".to_string()]));
        assert!(!check.ok());
        assert!(check.sentence().contains("wide"), "{}", check.sentence());
        let above = label(&rect("up", 1000, -2000, 10_000, 10_000));
        assert!(!checked(&above).ok());
        let below = label(&rect("low", 1000, 25_000, 10_000, 10_000));
        assert!(!checked(&below).ok());
    }

    #[test]
    fn text_drawn_past_the_label_edge_fails_the_area_check() {
        let text = |body: &str, fit: &str| {
            label(&format!(
                r#"{{"type":"text","id":"line","frame":{{"x":3000,"y":3000,"w":44000,"h":6000}},"text":"{body}","sizePt":10.0,"fit":"{fit}"}}"#
            ))
        };
        let long = "Prepped 04 Nov 10:00, use by 07 Nov 2026, keep cold";
        assert_eq!(checked(&text("Short", "none")), AreaCheck::Inside);
        // The frame is inside the label; the text it holds is not.
        assert_eq!(
            checked(&text(long, "none")),
            AreaCheck::Outside(vec!["line".to_string()])
        );
        assert_eq!(checked(&text(long, "shrink")), AreaCheck::Inside);
    }

    #[test]
    fn a_cut_off_element_is_told_how_to_fit() {
        let text = AreaCheck::Outside(vec!["title".to_string()]).sentence();
        assert_eq!(
            text,
            "title would be cut off. In Design, move it inside the label, or make its text fit its box: shorter, smaller or with more line spacing."
        );
    }

    #[test]
    fn text_that_shrank_a_lot_is_named_with_its_size() {
        assert_eq!(small_text_notice(&[]), None);
        assert_eq!(
            small_text_notice(&[("note".to_string(), 4.096)]).as_deref(),
            Some(
                "Text shrinks to fit and may be too small to read: note (4.1 pt). Check the preview."
            )
        );
        let many: Vec<(String, f32)> = (0..5).map(|n| (format!("e{n}"), 5.0)).collect();
        let text = small_text_notice(&many).expect("a notice");
        assert!(text.contains("e2 (5 pt) and 2 more"), "{text}");
    }

    #[test]
    fn a_hidden_element_is_not_checked() {
        let hidden = r#"{"type":"rect","id":"ghost","hidden":true,"frame":{"x":60000,"y":0,"w":5000,"h":5000},"strokeUm":200}"#;
        assert_eq!(checked(&label(hidden)), AreaCheck::Inside);
    }

    #[test]
    fn many_elements_outside_are_summarised() {
        let names: Vec<String> = (0..5).map(|n| format!("e{n}")).collect();
        let text = AreaCheck::Outside(names).sentence();
        assert!(text.starts_with("5 elements"), "{text}");
        assert!(text.contains("and 2 more"), "{text}");
    }

    #[test]
    fn a_label_wider_than_the_printer_is_a_warning_only() {
        assert_eq!(width_warning(50_000, None), None);
        assert_eq!(width_warning(50_000, Some(104_000)), None);
        let text = width_warning(110_000, Some(104_000)).expect("a warning");
        assert!(text.contains("110 mm") && text.contains("104 mm"), "{text}");
    }

    fn inputs<'a>(qr: &'a [ModuleReadout], area: &'a AreaCheck) -> PrintInputs<'a> {
        PrintInputs {
            printer_chosen: true,
            draw_error: None,
            qr,
            area,
            copies_ok: true,
            searching: false,
            sending: false,
            queue_running: false,
        }
    }

    #[test]
    fn print_is_enabled_when_every_check_passes() {
        let qr = [readout_of_dots("qr", 4, 203)];
        assert_eq!(print_block(&inputs(&qr, &AreaCheck::Inside)), None);
        assert_eq!(print_block(&inputs(&[], &AreaCheck::Inside)), None);
    }

    #[test]
    fn print_is_disabled_with_a_reason_when_a_check_fails() {
        // A QR module under the 0.40 mm minimum.
        let small = [readout_of_dots("qr", 2, 203)];
        let reason = print_block(&inputs(&small, &AreaCheck::Inside)).expect("blocked");
        assert!(reason.contains("minimum"), "{reason}");
        // An element past the edge.
        let outside = AreaCheck::Outside(vec!["title".to_string()]);
        let reason = print_block(&inputs(&[], &outside)).expect("blocked");
        assert!(reason.contains("title"), "{reason}");
        // No printer.
        let mut i = inputs(&[], &AreaCheck::Inside);
        i.printer_chosen = false;
        assert_eq!(print_block(&i).as_deref(), Some("Choose a printer first."));
        // A label that cannot be drawn.
        let mut i = inputs(&[], &AreaCheck::Inside);
        i.draw_error = Some("barcode too wide");
        assert!(
            print_block(&i)
                .expect("blocked")
                .contains("barcode too wide")
        );
    }

    #[test]
    fn print_is_disabled_while_something_is_being_sent() {
        let mut i = inputs(&[], &AreaCheck::Inside);
        i.sending = true;
        assert!(print_block(&i).is_some());
        let mut i = inputs(&[], &AreaCheck::Inside);
        i.queue_running = true;
        assert!(print_block(&i).expect("blocked").contains("queue"));
    }

    #[test]
    fn the_settings_panel_shows_only_supported_fields() {
        let all = OptionsSupport {
            extra_feed: true,
            shift_right: true,
            shift_down: true,
            unknown: false,
        };
        assert_eq!(
            setting_fields(all),
            vec![
                SettingField::ExtraFeed,
                SettingField::ShiftRight,
                SettingField::ShiftDown
            ]
        );
        let feed_only = OptionsSupport {
            extra_feed: true,
            shift_right: false,
            shift_down: false,
            unknown: false,
        };
        assert_eq!(setting_fields(feed_only), vec![SettingField::ExtraFeed]);
        assert!(setting_fields(OptionsSupport::none()).is_empty());
    }

    #[test]
    fn the_copies_box_must_hold_what_is_sent() {
        for good in ["1", " 7 ", "99"] {
            assert!(copies_valid(good), "{good}");
        }
        for bad in ["", "0", "100", "500", "2.5", "abc", "-1"] {
            assert!(!copies_valid(bad), "{bad}");
        }
        let mut i = inputs(&[], &AreaCheck::Inside);
        i.copies_ok = false;
        assert_eq!(print_block(&i).as_deref(), Some(COPIES_ERROR));
    }

    #[test]
    fn print_waits_for_a_printer_search_to_end() {
        let mut i = inputs(&[], &AreaCheck::Inside);
        i.searching = true;
        let reason = print_block(&i).expect("blocked");
        assert!(reason.contains("search"), "{reason}");
    }

    #[test]
    fn a_run_of_copies_sends_each_one_once() {
        let mut run = CopyRun::new(3, 0);
        let mut sent = 0;
        while run.wants_more() {
            assert_eq!(run.progress(), format!("Sending copy {} of 3…", sent + 1));
            run.copy_sent();
            sent += 1;
        }
        assert_eq!(sent, 3);
        assert_eq!(run.outcome, CopyOutcome::Done);
        assert_eq!(run.summary(), "3 of 3 copies sent.");
        assert_eq!(run.resume_from(), 0);
        // A single copy says nothing extra.
        let mut one = CopyRun::new(1, 0);
        assert_eq!(one.progress(), "");
        one.copy_sent();
        assert_eq!(one.summary(), "");
    }

    #[test]
    fn a_failed_copy_stops_the_rest_and_a_retry_sends_only_what_is_left() {
        let mut run = CopyRun::new(5, 0);
        run.copy_sent();
        run.copy_sent();
        run.copy_failed();
        assert!(!run.wants_more(), "nothing is sent after a failure");
        assert_eq!(run.outcome, CopyOutcome::Failed);
        let text = run.summary();
        assert!(text.contains("copy 3 of 5"), "{text}");
        assert!(text.contains("2 already sent, 3 still unsent"), "{text}");
        // The retry starts after the two that were sent.
        let mut retry = CopyRun::new(5, run.resume_from());
        let mut sent = 0;
        while retry.wants_more() {
            retry.copy_sent();
            sent += 1;
        }
        assert_eq!(sent, 3, "copies 1 and 2 are not printed twice");
        assert_eq!(retry.summary(), "5 of 5 copies sent.");
        // Copies lowered to what was already sent: the retry sends nothing more.
        let nothing_left = CopyRun::new(2, 2);
        assert!(!nothing_left.wants_more());
        assert_eq!(nothing_left.summary(), "2 of 2 copies sent.");
        assert!(!CopyRun::new(2, 9).wants_more());
    }

    #[test]
    fn stop_takes_effect_between_copies() {
        let mut run = CopyRun::new(4, 0);
        run.copy_sent();
        run.stop();
        assert!(!run.wants_more());
        assert_eq!(run.summary(), "Stopped: 1 of 4 copies sent.");
        // Stopping after the last copy changes nothing.
        let mut done = CopyRun::new(1, 0);
        done.copy_sent();
        done.stop();
        assert_eq!(done.outcome, CopyOutcome::Done);
    }
}
