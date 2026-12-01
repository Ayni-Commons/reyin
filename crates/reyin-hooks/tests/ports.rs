//! `default_ports_are_distinct` (HK-I2, RR-25): the three default ports differ, over the
//! configuration defaults, the sources of the other two listeners and the docs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use reyin_hooks::inbound::{DEFAULT_PORT, InboundConfig, Listen};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn port_in(text: &str, after: &str) -> u16 {
    let i = text
        .find(after)
        .unwrap_or_else(|| panic!("{after} not found"));
    let rest = &text[i + after.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap()
}

#[test]
fn default_ports_are_distinct() {
    let hooks = match InboundConfig::default().listen {
        Listen::Tcp(a) => a.port(),
        Listen::Unix(_) => panic!("the default is TCP"),
    };
    assert_eq!(hooks, DEFAULT_PORT);
    assert_eq!(hooks, 8633);
    let editor_src =
        std::fs::read_to_string(root().join("crates/reyin-editor-ui/src/web_print.rs")).unwrap();
    let editor = port_in(&editor_src, "DEFAULT_SERVER: &str = \"http://127.0.0.1:");
    let ipp_src = std::fs::read_to_string(root().join("crates/reyin-ipp/src/server.rs")).unwrap();
    let ipp = port_in(&ipp_src, "SocketAddr::from(([127, 0, 0, 1], ");
    assert_eq!((ipp, editor), (8631, 8632));
    let all = [ipp, editor, hooks];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b);
        }
    }
    // The channel registry states the same table (not in every checkout).
    if let Ok(channels) = std::fs::read_to_string(root().join("docs/security/channels.md")) {
        assert!(channels.contains("8633"));
    }
}
