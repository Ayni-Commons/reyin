//! `is_date_value` is the engine's own date reader, so a value the editor keeps in a
//! label file is one the engine reads back.

use reyin_templates::is_date_value;

#[test]
fn the_check_accepts_exactly_what_a_date_variable_reads() {
    for good in [
        "2026-11-01",
        "2026-11-01T10:00:00Z",
        "2026-11-01T10:00:00+02:00",
        "2026-11-01T10:00:00",
        "2026-11-01T10:00:00.250",
    ] {
        assert!(is_date_value(good), "{good}");
    }
    for bad in [
        "",
        "tomorrow",
        "today+3d",
        "2026-13-01",
        "01/11/2026",
        " 2026-11-01",
    ] {
        assert!(!is_date_value(bad), "{bad}");
    }
}
