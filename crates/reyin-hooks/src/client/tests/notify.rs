// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `notify` executor against a local TLS server and a resolver stub.

use std::sync::atomic::AtomicUsize;

use reyin_flow::testing::FakeSecrets;
use reyin_flow::{
    ActionErrorCode, ActionExecutor, BatchKey, CancelToken, FlowId, IdemKey, RunId, RunMode,
    StepContext, StepId, Timestamp,
};
use serde_json::{Value, json};

use super::*;
use crate::client::notify::{Level, LocalNotices, NotifyExecutor, NotifyTarget};

const KEY: &str = "rf1-abcdefghijklmnopqrstuvwxyz234567";
const URL_TOKEN: &str = "WEBHOOK-PATH-TOKEN-0123456789";

fn cx(mode: RunMode) -> StepContext {
    StepContext::new(
        RunId::parse("run-1").unwrap(),
        FlowId::parse("shop").unwrap(),
        StepId::parse("s1").unwrap(),
        1,
        IdemKey::parse(KEY).unwrap(),
        BatchKey::parse("flow:run-1:s1").unwrap(),
        Timestamp::from_millis(99),
        CancelToken::never(),
        Arc::new(FakeSecrets::new()),
        mode,
    )
}

#[derive(Default)]
struct Sink {
    seen: StdMutex<Vec<(Level, usize)>>,
}

impl LocalNotices for Sink {
    fn raise<'a>(
        &'a self,
        _: &'a StepContext,
        level: Level,
        message_len: usize,
    ) -> BoxFuture<'a, Result<(), reyin_flow::ActionError>> {
        self.seen.lock().unwrap().push((level, message_len));
        Box::pin(async { Ok(()) })
    }
}

struct Ex {
    r: Rig,
    exec: NotifyExecutor,
    sink: Arc<Sink>,
}

async fn ex(handler: Handler) -> Ex {
    let r = rig(handler, |c, _| {
        // The notify connection, not `shop`, is the one under test: give the policy its own.
        c.id = id("chat");
    })
    .await;
    let port = r.server.port;
    let target = NotifyTarget::parse(
        id("chat"),
        &format!("https://api.example/hooks/{URL_TOKEN}"),
        Some(port),
    )
    .unwrap();
    let sink = Arc::new(Sink::default());
    let secrets: Vec<(SecretRef, Arc<dyn SecretSetStore>)> = vec![(
        SecretRef::parse("shop_token").unwrap(),
        Arc::new(FakeStore { deny: false }),
    )];
    // The target's own egress rules are what the daemon gives the client.
    assert!(target.egress().is_ok());
    let exec = NotifyExecutor::new(
        Some(Arc::new(r.client.clone())),
        [target],
        Some(Arc::clone(&sink) as Arc<dyn LocalNotices>),
        secrets,
    );
    Ex { r, exec, sink }
}

fn step(extra: Value) -> Value {
    let mut p = json!({"connection": "chat", "message": "hello", "level": "info"});
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    p
}

impl Ex {
    async fn run(&self, p: Value) -> Result<Value, reyin_flow::ActionError> {
        self.exec
            .execute(&cx(RunMode::Live), p)
            .await
            .map(|o| o.value)
    }
}

#[tokio::test]
async fn notify_local_sends_no_network_traffic() {
    let e = ex(json_ok()).await;
    let out = e
        .run(step(json!({"connection": "local", "level": "error"})))
        .await
        .unwrap();
    assert_eq!(out, json!({"delivered": true}));
    assert_eq!(e.r.server.accepted(), 0);
    assert_eq!(e.r.resolver.calls(), 0);
    assert_eq!(*e.sink.seen.lock().unwrap(), vec![(Level::Error, 5)]);
    // A dry run records nothing either.
    let out = e
        .exec
        .dry_run(&cx(RunMode::Dry), step(json!({"connection": "local"})))
        .await
        .unwrap();
    assert_eq!(out.value["dry_run"], true);
    assert_eq!(e.sink.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn notify_message_capped_at_1_kib() {
    let e = ex(json_ok()).await;
    e.run(step(json!({"message": "a".repeat(5000)})))
        .await
        .unwrap();
    let head = e.r.server.heads()[0].clone();
    let body: Value = serde_json::from_str(head.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["message"].as_str().unwrap().len(), 1024);
    // The local length is the capped one too.
    e.run(step(
        json!({"connection": "local", "message": "b".repeat(5000)}),
    ))
    .await
    .unwrap();
    assert_eq!(e.sink.seen.lock().unwrap()[0].1, 1024);
}

#[tokio::test]
async fn notify_webhook_uses_guarded_client() {
    let e = ex(json_ok()).await;
    e.run(step(json!({}))).await.unwrap();
    let head = e.r.server.heads()[0].clone();
    assert_eq!(path_of(&head), format!("/hooks/{URL_TOKEN}"));
    assert!(
        head.to_ascii_lowercase()
            .contains(&format!("idempotency-key: {KEY}"))
    );
    // The guard refuses private and metadata addresses: nothing is sent.
    let before = e.r.server.accepted();
    for ip in ["169.254.169.254", "10.0.0.5", "::1"] {
        e.r.resolver.set("api.example", &[&[ip]]);
        let err = e.run(step(json!({}))).await.unwrap_err();
        assert_eq!(err.code, ActionErrorCode::Policy, "{ip}");
    }
    assert_eq!(e.r.server.accepted(), before);
    // Members that could name a destination are not members; an unknown connection is refused.
    for member in ["url", "host", "path", "headers"] {
        let err = e.run(step(json!({ member: "x" }))).await.unwrap_err();
        assert_eq!(err.code, ActionErrorCode::Invalid, "{member}");
    }
    let err = e
        .run(step(json!({"connection": "shop"})))
        .await
        .unwrap_err();
    assert_eq!(err.code, ActionErrorCode::Policy);
    assert!(
        e.exec
            .validate(&step(json!({"connection": "shop"})))
            .iter()
            .any(|i| i.code == "param_connection_not_bound")
    );
    assert!(e.exec.validate(&step(json!({}))).is_empty());
    assert!(
        e.exec
            .validate(&step(json!({"level": "loud"})))
            .iter()
            .any(|i| i.code == "param_bad_value")
    );
}

#[tokio::test]
async fn notify_message_secret_canary_scrubbed() {
    let e = ex(json_ok()).await;
    let token = std::str::from_utf8(TOKEN).unwrap();
    let text = format!("x {token} y {URL_TOKEN} z");
    e.run(step(json!({"message": text}))).await.unwrap();
    let head = e.r.server.heads()[0].clone();
    let body = head.split_once("\r\n\r\n").unwrap().1;
    assert!(!body.contains(token) && !body.contains(URL_TOKEN), "{body}");
    assert!(body.contains("x <secret> y <secret> z"), "{body}");
    // The target and the executor print no URL.
    let shown = format!(
        "{:?}{:?}",
        e.exec,
        NotifyTarget::parse(
            id("chat"),
            &format!("https://api.example/{URL_TOKEN}"),
            None
        )
        .unwrap()
    );
    assert!(!shown.contains(URL_TOKEN) && !shown.contains("api.example"));
}

#[tokio::test]
async fn notify_failure_is_not_retried_beyond_three() {
    let count = Arc::new(AtomicUsize::new(0));
    let c2 = count.clone();
    let e = ex(Arc::new(move |_, _| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(reply("503 Service Unavailable", &[], b""))
    }))
    .await;
    // One attempt per call: the executor never retries by itself.
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    let d = e.exec.defaults();
    assert_eq!(
        (d.max_attempts, d.timeout_ms, d.idempotent),
        (3, 15_000, false)
    );
    // Errors carry no URL.
    assert!(!format!("{err:?}").contains(URL_TOKEN));
}

#[test]
fn notify_target_url_rules() {
    for bad in [
        "http://api.example/x",
        "https://127.0.0.1/x",
        "https://[::1]/x",
        "https://u:p@api.example/x",
        "https://api.example/x?token=1",
        "https://api.example/x#f",
        "https://localhost/x",
        "https://api.example/a%2Fb",
        "https://api.example/a//b",
    ] {
        assert!(NotifyTarget::parse(id("chat"), bad, None).is_err(), "{bad}");
    }
    assert!(NotifyTarget::parse(id("chat"), "https://api.example:8443/a/b", None).is_ok());
}

fn sent_message(e: &Ex, i: usize) -> String {
    let head = e.r.server.heads()[i].clone();
    let body: Value = serde_json::from_str(head.split_once("\r\n\r\n").unwrap().1).unwrap();
    body["message"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn notify_cut_lands_on_a_character_boundary() {
    let e = ex(json_ok()).await;
    // Two ASCII bytes, then 3-byte characters: byte 1024 is inside a character.
    let text = format!("ab{}", "€".repeat(400));
    let out = e.run(step(json!({"message": text}))).await.unwrap();
    assert_eq!(out, json!({"delivered": true, "truncated": true}));
    let sent = sent_message(&e, 0);
    assert_eq!(sent.len(), 1022);
    assert!(sent.starts_with("ab€") && sent.ends_with('€'));
    // Not cut: no marker.
    let out = e.run(step(json!({}))).await.unwrap();
    assert_eq!(out, json!({"delivered": true}));
}

#[tokio::test]
async fn notify_secret_across_the_cap_is_removed() {
    let e = ex(json_ok()).await;
    // The URL token starts at byte 1000 and would be cut at 1024 if the cap came first.
    let text = format!("{}{URL_TOKEN} tail", "a".repeat(1000));
    e.run(step(json!({"message": text}))).await.unwrap();
    let sent = sent_message(&e, 0);
    assert!(!sent.contains("WEBHOOK-PATH"), "{sent}");
    assert!(sent.contains("<secret>"));
}

#[tokio::test]
async fn notify_message_control_characters_become_spaces() {
    let e = ex(json_ok()).await;
    e.run(step(json!({"message": "a\nb\r\u{7}c\u{202e}d\u{2028}e"})))
        .await
        .unwrap();
    assert_eq!(sent_message(&e, 0), "a b  c d e");
    // Chat markup is passed through as text (documented).
    e.run(step(
        json!({"message": "<!channel> <https://x.example|go>"}),
    ))
    .await
    .unwrap();
    assert_eq!(sent_message(&e, 1), "<!channel> <https://x.example|go>");
}

struct Missing;

impl SecretStore for Missing {
    fn get<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async { Err(SecretError::NotFound) })
    }
}

impl SecretSetStore for Missing {
    fn get_set<'a>(
        &'a self,
        _: &'a SecretRef,
    ) -> BoxFuture<'a, Result<crate::secrets::SecretSet, SecretStoreError>> {
        Box::pin(async { Err(SecretStoreError::NotFound) })
    }

    fn exists<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async { Ok(false) })
    }
}

#[tokio::test]
async fn notify_a_missing_secret_does_not_stop_a_notice() {
    let e = ex(json_ok()).await;
    let target = NotifyTarget::parse(
        id("chat"),
        "https://api.example/hooks/abcdefghij",
        Some(e.r.server.port),
    )
    .unwrap();
    let missing: Vec<(SecretRef, Arc<dyn SecretSetStore>)> =
        vec![(SecretRef::parse("gone_secret").unwrap(), Arc::new(Missing))];
    let exec = NotifyExecutor::new(Some(Arc::new(e.r.client.clone())), [target], None, missing);
    exec.execute(&cx(RunMode::Live), step(json!({})))
        .await
        .unwrap();
    // A store that fails for another reason does stop it, before anything is sent.
    let target = NotifyTarget::parse(
        id("chat"),
        "https://api.example/hooks/abcdefghij",
        Some(e.r.server.port),
    )
    .unwrap();
    let denied: Vec<(SecretRef, Arc<dyn SecretSetStore>)> = vec![(
        SecretRef::parse("x_secret").unwrap(),
        Arc::new(FakeStore { deny: true }),
    )];
    let exec = NotifyExecutor::new(Some(Arc::new(e.r.client.clone())), [target], None, denied);
    let before = e.r.server.accepted();
    assert!(
        exec.execute(&cx(RunMode::Live), step(json!({})))
            .await
            .is_err()
    );
    assert_eq!(e.r.server.accepted(), before);
}
