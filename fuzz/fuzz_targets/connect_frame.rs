//! Fuzz the relay frame decoder and every typed message parser.
#![no_main]

use libfuzzer_sys::fuzz_target;

use reyin_connect::message::{Control, Ping, RelayError};
use reyin_connect::offer::JobOffer;
use reyin_connect::wire::{decode_frame, parse_auth, parse_hello, parse_message, parse_welcome};

fuzz_target!(|data: &[u8]| {
    let Ok((kind, frame)) = decode_frame(data) else {
        return;
    };
    match kind.as_str() {
        "hello" => {
            let _ = parse_hello(&frame);
        }
        "welcome" => {
            let _ = parse_welcome(&frame);
        }
        "ping" => {
            let _ = Ping::parse(&frame);
        }
        "error" => {
            let _ = RelayError::parse(&frame);
        }
        "auth" => {
            let _ = parse_auth(&frame);
        }
        _ => {
            let body = match parse_message(&frame) {
                Ok(envelope) => envelope.body,
                Err(_) => frame,
            };
            let _ = JobOffer::parse(&body);
            let _ = Control::parse(&kind, &body);
        }
    }
});
