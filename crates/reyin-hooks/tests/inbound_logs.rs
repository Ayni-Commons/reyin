//! The listener logs causes and never the path token, a signature, a secret or a body
//! (HK-L3, WH-16). Own test binary: the subscriber is global, so the callsite cache of other
//! tests cannot hide events.
#![allow(clippy::unwrap_used, clippy::expect_used)]

// Keep this file to one test: the subscriber is installed globally.
mod common;

use std::sync::Arc;

use common::*;

const CT: (&str, &str) = ("Content-Type", "application/json");

// ---- logs and status never hold the token or the body (HK-L3, WH-16) -------------------------

#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

#[tokio::test]
async fn path_token_absent_from_logs_and_status() {
    let cap = Capture::default();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(cap.clone())
        .finish();
    tracing::subscriber::set_global_default(sub).unwrap();
    let (r, _store, _) = start(base_config()).await;
    let marker = b"{\"name\":\"BODY-MARKER-QQ\"}";
    let bad_sig = shopify("/hooks/shop", marker, b"another-secret-value", "i", "t");
    let bad_sig_value = sig(b"another-secret-value", marker);
    raw(r.addr, &bad_sig).await;
    raw(
        r.addr,
        &req(
            "POST",
            &format!("/hooks/hintconn/{HINT_TOKEN}"),
            &[CT],
            marker,
        ),
    )
    .await;
    raw(
        r.addr,
        &req(
            "POST",
            "/hooks/hintconn/WRONGtoken0123456789abcdef",
            &[CT],
            marker,
        ),
    )
    .await;
    raw(
        r.addr,
        &req("POST", &format!("/hooks/ghost/{HINT_TOKEN}"), &[CT], marker),
    )
    .await;
    raw(
        r.addr,
        &req("POST", &format!("/hooks/shop/{HINT_TOKEN}"), &[CT], marker),
    )
    .await;
    let logs = String::from_utf8(cap.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.is_empty(), "the listener logs causes");
    for needle in [
        HINT_TOKEN,
        "WRONGtoken0123456789abcdef",
        "BODY-MARKER-QQ",
        bad_sig_value.as_str(),
        "another-secret-value",
        std::str::from_utf8(SHOP_SECRET).unwrap(),
    ] {
        assert!(!logs.contains(needle), "log holds {needle}");
    }
    let status_dump = format!("{:?}", r.listener.status());
    assert!(!status_dump.contains(HINT_TOKEN));
    let fp = r.listener.status().connections[&conn("hintconn")]
        .token_fingerprint
        .clone()
        .unwrap();
    assert_eq!(fp.len(), 4);
}
