//! Print options (F-04 step 3): extra feed and image shift, their bounds, and
//! which of them the chosen printer actually supports.
//!
//! The fields are only shown when they can do something: a known desktop profile
//! that advertises no tear/media range does not get the field, and the web print
//! server ignores both settings. When the printer's ranges are unknown (an
//! externally saved target) the fields stay visible with a truthful note; the
//! print path re-reads the capabilities and clamps at send time.

use reyin_model::device::DeviceProfile;

/// Per-print adjustments, in micrometres.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Adjust {
    /// Extra feed after the label (tear-off offset).
    pub extra_feed_um: i32,
    /// Move the image to the right on the label.
    pub shift_right_um: i32,
    /// Move the image down on the label.
    pub shift_down_um: i32,
}

impl Adjust {
    /// The same values as the queue contract's raw adjustments, resolved against a printer's
    /// ranges only when sent (`PrintAdjust::resolve`).
    #[must_use]
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub fn to_model(self) -> reyin_model::queue::PrintAdjust {
        reyin_model::queue::PrintAdjust::new(
            self.extra_feed_um,
            self.shift_right_um,
            self.shift_down_um,
        )
    }
}

/// Largest image shift accepted from the option fields; the printer's own range
/// clamps further at send time.
pub(crate) const MAX_SHIFT_MM: i32 = 20;

/// Largest extra feed accepted from the option field.
pub(crate) const MAX_FEED_MM: f64 = 5.0;

/// The text the option fields start with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OptionsDraft {
    pub(crate) feed_text: String,
    pub(crate) shift_right_text: String,
    pub(crate) shift_down_text: String,
}

impl Default for OptionsDraft {
    fn default() -> Self {
        Self {
            feed_text: "3".to_string(),
            shift_right_text: "0".to_string(),
            shift_down_text: "0".to_string(),
        }
    }
}

impl OptionsDraft {
    /// The adjustments this draft asks for, with the field bounds applied.
    pub(crate) fn adjust(&self) -> Adjust {
        Adjust {
            extra_feed_um: feed_um_from_text(&self.feed_text),
            shift_right_um: shift_um_from_text(&self.shift_right_text, false),
            shift_down_um: shift_um_from_text(&self.shift_down_text, true),
        }
    }

    /// The adjustments that will actually be sent: an option the printer does
    /// not advertise is not sent, even if the field carries its default value.
    pub(crate) fn sent_adjust(&self, support: OptionsSupport) -> Adjust {
        let mut adjust = self.adjust();
        if !support.extra_feed {
            adjust.extra_feed_um = 0;
        }
        if !support.shift_right {
            adjust.shift_right_um = 0;
        }
        if !support.shift_down {
            adjust.shift_down_um = 0;
        }
        adjust
    }
}

/// How the chosen target receives the print job.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrintTransport {
    /// A desktop printer or the Simulator.
    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    Desktop,
    /// A USB printer driven directly by the browser.
    WebUsb,
    /// A Bluetooth printer driven directly by the phone app.
    #[cfg_attr(not(kind_mobile), allow(dead_code))]
    WebBluetooth,
    /// A network printer, reached by its address, driven directly by the phone app.
    #[cfg_attr(not(kind_mobile), allow(dead_code))]
    WebNetwork,
    /// The optional web print server.
    WebServer,
}

/// The adjustments a printer advertises, flattened for the UI. Building this
/// from a profile is cheap and keeps the support rules testable without a
/// provider.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProfileRanges {
    pub(crate) tear_offset: bool,
    pub(crate) media_offset: bool,
}

impl ProfileRanges {
    /// Which adjustable ranges this profile advertises.
    pub(crate) fn of_profile(profile: &DeviceProfile) -> Self {
        Self {
            tear_offset: profile.ranges.tear_offset_um.is_some(),
            media_offset: profile.ranges.media_offset_um.is_some(),
        }
    }
}

/// Which option fields to show, and whether the printer's ranges are unknown.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct OptionsSupport {
    pub(crate) extra_feed: bool,
    pub(crate) shift_right: bool,
    pub(crate) shift_down: bool,
    pub(crate) unknown: bool,
}

impl OptionsSupport {
    /// No option can be sent to this target.
    pub(crate) fn none() -> Self {
        Self {
            extra_feed: false,
            shift_right: false,
            shift_down: false,
            unknown: false,
        }
    }

    /// Whether any option field is shown.
    pub(crate) fn any(&self) -> bool {
        self.extra_feed || self.shift_right || self.shift_down
    }
}

/// Which fields are useful for a target. A known profile that advertises the
/// range gets the field; a known profile without it does not; an unknown
/// desktop target keeps both (the print path drops what the printer refuses).
pub(crate) fn support(transport: PrintTransport, ranges: Option<ProfileRanges>) -> OptionsSupport {
    match (transport, ranges) {
        (PrintTransport::WebServer, _) => OptionsSupport::none(),
        (_, Some(ranges)) => OptionsSupport {
            extra_feed: ranges.tear_offset,
            shift_right: ranges.media_offset,
            shift_down: ranges.media_offset,
            unknown: false,
        },
        (PrintTransport::Desktop, None) => OptionsSupport {
            extra_feed: true,
            shift_right: true,
            shift_down: true,
            unknown: true,
        },
        (
            PrintTransport::WebUsb | PrintTransport::WebBluetooth | PrintTransport::WebNetwork,
            None,
        ) => OptionsSupport::none(),
    }
}

/// A truthful note under the option fields, or an empty string when everything
/// shown will be sent.
pub(crate) fn note(transport: PrintTransport, support: OptionsSupport) -> String {
    if transport == PrintTransport::WebServer {
        let direct = if cfg!(kind_mobile) {
            "a USB or Bluetooth"
        } else {
            "a desktop or USB"
        };
        return format!(
            "The print server prints the label at the selected size and ignores extra feed and image shift. Those settings need {direct} printer."
        );
    }
    if support.unknown {
        return "Extra feed and image shift are sent only when the printer advertises the setting; otherwise the printer ignores them.".to_string();
    }
    match (support.extra_feed, support.shift_right) {
        (false, false) if transport == PrintTransport::WebUsb => {
            "This browser printer does not advertise extra feed or image shift, so those settings are hidden.".to_string()
        }
        (false, false) if transport == PrintTransport::WebBluetooth => {
            "This Bluetooth printer does not advertise extra feed or image shift, so those settings are hidden.".to_string()
        }
        (false, false) if transport == PrintTransport::WebNetwork => {
            "This network printer does not advertise extra feed or image shift, so those settings are hidden.".to_string()
        }
        (false, false) => {
            "This printer does not advertise extra feed or image shift, so those settings are hidden.".to_string()
        }
        (false, true) => "This printer does not advertise extra feed, so that setting is hidden.".to_string(),
        (true, false) => "This printer does not advertise image shift, so those settings are hidden.".to_string(),
        (true, true) => String::new(),
    }
}

/// A one-line summary for the completed Options step. An option the printer does
/// not advertise is not shown as if it would be sent.
pub(crate) fn summary_for(support: OptionsSupport, adjust: Adjust) -> String {
    if !support.any() {
        return "not available for this printer".to_string();
    }
    summary(adjust)
}

/// A one-line summary of the adjustments for the completed step.
pub(crate) fn summary(adjust: Adjust) -> String {
    let mm = |um: i32| format!("{} mm", um as f64 / 1000.0);
    if adjust.extra_feed_um == 0 && adjust.shift_right_um == 0 && adjust.shift_down_um == 0 {
        return "no extra feed or shift".to_string();
    }
    let mut parts = Vec::new();
    if adjust.extra_feed_um > 0 {
        parts.push(format!("feed {}", mm(adjust.extra_feed_um)));
    }
    if adjust.shift_right_um != 0 {
        parts.push(format!("right {}", mm(adjust.shift_right_um)));
    }
    if adjust.shift_down_um != 0 {
        parts.push(format!("down {}", mm(adjust.shift_down_um)));
    }
    parts.join(", ")
}

/// The extra feed in micrometres from the text box: 0 to 5 mm, anything else
/// counts as 0.
pub(crate) fn feed_um_from_text(text: &str) -> i32 {
    let mm: f64 = text.trim().parse().unwrap_or(0.0);
    if mm.is_finite() {
        (mm.clamp(0.0, MAX_FEED_MM) * 1000.0).round() as i32
    } else {
        0
    }
}

/// The image shift in micrometres from a text box: up to 20 mm, and down to
/// -20 mm when signed; anything else counts as 0. The horizontal shift is not
/// signed: the TSPL and EPL drivers clamp a negative left offset to 0.
pub(crate) fn shift_um_from_text(text: &str, signed: bool) -> i32 {
    let mm: f64 = text.trim().parse().unwrap_or(0.0);
    if mm.is_finite() {
        let low = if signed {
            -f64::from(MAX_SHIFT_MM)
        } else {
            0.0
        };
        (mm.clamp(low, f64::from(MAX_SHIFT_MM)) * 1000.0).round() as i32
    } else {
        0
    }
}

/// Whether the chosen printer is reached over Bluetooth. A choice that carries
/// the printer's address says its kind (only ble and bt-classic count); the
/// b| prefix only records that the Bluetooth search was switched on, so it is
/// used when the choice has no address.
pub(crate) fn choice_is_bluetooth(choice: &str) -> bool {
    let mut fields = choice.split('\u{1f}');
    let head = fields.next().unwrap_or(choice);
    match fields.next() {
        Some(kind) => matches!(kind, "ble" | "bt-classic"),
        None => head.starts_with("b|"),
    }
}

/// The Bluetooth delay note, shown before Print when the target is Bluetooth.
pub(crate) const BLUETOOTH_NOTE: &str =
    "Printing over Bluetooth can take several seconds. Wait before pressing Print again.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extra_feed_text_is_clamped_to_zero_to_five_mm() {
        assert_eq!(feed_um_from_text("3"), 3000);
        assert_eq!(feed_um_from_text(" 2.5 "), 2500);
        assert_eq!(feed_um_from_text("0"), 0);
        assert_eq!(feed_um_from_text("9"), 5000);
        assert_eq!(feed_um_from_text("-4"), 0);
        assert_eq!(feed_um_from_text(""), 0);
        assert_eq!(feed_um_from_text("abc"), 0);
        assert_eq!(feed_um_from_text("NaN"), 0);
    }

    #[test]
    fn the_image_shift_is_clamped() {
        assert_eq!(shift_um_from_text("1.5", true), 1500);
        assert_eq!(shift_um_from_text("-2", true), -2000);
        assert_eq!(shift_um_from_text("-2", false), 0);
        assert_eq!(shift_um_from_text("99", false), 20_000);
        assert_eq!(shift_um_from_text("-99", true), -20_000);
        assert_eq!(shift_um_from_text("x", true), 0);
        assert_eq!(shift_um_from_text("NaN", true), 0);
    }

    #[test]
    fn the_bluetooth_choice_is_recognised_from_the_encoded_target() {
        let with = |bt: &str, kind: &str| format!("{bt}|id\u{1f}{kind}\u{1f}addr\u{1f}profile");
        assert!(!choice_is_bluetooth(&with("b", "usb")));
        assert!(!choice_is_bluetooth(&with("b", "tcp")));
        assert!(choice_is_bluetooth(&with("b", "ble")));
        assert!(choice_is_bluetooth(&with("n", "bt-classic")));
        // Without an address the search switch decides.
        assert!(choice_is_bluetooth("b|ble:abc"));
        assert!(!choice_is_bluetooth("n|usb:1"));
        assert!(!choice_is_bluetooth("sim"));
    }

    #[test]
    fn a_known_profile_only_gets_the_fields_it_advertises() {
        let both = support(
            PrintTransport::Desktop,
            Some(ProfileRanges {
                tear_offset: true,
                media_offset: true,
            }),
        );
        assert!(both.extra_feed && both.shift_right && both.shift_down);
        assert!(!both.unknown);
        assert_eq!(note(PrintTransport::Desktop, both), "");

        let feed_only = support(
            PrintTransport::Desktop,
            Some(ProfileRanges {
                tear_offset: true,
                media_offset: false,
            }),
        );
        assert!(feed_only.extra_feed);
        assert!(!feed_only.shift_right);
        assert!(!note(PrintTransport::Desktop, feed_only).is_empty());

        let none = support(
            PrintTransport::Desktop,
            Some(ProfileRanges {
                tear_offset: false,
                media_offset: false,
            }),
        );
        assert!(!none.any());
        assert!(note(PrintTransport::Desktop, none).contains("does not advertise"));
    }

    #[test]
    fn an_unknown_desktop_target_keeps_the_fields_with_a_truthful_note() {
        let unknown = support(PrintTransport::Desktop, None);
        assert!(unknown.any() && unknown.unknown);
        assert!(
            note(PrintTransport::Desktop, unknown).contains("only when the printer advertises")
        );
    }

    #[test]
    fn the_web_print_server_gets_no_option_fields() {
        let server = support(PrintTransport::WebServer, None);
        assert!(!server.any());
        assert!(note(PrintTransport::WebServer, server).contains("ignores"));
        // A USB printer in the browser follows its profile's advertised ranges.
        let usb = support(
            PrintTransport::WebUsb,
            Some(ProfileRanges {
                tear_offset: true,
                media_offset: false,
            }),
        );
        assert!(usb.extra_feed && !usb.shift_right);
        let usb_unknown = support(PrintTransport::WebUsb, None);
        assert!(!usb_unknown.any());
    }

    #[test]
    fn the_draft_applies_the_bounds_and_summarises_the_result() {
        let draft = OptionsDraft {
            feed_text: "9".into(),
            shift_right_text: "-4".into(),
            shift_down_text: "2.5".into(),
        };
        assert_eq!(
            draft.adjust(),
            Adjust {
                extra_feed_um: 5000,
                shift_right_um: 0,
                shift_down_um: 2500,
            }
        );
        assert_eq!(summary(draft.adjust()), "feed 5 mm, down 2.5 mm");
        assert_eq!(summary(Adjust::default()), "no extra feed or shift");
        let no_shift = OptionsSupport {
            extra_feed: true,
            shift_right: false,
            shift_down: false,
            unknown: false,
        };
        let sent = draft.sent_adjust(no_shift);
        assert_eq!(sent.extra_feed_um, 5000);
        assert_eq!(sent.shift_right_um, 0);
        assert_eq!(sent.shift_down_um, 0);
        assert_eq!(summary_for(no_shift, sent), "feed 5 mm");
        assert_eq!(
            summary_for(OptionsSupport::none(), sent),
            "not available for this printer"
        );
    }

    #[test]
    fn the_note_for_a_network_printer_says_network() {
        let none = support(PrintTransport::WebNetwork, None);
        assert_eq!(none, OptionsSupport::none());
        let text = note(PrintTransport::WebNetwork, none);
        assert!(text.contains("This network printer"), "{text}");
        assert!(!text.contains("browser"), "{text}");
        // A profile that advertises the ranges still gets the fields.
        let ranges = ProfileRanges {
            tear_offset: true,
            media_offset: true,
        };
        assert!(support(PrintTransport::WebNetwork, Some(ranges)).any());
    }

    #[test]
    fn the_note_for_a_bluetooth_printer_says_bluetooth() {
        let none = support(PrintTransport::WebBluetooth, None);
        let text = note(PrintTransport::WebBluetooth, none);
        assert!(text.contains("This Bluetooth printer"), "{text}");
        assert!(!text.contains("browser"), "{text}");
    }
}
