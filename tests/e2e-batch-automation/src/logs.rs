// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Daemon log capture: one process-wide subscriber writing into a bounded buffer, so a scenario
//! can scan every byte the daemon logged. The buffer is shared by all scenarios of the process;
//! each canary is unique to its scenario, and a positive control logs one on purpose.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

const CAP: usize = 64 * 1024 * 1024;

static BUF: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

#[derive(Clone)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut b = self.0.lock().unwrap();
        if b.len() + data.len() <= CAP {
            b.extend_from_slice(data);
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;
    fn make_writer(&'a self) -> Sink {
        self.clone()
    }
}

/// Installs the capturing subscriber (once per process). Safe to call from every scenario.
pub fn init() {
    let buf = BUF.get_or_init(|| Arc::new(Mutex::new(Vec::new())));
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing_subscriber::filter::LevelFilter::DEBUG)
        .with_writer(Sink(Arc::clone(buf)))
        .try_init();
}

/// Everything logged so far in this process.
pub fn captured() -> Vec<u8> {
    BUF.get()
        .map(|b| b.lock().unwrap().clone())
        .unwrap_or_default()
}

/// Whether the capture contains `needle`.
pub fn contains(needle: &str) -> bool {
    crate::scan::contains(&captured(), needle)
}

/// Logs one event with `text` through the subscriber (the positive control of the log scan).
pub fn emit(text: &str) {
    init();
    tracing::info!(probe = %text, "e2e log probe");
}
