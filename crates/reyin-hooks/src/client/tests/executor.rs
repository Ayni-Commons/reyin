// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `http_request` executor against local TLS servers and resolver stubs. No real
//! network; the destination is always the connection's, which these tests build themselves.

use reyin_flow::testing::FakeSecrets;
use reyin_flow::{
    ActionErrorCode, ActionExecutor, BatchKey, CancelToken, FlowId, IdemKey, RunId, RunMode,
    StepContext, StepId, Timestamp,
};
use serde_json::{Value, json};

use super::*;
use crate::client::executor::{Destination, HttpRequestExecutor, MAX_OUTPUT_BODY};

const KEY: &str = "rf1-abcdefghijklmnopqrstuvwxyz234567";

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

/// The connection as the host builds it: the same allow list and slot as the rig's.
fn shop_conn(port: u16, form: Option<Form>, follow: bool) -> ConnectionEgress {
    let mut c = ConnectionEgress::new(id("shop"));
    c.allow = ["api.example", "b.example"]
        .iter()
        .map(|h| AllowEntry::host(h).unwrap().with_ports(&[port]).unwrap())
        .collect();
    c.local_exceptions = vec!["127.0.0.0/16".parse().unwrap()];
    if follow {
        c.redirects = RedirectPolicy::Follow { max_hops: 2 };
    }
    if let Some(f) = form {
        c.auth = Some((slot_for(f), Arc::new(FakeStore { deny: false })));
    }
    c
}

struct Ex {
    r: Rig,
    exec: HttpRequestExecutor,
}

async fn ex_with(handler: Handler, form: Option<Form>, follow: bool) -> Ex {
    let r = rig(handler, move |c, _| {
        if follow {
            c.redirects = RedirectPolicy::Follow { max_hops: 2 };
        }
        if let Some(f) = form {
            c.auth = Some((slot_for(f), Arc::new(FakeStore { deny: false })));
        }
    })
    .await;
    let port = r.server.port;
    let dest = Destination::new(&shop_conn(port, form, follow), "api.example", Some(port)).unwrap();
    let client = if follow {
        r.client
            .clone()
            .with_hop_exceptions(vec!["127.0.0.0/16".parse().unwrap()])
    } else {
        r.client.clone()
    };
    let exec = HttpRequestExecutor::new(Some(Arc::new(client)), [dest]);
    Ex { r, exec }
}

async fn ex(handler: Handler) -> Ex {
    ex_with(handler, None, false).await
}

fn step(extra: Value) -> Value {
    let mut p = json!({"connection": "shop", "method": "GET", "path": "/orders"});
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

fn head_has(head: &str, line: &str) -> bool {
    head.to_ascii_lowercase()
        .contains(&format!("\r\n{}\r\n", line.to_ascii_lowercase()))
}

// ---- the destination --------------------------------------------------------------------------

#[tokio::test]
async fn http_request_destination_comes_only_from_the_connection() {
    let e = ex(json_ok()).await;
    // A hostile value in a path or a query reaches the connection's host as harmless text.
    let out = e
        .run(step(json!({
            "path": "/orders/user%3Apass%40evil.example",
            "query": {"q": "a%26b%3Dc%23%40%3Fx"}
        })))
        .await
        .unwrap();
    assert_eq!(out, json!({"status": 200, "body": {"ok": true}}));
    let head = e.r.server.heads()[0].clone();
    assert_eq!(
        path_of(&head),
        "/orders/user%3Apass%40evil.example?q=a%26b%3Dc%23%40%3Fx"
    );
    assert!(head_has(
        &head,
        &format!("host: api.example:{}", e.r.server.port)
    ));
    // Everything that would change the host, the scheme, the port or the path is refused
    // before a socket opens.
    for path in [
        "https://evil.example/x",
        "//evil.example/x",
        "/a/../b",
        "/a/%2e%2e/b",
        "/a/%2E%2e/b",
        "/a%2Fb",
        "/a/",
        "/a//b",
        "evil.example/x",
        "/a%00b",
        "/a\\b",
    ] {
        let err = e.run(step(json!({"path": path}))).await.unwrap_err();
        assert!(!err.retryable, "{path}");
        assert!(
            matches!(err.code, ActionErrorCode::Invalid | ActionErrorCode::Policy),
            "{path}: {err:?}"
        );
    }
    assert_eq!(e.r.server.accepted(), 1);
    // `?` and `#` in a path are text of one segment: they cannot start a query or a fragment.
    e.run(step(json!({"path": "/a?b=c"}))).await.unwrap();
    e.run(step(json!({"path": "/a#frag"}))).await.unwrap();
    assert_eq!(path_of(&e.r.server.heads()[1]), "/a%3Fb%3Dc");
    assert_eq!(path_of(&e.r.server.heads()[2]), "/a%23frag");
    // A member that could carry a destination is not a member.
    for member in ["host", "url", "port", "scheme", "base_url", "proxy"] {
        let err = e
            .run(step(json!({ member: "evil.example" })))
            .await
            .unwrap_err();
        assert_eq!(err.code, ActionErrorCode::Invalid, "{member}");
    }
    // A connection that has no destination is refused, and so is a missing one.
    let err = e
        .run(step(json!({"connection": "evil"})))
        .await
        .unwrap_err();
    assert_eq!(err.code, ActionErrorCode::Policy);
    assert_eq!(e.r.server.accepted(), 3);
}

#[tokio::test]
async fn http_request_refuses_private_and_metadata_addresses() {
    let e = ex(json_ok()).await;
    for ip in [
        "169.254.169.254",
        "10.0.0.5",
        "192.168.1.1",
        "::1",
        "fd00::1",
        "100.64.0.1",
    ] {
        e.r.resolver.set("api.example", &[&[ip]]);
        let err = e.run(step(json!({}))).await.unwrap_err();
        assert_eq!(err.code, ActionErrorCode::Policy, "{ip}");
        assert!(!err.retryable, "{ip}");
    }
    assert_eq!(e.r.server.accepted(), 0);
}

#[tokio::test]
async fn http_request_redirect_off_by_default() {
    let e = ex(Arc::new(|_, _| {
        Some(redirect_to("https://b.example/steal"))
    }))
    .await;
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(err.code, ActionErrorCode::Upstream);
    assert!(!err.retryable, "a GET changes nothing: a plain failure");
    // Only the first request was made: the second host never saw a connection.
    assert_eq!(e.r.server.accepted(), 1);
    assert_eq!(e.r.resolver.calls(), 1);
}

#[test]
fn destination_needs_a_plain_allowed_name() {
    let c = shop_conn(443, None, false);
    for bad in [
        "127.0.0.1",
        "[::1]",
        "*.example",
        "api.example:8443",
        "localhost",
        "b.other",
    ] {
        assert!(Destination::new(&c, bad, None).is_err(), "{bad}");
    }
    assert!(
        Destination::new(&c, "api.example", Some(8443)).is_err(),
        "port is not listed"
    );
    assert!(Destination::new(&c, "api.example", None).is_ok());
    assert!(Destination::new(&c, "api.example", Some(443)).is_ok());
}

// ---- headers, body and the key ------------------------------------------------------------------

#[tokio::test]
async fn http_request_header_names_are_fixed_or_from_the_list() {
    let e = ex(json_ok()).await;
    for name in [
        "Host",
        "Authorization",
        "Cookie",
        "Proxy-Authorization",
        "Content-Length",
        "Transfer-Encoding",
        "Connection",
        "Idempotency-Key",
        "Accept",
        "User-Agent",
        "X-HTTP-Method-Override",
        "X-Forwarded-For",
        "X-Api-Key",
        "X-Shopify-Access-Token",
        "Origin",
        "Referer",
        // No `x-` name is open: a flow cannot say who the caller is or what the request was.
        "X-Original-URI",
        "X-User-Id",
        "X-Jwt-Assertion",
        "X-Accel-Redirect",
        "X-Tenant",
        "X-Sendfile",
        "X-Anything",
    ] {
        let err = e
            .run(step(json!({"headers": {name: "v"}})))
            .await
            .unwrap_err();
        assert!(
            !err.retryable && err.code != ActionErrorCode::Network,
            "{name}: {err:?}"
        );
    }
    assert_eq!(e.r.server.accepted(), 0);
    e.run(step(
        json!({"headers": {"X-Api-Version": "2", "If-None-Match": "abc"}}),
    ))
    .await
    .unwrap();
    let head = e.r.server.heads()[0].clone();
    assert!(head_has(&head, "x-api-version: 2") && head_has(&head, "if-none-match: abc"));
    // A header value that is not plain text is refused.
    assert!(
        e.run(step(
            json!({"headers": {"X-Request-Id": "a\r\nHost: evil"}})
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn http_request_body_and_content_type() {
    let e = ex(json_ok()).await;
    e.run(step(json!({"method": "PUT", "body": {"a": [1, 2]}})))
        .await
        .unwrap();
    e.run(step(json!({"method": "PUT", "body": "plain text"})))
        .await
        .unwrap();
    e.run(step(
        json!({"method": "PUT", "body": "{}", "headers": {"content-type": "application/json"}}),
    ))
    .await
    .unwrap();
    let heads = e.r.server.heads();
    assert!(
        head_has(&heads[0], "content-type: application/json")
            && heads[0].ends_with(r#"{"a":[1,2]}"#)
    );
    assert!(
        head_has(&heads[1], "content-type: text/plain; charset=utf-8")
            && heads[1].ends_with("plain text")
    );
    assert!(head_has(&heads[2], "content-type: application/json"));
    // A body on GET is refused, and so is a number as a body.
    assert!(e.run(step(json!({"body": "x"}))).await.is_err());
    assert!(
        e.run(step(json!({"method": "POST", "body": 5})))
            .await
            .is_err()
    );
    assert_eq!(e.r.server.accepted(), 3);
}

#[tokio::test]
async fn http_request_idempotency_key_header_set_from_step_key() {
    let e = ex(json_ok()).await;
    e.run(step(json!({"method": "POST", "body": {}})))
        .await
        .unwrap();
    e.run(step(json!({"method": "PATCH", "body": {}})))
        .await
        .unwrap();
    e.run(step(json!({"method": "GET"}))).await.unwrap();
    e.run(step(json!({"method": "DELETE", "idempotency_key": true})))
        .await
        .unwrap();
    let heads = e.r.server.heads();
    let line = format!("idempotency-key: {KEY}");
    assert!(head_has(&heads[0], &line), "{}", heads[0]);
    assert!(head_has(&heads[1], &line));
    assert!(!heads[2].to_ascii_lowercase().contains("idempotency-key"));
    assert!(head_has(&heads[3], &line));
}

#[tokio::test]
async fn http_request_idempotency_key_not_sent_across_hosts() {
    let r = ex_with(hop_handler(), Some(Form::Header), true).await;
    r.run(step(json!({"method": "POST", "path": "/ab", "body": {}})))
        .await
        .unwrap();
    let heads = r.r.server.heads();
    assert_eq!(heads.len(), 2);
    assert!(head_has(&heads[0], &format!("idempotency-key: {KEY}")));
    assert!(has_credential(Form::Header, &heads[0]));
    // The request that followed the redirect to the other host carries neither.
    assert!(heads[1].to_ascii_lowercase().contains("host: b.example"));
    assert!(
        !heads[1].to_ascii_lowercase().contains("idempotency-key"),
        "{}",
        heads[1]
    );
    assert!(!has_credential(Form::Header, &heads[1]));
}

// ---- secrets ---------------------------------------------------------------------------------------

#[tokio::test]
async fn http_request_secret_goes_only_to_the_auth_slot() {
    let token = std::str::from_utf8(TOKEN).unwrap().to_owned();
    for form in [Form::Header, Form::Basic, Form::Query] {
        // The service echoes whatever it was sent, the credential included.
        let handler: Handler = Arc::new(|_, head| {
            let body =
                json!({"echo": head, "list": [head.lines().next().unwrap_or("")]}).to_string();
            Some(reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                body.as_bytes(),
            ))
        });
        let e = ex_with(handler, Some(form), false).await;
        let out = e.run(step(json!({}))).await.unwrap();
        // Positive control: the credential did reach the service, in the slot.
        assert!(has_credential(form, &e.r.server.heads()[0]), "{form:?}");
        let text = out.to_string();
        assert!(!text.contains(&token), "{form:?}: {text}");
        if !matches!(form, Form::Basic) {
            assert!(text.contains("<secret>"), "{form:?}: {text}");
        }
        for debug in [format!("{:?}", e.exec), format!("{:?}", cx(RunMode::Live))] {
            assert!(!debug.contains(&token));
        }
    }
    // A step cannot add its own credential, in a header or in the slot's query parameter.
    let e = ex_with(json_ok(), Some(Form::Query), false).await;
    for p in [
        step(json!({"query": {"key": "mine"}})),
        step(json!({"query": {"KEY": "mine"}})),
        step(json!({"headers": {"Authorization": "Bearer x"}})),
    ] {
        assert!(e.run(p).await.is_err());
    }
    assert_eq!(e.r.server.accepted(), 0);
    // An error text carries no credential, no host and no path.
    let e = ex_with(
        Arc::new(|_, _| Some(reply("500 Internal Server Error", &[], b"boom"))),
        Some(Form::Header),
        false,
    )
    .await;
    let err = e
        .run(step(json!({"path": "/secret-path"})))
        .await
        .unwrap_err();
    let shown = format!("{err} {err:?}");
    for needle in [token.as_str(), "api.example", "secret-path", "boom"] {
        assert!(!shown.contains(needle), "{shown}");
    }
}

// ---- the answer --------------------------------------------------------------------------------------

#[tokio::test]
async fn http_request_response_is_capped_and_not_stored_whole() {
    let big = vec![b'a'; MAX_OUTPUT_BODY + 1];
    let ok = vec![b'a'; MAX_OUTPUT_BODY - 2];
    let (big2, ok2) = (big.clone(), ok.clone());
    let e = ex(Arc::new(move |i, _| {
        let mut body = if i == 0 { ok2.clone() } else { big2.clone() };
        // Valid JSON strings.
        body.insert(0, b'"');
        body.push(b'"');
        if i == 2 {
            body = vec![b'x'; 2 * 1024 * 1024];
        }
        Some(reply(
            "200 OK",
            &[("Content-Type", "application/json")],
            &body,
        ))
    }))
    .await;
    let out = e.run(step(json!({}))).await.unwrap();
    assert_eq!(out["body"].as_str().unwrap().len(), MAX_OUTPUT_BODY - 2);
    // Over what a step output may hold: no output at all.
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::Upstream, false)
    );
    // Over the client's own cap while it streams.
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::Upstream, false)
    );
}

#[tokio::test]
async fn http_request_status_and_body_mapping() {
    let h: Handler = Arc::new(|i, _| {
        Some(match i {
            0 => reply("401 Unauthorized", &[], b""),
            1 => reply(
                "404 Not Found",
                &[("Content-Type", "application/json")],
                b"{}",
            ),
            2 => reply("429 Too Many Requests", &[("Retry-After", "7")], b""),
            3 => reply("503 Service Unavailable", &[], b""),
            4 => reply(
                "404 Not Found",
                &[("Content-Type", "application/json")],
                b"{\"gone\":1}",
            ),
            5 => reply("204 No Content", &[], b""),
            6 => reply(
                "200 OK",
                &[("Content-Type", "text/plain; charset=utf-8")],
                b"hello",
            ),
            7 => reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                b"{not json",
            ),
            8 => reply(
                "201 Created",
                &[("Content-Type", "application/json")],
                b"[1]",
            ),
            _ => reply("418 I'm a teapot", &[], b""),
        })
    });
    let e = ex(h).await;
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::Unauthorized, false)
    );
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::NotFound, false)
    );
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::RateLimited, true)
    );
    assert_eq!(err.retry_after, Some(Duration::from_secs(7)));
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!((err.code, err.retryable), (ActionErrorCode::Upstream, true));
    // The step expects 404.
    let out = e.run(step(json!({"expect_status": [404]}))).await.unwrap();
    assert_eq!(out, json!({"status": 404, "body": {"gone": 1}}));
    assert_eq!(
        e.run(step(json!({}))).await.unwrap(),
        json!({"status": 204, "body": null})
    );
    assert_eq!(e.run(step(json!({}))).await.unwrap()["body"], "hello");
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::Upstream, false)
    );
    // 201 is not in the list the step expects.
    let err = e
        .run(step(json!({"expect_status": [200]})))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::Upstream, false)
    );
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert_eq!(err.code, ActionErrorCode::Upstream);
}

#[tokio::test]
async fn http_request_gateway_statuses_are_transient() {
    let e = ex(Arc::new(|i, _| {
        Some(match i {
            0 => reply("502 Bad Gateway", &[], b""),
            1 => reply("504 Gateway Timeout", &[("Retry-After", "3")], b""),
            2 => reply("408 Request Timeout", &[], b""),
            _ => reply("425 Too Early", &[], b""),
        })
    }))
    .await;
    for (n, after) in [(0, None), (1, Some(3)), (2, None), (3, None)] {
        let err = e.run(step(json!({}))).await.unwrap_err();
        assert_eq!(
            (err.code, err.retryable),
            (ActionErrorCode::Upstream, true),
            "{n}"
        );
        assert_eq!(err.retry_after, after.map(Duration::from_secs), "{n}");
    }
}

#[tokio::test]
async fn http_request_network_failures_are_classified() {
    let e = ex(Arc::new(|_, _| None)).await;
    e.r.resolver.set("api.example", &[&[]]);
    let err = e.run(step(json!({}))).await.unwrap_err();
    assert!(err.retryable);
    let none = HttpRequestExecutor::new(None, []);
    let err = none
        .execute(&cx(RunMode::Live), step(json!({})))
        .await
        .unwrap_err();
    assert_eq!((err.code, err.retryable), (ActionErrorCode::Policy, false));
}

// ---- dry run and validation ---------------------------------------------------------------------------

#[tokio::test]
async fn dry_run_sends_nothing() {
    let e = ex_with(json_ok(), Some(Form::Header), false).await;
    let out = e
        .exec
        .dry_run(
            &cx(RunMode::Dry),
            step(json!({"method": "POST", "query": {"a": "b%20c"}, "body": {"n": 1}, "headers": {"X-Request-Id": "1"}})),
        )
        .await
        .unwrap()
        .value;
    assert_eq!(e.r.server.accepted(), 0);
    assert_eq!(e.r.resolver.calls(), 0);
    let shown = out.to_string();
    assert_eq!(out["request"]["host"], "api.example");
    assert_eq!(out["request"]["target"], "/orders?a=b%20c");
    assert_eq!(out["request"]["idempotency_key"], true);
    // The credential is attached only on a live call.
    assert!(!shown.contains(std::str::from_utf8(TOKEN).unwrap()));
    // A dry run refuses what a live call refuses.
    assert!(
        e.exec
            .dry_run(
                &cx(RunMode::Dry),
                step(json!({"path": "https://evil.example/"}))
            )
            .await
            .is_err()
    );
    assert!(
        e.exec
            .dry_run(&cx(RunMode::Dry), step(json!({"connection": "evil"})))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn validate_refuses_what_a_step_may_not_say() {
    let e = ex_with(json_ok(), Some(Form::Query), false).await;
    let codes = |p: Value| -> Vec<(&'static str, String)> {
        e.exec
            .validate(&p)
            .into_iter()
            .map(|i| (i.code, i.pointer))
            .collect()
    };
    assert!(codes(step(json!({"query": {"a": "{{trigger.payload.x}}"}, "headers": {"X-Request-Id": "1"}, "expect_status": [200, 404], "idempotency_key": true}))).is_empty());
    assert_eq!(
        codes(step(json!({"connection": "other"}))),
        [("param_connection_not_bound", "/connection".to_owned())]
    );
    assert_eq!(
        codes(step(json!({"headers": {"Authorization": "x"}}))),
        [(
            "param_header_not_allowed",
            "/headers/Authorization".to_owned()
        )]
    );
    assert_eq!(
        codes(step(json!({"query": {"key": "x"}}))),
        [("param_credential_name", "/query/key".to_owned())]
    );
    assert_eq!(
        codes(step(json!({"body": {}}))),
        [("param_body_on_get", "/body".to_owned())]
    );
    assert_eq!(
        codes(
            json!({"connection": "shop", "method": "TRACE", "path": "/x", "url": "https://evil.example"})
        ),
        [
            ("param_unknown_member", "/url".to_owned()),
            ("param_bad_value", "/method".to_owned())
        ]
    );
    assert_eq!(codes(json!({})).len(), 3);
    assert_eq!(codes(json!([])), [("param_wrong_type", String::new())]);
    assert!(e.exec.is_bound("shop") && !e.exec.is_bound("other"));
    for i in e.exec.validate(&step(
        json!({"headers": {"Authorization": "secret-value-123456"}}),
    )) {
        assert!(!i.pointer.contains("secret-value"));
    }
}

// ---- answers that cannot be used, derived secrets, validators ---------

/// One answer per request index: a redirect that is not followed, a type that is refused, a
/// body over what an output may hold, a body that is not JSON.
fn unusable_answers() -> Handler {
    Arc::new(|i, _| {
        Some(match i % 4 {
            0 => redirect_to("https://b.example/x"),
            1 => reply("200 OK", &[("Content-Type", "text/html")], b"<p>ok</p>"),
            2 => {
                let mut body = vec![b'a'; MAX_OUTPUT_BODY + 10];
                body.insert(0, b'"');
                body.push(b'"');
                reply(
                    "201 Created",
                    &[("Content-Type", "application/json")],
                    &body,
                )
            }
            _ => reply(
                "201 Created",
                &[("Content-Type", "application/json")],
                b"{not json",
            ),
        })
    })
}

#[tokio::test]
async fn http_request_post_failures_after_send_are_unknown_outcome() {
    let e = ex(unusable_answers()).await;
    // The request was sent and answered: a POST may have taken effect, so the error is the one
    // the engine treats as an unknown outcome (retryable `Upstream`), never a refusal.
    for n in 0..4 {
        let err = e
            .run(step(json!({"method": "POST", "body": {}})))
            .await
            .unwrap_err();
        assert_eq!(
            (err.code, err.retryable),
            (ActionErrorCode::Upstream, true),
            "{n}: {err:?}"
        );
        assert!(err.message.contains("may have taken effect"), "{n}");
        assert_eq!(
            e.r.server.accepted(),
            n + 1,
            "one request each, no hidden retry"
        );
    }
    // The same answers to a GET change nothing: plain failures.
    for n in 0..4 {
        let err = e.run(step(json!({}))).await.unwrap_err();
        assert_eq!(
            (err.code, err.retryable),
            (ActionErrorCode::Upstream, false),
            "{n}: {err:?}"
        );
    }
    // DELETE and PATCH are not GET.
    let e = ex(unusable_answers()).await;
    for method in ["PUT", "PATCH", "DELETE"] {
        let err = e.run(step(json!({"method": method}))).await.unwrap_err();
        assert!(err.retryable, "{method}");
    }
}

#[tokio::test]
async fn http_request_not_sent_errors_say_so() {
    let e = ex(json_ok()).await;
    e.r.resolver.set("api.example", &[&[]]);
    let err = e
        .run(step(json!({"method": "POST", "body": {}})))
        .await
        .unwrap_err();
    assert!(err.message.contains("nothing was sent"), "{err:?}");
    // A credential that cannot be read is a definite failure, found before anything is sent.
    let r = rig(json_ok(), |c, _| {
        c.auth = Some((slot_for(Form::Header), Arc::new(FakeStore { deny: true })));
    })
    .await;
    let port = r.server.port;
    let mut conn = shop_conn(port, None, false);
    conn.auth = Some((slot_for(Form::Header), Arc::new(FakeStore { deny: true })));
    let dest = Destination::new(&conn, "api.example", Some(port)).unwrap();
    let exec = HttpRequestExecutor::new(Some(Arc::new(r.client.clone())), [dest]);
    let err = exec
        .execute(
            &cx(RunMode::Live),
            step(json!({"method": "POST", "body": {}})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        (err.code, err.retryable),
        (ActionErrorCode::Internal, false)
    );
    assert_eq!(r.server.accepted(), 0);
}

#[tokio::test]
async fn validate_refuses_a_template_in_a_string_body_that_is_not_text() {
    let e = ex(json_ok()).await;
    let codes = |p: Value| -> Vec<&'static str> {
        e.exec.validate(&p).into_iter().map(|i| i.code).collect()
    };
    let post = |body: &str, ct: Option<&str>| {
        let mut p = step(json!({"method": "POST", "body": body}));
        if let Some(ct) = ct {
            p["headers"] = json!({"Content-Type": ct});
        }
        p
    };
    for ct in [
        "application/json",
        "application/x-www-form-urlencoded",
        "application/xml; charset=utf-8",
        // Structured text: a value could add elements, fields or members.
        "text/xml",
        "text/json",
        "text/html",
        "text/csv",
        "TEXT/xml",
        "text/xml; charset=utf-8",
        "text/plainx",
    ] {
        assert_eq!(
            codes(post("note={{ trigger.payload.note }}", Some(ct))),
            ["param_body_template_unsafe"],
            "{ct}"
        );
        // A bare placeholder is the whole body: still buyer text.
        assert_eq!(
            codes(post("{{ trigger.payload.note }}", Some(ct))),
            ["param_body_template_unsafe"]
        );
        // No template: fine.
        assert!(codes(post("a=b", Some(ct))).is_empty());
    }
    // Plain text, and no content type at all (sent as text/plain), stay allowed; so does an
    // object body, which is encoded as a whole.
    assert!(codes(post("hi {{ trigger.payload.note }}", Some("text/plain"))).is_empty());
    assert!(
        codes(post(
            "hi {{ trigger.payload.note }}",
            Some("text/plain; charset=utf-8")
        ))
        .is_empty()
    );
    assert!(codes(post("hi {{ trigger.payload.note }}", Some("TEXT/PLAIN"))).is_empty());
    assert!(codes(post("hi {{ trigger.payload.note }}", None)).is_empty());
    let mut obj = step(json!({"method": "POST", "body": {"n": "{{ trigger.payload.note }}"}}));
    obj["headers"] = json!({"content-type": "application/json"});
    assert!(codes(obj).is_empty());
}

#[tokio::test]
async fn http_request_refuses_headers_that_differ_only_by_case() {
    let e = ex(json_ok()).await;
    let p = step(
        json!({"method": "PUT", "body": {}, "headers": {"Content-Type": "application/json", "content-type": "text/plain"}}),
    );
    assert!(e.run(p.clone()).await.is_err());
    assert!(e.exec.dry_run(&cx(RunMode::Dry), p.clone()).await.is_err());
    assert_eq!(e.r.server.accepted(), 0);
    let issues: Vec<_> = e.exec.validate(&p).into_iter().map(|i| i.code).collect();
    assert_eq!(issues, ["param_duplicate_header"]);
}

#[tokio::test]
async fn http_request_credential_query_name_is_compared_after_decoding() {
    let e = ex_with(json_ok(), Some(Form::Query), false).await;
    for key in ["key", "KEY", "ke%79", "KE%79", "%6Bey", "%4bEy"] {
        let mut q = serde_json::Map::new();
        q.insert(key.to_owned(), json!("mine"));
        let p = step(json!({ "query": q }));
        assert!(e.run(p.clone()).await.is_err(), "{key}");
        assert!(
            e.exec
                .validate(&p)
                .iter()
                .any(|i| i.code == "param_credential_name"),
            "{key}"
        );
    }
    assert_eq!(e.r.server.accepted(), 0);
    // A name that merely contains it is another parameter.
    e.run(step(json!({"query": {"keyword": "x"}})))
        .await
        .unwrap();
}

#[tokio::test]
async fn http_request_numbers_and_booleans_in_a_query_are_their_text() {
    let e = ex(json_ok()).await;
    e.run(step(
        json!({"query": {"limit": 10, "flag": true, "ratio": 1.5}}),
    ))
    .await
    .unwrap();
    assert_eq!(
        path_of(&e.r.server.heads()[0]),
        "/orders?flag=true&limit=10&ratio=1.5"
    );
    assert!(
        e.exec
            .validate(&step(json!({"query": {"a": [1]}})))
            .iter()
            .any(|i| i.code == "param_wrong_type")
    );
}

#[tokio::test]
async fn http_request_echo_scrub_covers_derived_forms() {
    use base64::Engine as _;
    let token = std::str::from_utf8(TOKEN).unwrap();
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("shopuser:{token}"));
    let bare = basic.trim_end_matches('=').to_owned();
    for form in [Form::Basic, Form::Header, Form::Query] {
        let (b1, b2) = (basic.clone(), bare.clone());
        let handler: Handler = Arc::new(move |_, _| {
            let mut body = serde_json::Map::new();
            body.insert("padded".into(), json!(b1));
            body.insert("bare".into(), json!(b2));
            body.insert("whole".into(), json!(format!("Basic {b1}")));
            body.insert("nested".into(), json!([{"x": format!("t={TOKEN_TEXT}&")}]));
            // The credential as a key.
            body.insert(TOKEN_TEXT.into(), json!(1));
            Some(reply(
                "200 OK",
                &[("Content-Type", "application/json")],
                Value::Object(body).to_string().as_bytes(),
            ))
        });
        let e = ex_with(handler, Some(form), false).await;
        let out = e.run(step(json!({}))).await.unwrap().to_string();
        assert!(!out.contains(token), "{form:?}: {out}");
        // The encoded forms are the credential's only where the slot sends them.
        if matches!(form, Form::Basic) {
            assert!(
                !out.contains(basic.as_str()) && !out.contains(bare.as_str()),
                "{out}"
            );
        }
        assert!(out.contains("<secret>"), "{form:?}: {out}");
    }
}

const TOKEN_TEXT: &str = "tok_0123456789abcdefghij";

#[tokio::test]
async fn validate_checks_the_literal_path_header_values_and_the_connections_own_header() {
    // A slot that fills a header a step could otherwise name.
    let r = rig(json_ok(), |_, _| {}).await;
    let port = r.server.port;
    let mut conn = shop_conn(port, None, false);
    conn.auth = Some((
        AuthSlot::Header {
            name: HeaderName::from_static("x-request-id"),
            prefix: String::new(),
            secret: SecretRef::parse("shop_token").unwrap(),
        },
        Arc::new(FakeStore { deny: false }),
    ));
    let dest = Destination::new(&conn, "api.example", Some(port)).unwrap();
    let exec = HttpRequestExecutor::new(Some(Arc::new(r.client.clone())), [dest]);
    let codes =
        |p: Value| -> Vec<&'static str> { exec.validate(&p).into_iter().map(|i| i.code).collect() };
    assert_eq!(
        codes(step(json!({"headers": {"X-Request-Id": "mine"}}))),
        ["param_auth_header"]
    );
    // The dry run refuses it too (it used to pass, and the live call failed late).
    assert!(
        exec.dry_run(
            &cx(RunMode::Dry),
            step(json!({"headers": {"x-request-id": "mine"}}))
        )
        .await
        .is_err()
    );
    for path in [
        "orders",
        "/orders/",
        "/a//b",
        "https://evil.example/x",
        "/a/%zz",
        // Literal dot segments, encoded dots and slashes and a backslash fail at validate, not
        // late at run.
        "/a/../b",
        "/a/./b",
        "/a/%2e%2e/b",
        "/a/%2E/b",
        "/a%2Fb",
        "/a%2fb",
        "/a\\b",
        "/a%5Cb",
        "/a%00b",
    ] {
        assert_eq!(
            codes(step(json!({"path": path}))),
            ["param_path_invalid"],
            "{path}"
        );
    }
    // A path with a placeholder is checked on its literal text.
    assert!(codes(step(json!({"path": "/orders/{{ trigger.payload.id }}"}))).is_empty());
    assert_eq!(
        codes(step(json!({"path": "/orders/{{ trigger.payload.id }}/"}))),
        ["param_path_invalid"]
    );
    assert!(codes(step(json!({"path": "/"}))).is_empty());
    for value in ["caf\u{e9}", "a\r\nb", "a\u{0}b"] {
        assert_eq!(
            codes(step(json!({"headers": {"X-Correlation-Id": value}}))),
            ["param_header_value"],
            "{value:?}"
        );
    }
}

/// A credential made of the characters whose encoded forms differ from the text.
const ODD_SECRET: &str = "pa ss\"wo\\rd/+=&é-0123";

struct OddStore;

impl SecretStore for OddStore {
    fn get<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async move { SecretValue::from_slice(ODD_SECRET.as_bytes()) })
    }
}

impl SecretSetStore for OddStore {
    fn get_set<'a>(
        &'a self,
        _: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>> {
        Box::pin(async move {
            SecretSet::new(vec![
                SecretValue::from_slice(ODD_SECRET.as_bytes()).unwrap(),
            ])
        })
    }

    fn exists<'a>(&'a self, _: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async move { Ok(true) })
    }
}

fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(t) => out.push(t.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(m) => m.iter().for_each(|(k, x)| {
            out.push(k.clone());
            strings(x, out);
        }),
        _ => {}
    }
}

fn odd_slot() -> (AuthSlot, Arc<OddStore>) {
    (
        AuthSlot::Header {
            name: http::header::AUTHORIZATION,
            prefix: "Bearer ".into(),
            secret: SecretRef::parse("shop_token").unwrap(),
        },
        Arc::new(OddStore),
    )
}

#[tokio::test]
async fn http_request_echo_scrub_covers_percent_and_json_forms_of_a_reserved_secret() {
    let encoded = crate::egress::percent_encode(ODD_SECRET);
    let escaped = serde_json::to_string(ODD_SECRET).unwrap();
    let escaped = escaped.trim_matches('"').to_owned();
    // The forms really differ from the text (otherwise this test proves nothing).
    assert!(encoded != ODD_SECRET && escaped != ODD_SECRET && encoded != escaped);
    let (e1, e2) = (encoded.clone(), escaped.clone());
    // The service echoes the credential as a query string, inside a JSON text it embeds, and as
    // it is.
    let handler: Handler = Arc::new(move |_, _| {
        let body = json!({"query": format!("key={e1}&x=1"),
                          "embedded": format!("{{\"k\":\"{e2}\"}}"),
                          "plain": ODD_SECRET});
        Some(reply(
            "200 OK",
            &[("Content-Type", "application/json")],
            body.to_string().as_bytes(),
        ))
    });
    let r = rig(handler, |c, _| {
        let (slot, store) = odd_slot();
        c.auth = Some((slot, store));
    })
    .await;
    let port = r.server.port;
    let mut conn = shop_conn(port, None, false);
    let (slot, store) = odd_slot();
    conn.auth = Some((slot, store));
    let dest = Destination::new(&conn, "api.example", Some(port)).unwrap();
    let exec = HttpRequestExecutor::new(Some(Arc::new(r.client.clone())), [dest]);
    let out = exec
        .execute(&cx(RunMode::Live), step(json!({})))
        .await
        .unwrap()
        .value;
    let mut all = Vec::new();
    strings(&out, &mut all);
    for leak in [ODD_SECRET, encoded.as_str(), escaped.as_str()] {
        assert!(all.iter().all(|t| !t.contains(leak)), "{leak}: {out}");
    }
    assert_eq!(
        all.iter().filter(|t| t.contains("<secret>")).count(),
        3,
        "{out}"
    );
}
