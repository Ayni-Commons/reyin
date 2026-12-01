//! Fuzz target for the Niimbot packet parser used by the interactive job
//! walk (frame validation and payload parsers):
//! `cargo +nightly fuzz run niimbot_packet`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reyin_driver_niimbot::packet::{
    parse_heartbeat, parse_info_reply, parse_paper_info, parse_print_status, parse_rfid_info,
};

fuzz_target!(|data: &[u8]| {
    let Ok(frame) = reyin_driver_niimbot::packet::parse_frame(data) else {
        return;
    };
    let _ = parse_heartbeat(frame.command, frame.payload);
    let _ = parse_print_status(frame.payload);
    let _ = parse_rfid_info(frame.payload);
    let _ = parse_paper_info(frame.payload);
    let _ = parse_info_reply(&frame);
});
