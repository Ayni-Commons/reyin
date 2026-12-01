//! Published canonical vectors for reyin-connect.v1.
//!
//! The vector file is generated from the implementation and checked into the
//! crate so independent relay implementations can test their encoder and
//! signature code. Regenerate only with REYIN_BLESS=1 and review the diff:
//!
//! REYIN_BLESS=1 cargo test -p reyin-connect --test vectors

#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use ciborium::Value;
use common::Fixture;
use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use reyin_connect::cert::key_id;
use reyin_connect::codec::canonical;
use reyin_connect::message::{
    InventoryPrinter, JobUpdate, RelayError, StatusReport, inventory_frame, job_accept_frame,
    job_reject_frame, job_update_frame, pong_frame, status_frame, sync_ticket_request_frame,
};
use reyin_connect::policy::{LocalPolicy, ServerPolicy};
use reyin_connect::session::{Envelope, auth_value};
use reyin_connect::wire::{auth_frame, hello_frame, message_frame, ping_frame, welcome_frame};
use sha2::{Digest, Sha256};

const VECTOR_PATH: &str = "vectors/reyin-connect.v1.json";
const NOW: i64 = 1_700_000_000;

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn cbor(value: &Value) -> String {
    hex(&reyin_connect::codec::encode(value).unwrap())
}

struct Signers {
    fixture: Fixture,
    client: ed25519_dalek::SigningKey,
}

impl Signers {
    fn new() -> Self {
        Self {
            fixture: Fixture::new(),
            client: ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]),
        }
    }

    fn key(&self, name: &str) -> &ed25519_dalek::SigningKey {
        match name {
            "root" => &self.fixture.root,
            "signing" => &self.fixture.signing,
            "status" => &self.fixture.status,
            "client" => &self.client,
            "connector" => self.fixture.connector.signing(),
            other => panic!("unknown signer {other}"),
        }
    }
}

fn server_policy() -> ServerPolicy {
    ServerPolicy {
        exposed: vec!["printer".into()],
        allow_raw: false,
        allow_native: true,
        allow_remote_settings: true,
        max_payload_mib: 32,
        require_confirm_reprint: true,
    }
}

fn offer_body() -> Value {
    Value::Map(vec![
        (
            Value::Text("printer_uid".into()),
            Value::Text("printer".into()),
        ),
        (Value::Text("kind".into()), Value::Text("raster".into())),
        (Value::Text("job_id".into()), Value::Text("job-1".into())),
        (Value::Text("dispatch".into()), Value::Bytes(vec![9u8; 16])),
        (Value::Text("ephemeral".into()), Value::Bytes(vec![8u8; 32])),
        (
            Value::Text("sealed_key".into()),
            Value::Bytes(vec![1, 2, 3, 4]),
        ),
        (
            Value::Text("sealed_payload".into()),
            Value::Bytes(vec![5, 6, 7, 8]),
        ),
        (
            Value::Text("payload_sha256".into()),
            Value::Bytes(vec![7u8; 32]),
        ),
        (
            Value::Text("expires_at".into()),
            Value::Integer((NOW + 300).into()),
        ),
        (
            Value::Text("media".into()),
            Value::Map(vec![
                (
                    Value::Text("width_um".into()),
                    Value::Integer(50_000.into()),
                ),
                (
                    Value::Text("length_um".into()),
                    Value::Integer(40_000.into()),
                ),
            ]),
        ),
    ])
}

fn signed_entries(signers: &Signers) -> Vec<serde_json::Value> {
    let fixture = &signers.fixture;
    let mut entries = Vec::new();

    let push = |name: &str,
                label: &str,
                signer: &str,
                value: Value,
                entries: &mut Vec<serde_json::Value>| {
        let bytes = canonical(label, value.clone()).unwrap();
        let signature = signers.key(signer).sign(&bytes).to_bytes();
        entries.push(serde_json::json!({
            "name": name,
            "label": label,
            "signer": signer,
            "value": cbor(&value),
            "bytes": hex(&bytes),
            "signature": hex(&signature),
        }));
    };

    let signing_cert = fixture.signed_cert(
        &fixture.signing,
        reyin_connect::cert::CertRole::Signing,
        NOW,
    );
    push(
        "cert",
        "reyin connect cert v1",
        "root",
        signing_cert.cert.value(),
        &mut entries,
    );

    let (crl, _) = fixture.signed_crl(3, NOW, NOW + 86_400, &["sha256:revoked"]);
    push(
        "crl",
        "reyin connect crl v1",
        "status",
        crl.value(),
        &mut entries,
    );

    let reset = reyin_connect::cert::RecoveryReset {
        epoch: 2,
        issued_at: NOW,
        connector_id: Some("*".into()),
        floor: NOW - 10,
        revoked_key_ids: vec!["sha256:revoked".into()],
        highest_seq: vec![("sha256:status".into(), 9)],
    };
    push(
        "reset",
        "reyin connect reset v1",
        "root",
        reset.value(),
        &mut entries,
    );

    let (auth, _) = auth_value(
        &fixture.connector,
        &fixture.connector_id,
        &[7u8; 32],
        &[8u8; 32],
        NOW,
        7,
    );
    push(
        "auth",
        "reyin connect auth v1",
        "connector",
        auth,
        &mut entries,
    );

    let (welcome, _) = fixture.welcome([8u8; 32], NOW, server_policy());
    push(
        "welcome",
        "reyin connect welcome v1",
        "signing",
        welcome.value(),
        &mut entries,
    );

    let bodies = [
        ("msg:job.offer", offer_body()),
        (
            "msg:job.cancel",
            Value::Map(vec![(
                Value::Text("job_id".into()),
                Value::Text("job-1".into()),
            )]),
        ),
        (
            "msg:printer.query",
            Value::Map(vec![
                (Value::Text("request".into()), Value::Text("req-1".into())),
                (
                    Value::Text("printer_uid".into()),
                    Value::Text("printer".into()),
                ),
                (Value::Text("probe".into()), Value::Bool(true)),
            ]),
        ),
        (
            "msg:printer.settings",
            Value::Map(vec![
                (Value::Text("request".into()), Value::Text("req-2".into())),
                (
                    Value::Text("printer_uid".into()),
                    Value::Text("printer".into()),
                ),
                (
                    Value::Text("settings".into()),
                    Value::Map(vec![
                        (
                            Value::Text("width_um".into()),
                            Value::Integer(50_000.into()),
                        ),
                        (
                            Value::Text("darkness_pct".into()),
                            Value::Integer(20.into()),
                        ),
                    ]),
                ),
            ]),
        ),
        (
            "msg:policy",
            Value::Map(vec![(
                Value::Text("policy".into()),
                server_policy().value(),
            )]),
        ),
        (
            "msg:status.crl",
            Value::Map(vec![
                (Value::Text("crl".into()), crl.value()),
                (Value::Text("sig".into()), Value::Bytes(vec![3u8; 64])),
            ]),
        ),
        (
            "msg:sync.ticket",
            Value::Map(vec![
                (
                    Value::Text("hub".into()),
                    Value::Text("https://sync.example/v1".into()),
                ),
                (
                    Value::Text("ticket".into()),
                    Value::Text("header.payload.signature".into()),
                ),
                (
                    Value::Text("expires_at".into()),
                    Value::Integer((NOW + 600).into()),
                ),
            ]),
        ),
    ];
    for (name, body) in bodies {
        let envelope = Envelope {
            connector_id: fixture.connector_id.clone(),
            account: fixture.account.clone(),
            kind: name.trim_start_matches("msg:").to_string(),
            key_id: key_id(&fixture.signing.verifying_key().to_bytes()),
            seq: 1,
            exp: NOW + 60,
            body,
            signature: [0u8; 64],
        };
        push(
            name,
            "reyin connect msg v1",
            "signing",
            envelope.value(),
            &mut entries,
        );
    }

    let token = reyin_connect::enrol::EnrolToken::parse(&format!(
        "reyin-enrol:v1:{}:{}",
        hex(&[42u8; 32]),
        hex(&[7u8; 8])
    ))
    .unwrap();
    let proof = reyin_connect::enrol::EnrolProof::create(&token, &fixture.connector).unwrap();
    let enrol_value = Value::Array(vec![
        Value::Bytes(proof.token_hash.to_vec()),
        Value::Bytes(proof.ed25519.to_vec()),
        Value::Bytes(proof.x25519.to_vec()),
    ]);
    push(
        "enrol",
        "reyin connect enrol v1",
        "connector",
        enrol_value,
        &mut entries,
    );

    let eph = [8u8; 32];
    let connector_x = fixture.connector.x25519_public();
    push(
        "payload_info",
        "reyin connect payload v1",
        "connector",
        Value::Array(vec![
            Value::Bytes(eph.to_vec()),
            Value::Bytes(connector_x.to_vec()),
            Value::Text(fixture.connector_id.clone()),
        ]),
        &mut entries,
    );
    push(
        "payload_aad",
        "reyin connect payload aad v1",
        "connector",
        Value::Array(vec![
            Value::Bytes(vec![9u8; 16]),
            Value::Text(fixture.connector_id.clone()),
        ]),
        &mut entries,
    );
    push(
        "e2e_info",
        "reyin connect e2e v1",
        "connector",
        Value::Array(vec![
            Value::Bytes(eph.to_vec()),
            Value::Bytes(connector_x.to_vec()),
            Value::Text(fixture.connector_id.clone()),
        ]),
        &mut entries,
    );
    push(
        "e2e_aad",
        "reyin connect e2e aad v1",
        "connector",
        Value::Array(vec![
            Value::Text("job-1".into()),
            Value::Text("printer".into()),
            Value::Text(fixture.connector_id.clone()),
            Value::Integer((NOW + 300).into()),
        ]),
        &mut entries,
    );
    let digest = Sha256::digest(b"ciphertext");
    push(
        "e2e_sig",
        "reyin connect e2e sig v1",
        "connector",
        Value::Array(vec![
            Value::Text(fixture.connector_id.clone()),
            Value::Text("job-1".into()),
            Value::Text("printer".into()),
            Value::Integer((NOW + 300).into()),
            Value::Bytes(eph.to_vec()),
            Value::Bytes(vec![4u8; 24]),
            Value::Bytes(digest.to_vec()),
        ]),
        &mut entries,
    );

    entries
}

fn message_entries(signers: &Signers) -> Vec<serde_json::Value> {
    let fixture = &signers.fixture;
    let mut entries = Vec::new();
    let push = |name: &str, direction: &str, frame: Value, entries: &mut Vec<serde_json::Value>| {
        entries.push(serde_json::json!({
            "name": name,
            "direction": direction,
            "frame": cbor(&frame),
        }));
    };

    push("hello", "server", hello_frame(&[7u8; 32]), &mut entries);
    push("ping", "server", ping_frame(Some(&[1, 2, 3])), &mut entries);
    push(
        "error",
        "server",
        RelayError {
            code: "E_POLICY".into(),
            request: Some("req-1".into()),
        }
        .value(),
        &mut entries,
    );

    let (welcome, welcome_signature) = fixture.welcome([8u8; 32], NOW, server_policy());
    push(
        "welcome",
        "server",
        welcome_frame(
            &key_id(&fixture.signing.verifying_key().to_bytes()),
            &welcome,
            &welcome_signature,
        ),
        &mut entries,
    );

    let bodies = [
        ("job.offer", offer_body()),
        (
            "job.cancel",
            Value::Map(vec![(
                Value::Text("job_id".into()),
                Value::Text("job-1".into()),
            )]),
        ),
        (
            "printer.query",
            Value::Map(vec![
                (Value::Text("request".into()), Value::Text("req-1".into())),
                (
                    Value::Text("printer_uid".into()),
                    Value::Text("printer".into()),
                ),
                (Value::Text("probe".into()), Value::Bool(false)),
            ]),
        ),
        (
            "printer.settings",
            Value::Map(vec![
                (Value::Text("request".into()), Value::Text("req-2".into())),
                (
                    Value::Text("printer_uid".into()),
                    Value::Text("printer".into()),
                ),
                (
                    Value::Text("settings".into()),
                    Value::Map(vec![(
                        Value::Text("darkness_pct".into()),
                        Value::Integer(20.into()),
                    )]),
                ),
            ]),
        ),
        (
            "policy",
            Value::Map(vec![(
                Value::Text("policy".into()),
                server_policy().value(),
            )]),
        ),
        (
            "status.crl",
            Value::Map(vec![
                (
                    Value::Text("crl".into()),
                    fixture.signed_crl(3, NOW, NOW + 86_400, &[]).0.value(),
                ),
                (Value::Text("sig".into()), Value::Bytes(vec![3u8; 64])),
            ]),
        ),
        (
            "sync.ticket",
            Value::Map(vec![
                (
                    Value::Text("hub".into()),
                    Value::Text("https://sync.example/v1".into()),
                ),
                (
                    Value::Text("ticket".into()),
                    Value::Text("header.payload.signature".into()),
                ),
                (
                    Value::Text("expires_at".into()),
                    Value::Integer((NOW + 600).into()),
                ),
            ]),
        ),
    ];
    for (seq, (kind, body)) in (1u64..).zip(bodies) {
        let envelope = fixture.envelope(kind, body, seq, NOW);
        push(kind, "server", message_frame(&envelope), &mut entries);
    }

    let (auth, signature) = auth_value(
        &fixture.connector,
        &fixture.connector_id,
        &[7u8; 32],
        &[8u8; 32],
        NOW,
        0,
    );
    push(
        "auth",
        "connector",
        auth_frame(auth, &signature),
        &mut entries,
    );
    push(
        "inventory",
        "connector",
        inventory_frame(&[InventoryPrinter {
            printer_uid: "printer".into(),
            name: "Printer".into(),
            profile_id: "zebra-zd421-203".into(),
            state: "idle".into(),
        }]),
        &mut entries,
    );
    push(
        "status",
        "connector",
        status_frame(&StatusReport {
            request: "req-1".into(),
            printer_uid: "printer".into(),
            state: "idle".into(),
            reasons: vec!["media-low".into()],
            media: None,
            labels_printed: Some(7),
            batch_remaining: None,
            capabilities: None,
        }),
        &mut entries,
    );
    push(
        "job.accept",
        "connector",
        job_accept_frame("job-1"),
        &mut entries,
    );
    push(
        "job.reject",
        "connector",
        job_reject_frame("job-1", "E_POLICY"),
        &mut entries,
    );
    push(
        "job.update",
        "connector",
        job_update_frame(&JobUpdate {
            job_id: "job-1".into(),
            state: "completed".into(),
            pause_reason: None,
            labels_sent: 1,
            labels_confirmed: 1,
        }),
        &mut entries,
    );
    push(
        "sync.ticket_request",
        "connector",
        sync_ticket_request_frame("session-1"),
        &mut entries,
    );
    push(
        "pong",
        "connector",
        pong_frame(Some(&[1, 2, 3])),
        &mut entries,
    );

    entries
}

fn build_vectors() -> serde_json::Value {
    let signers = Signers::new();
    let fixture = &signers.fixture;
    let local = LocalPolicy::default();
    let effective = local.effective(&server_policy());
    serde_json::json!({
        "protocol": "reyin-connect.v1",
        "note": "Generated by crates/reyin-connect/tests/vectors.rs. Regenerate with REYIN_BLESS=1 cargo test -p reyin-connect --test vectors. Test keys only; never use them on a relay. The tests decode and re-encode every value with an independent canonical CBOR encoder and verify every signature, so a relay implementation can use these as the contract.",
        "keys": {
            "root": {"seed": hex(&fixture.root.to_bytes()), "public": hex(&fixture.root.verifying_key().to_bytes())},
            "signing": {"seed": hex(&fixture.signing.to_bytes()), "public": hex(&fixture.signing.verifying_key().to_bytes())},
            "status": {"seed": hex(&fixture.status.to_bytes()), "public": hex(&fixture.status.verifying_key().to_bytes())},
            "connector_ed25519": {"seed": hex(&fixture.connector.ed25519_secret_bytes()), "public": hex(&fixture.connector.ed25519_public())},
            "connector_x25519": {"secret": hex(&fixture.connector.x25519_secret_bytes()), "public": hex(&fixture.connector.x25519_public())},
            "client": {"seed": hex(&signers.client.to_bytes()), "public": hex(&signers.client.verifying_key().to_bytes())},
            "connector_id": fixture.connector_id,
            "account": fixture.account,
        },
        "policy": {
            "effective_exposed": effective.exposed,
            "effective_max_payload_mib": effective.max_payload_mib,
        },
        "signed": signed_entries(&signers),
        "messages": message_entries(&signers),
    })
}

fn vector_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(VECTOR_PATH)
}

/// The published vectors, or the generated ones while blessing.
fn published() -> serde_json::Value {
    if std::env::var("REYIN_BLESS").as_deref() == Ok("1") {
        return build_vectors();
    }
    let text = std::fs::read_to_string(vector_path())
        .expect("vectors file is missing; run REYIN_BLESS=1 cargo test --test vectors");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn published_vectors_match_the_implementation() {
    let generated = build_vectors();
    let path = vector_path();
    if std::env::var("REYIN_BLESS").as_deref() == Ok("1") {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut text = serde_json::to_string_pretty(&generated).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
        return;
    }
    let text = std::fs::read_to_string(&path)
        .expect("vectors file is missing; run REYIN_BLESS=1 cargo test --test vectors");
    let published: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        published, generated,
        "published vectors differ from the implementation; regenerate with REYIN_BLESS=1 and review the diff"
    );
}

fn decode(hex_text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex_text.len() / 2);
    for chunk in hex_text.as_bytes().chunks(2) {
        out.push(u8::from_str_radix(std::str::from_utf8(chunk).unwrap(), 16).unwrap());
    }
    out
}

/// A canonical CBOR encoder written for the test only.
///
/// It deliberately shares no code with the crate codec: a relay implementation
/// reading the vectors needs a second opinion on the canonical bytes, and this
/// encoder is that opinion for the test suite.
fn independent_encode(value: &Value, out: &mut Vec<u8>) {
    fn head(major: u8, value: u64, out: &mut Vec<u8>) {
        let flags = major << 5;
        if value < 24 {
            out.push(flags | value as u8);
        } else if value <= u64::from(u8::MAX) {
            out.push(flags | 24);
            out.push(value as u8);
        } else if value <= u64::from(u16::MAX) {
            out.push(flags | 25);
            out.extend_from_slice(&(value as u16).to_be_bytes());
        } else if value <= u64::from(u32::MAX) {
            out.push(flags | 26);
            out.extend_from_slice(&(value as u32).to_be_bytes());
        } else {
            out.push(flags | 27);
            out.extend_from_slice(&value.to_be_bytes());
        }
    }

    match value {
        Value::Null => out.push(0xf6),
        Value::Bool(false) => out.push(0xf4),
        Value::Bool(true) => out.push(0xf5),
        Value::Integer(integer) => {
            let number = i64::try_from(*integer).unwrap();
            if number >= 0 {
                head(0, number as u64, out);
            } else {
                head(1, u64::try_from(-1 - number).unwrap(), out);
            }
        }
        Value::Bytes(bytes) => {
            head(2, bytes.len() as u64, out);
            out.extend_from_slice(bytes);
        }
        Value::Text(text) => {
            head(3, text.len() as u64, out);
            out.extend_from_slice(text.as_bytes());
        }
        Value::Array(items) => {
            head(4, items.len() as u64, out);
            for item in items {
                independent_encode(item, out);
            }
        }
        Value::Map(entries) => {
            let mut pairs: Vec<(Vec<u8>, Vec<u8>)> = entries
                .iter()
                .map(|(key, value)| {
                    let mut encoded_key = Vec::new();
                    independent_encode(key, &mut encoded_key);
                    let mut encoded_value = Vec::new();
                    independent_encode(value, &mut encoded_value);
                    (encoded_key, encoded_value)
                })
                .collect();
            pairs.sort_by(|left, right| left.0.cmp(&right.0));
            head(5, pairs.len() as u64, out);
            for (key, value) in pairs {
                out.extend_from_slice(&key);
                out.extend_from_slice(&value);
            }
        }
        Value::Tag(..) => panic!("vectors do not use CBOR tags"),
        _ => panic!("vectors use only the JSON data model"),
    }
}

#[test]
fn vectors_are_independently_decoded_and_canonical() {
    let published = published();
    let keys = published["keys"].as_object().unwrap();
    for entry in published["signed"].as_array().unwrap() {
        let name = entry["name"].as_str().unwrap();
        let value_bytes = decode(entry["value"].as_str().unwrap());
        // Plain ciborium decoding, not the crate strict decoder.
        let value: Value = ciborium::de::from_reader(value_bytes.as_slice())
            .unwrap_or_else(|error| panic!("{name}: independent decode: {error}"));
        let mut reencoded = Vec::new();
        independent_encode(&value, &mut reencoded);
        assert_eq!(reencoded, value_bytes, "{name}: canonical value bytes");

        let bytes = decode(entry["bytes"].as_str().unwrap());
        let signed: Value = ciborium::de::from_reader(bytes.as_slice()).unwrap();
        let mut independent = Vec::new();
        independent_encode(&signed, &mut independent);
        assert_eq!(independent, bytes, "{name}: independently canonical bytes");
        match &signed {
            Value::Array(items) if items.len() == 2 => {
                assert_eq!(
                    items[0].as_text(),
                    Some(entry["label"].as_str().unwrap()),
                    "{name}: label"
                );
                let mut value_again = Vec::new();
                independent_encode(&items[1], &mut value_again);
                assert_eq!(value_again, value_bytes, "{name}: [label, value]");
            }
            _ => panic!("{name}: signed bytes are not [label, value]"),
        }

        let signer = entry["signer"].as_str().unwrap();
        let key_name = if signer == "connector" {
            "connector_ed25519"
        } else {
            signer
        };
        let verifying = VerifyingKey::from_bytes(
            &decode(keys[key_name]["public"].as_str().unwrap())
                .try_into()
                .unwrap(),
        )
        .unwrap();
        let signature: [u8; 64] = decode(entry["signature"].as_str().unwrap())
            .try_into()
            .unwrap();
        verifying
            .verify(&bytes, &Signature::from_bytes(&signature))
            .unwrap_or_else(|error| panic!("{name}: independent signature check: {error}"));
    }

    for entry in published["messages"].as_array().unwrap() {
        let name = entry["name"].as_str().unwrap();
        let bytes = decode(entry["frame"].as_str().unwrap());
        let frame: Value = ciborium::de::from_reader(bytes.as_slice())
            .unwrap_or_else(|error| panic!("{name}: independent frame decode: {error}"));
        let mut independent = Vec::new();
        independent_encode(&frame, &mut independent);
        assert_eq!(independent, bytes, "{name}: frame is canonical");
    }
}

#[test]
fn signed_vectors_have_canonical_bytes_and_valid_signatures() {
    let published = published();
    let keys = published["keys"].as_object().unwrap();
    let entries = published["signed"].as_array().unwrap();
    assert!(entries.len() >= 18, "every signed structure is published");
    for entry in entries {
        let name = entry["name"].as_str().unwrap();
        let label = entry["label"].as_str().unwrap();
        let signer = entry["signer"].as_str().unwrap();
        let value = reyin_connect::codec::decode_strict(&decode(entry["value"].as_str().unwrap()))
            .unwrap_or_else(|error| panic!("{name}: value is not strict CBOR: {error}"));
        let bytes = canonical(label, value)
            .unwrap_or_else(|error| panic!("{name}: canonical bytes: {error}"));
        assert_eq!(hex(&bytes), entry["bytes"].as_str().unwrap(), "{name}");
        let key_name = if signer == "connector" {
            "connector_ed25519"
        } else {
            signer
        };
        let verifying = VerifyingKey::from_bytes(
            &decode(keys[key_name]["public"].as_str().unwrap())
                .try_into()
                .unwrap(),
        )
        .unwrap();
        let signature_bytes: [u8; 64] = decode(entry["signature"].as_str().unwrap())
            .try_into()
            .unwrap();
        verifying
            .verify(&bytes, &Signature::from_bytes(&signature_bytes))
            .unwrap_or_else(|error| panic!("{name}: signature: {error}"));
        let seed: [u8; 32] = decode(keys[key_name]["seed"].as_str().unwrap())
            .try_into()
            .unwrap();
        let deterministic = ed25519_dalek::SigningKey::from_bytes(&seed).sign(&bytes);
        assert_eq!(
            deterministic.to_bytes(),
            signature_bytes,
            "{name}: Ed25519 signatures are deterministic"
        );
    }
}

#[test]
fn message_vectors_parse_and_round_trip() {
    use reyin_connect::wire::decode_frame;
    use reyin_connect::wire::encode_frame;

    let published = published();
    let entries = published["messages"].as_array().unwrap();
    let mut seen = BTreeSet::new();
    for entry in entries {
        let name = entry["name"].as_str().unwrap();
        seen.insert(name.to_string());
        let bytes = decode(entry["frame"].as_str().unwrap());
        let (kind, frame) = decode_frame(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
        let expected_kind = if name == "job.offer" {
            "job.offer"
        } else {
            name
        };
        assert_eq!(kind, expected_kind, "{name}: frame type");
        match name {
            "hello" => {
                reyin_connect::wire::parse_hello(&frame).unwrap();
            }
            "ping" => {
                reyin_connect::message::Ping::parse(&frame).unwrap();
            }
            "error" => {
                reyin_connect::message::RelayError::parse(&frame).unwrap();
            }
            "welcome" => {
                reyin_connect::wire::parse_welcome(&frame).unwrap();
            }
            "auth" => {
                reyin_connect::wire::parse_auth(&frame).unwrap();
            }
            "inventory"
            | "status"
            | "job.accept"
            | "job.reject"
            | "job.update"
            | "sync.ticket_request"
            | "pong" => {}
            signed => {
                let envelope = reyin_connect::wire::parse_message(&frame).unwrap();
                assert_eq!(envelope.kind, signed, "{name}: envelope kind");
                assert_eq!(
                    encode_frame(message_frame(&envelope)).unwrap(),
                    bytes,
                    "{name}: frame round trip"
                );
            }
        }
        assert_eq!(
            encode_frame(frame).unwrap(),
            bytes,
            "{name}: canonical frame round trip"
        );
    }
    for expected in [
        "hello",
        "ping",
        "error",
        "welcome",
        "auth",
        "inventory",
        "status",
        "job.accept",
        "job.reject",
        "job.update",
        "sync.ticket_request",
        "pong",
        "job.offer",
        "job.cancel",
        "printer.query",
        "printer.settings",
        "policy",
        "status.crl",
        "sync.ticket",
    ] {
        assert!(seen.contains(expected), "missing message vector {expected}");
    }
}
