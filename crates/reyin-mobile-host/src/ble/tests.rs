//! The Bluetooth bridge against a scripted fake of the native side: no radio, no simulator.

use std::ffi::c_void;
use std::sync::Mutex;

use reyin_model::device::TransportTuning;
use reyin_model::transport::{DeviceAddress, Transport, TransportKind, TransportProvider};
use reyin_transport_ble::{BleProvider, HostBackend};

use reyin_transport_ble::host_codec::lenient::{MAX_NAME_CHARS, clean_name};

use super::*;
use crate::BRIDGE_VERSION;

const NORDIC: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const WRITE: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
const NOTIFY: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

/// The links are process-wide: the tests that count them or fill them run one at a time.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the fake native side does with a request.
enum Reply {
    Ok(Value),
    Status(i32),
    /// Never answers (a hung radio); only a cancel or a deadline ends the request.
    Silent,
}

type Script = Box<dyn Fn(&Value, u64) -> Reply + Send + Sync>;

struct Fake {
    log: Mutex<Vec<(u64, Value)>>,
    script: Script,
}

impl Fake {
    fn ops(&self, op: &str) -> Vec<Value> {
        let log = self.log.lock().unwrap();
        log.iter()
            .filter(|(_, body)| body["op"] == op)
            .map(|(_, body)| body.clone())
            .collect()
    }

    fn count(&self) -> usize {
        self.log.lock().unwrap().len()
    }
}

unsafe extern "C" fn dispatch(host: *mut c_void, id: u64, json: *const u8, len: usize) {
    // SAFETY: the tests leak the `Fake` and pass it as `host`; the bridge passes `len` bytes.
    let fake = unsafe { &*(host as *const Fake) };
    let bytes = unsafe { std::slice::from_raw_parts(json, len) };
    let body: Value = serde_json::from_slice(bytes).expect("the bridge sends JSON");
    fake.log.lock().unwrap().push((id, body.clone()));
    // The lock is not held while the script runs: it may call the native entries itself.
    let (status, text) = match (fake.script)(&body, id) {
        Reply::Ok(value) => (0, value.to_string()),
        Reply::Status(status) => (status, String::new()),
        Reply::Silent => return,
    };
    // SAFETY: the pointer and length describe `text`, which outlives the call.
    unsafe { crate::reyin_host_complete(id, status, text.as_ptr(), text.len()) };
}

fn start(
    script: impl Fn(&Value, u64) -> Reply + Send + Sync + 'static,
) -> (BridgeBle, &'static Fake) {
    let fake: &'static Fake = Box::leak(Box::new(Fake {
        log: Mutex::new(Vec::new()),
        script: Box::new(script),
    }));
    let vtable = HostVtable {
        version: BRIDGE_VERSION,
        host: std::ptr::from_ref(fake) as *mut c_void,
        request: dispatch,
    };
    (
        BridgeBle::from_vtable(vtable).expect("a current table"),
        fake,
    )
}

/// A healthy label printer on a Nordic UART service.
fn printer(body: &Value, _id: u64) -> Reply {
    match body["op"].as_str().unwrap() {
        "scan" => {
            Reply::Ok(json!([{"id": "P1", "name": "ZD421", "rssi": -50, "services": [NORDIC]}]))
        }
        "discover" => Reply::Ok(json!([{"uuid": NORDIC, "characteristics": [
            {"uuid": WRITE, "write": true, "write_without_response": true},
            {"uuid": NOTIFY, "notify": true},
        ]}])),
        "mtu" => Reply::Ok(json!({"mtu": 185})),
        "read" => Reply::Ok(json!({"data": [1, 2, 3]})),
        _ => Reply::Ok(json!({})),
    }
}

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).unwrap()
}

async fn connected(ble: &BridgeBle) -> Arc<dyn HostConnection> {
    ble.connect("P1").await.expect("connected")
}

fn token_of(fake: &Fake) -> u64 {
    fake.ops("connect").last().expect("a connect")["connection"]
        .as_u64()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_scripted_printer_is_found_opened_and_written_in_mtu_chunks() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(printer);
    let provider = BleProvider::with_backend(Arc::new(HostBackend::new(Arc::new(ble))));
    let found = provider.discover(Duration::from_secs(1)).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].address.address, "ble:P1");
    assert_eq!(found[0].rssi, Some(-50));
    let scan = &fake.ops("scan")[0];
    assert_eq!(scan["timeout_ms"], 1000);
    assert!(scan["services"].as_array().unwrap().len() <= MAX_ITEMS);

    let address = DeviceAddress {
        kind: TransportKind::Ble,
        address: "ble:P1".into(),
    };
    let transport = provider
        .open_ble(&address, &TransportTuning::default())
        .await
        .unwrap();
    // MTU 185 is 182 payload bytes per write.
    assert_eq!(transport.info().mtu, Some(182));
    let label = vec![7u8; 1000];
    transport.write_all(&label).await.unwrap();
    let writes = fake.ops("write");
    let sent: Vec<u8> = writes
        .iter()
        .flat_map(|w| {
            w["data"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_u64().unwrap() as u8)
        })
        .collect();
    assert_eq!(sent, label);
    assert!(
        writes.len() >= 6,
        "1000 bytes need at least six 182-byte writes"
    );
    for write in &writes {
        assert!(write["data"].as_array().unwrap().len() <= 182);
        assert_eq!(write["characteristic"], WRITE);
        assert_eq!(write["connection"].as_u64().unwrap(), token_of(fake));
    }
    transport.close().await.unwrap();
}

/// The wire the three codec users pin once (see `reyin-transport-ble`'s `host-wire.json`).
fn wire() -> Value {
    serde_json::from_str(include_str!("../../../reyin-transport-ble/host-wire.json")).unwrap()
}

#[tokio::test(start_paused = true)]
async fn the_requests_sent_and_the_replies_taken_are_the_pinned_ones() {
    let _one = ONE_AT_A_TIME.lock().await;
    let pinned = wire();
    let replies = pinned["replies"].clone();
    let (ble, fake) = start(move |body, _| {
        let name = match body["op"].as_str().unwrap() {
            op @ ("scan" | "discover" | "mtu" | "read") => op,
            _ => "empty",
        };
        Reply::Ok(replies[name].clone())
    });
    let found = ble
        .scan(&[uuid(NORDIC)], Duration::from_millis(1500))
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    let link = connected(&ble).await;
    assert_eq!(link.discover().await.unwrap().len(), 1);
    link.subscribe(uuid(NOTIFY)).await.unwrap();
    link.unsubscribe(uuid(NOTIFY)).await.unwrap();
    assert_eq!(link.mtu(247).await.unwrap(), 247);
    link.write(uuid(WRITE), &[0, 255], WriteKind::WithResponse)
        .await
        .unwrap();
    assert_eq!(link.read(uuid(WRITE)).await.unwrap(), [1, 2, 3]);
    link.request_high_priority().await.unwrap();
    link.disconnect().await.unwrap();
    for (name, request) in pinned["requests"].as_object().unwrap() {
        let sent = fake.ops(name);
        assert_eq!(sent.len(), 1, "{name}");
        let mut sent = sent[0].clone();
        if sent.get("connection").is_some() {
            // The token is Rust's own; the pinned requests use 7.
            sent["connection"] = request["connection"].clone();
        }
        assert_eq!(&sent, request, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_disconnect_in_the_middle_of_a_write_ends_the_link_for_good() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(|body, _| {
        if body["op"] == "write" && body["data"] == json!([2]) {
            // The radio drops: the native side reports the link down, then fails the write.
            reyin_host_disconnected(body["connection"].as_u64().unwrap());
            return Reply::Status(2);
        }
        printer(body, 0)
    });
    let connection = connected(&ble).await;
    let mut down = connection.disconnect_events();
    connection
        .write(uuid(WRITE), &[1], WriteKind::WithResponse)
        .await
        .unwrap();
    let failed = connection
        .write(uuid(WRITE), &[2], WriteKind::WithResponse)
        .await;
    assert!(matches!(failed, Err(TransportError::Gone)));
    assert_eq!(down.next().await, Some(()));
    assert_eq!(down.next().await, None);
    // A later event stream sees the link already down, and nothing reaches the native side.
    assert_eq!(connection.disconnect_events().next().await, Some(()));
    let before = fake.count();
    let later = connection
        .write(uuid(WRITE), &[3], WriteKind::WithoutResponse)
        .await;
    assert!(matches!(later, Err(TransportError::Gone)));
    assert_eq!(fake.count(), before);
    drop(connection);
    assert!(
        fake.ops("disconnect").is_empty(),
        "native already lost the link"
    );
}

#[tokio::test]
async fn malformed_adverts_are_skipped_and_the_rest_are_shown() {
    let long = "n".repeat(200);
    let (ble, _) = start(move |_, _| {
        Reply::Ok(json!([
            {"id": "ok", "name": "Good", "rssi": -40, "services": [NORDIC]},
            {"id": "badservice", "services": ["not-a-uuid"]},
            {"services": []},
            {"id": "ctl\u{0}", "services": []},
            {"id": "wide", "name": format!("\u{202E}{long}\u{7}"), "rssi": 70000, "services": []},
            {"id": "ok", "name": "Twin", "services": []},
            {"id": "noservices"},
            {"id": "toomany", "services": vec![NORDIC; MAX_ITEMS + 1]},
        ]))
    });
    let found = ble.scan(&[], Duration::from_secs(1)).await.unwrap();
    let ids: Vec<&str> = found.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["ok", "wide"]);
    assert_eq!(found[0].name.as_deref(), Some("Good"));
    let name = found[1].name.as_deref().unwrap();
    assert_eq!(name.chars().count(), MAX_NAME_CHARS);
    assert!(name.chars().all(|c| c == 'n'));
    assert_eq!(
        found[1].rssi, None,
        "an out of range strength is not believed"
    );
}

#[tokio::test]
async fn an_oversize_or_misshapen_scan_reply_is_refused() {
    let items = vec![json!({"id": "a", "services": []}); MAX_ITEMS + 1];
    let (ble, _) = start(move |_, _| Reply::Ok(Value::Array(items.clone())));
    assert!(ble.scan(&[], Duration::from_secs(1)).await.is_err());
    let (ble, _) = start(|_, _| Reply::Ok(json!({"id": "a"})));
    assert!(ble.scan(&[], Duration::from_secs(1)).await.is_err());
    let (ble, _) = start(printer);
    let many = vec![uuid(NORDIC); MAX_ITEMS + 1];
    assert!(matches!(
        ble.scan(&many, Duration::from_secs(1)).await,
        Err(TransportError::Unsupported)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_broken_service_table_is_refused_whole() {
    let _one = ONE_AT_A_TIME.lock().await;
    for table in [
        json!({"uuid": NORDIC}),
        json!([{"uuid": "zzz", "characteristics": []}]),
        json!([{"uuid": NORDIC}]),
        json!([{"uuid": NORDIC, "characteristics": [{"uuid": "zzz"}]}]),
        Value::Array(vec![
            json!({"uuid": NORDIC, "characteristics": []});
            MAX_ITEMS + 1
        ]),
        json!([{"uuid": NORDIC, "characteristics": vec![json!({"uuid": WRITE}); MAX_ITEMS + 1]}]),
    ] {
        let (ble, _) = start(move |body, id| {
            if body["op"] == "discover" {
                Reply::Ok(table.clone())
            } else {
                printer(body, id)
            }
        });
        let connection = connected(&ble).await;
        assert!(connection.discover().await.is_err());
    }
    let (ble, _) = start(printer);
    let services = connected(&ble).await.discover().await.unwrap();
    assert_eq!(services.len(), 1);
    assert!(
        services[0].characteristics[0]
            .properties
            .write_without_response
    );
    assert!(services[0].characteristics[1].properties.notify);
}

#[tokio::test(start_paused = true)]
async fn payloads_and_numbers_are_bounded() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(|body, id| match body["op"].as_str().unwrap() {
        "mtu" => match body["target"].as_u64().unwrap() {
            1 => Reply::Ok(json!({"mtu": 22})),
            2 => Reply::Ok(json!({"mtu": 513})),
            3 => Reply::Ok(json!({"mtu": "big"})),
            _ => Reply::Ok(json!({"mtu": 247})),
        },
        "read" => match body["characteristic"].as_str().unwrap() {
            WRITE => Reply::Ok(json!({"data": vec![0; MAX_PAYLOAD + 1]})),
            NOTIFY => Reply::Ok(json!({"data": [1, 300]})),
            _ => printer(body, id),
        },
        _ => printer(body, id),
    });
    let connection = connected(&ble).await;
    for target in 1..=3 {
        assert!(connection.mtu(target).await.is_err());
    }
    assert_eq!(connection.mtu(4).await.unwrap(), 247);
    assert!(connection.read(uuid(WRITE)).await.is_err());
    assert!(connection.read(uuid(NOTIFY)).await.is_err());
    assert_eq!(connection.read(uuid(NORDIC)).await.unwrap(), [1, 2, 3]);
    let before = fake.count();
    let big = vec![0u8; MAX_PAYLOAD + 1];
    assert!(
        connection
            .write(uuid(WRITE), &big, WriteKind::WithResponse)
            .await
            .is_err()
    );
    assert_eq!(
        fake.count(),
        before,
        "an oversize write never reaches the native side"
    );
    connection
        .write(uuid(WRITE), &big[..MAX_PAYLOAD], WriteKind::WithoutResponse)
        .await
        .unwrap();
    assert_eq!(fake.ops("write")[0]["with_response"], false);
}

#[tokio::test(start_paused = true)]
async fn notifications_need_a_live_token_and_are_bounded() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(|body, id| {
        if body["op"] == "connect" {
            // Before the connect completes the token is not live: this packet is dropped.
            let token = body["connection"].as_u64().unwrap();
            // SAFETY: a live array of three bytes for the call.
            unsafe { reyin_host_notify(token, [9u8, 9, 9].as_ptr(), 3) };
        }
        printer(body, id)
    });
    let connection = connected(&ble).await;
    let token = token_of(fake);
    let mut stream = connection.notifications();
    for n in 0..(NOTIFY_QUEUE + 40) {
        let packet = [n as u8; 2];
        // SAFETY: a live array of two bytes for the call.
        unsafe { reyin_host_notify(token, packet.as_ptr(), 2) };
    }
    // Too long, empty, null and for another token: all ignored.
    let long = [0u8; MAX_PAYLOAD + 1];
    // SAFETY: the pointers are live for the lengths given, or null with a zero length.
    unsafe {
        reyin_host_notify(token, long.as_ptr(), long.len());
        reyin_host_notify(token, long.as_ptr(), 0);
        reyin_host_notify(token, std::ptr::null(), 4);
        reyin_host_notify(token + 1000, long.as_ptr(), 2);
    }
    let first = stream.next().await.unwrap();
    assert_eq!(
        first,
        [0, 0],
        "the pre-connect packet was dropped, arrival order kept"
    );
    let mut taken = 1;
    while tokio::time::timeout(Duration::from_millis(1), stream.next())
        .await
        .is_ok()
    {
        taken += 1;
    }
    assert_eq!(taken, NOTIFY_QUEUE, "a flood past the queue is dropped");
    // The stream is handed out once.
    assert_eq!(connection.notifications().next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_refused_timed_out_or_cancelled_connect_leaves_no_token_behind() {
    let _one = ONE_AT_A_TIME.lock().await;
    let base = links().len();
    let (ble, _) = start(|_, _| Reply::Status(4));
    assert!(matches!(
        ble.connect("P1").await,
        Err(TransportError::Permission(PermissionKind::Bluetooth))
    ));
    assert_eq!(links().len(), base);

    let (ble, fake) = start(|_, _| Reply::Silent);
    assert!(matches!(
        ble.connect("P1").await,
        Err(TransportError::Timeout)
    ));
    assert_eq!(links().len(), base);
    let connect_id = fake.log.lock().unwrap()[0].0;
    let cancels = fake.ops("cancel");
    assert_eq!(cancels.len(), 1, "the native connect is told to stop");
    assert_eq!(cancels[0]["target"].as_u64().unwrap(), connect_id);
    // The late answer and a late packet for the abandoned token are ignored.
    let token = token_of(fake);
    // SAFETY: a live array of one byte for the call.
    unsafe { reyin_host_notify(token, [1u8].as_ptr(), 1) };
    let text = "{}";
    // SAFETY: the pointer and length describe `text`.
    unsafe { crate::reyin_host_complete(connect_id, 0, text.as_ptr(), text.len()) };
    assert_eq!(links().len(), base);

    // The native side ending the link while it connects makes the connect fail.
    let (ble, _) = start(|body, id| {
        if body["op"] == "connect" {
            reyin_host_disconnected(body["connection"].as_u64().unwrap());
        }
        printer(body, id)
    });
    assert!(matches!(ble.connect("P1").await, Err(TransportError::Gone)));
    assert_eq!(links().len(), base);
    // A bad id never reaches the native side.
    let (ble, fake) = start(printer);
    for id in ["", "a\nb", &"x".repeat(MAX_ID_BYTES + 1)] {
        assert!(ble.connect(id).await.is_err());
    }
    assert_eq!(fake.count(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_native_status_is_one_of_the_fixed_categories() {
    let _one = ONE_AT_A_TIME.lock().await;
    for (status, ok) in [
        (1, "Timeout"),
        (2, "Gone"),
        (3, "Busy"),
        (4, "Permission"),
        (5, "Gone"),
        (6, "Io"),
        (99, "Io"),
    ] {
        let (ble, _) = start(move |_, _| Reply::Status(status));
        let error = ble.scan(&[], Duration::from_secs(1)).await.unwrap_err();
        let name = format!("{error:?}");
        assert!(name.starts_with(ok), "status {status} gave {name}");
        // Never a native diagnostic.
        assert!(!name.contains("secret"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_scan_that_never_answers_ends_at_its_deadline_and_is_cancelled() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(|_, _| Reply::Silent);
    // A long timeout is clamped to 30 s for the native side.
    let result = ble.scan(&[], Duration::from_secs(600)).await;
    assert!(matches!(result, Err(TransportError::Timeout)));
    assert_eq!(fake.ops("scan")[0]["timeout_ms"], 30_000);
    assert_eq!(fake.ops("cancel").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn at_most_eight_links_and_a_dropped_one_is_closed_natively() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(printer);
    let mut open = Vec::new();
    let room = MAX_LINKS - links().len();
    for _ in 0..room {
        open.push(connected(&ble).await);
    }
    assert!(matches!(
        ble.connect("P1").await,
        Err(TransportError::Busy(_))
    ));
    let tokens: Vec<u64> = fake
        .ops("connect")
        .iter()
        .map(|c| c["connection"].as_u64().unwrap())
        .collect();
    assert!(
        tokens.windows(2).all(|w| w[0] < w[1]),
        "tokens are never reused"
    );
    drop(open.pop());
    assert_eq!(
        fake.ops("disconnect").len(),
        1,
        "the dropped link is closed on the radio"
    );
    open.push(connected(&ble).await);
    assert!(token_of(fake) > *tokens.last().unwrap());
    drop(open);
    assert_eq!(fake.ops("disconnect").len(), 1 + room);
}

#[tokio::test(start_paused = true)]
async fn a_disconnect_is_told_again_when_the_native_answer_is_missing() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(|body, id| {
        if body["op"] == "disconnect" && body["connection"].is_u64() {
            // Silent for the request Rust waits on.
            return Reply::Silent;
        }
        printer(body, id)
    });
    let connection = connected(&ble).await;
    let result = connection.disconnect().await;
    assert!(matches!(result, Err(TransportError::Timeout)));
    // The request, then the repeat that nobody waits for.
    assert_eq!(fake.ops("disconnect").len(), 2);
    assert!(matches!(
        connection.read(uuid(NORDIC)).await,
        Err(TransportError::Gone)
    ));
    drop(connection);
    assert_eq!(fake.ops("disconnect").len(), 2);

    let (ble, fake) = start(printer);
    let connection = connected(&ble).await;
    connection.disconnect().await.unwrap();
    assert_eq!(fake.ops("disconnect").len(), 1);
}

#[test]
fn names_lose_every_hidden_character() {
    let name =
        clean_name("a\u{200B}b\u{FEFF}c\u{2028}d\u{2029}e\u{061C}\u{200F}\u{202E}f\u{2066}g\u{7}h");
    assert_eq!(name, "abcdefgh");
}

#[tokio::test(start_paused = true)]
async fn a_connect_dropped_after_the_native_answer_closes_the_link() {
    let _one = ONE_AT_A_TIME.lock().await;
    let base = links().len();
    let (ble, fake) = start(|body, id| {
        if body["op"] == "connect" {
            Reply::Silent
        } else {
            printer(body, id)
        }
    });
    let mut connect = Box::pin(ble.connect("P1"));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(std::future::Future::poll(connect.as_mut(), &mut cx).is_pending());
    // The radio connected and answered ok, but nobody polls the future again: it is dropped.
    let (connect_id, token) = {
        let log = fake.log.lock().unwrap();
        (log[0].0, log[0].1["connection"].as_u64().unwrap())
    };
    // SAFETY: the pointer and length describe the text.
    unsafe { crate::reyin_host_complete(connect_id, 0, b"{}".as_ptr(), 2) };
    drop(connect);
    let told = fake.ops("disconnect");
    assert_eq!(told.len(), 1, "the radio link is closed");
    assert_eq!(told[0]["connection"].as_u64().unwrap(), token);
    assert_eq!(links().len(), base);
}

/// The JNI entry's path (`android.rs`): the Java array's length is checked and the token looked
/// up before a byte is copied, so an oversized, negative, empty or unknown-token notification is
/// dropped without being read.
#[tokio::test(start_paused = true)]
async fn a_kotlin_notification_is_bounded_and_needs_a_live_token_before_it_is_copied() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (ble, fake) = start(|body, id| {
        if body["op"] == "connect" {
            let token = body["connection"].as_u64().unwrap();
            take_notification(token, 1, |_| panic!("copied before the link was live"));
        }
        printer(body, id)
    });
    let connection = connected(&ble).await;
    let token = token_of(fake);
    let mut stream = connection.notifications();
    let over = i32::try_from(MAX_PAYLOAD).unwrap() + 1;
    for (to, length) in [
        (token, over),
        (token, i32::MAX),
        (token, -1),
        (token, 0),
        (token + 1000, 2),
    ] {
        take_notification(to, length, |_| {
            panic!("copied {length} bytes for token {to}")
        });
    }
    // A copy that fails (the Java call threw) delivers nothing.
    take_notification(token, 2, |_| None);
    let limit = i32::try_from(MAX_PAYLOAD).unwrap();
    take_notification(token, limit, |n| Some(vec![5; n]));
    assert_eq!(
        stream.next().await.unwrap().len(),
        MAX_PAYLOAD,
        "the limit itself passes"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(1), stream.next())
            .await
            .is_err(),
        "nothing else was delivered"
    );
}
