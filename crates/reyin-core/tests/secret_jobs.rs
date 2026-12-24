//! A job with secret values leaves no
//! value-derived bytes in the data directory: not the value, not a digest of the
//! resolved document, not an encoding of either. The scan reads every file under
//! the data directory (journal, WAL, shared memory, spool, lock file).
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reyin_core::{
    Document, JobFilter, JobOrigin, JobState, Manager, PauseReason, PrintOptions, PrinterInfo,
    SubmitRequest,
};
use reyin_driver_zpl::ZplDriver;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use sha2::{Digest as _, Sha256};

const CANARY: &str = "CANARY-wifi-5ecret-93f1";

async fn manager_in(dir: &Path, provider: &SimProvider) -> Manager {
    Manager::builder()
        .data_dir(dir)
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider.clone()))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap()
}

async fn the_printer(manager: &Manager) -> PrinterInfo {
    manager
        .discover(Duration::from_millis(50))
        .await
        .unwrap()
        .remove(0)
}

fn wifi_request(secret: &str, hold: bool) -> SubmitRequest {
    let doc = reyin_templates::builtin::get("builtin:wifi").unwrap();
    let mut record = reyin_templates::builtin::sample("builtin:wifi").unwrap();
    record.insert("wifi_key".into(), secret.into());
    SubmitRequest {
        document: Document::Label {
            doc: Box::new(doc),
            data: vec![record],
        },
        options: PrintOptions::default(),
        title: "wifi".into(),
        origin: JobOrigin::Api,
        hold,
        reprint_safe: false,
        contains_secrets: false,
        render_time: Some(time::OffsetDateTime::from_unix_timestamp(RENDER_TIME).unwrap()),
        untrusted_values: false,
        value_source: Default::default(),
    }
}

fn hex(bytes: &[u8], upper: bool) -> String {
    bytes
        .iter()
        .map(|b| {
            if upper {
                format!("{b:02X}")
            } else {
                format!("{b:02x}")
            }
        })
        .collect()
}

/// Standard and URL-safe Base64 of `bytes`, with and without padding, with the
/// ragged edges removed so the result is found at any offset inside a larger
/// buffer (three alignments).
fn base64_forms(bytes: &[u8]) -> Vec<String> {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let encode = |data: &[u8]| -> String {
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(STD[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    };
    let mut forms = Vec::new();
    for lead in 0..3usize {
        let mut data = vec![0u8; lead];
        data.extend_from_slice(bytes);
        let text = encode(&data);
        let start = (lead * 8).div_ceil(6);
        let trimmed = &text[start..text.len() - 1];
        forms.push(trimmed.to_string());
        forms.push(trimmed.replace('+', "-").replace('/', "_"));
    }
    forms
}

/// Every encoding of `value` the scan looks for: raw, hex (both cases), Base64.
fn forms_of(value: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut forms = vec![
        ("raw".to_string(), value.to_vec()),
        ("hex".to_string(), hex(value, false).into_bytes()),
        ("HEX".to_string(), hex(value, true).into_bytes()),
    ];
    for (i, b64) in base64_forms(value).into_iter().enumerate() {
        forms.push((format!("base64-{i}"), b64.into_bytes()));
    }
    forms
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        // A transient file (the journal's write-ahead log or shared memory) can vanish
        // between the listing and the read: a directory or entry that is gone is skipped.
        let Ok(entries) = std::fs::read_dir(d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// A lock file that a live manager holds. Windows locks are mandatory, so its bytes cannot be
/// read while the manager runs (error 33); it is never written, so an empty length shows it
/// holds no secret.
fn held_lock_file(path: &Path, error: &std::io::Error) -> bool {
    const ERROR_LOCK_VIOLATION: i32 = 33;
    cfg!(windows)
        && error.raw_os_error() == Some(ERROR_LOCK_VIOLATION)
        && std::fs::metadata(path).is_ok_and(|m| m.len() == 0)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

const RENDER_TIME: i64 = 1_700_000_000;

/// The resolved document exactly as core builds it for `wifi_request`: the
/// JSON array of the resolved label documents.
fn resolved_document() -> Vec<u8> {
    let doc = reyin_templates::builtin::get("builtin:wifi").unwrap();
    let mut record = reyin_templates::builtin::sample("builtin:wifi").unwrap();
    record.insert("wifi_key".into(), CANARY.into());
    let mut ctx = reyin_templates::RenderContext::fixed();
    ctx.now = time::OffsetDateTime::from_unix_timestamp(RENDER_TIME).unwrap();
    let outcome = reyin_templates::Engine::new()
        .resolve(&doc, &[record], &mut ctx)
        .unwrap();
    assert!(outcome.contains_secrets);
    let documents: Vec<_> = outcome.labels.iter().map(|l| &l.document).collect();
    serde_json::to_vec(&documents).unwrap()
}

/// Needles: the canary, the SHA-256 of it, and the SHA-256 of the resolved
/// document (the value the defect stored), each in every encoding, and 8-byte
/// prefixes of the digests.
fn canary_needles() -> Vec<(String, Vec<u8>)> {
    let mut needles = Vec::new();
    for (form, bytes) in forms_of(CANARY.as_bytes()) {
        needles.push((format!("canary {form}"), bytes));
    }
    for (name, digest) in [
        ("sha256(canary)", Sha256::digest(CANARY.as_bytes())),
        ("sha256(document)", Sha256::digest(resolved_document())),
    ] {
        for (form, bytes) in forms_of(&digest) {
            needles.push((format!("{name} {form}"), bytes));
        }
        for (form, bytes) in forms_of(&digest[..8]) {
            needles.push((format!("{name} prefix {form}"), bytes));
        }
    }
    needles
}

/// Run of 64 lower- or upper-case hex digits: the shape of any SHA-256 the
/// journal could hold. Ids in the journal are ULIDs, so none matches.
fn has_digest_shaped_run(bytes: &[u8]) -> bool {
    let mut run = 0;
    for b in bytes {
        if b.is_ascii_hexdigit() {
            run += 1;
            if run >= 64 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// Findings of a scan over the whole data directory.
fn scan(dir: &Path, needles: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut found = Vec::new();
    for path in files_under(dir) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            // Vanished since it was listed.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) if held_lock_file(&path, &e) => continue,
            Err(e) => panic!("{}: {e}", path.display()),
        };
        let name = path.strip_prefix(dir).unwrap().display().to_string();
        for (what, needle) in needles {
            if contains(&bytes, needle) {
                found.push(format!("{name}: {what}"));
            }
        }
        if has_digest_shaped_run(&bytes) {
            found.push(format!("{name}: a 64-digit hex run (digest shaped)"));
        }
    }
    found
}

#[test]
fn scan_has_a_positive_control() {
    // The scan must see every form it is meant to see, inside other bytes and at
    // every Base64 alignment, or an empty result proves nothing.
    let needles = canary_needles();
    for (index, (what, needle)) in needles.iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = b"noise\x00\x01".to_vec();
        bytes.extend_from_slice(needle);
        bytes.extend_from_slice(b"\xffnoise");
        std::fs::write(dir.path().join("planted.bin"), &bytes).unwrap();
        let found = scan(dir.path(), &needles);
        assert!(
            found.iter().any(|f| f.contains(what)),
            "needle {index} ({what}) not detected: {found:?}"
        );
    }
    for lead in 0..3usize {
        for form in 0..2 {
            let mut data = vec![b'x'; lead];
            data.extend_from_slice(CANARY.as_bytes());
            let std = {
                let forms = base64_forms(&data);
                forms[form].clone()
            };
            // The encoding of a buffer that embeds the canary at this offset
            // contains one of the three alignment forms of the canary itself.
            assert!(
                base64_forms(CANARY.as_bytes())
                    .iter()
                    .any(|f| std.contains(f.as_str())),
                "alignment {lead}/{form}"
            );
        }
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("d.bin"), "0123456789abcdef".repeat(4)).unwrap();
    assert!(!scan(dir.path(), &[]).is_empty(), "digest-shaped run");
}

fn journal_rows(dir: &Path) -> Vec<(bool, String)> {
    let conn = rusqlite::Connection::open(dir.join("journal.sqlite")).unwrap();
    let mut stmt = conn
        .prepare("SELECT contains_secrets, source_sha256 FROM jobs ORDER BY created_at, id")
        .unwrap();
    stmt.query_map([], |r| {
        Ok((r.get::<_, i64>(0)? != 0, r.get::<_, String>(1)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[tokio::test(start_paused = true)]
async fn journal_contains_no_value_derived_bytes_for_secret_jobs() {
    let provider = SimProvider::new();
    provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1"));
    let dir = tempfile::tempdir().unwrap();
    let needles = canary_needles();

    let manager = manager_in(dir.path(), &provider).await;
    let info = the_printer(&manager).await;
    let printer = manager.printer(&info.id).await.unwrap();

    // Printed to the end.
    let printed = printer
        .submit_with(wifi_request(CANARY, false))
        .await
        .unwrap();
    let done = printed.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    // Held, then canceled.
    let canceled = printer
        .submit_with(wifi_request(CANARY, true))
        .await
        .unwrap();
    canceled.cancel().await.unwrap();
    // Held across a restart (recovery), then canceled after it.
    let held = printer
        .submit_with(wifi_request(CANARY, true))
        .await
        .unwrap();

    // Live data directory: the WAL is still there.
    let found = scan(dir.path(), &needles);
    assert!(found.is_empty(), "while running: {found:?}");
    for (secret, digest) in journal_rows(dir.path()) {
        assert!(secret, "only secret jobs in this test");
        assert_eq!(digest, "redacted", "no digest, only the marker");
    }

    manager.shutdown().await.unwrap();
    let found = scan(dir.path(), &needles);
    assert!(found.is_empty(), "after shutdown: {found:?}");

    let manager = manager_in(dir.path(), &provider).await;
    let reloaded = manager.job(&held.id()).await.unwrap();
    let state = reloaded.info().await.unwrap();
    assert_eq!(state.state, JobState::Held);
    assert_eq!(state.pause_reason, Some(PauseReason::SecretsNotRetained));
    reloaded.cancel().await.unwrap();
    let jobs = manager.jobs(JobFilter::default()).await.unwrap();
    assert_eq!(jobs.len(), 3);
    assert!(jobs.iter().all(|j| j.state.is_terminal()), "{jobs:?}");
    manager.shutdown().await.unwrap();

    let found = scan(dir.path(), &needles);
    assert!(found.is_empty(), "after recovery: {found:?}");
    // No spool file was ever written for a secret job.
    for path in files_under(dir.path()) {
        assert!(
            !path.to_string_lossy().contains("document.bin"),
            "{}",
            path.display()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn non_secret_job_digest_unchanged() {
    let provider = SimProvider::new();
    provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1"));
    let dir = tempfile::tempdir().unwrap();
    let manager = manager_in(dir.path(), &provider).await;
    let info = the_printer(&manager).await;
    let printer = manager.printer(&info.id).await.unwrap();

    let mut req = wifi_request("irrelevant", true);
    // A template without Secret variables: same path, no secret.
    let doc = reyin_templates::builtin::get("builtin:food-prep").unwrap();
    let record = reyin_templates::builtin::sample("builtin:food-prep").unwrap();
    req.document = Document::Label {
        doc: Box::new(doc),
        data: vec![record],
    };
    let job = printer.submit_with(req.clone()).await.unwrap();
    let again = printer.submit_with(req).await.unwrap();

    let spool = |id: &reyin_core::Job| {
        std::fs::read(
            dir.path()
                .join("spool")
                .join(id.id().to_string())
                .join("document.bin"),
        )
        .unwrap()
    };
    let rows = journal_rows(dir.path());
    assert_eq!(rows.len(), 2);
    // Each row holds the SHA-256 of a spooled document, as before.
    let expected = [
        hex(&Sha256::digest(spool(&job)), false),
        hex(&Sha256::digest(spool(&again)), false),
    ];
    for (secret, digest) in &rows {
        assert!(!secret);
        assert!(expected.contains(digest), "{digest}");
    }
    assert_ne!(rows[0].1, rows[1].1, "different spooled documents");
    job.cancel().await.unwrap();
    again.cancel().await.unwrap();
    manager.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn secret_job_source_sha256_is_marker() {
    let provider = SimProvider::new();
    provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1"));
    let dir = tempfile::tempdir().unwrap();
    let manager = manager_in(dir.path(), &provider).await;
    let info = the_printer(&manager).await;
    let printer = manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit_with(wifi_request(CANARY, true))
        .await
        .unwrap();
    assert_eq!(
        journal_rows(dir.path()),
        [(true, "redacted".to_string())],
        "the marker, not a digest"
    );
    job.cancel().await.unwrap();
    manager.shutdown().await.unwrap();
}

/// A journal written by a build before the fix: secret jobs with the document
/// digest, rewritten on every state change and pruned afterwards, all without
/// `secure_delete`. Copies of the digest sit in live rows, freed space and the
/// WAL. Opening it with this build removes every copy, also when no secret row
/// is left.
#[tokio::test(start_paused = true)]
async fn old_secret_job_digests_are_removed_on_first_open() {
    let provider = SimProvider::new();
    provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1"));
    let digest = Sha256::digest(resolved_document());
    let old = hex(&digest, false);
    let needles = [
        ("old digest hex".to_string(), old.clone().into_bytes()),
        ("old digest raw".to_string(), digest.to_vec()),
    ];
    for keep_live_secret_row in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager_in(dir.path(), &provider).await;
        let info = the_printer(&manager).await;
        manager.shutdown().await.unwrap();
        {
            // Model the old build: no secure_delete, no scrub marker.
            let conn = rusqlite::Connection::open(dir.path().join("journal.sqlite")).unwrap();
            conn.pragma_update(None, "secure_delete", false).unwrap();
            conn.execute_batch("DROP TABLE journal_scrubs").unwrap();
            for i in 0..40 {
                conn.execute(
                    "INSERT INTO jobs(id,printer_id,state,title,origin,format,options_json,\
                     source_sha256,contains_secrets,render_time,created_at,updated_at,writer_schema) \
                     VALUES(?1,?2,'pending','wifi','{\"kind\":\"api\"}','\"label\"','{}',?3,1,1,1,1,4)",
                    rusqlite::params![format!("old-{i:03}"), info.id.0, old],
                )
                .unwrap();
            }
            conn.execute("UPDATE jobs SET state = 'completed', updated_at = 2", [])
                .unwrap();
            if keep_live_secret_row {
                conn.execute("DELETE FROM jobs WHERE id != 'old-039'", [])
                    .unwrap();
            } else {
                conn.execute("DELETE FROM jobs", []).unwrap();
            }
        }
        assert!(
            !scan(dir.path(), &needles).is_empty(),
            "the old journal holds digests (keep={keep_live_secret_row})"
        );

        // Opening runs the one-time step; scan while this manager is still open
        // (a clean close would checkpoint by itself and hide a missing one).
        let manager = manager_in(dir.path(), &provider).await;
        let found = scan(dir.path(), &needles);
        assert!(found.is_empty(), "keep={keep_live_secret_row}: {found:?}");
        let live: Vec<_> = journal_rows(dir.path());
        assert!(live.iter().all(|(_, d)| d == "redacted"), "{live:?}");
        manager.shutdown().await.unwrap();

        // A second open does not repeat the step (and changes nothing).
        let manager = manager_in(dir.path(), &provider).await;
        manager.shutdown().await.unwrap();
        assert!(scan(dir.path(), &needles).is_empty());
    }
}
