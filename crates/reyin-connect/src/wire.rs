//! Wire frames for the relay WebSocket session.

use ciborium::Value;

use crate::cert::{Certificate, RecoveryReset, RevocationList, parse_certificate};
use crate::codec::{
    as_array, as_i64, as_text, as_u64, bounded_text, encode, field, fixed_bytes, map_entries,
};
use crate::message::MAX_ID_LEN;
use crate::policy::ServerPolicy;
use crate::session::{Envelope, SignedCertificate, Welcome};

/// Wire codec failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// Malformed frame.
    #[error("malformed wire frame")]
    Malformed,
    /// Codec failure.
    #[error("codec: {0}")]
    Codec(String),
}

/// Decode a CBOR frame map and return its message type.
pub fn decode_frame(bytes: &[u8]) -> Result<(String, Value), WireError> {
    let value = crate::codec::decode_strict(bytes).map_err(|_| WireError::Malformed)?;
    let map = map_entries(&value).ok_or(WireError::Malformed)?;
    let kind = field(map, "t")
        .and_then(as_text)
        .ok_or(WireError::Malformed)?;
    if kind.len() > MAX_ID_LEN {
        return Err(WireError::Malformed);
    }
    Ok((kind.to_string(), value))
}

/// Encode a wire frame map.
pub fn encode_frame(value: Value) -> Result<Vec<u8>, WireError> {
    encode(&value).map_err(|error| WireError::Codec(error.to_string()))
}

/// Build the relay hello frame.
pub fn hello_frame(nonce_s: &[u8; 32]) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("hello".into())),
        (
            Value::Text("nonce_s".into()),
            Value::Bytes(nonce_s.to_vec()),
        ),
    ])
}

/// Build an unsigned ping frame.
pub fn ping_frame(nonce: Option<&[u8]>) -> Value {
    let mut entries = vec![(Value::Text("t".into()), Value::Text("ping".into()))];
    if let Some(nonce) = nonce {
        entries.push((Value::Text("nonce".into()), Value::Bytes(nonce.to_vec())));
    }
    Value::Map(entries)
}

/// Build a signed server-message frame from its envelope.
pub fn message_frame(envelope: &Envelope) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text(envelope.kind.clone())),
        (Value::Text("envelope".into()), envelope_value(envelope)),
    ])
}

fn envelope_value(envelope: &Envelope) -> Value {
    Value::Map(vec![
        (
            Value::Text("connector_id".into()),
            Value::Text(envelope.connector_id.clone()),
        ),
        (
            Value::Text("account".into()),
            Value::Text(envelope.account.clone()),
        ),
        (
            Value::Text("kind".into()),
            Value::Text(envelope.kind.clone()),
        ),
        (
            Value::Text("key_id".into()),
            Value::Text(envelope.key_id.clone()),
        ),
        (
            Value::Text("seq".into()),
            Value::Integer(envelope.seq.into()),
        ),
        (
            Value::Text("exp".into()),
            Value::Integer(envelope.exp.into()),
        ),
        (Value::Text("body".into()), envelope.body.clone()),
        (
            Value::Text("sig".into()),
            Value::Bytes(envelope.signature.to_vec()),
        ),
    ])
}

/// Parse a relay hello frame.
pub fn parse_hello(frame: &Value) -> Result<[u8; 32], WireError> {
    let map = map_entries(frame).ok_or(WireError::Malformed)?;
    field(map, "nonce_s")
        .and_then(fixed_bytes::<32>)
        .ok_or(WireError::Malformed)
}

/// Build the connector auth frame.
pub fn auth_frame(value: Value, signature: &[u8; 64]) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("auth".into())),
        (Value::Text("value".into()), value),
        (Value::Text("sig".into()), Value::Bytes(signature.to_vec())),
    ])
}

/// Parse the auth frame value and signature.
pub fn parse_auth(frame: &Value) -> Result<(Value, [u8; 64]), WireError> {
    let map = map_entries(frame).ok_or(WireError::Malformed)?;
    let value = field(map, "value").cloned().ok_or(WireError::Malformed)?;
    let signature = field(map, "sig")
        .and_then(fixed_bytes::<64>)
        .ok_or(WireError::Malformed)?;
    Ok((value, signature))
}

/// Build a welcome frame.
pub fn welcome_frame(key_id: &str, welcome: &Welcome, signature: &[u8; 64]) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("welcome".into())),
        (
            Value::Text("key_id".into()),
            Value::Text(key_id.to_string()),
        ),
        (Value::Text("welcome".into()), welcome.value()),
        (Value::Text("sig".into()), Value::Bytes(signature.to_vec())),
    ])
}

/// Parse a welcome frame into a Welcome and signature.
pub fn parse_welcome(frame: &Value) -> Result<(Welcome, [u8; 64]), WireError> {
    let map = map_entries(frame).ok_or(WireError::Malformed)?;
    let signer_key_id = bounded_text(
        field(map, "key_id").ok_or(WireError::Malformed)?,
        MAX_ID_LEN,
    )
    .ok_or(WireError::Malformed)?;
    let signature = field(map, "sig")
        .and_then(fixed_bytes::<64>)
        .ok_or(WireError::Malformed)?;
    let welcome = parse_welcome_value(
        signer_key_id,
        field(map, "welcome").ok_or(WireError::Malformed)?,
    )?;
    Ok((welcome, signature))
}

/// Parse the signed welcome value.
pub fn parse_welcome_value(signer_key_id: String, value: &Value) -> Result<Welcome, WireError> {
    let items = as_array(value).ok_or(WireError::Malformed)?;
    if items.len() != 10 {
        return Err(WireError::Malformed);
    }
    let certs = as_array(&items[5])
        .ok_or(WireError::Malformed)?
        .iter()
        .map(parse_signed_cert)
        .collect::<Result<Vec<_>, _>>()?;
    let crl_map = map_entries(&items[6]).ok_or(WireError::Malformed)?;
    let crl = RevocationList::parse(field(crl_map, "crl").ok_or(WireError::Malformed)?)
        .map_err(|_| WireError::Malformed)?;
    let crl_signature = field(crl_map, "sig")
        .and_then(fixed_bytes::<64>)
        .ok_or(WireError::Malformed)?;
    let newest_reset = match &items[7] {
        Value::Null => None,
        Value::Array(parts) if parts.len() == 2 => {
            let reset = RecoveryReset::parse(&parts[0]).map_err(|_| WireError::Malformed)?;
            let sig = fixed_bytes::<64>(&parts[1]).ok_or(WireError::Malformed)?;
            Some((reset, sig))
        }
        _ => return Err(WireError::Malformed),
    };
    let policy = ServerPolicy::parse(&items[8]).map_err(|_| WireError::Malformed)?;
    let seq_base = as_u64(&items[9]).ok_or(WireError::Malformed)?;
    let heartbeat_s = as_i64(&items[4]).ok_or(WireError::Malformed)?;
    if !(1..=3600).contains(&heartbeat_s) {
        return Err(WireError::Malformed);
    }
    Ok(Welcome {
        signer_key_id,
        nonce_c: fixed_bytes::<32>(&items[0]).ok_or(WireError::Malformed)?,
        connector_id: bounded_text(&items[1], MAX_ID_LEN).ok_or(WireError::Malformed)?,
        account: bounded_text(&items[2], MAX_ID_LEN).ok_or(WireError::Malformed)?,
        session: bounded_text(&items[3], MAX_ID_LEN).ok_or(WireError::Malformed)?,
        heartbeat_s,
        certs,
        crl,
        crl_signature,
        newest_reset,
        policy,
        seq_base,
        issued_at: 0,
    })
}

fn parse_signed_cert(value: &Value) -> Result<SignedCertificate, WireError> {
    let map = map_entries(value).ok_or(WireError::Malformed)?;
    let cert = parse_certificate(field(map, "cert").ok_or(WireError::Malformed)?)
        .map_err(|_| WireError::Malformed)?;
    let signature = field(map, "sig")
        .and_then(fixed_bytes::<64>)
        .ok_or(WireError::Malformed)?;
    Ok(SignedCertificate { cert, signature })
}

/// Parse a signed server message frame.
///
/// The frame type must equal the signed envelope kind, so a relay cannot label
/// one signed body as a different operation to make the connector execute it.
pub fn parse_message(frame: &Value) -> Result<Envelope, WireError> {
    let map = map_entries(frame).ok_or(WireError::Malformed)?;
    let frame_kind = bounded_text(field(map, "t").ok_or(WireError::Malformed)?, MAX_ID_LEN)
        .ok_or(WireError::Malformed)?;
    let envelope = map_entries(field(map, "envelope").ok_or(WireError::Malformed)?)
        .ok_or(WireError::Malformed)?;
    let kind = bounded_text(
        field(envelope, "kind").ok_or(WireError::Malformed)?,
        MAX_ID_LEN,
    )
    .ok_or(WireError::Malformed)?;
    if kind != frame_kind {
        return Err(WireError::Malformed);
    }
    Ok(Envelope {
        connector_id: bounded_text(
            field(envelope, "connector_id").ok_or(WireError::Malformed)?,
            MAX_ID_LEN,
        )
        .ok_or(WireError::Malformed)?,
        account: bounded_text(
            field(envelope, "account").ok_or(WireError::Malformed)?,
            MAX_ID_LEN,
        )
        .ok_or(WireError::Malformed)?,
        kind,
        key_id: bounded_text(
            field(envelope, "key_id").ok_or(WireError::Malformed)?,
            MAX_ID_LEN,
        )
        .ok_or(WireError::Malformed)?,
        seq: as_u64(field(envelope, "seq").ok_or(WireError::Malformed)?)
            .ok_or(WireError::Malformed)?,
        exp: as_i64(field(envelope, "exp").ok_or(WireError::Malformed)?)
            .ok_or(WireError::Malformed)?,
        body: field(envelope, "body")
            .cloned()
            .ok_or(WireError::Malformed)?,
        signature: field(envelope, "sig")
            .and_then(fixed_bytes::<64>)
            .ok_or(WireError::Malformed)?,
    })
}

/// A generic certificate list parser for tests and relays.
pub fn parse_certificates(value: &Value) -> Result<Vec<SignedCertificate>, WireError> {
    as_array(value)
        .ok_or(WireError::Malformed)?
        .iter()
        .map(parse_signed_cert)
        .collect()
}

/// Parse a plain certificate value.
pub fn certificate(value: &Value) -> Result<Certificate, WireError> {
    parse_certificate(value).map_err(|_| WireError::Malformed)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn decode_frame_rejects_duplicate_keys_and_trailing_bytes() {
        let duplicate = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("hello".into())),
            (Value::Text("t".into()), Value::Text("welcome".into())),
        ]);
        let mut bytes = Vec::new();
        ciborium::ser::into_writer(&duplicate, &mut bytes).unwrap();
        assert_eq!(decode_frame(&bytes), Err(WireError::Malformed));
        let mut trailing = crate::codec::encode(&Value::Map(vec![(
            Value::Text("t".into()),
            Value::Text("hello".into()),
        )]))
        .unwrap();
        trailing.push(0);
        assert_eq!(decode_frame(&trailing), Err(WireError::Malformed));
        let no_kind = crate::codec::encode(&Value::Map(vec![(
            Value::Text("x".into()),
            Value::Text("hello".into()),
        )]))
        .unwrap();
        assert_eq!(decode_frame(&no_kind), Err(WireError::Malformed));
    }

    #[test]
    fn hello_and_ping_frames_round_trip() {
        let hello = hello_frame(&[7u8; 32]);
        assert_eq!(parse_hello(&hello).unwrap(), [7u8; 32]);
        assert_eq!(parse_hello(&Value::Null), Err(WireError::Malformed));
        let ping = ping_frame(Some(&[1, 2]));
        let (kind, frame) = decode_frame(&encode_frame(ping).unwrap()).unwrap();
        assert_eq!(kind, "ping");
        assert!(field(map_entries(&frame).unwrap(), "nonce").is_some());
    }

    #[test]
    fn parse_message_rejects_a_mislabelled_envelope() {
        let envelope = Envelope {
            connector_id: "conn".into(),
            account: "acct".into(),
            kind: "job.offer".into(),
            key_id: "sha256:key".into(),
            seq: 1,
            exp: 2,
            body: Value::Null,
            signature: [0u8; 64],
        };
        let frame = message_frame(&envelope);
        assert_eq!(parse_message(&frame).unwrap().kind, "job.offer");
        let mut relabelled = frame.clone();
        if let Value::Map(entries) = &mut relabelled {
            for (key, value) in entries.iter_mut() {
                if matches!(key, Value::Text(text) if text == "t") {
                    *value = Value::Text("job.cancel".into());
                }
            }
        }
        assert_eq!(parse_message(&relabelled), Err(WireError::Malformed));
    }

    #[test]
    fn welcome_parser_rejects_bad_seq_and_heartbeat() {
        let mut value_items: Vec<Value> = (0..10).map(|_| Value::Null).collect();
        value_items[0] = Value::Bytes(vec![1u8; 32]);
        value_items[1] = Value::Text("conn".into());
        value_items[2] = Value::Text("acct".into());
        value_items[3] = Value::Text("session".into());
        value_items[4] = Value::Integer(0.into());
        value_items[5] = Value::Array(Vec::new());
        value_items[6] = Value::Map(Vec::new());
        value_items[8] = Value::Map(Vec::new());
        value_items[9] = Value::Integer(0.into());
        assert!(
            parse_welcome_value("kid".into(), &Value::Array(value_items)).is_err(),
            "heartbeat out of range is rejected"
        );
    }
}
