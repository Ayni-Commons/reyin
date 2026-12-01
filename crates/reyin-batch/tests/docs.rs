//! The documented notices of the crate (BAT-77).
#![allow(clippy::unwrap_used, missing_docs)]

mod docs {
    const MARKER: &str = "QR-CONTENT-BUYER-CHOSEN";

    /// `docs::qr_content_notice_present`: the crate documentation states the notice with its
    /// stable marker. The UI string table lives in the editor and the flow guide in
    /// `docs/guides`; each has its own test (`docs::qr_content_notice_present_in_flow_guide`).
    #[test]
    fn qr_content_notice_present() {
        let lib = include_str!("../src/lib.rs");
        let docs: String = lib
            .lines()
            .filter_map(|l| l.strip_prefix("//!"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(docs.contains(MARKER), "marker missing from the crate docs");
        let flat = docs.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains(
                "the content of QR codes and barcodes is chosen by whoever supplied the data"
            ),
            "notice sentence missing"
        );
        assert!(flat.contains("limits only their length and character set, never their meaning"));
    }

    /// The scale command the documentation names is the one the scale tests state.
    #[test]
    fn scale_command_is_documented() {
        let lib = include_str!("../src/lib.rs");
        let scale = include_str!("scale.rs");
        let cmd = "cargo test -p reyin-batch --all-features --test scale -- --ignored --test-threads=1 --nocapture";
        assert!(lib.contains(cmd));
        assert!(scale.contains(cmd));
    }
}
