//! No single allocation of the parser and validator grows past a small bound, whatever
//! the input (it does not bound total memory or time; the property tests and the
//! per-limit tests cover those).
//! Its own test binary because it installs the counting allocator.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use reyin_alloc_probe::{CountingAlloc, max_request, reset};
use reyin_flow::{limits, parse_flow_checked};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn worst_accepted_input_stays_small() {
    let mut inputs: Vec<Vec<u8>> = Vec::new();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors");
    for d in ["valid", "invalid", "canonical"] {
        for e in std::fs::read_dir(dir.join(d)).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "json") {
                inputs.push(std::fs::read(p).unwrap());
            }
        }
    }
    // Hostile shapes at the size limit.
    let n = limits::MAX_FILE_BYTES;
    inputs.push("[".repeat(n).into_bytes());
    inputs.push(format!("{{\"a\":\"{}\"}}", "x".repeat(n - 10)).into_bytes());
    inputs.push(format!("[{}]", vec!["0"; n / 2 - 1].join(",")).into_bytes());
    inputs.push(format!("[{}]", vec!["{}"; n / 3 - 1].join(",")).into_bytes());
    inputs.push(vec![b'"'; n]);
    inputs.push(b"\\u".repeat(n / 2));
    inputs.push(format!("{{\"a\":\"{}\"}}", "\\u00e9".repeat(n / 6 - 3)).into_bytes());
    for data in &inputs {
        reset();
        let _ = parse_flow_checked(data);
        // The file is at most 32 KiB; a single request above 1 MiB would be a bug.
        assert!(
            max_request() <= 1024 * 1024,
            "a single allocation of {} bytes",
            max_request()
        );
    }
}
