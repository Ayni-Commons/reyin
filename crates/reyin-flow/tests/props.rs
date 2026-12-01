//! Property tests for the parser. `cargo fuzz` does not link on every machine, so these
//! are the bounded stand-in for the `fuzz_parse_flow` target (`fuzz/fuzz_targets`):
//! the same assertions over random bytes, mutated valid files and random JSON trees.
//! They are not a coverage-guided run and do not replace one (BA-02 stays open).
//!
//! `fuzz_parse_flow` is the stable-toolchain test of that name: it needs no nightly.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use reyin_flow::{canonical_bytes, definition_hash, limits, parse_flow_checked};

/// The assertions shared with the fuzz target.
fn check(data: &[u8]) {
    match parse_flow_checked(data) {
        Ok(p) => {
            // Accepted input: canonical bytes are a fixed point with a stable hash.
            let bytes = canonical_bytes(&p.def);
            let again = reyin_flow::parse_flow(&bytes).expect("canonical bytes must parse");
            assert_eq!(canonical_bytes(&again), bytes);
            assert_eq!(definition_hash(&again), definition_hash(&p.def));
            assert!(bytes.len() <= limits::MAX_FILE_BYTES * 2);
            assert!(p.warnings.iter().all(|w| !w.is_error()));
            let _ = reyin_flow::CapabilitySummary::of(&p.def).hash();
        }
        Err(issues) => {
            assert!(!issues.is_empty() && issues.len() <= limits::MAX_ISSUES);
            for i in &issues {
                assert!(i.is_error());
                assert!(i.message.len() < 100 && i.pointer.len() < 450);
                assert!(i.pointer.is_empty() || i.pointer.starts_with('/'));
            }
            // Deterministic.
            assert_eq!(parse_flow_checked(data).unwrap_err(), issues);
        }
    }
}

fn vectors() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for d in ["valid", "canonical"] {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/vectors")
            .join(d);
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "json") {
                out.push(std::fs::read(p).unwrap());
            }
        }
    }
    out
}

fn json_value() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::from),
        (-10_000i64..10_000).prop_map(serde_json::Value::from),
        "[a-z{}. ?\"\\\\]{0,12}".prop_map(serde_json::Value::from),
    ];
    leaf.prop_recursive(5, 48, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..5).prop_map(serde_json::Value::Array),
            prop::collection::hash_map("[a-z_]{1,8}", inner, 0..5)
                .prop_map(|m| serde_json::Value::Object(m.into_iter().collect())),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn arbitrary_bytes_never_panic(data in prop::collection::vec(any::<u8>(), 0..2048)) {
        check(&data);
    }

    #[test]
    fn arbitrary_text_never_panics(s in "\\PC{0,400}") {
        check(s.as_bytes());
    }

    #[test]
    fn mutated_valid_files_never_panic(
        which in 0usize..64,
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>(), 0u8..3), 1..6),
    ) {
        let all = vectors();
        let mut data = all[which % all.len()].clone();
        for (at, byte, op) in edits {
            if data.is_empty() { break; }
            let i = at.index(data.len());
            match op {
                0 => data[i] = byte,
                1 => data.insert(i, byte),
                _ => { data.remove(i); }
            }
        }
        check(&data);
    }

    #[test]
    fn random_trees_as_params_never_panic(v in json_value(), kind in 0usize..5) {
        let kinds = ["set_variable", "print_label", "run_batch", "http_request", "notify"];
        let doc = serde_json::json!({
            "format": "reyin-flow", "format_version": 1, "id": "p", "name": "P", "revision": 1,
            "trigger": {"kind": "manual"},
            "steps": [{"id": "s", "kind": kinds[kind], "params": v, "when": v}]
        });
        check(&serde_json::to_vec(&doc).unwrap());
    }

    #[test]
    fn truncations_and_prefixes_never_panic(which in 0usize..64, cut in 0usize..40_000) {
        let all = vectors();
        let data = &all[which % all.len()];
        check(&data[..cut.min(data.len())]);
    }
}

/// Every `.json` and `.canonical` file under `dir`, and every file of the seed corpus.
fn files_in(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file() && !p.to_string_lossy().ends_with(".expect.json"))
        .collect();
    v.sort();
    v
}

/// The stable-toolchain form of the `fuzz_parse_flow` target: the shared `check` over every
/// vector file, the committed seed corpus, and a bounded, seeded mutation round over those
/// seeds (fixed case count and seed, so the same bytes every run). No coverage guidance.
#[test]
fn fuzz_parse_flow() {
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};

    let started = std::time::Instant::now();
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    let mut vector_files = 0;
    for d in ["valid", "canonical", "invalid", "invalid_extra"] {
        for f in files_in(&manifest.join("tests/vectors").join(d)) {
            if f.extension()
                .is_some_and(|x| x == "json" || x == "canonical")
            {
                let bytes = std::fs::read(&f).unwrap();
                check(&bytes);
                seeds.push(bytes);
                vector_files += 1;
            }
        }
    }
    assert!(
        vector_files >= 90,
        "vector files went missing: {vector_files}"
    );
    let corpus = manifest.join("../../fuzz/corpus/fuzz_parse_flow");
    let corpus_files = files_in(&corpus);
    assert!(
        corpus_files.len() >= 90,
        "the committed seed corpus went missing: {}",
        corpus_files.len()
    );
    for f in &corpus_files {
        let bytes = std::fs::read(f).unwrap();
        check(&bytes);
        seeds.push(bytes);
    }

    // The mutation round: fixed seed, fixed case count.
    let mut runner = TestRunner::new_with_rng(
        Config {
            cases: 1500,
            failure_persistence: None,
            ..Config::default()
        },
        TestRng::from_seed(RngAlgorithm::ChaCha, &[0x5a; 32]),
    );
    let edits = prop::collection::vec((any::<prop::sample::Index>(), any::<u8>(), 0u8..4), 1..8);
    runner
        .run(&(0usize..4096, edits), |(which, edits)| {
            let mut data = seeds[which % seeds.len()].clone();
            for (at, byte, op) in edits {
                if data.is_empty() {
                    break;
                }
                let i = at.index(data.len());
                match op {
                    0 => data[i] = byte,
                    1 => data.insert(i, byte),
                    2 => {
                        data.remove(i);
                    }
                    _ => data.truncate(i),
                }
            }
            check(&data);
            Ok(())
        })
        .unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn hostile_shapes_are_cheap() {
    // Deep nesting, long strings and many keys inside the file limit finish quickly.
    let started = std::time::Instant::now();
    let deep = format!("{}{}", "[".repeat(30_000), "]".repeat(30_000));
    check(deep.as_bytes());
    check(format!("{{\"a\":\"{}\"}}", "x".repeat(30_000)).as_bytes());
    let keys: Vec<String> = (0..3000).map(|i| format!("\"k{i}\":1")).collect();
    check(format!("{{{}}}", keys.join(",")).as_bytes());
    let arr = format!("[{}]", vec!["[]"; 8000].join(","));
    check(arr.as_bytes());
    check(&b"{\"a\":".repeat(5000));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
