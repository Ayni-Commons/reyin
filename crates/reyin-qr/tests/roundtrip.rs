#![allow(clippy::unwrap_used)]

//! JSON round trips of the `Payload` enum (the `format`-tagged representation used by
//! label documents) and parse/serialize round trips across every format.

use reyin_qr::{CalendarEvent, Contact, CryptoScheme, Payload, VcardVersion, WifiSecurity};
use rust_decimal::Decimal;
use time::Month;

fn samples() -> Vec<Payload> {
    vec![
        Payload::Url {
            url: "https://example.com/x".into(),
        },
        Payload::Text {
            text: "hello 😀".into(),
        },
        Payload::Wifi {
            ssid: "Guest;Net".into(),
            security: WifiSecurity::Wpa,
            password: Some("p:ä ss".into()),
            hidden: true,
        },
        Payload::Vcard {
            version: VcardVersion::V4,
            contact: Contact {
                first_name: "Ada".into(),
                last_name: "Lovelace".into(),
                organization: Some("Analytical Engines".into()),
                title: Some("Countess".into()),
                phones: vec!["+44123456789".into()],
                emails: vec!["ada@example.com".into()],
                urls: vec!["https://example.com/ada".into()],
                addresses: vec!["12 Example St, London".into()],
                note: Some("first programmer".into()),
            },
        },
        Payload::Mecard {
            contact: Contact {
                first_name: "Ada".into(),
                last_name: "Lovelace".into(),
                phones: vec!["+44123456789".into()],
                ..Contact::default()
            },
        },
        Payload::Email {
            to: "user@example.com".into(),
            subject: Some("s & b".into()),
            body: Some("body text".into()),
        },
        Payload::Phone {
            number: "+15551234567".into(),
        },
        Payload::Sms {
            number: "+15551234567".into(),
            message: Some("hi".into()),
        },
        Payload::Whatsapp {
            number: "5511987654321".into(),
            message: Some("olá".into()),
        },
        Payload::Geo {
            lat: -23.55,
            lon: -46.63,
            query: Some("São Paulo".into()),
        },
        Payload::Event {
            event: CalendarEvent {
                summary: "Launch".into(),
                start: time::macros::datetime!(2026-11-02 14:00:00),
                end: time::macros::datetime!(2026-11-02 15:00:00),
                utc: true,
                location: Some("São Paulo".into()),
                description: Some("desc".into()),
            },
        },
        Payload::Pix {
            key: "email@example.com".into(),
            name: "JANE DOE".into(),
            city: "SAO PAULO".into(),
            amount: Some(Decimal::new(1234, 2)),
            txid: Some("LOJA0001".into()),
            description: None,
        },
        Payload::Epc {
            bic: Some("COBADEFFXXX".into()),
            name: "Jane Doe".into(),
            iban: "DE89370400440532013000".into(),
            amount: Some(Decimal::new(1234, 2)),
            purpose: None,
            reference: Some("RF18539007547034".into()),
            text: None,
        },
        Payload::Crypto {
            scheme: CryptoScheme::Bitcoin,
            address: "1BoatSLRHtKNngkdXEeobR76b53LETtpyT".into(),
            amount: Some(Decimal::new(1050, 3)),
            label: Some("label".into()),
        },
        Payload::Crypto {
            scheme: CryptoScheme::Ethereum,
            address: "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".into(),
            amount: Some(Decimal::new(1, 0)),
            label: None,
        },
        Payload::AppStore {
            ios: Some("123456789".into()),
            android: Some("com.example.app".into()),
            fallback: "https://example.com/app".into(),
        },
        Payload::Gs1DigitalLink {
            gtin: "04006381333931".into(),
            lot: Some("BATCH-42".into()),
            expiry: Some(time::Date::from_calendar_date(2027, Month::November, 30).unwrap()),
            serial: Some("SN123".into()),
            domain: "id.example.com".into(),
        },
        Payload::Raw {
            data: vec![0x00, 0x01, 0xFF, b'a'],
        },
    ]
}

#[test]
fn serde_round_trips_every_payload() {
    for payload in samples() {
        let json = serde_json::to_string(&payload).expect("serialize");
        assert!(json.contains("\"format\""), "tagged representation: {json}");
        let back: Payload = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, payload, "serde round trip for {json}");
    }
}

#[test]
fn parse_serialize_round_trips_every_payload() {
    for payload in samples() {
        if matches!(payload, Payload::Raw { .. } | Payload::AppStore { .. }) {
            continue; // Raw is byte-based, AppStore serializes to a plain URL
        }
        let text = payload.serialize();
        let parsed = Payload::parse(&text)
            .unwrap_or_else(|| panic!("parse failed for {payload:?} -> {text:?}"));
        // Compare re-serialization: parsing preserves content even when the
        // structured form normalizes (e.g. phone number formatting).
        assert_eq!(parsed.serialize(), text, "round trip for {payload:?}");
    }
}

#[test]
fn raw_payload_uses_bytes_verbatim() {
    let payload = Payload::Raw {
        data: vec![0xFF, 0x00],
    };
    assert_eq!(payload.serialize_bytes(), vec![0xFF, 0x00]);
    assert!(payload.encode().unwrap().eci_utf8);
}

#[test]
fn tag_names_are_kebab_case() {
    let json = serde_json::to_string(&Payload::Gs1DigitalLink {
        gtin: "04006381333931".into(),
        lot: None,
        expiry: None,
        serial: None,
        domain: "id.example.com".into(),
    })
    .unwrap();
    assert!(json.contains("\"format\":\"gs1-digital-link\""), "{json}");
}
