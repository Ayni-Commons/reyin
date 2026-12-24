//! Secrets in pack runs (LP1 section 21): the canary over the whole data directory with
//! positive controls, the derived-byte needles, the link rule, non-resumable runs, zeroing,
//! the keyed-MAC idempotency check and metadata that never holds a secret.
//! Simulator printers, no hardware, no firmware.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod rig;

use std::path::{Path, PathBuf};

use reyin_batch::pack_run::{
    LinkKind, LinkProbe, LinkSecurity, PackRuns, SecretLinkVerdict, judge_secret_links,
    secret_link_verdict,
};
use reyin_batch::queue::QueueService;
use reyin_batch::{
    BatchConfig, BatchError, BatchState, RetryOptions, RetryScope, RowState, StartMode,
    StartOptions,
};
use reyin_model::ids::PrinterId;
use reyin_model::transport::TransportKind;
use rig::*;
use sha2::Digest as _;

fn runs(rig: &Rig) -> PackRuns {
    PackRuns::new(&rig.manager, BatchConfig::default())
        .unwrap()
        .with_test_person_host()
}

fn ack() -> StartOptions {
    let mut o = StartOptions::default();
    o.secret_transport_ack = true;
    o
}

fn ack_pending() -> StartOptions {
    let mut o = ack();
    o.start_mode = StartMode::Pending;
    o
}

// ---- the scan ------------------------------------------------------------------------

fn hex(b: &[u8], upper: bool) -> Vec<u8> {
    b.iter()
        .flat_map(|x| {
            if upper {
                format!("{x:02X}")
            } else {
                format!("{x:02x}")
            }
            .into_bytes()
        })
        .collect()
}

fn b64_forms(bytes: &[u8]) -> Vec<Vec<u8>> {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let encode = |data: &[u8]| -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in data.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(STD[((n >> (18 - 6 * i)) & 63) as usize]);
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
        let trimmed = text[start..text.len() - 1].to_vec();
        forms.push(
            trimmed
                .iter()
                .map(|c| match c {
                    b'+' => b'-',
                    b'/' => b'_',
                    c => *c,
                })
                .collect(),
        );
        forms.push(trimmed);
    }
    forms
}

fn percent(bytes: &[u8], upper: bool) -> Vec<u8> {
    bytes
        .iter()
        .flat_map(|x| {
            if upper {
                format!("%{x:02X}")
            } else {
                format!("%{x:02x}")
            }
            .into_bytes()
        })
        .collect()
}

/// Every encoding of `value` the scan looks for, whole.
fn forms(value: &[u8]) -> Vec<(String, Vec<u8>)> {
    let utf16: Vec<u8> = String::from_utf8_lossy(value)
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut out = vec![
        ("raw".to_owned(), value.to_vec()),
        ("hex".to_owned(), hex(value, false)),
        ("HEX".to_owned(), hex(value, true)),
        ("utf16le".to_owned(), utf16),
        ("pct".to_owned(), percent(value, true)),
        ("pct-lower".to_owned(), percent(value, false)),
    ];
    for (i, f) in b64_forms(value).into_iter().enumerate() {
        out.push((format!("b64-{i}"), f));
    }
    out
}

/// The canary needles: every 12-byte window of every form (LP1 section 21.6, step 4).
fn canary_windows() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for (name, f) in forms(CANARY.as_bytes()) {
        if f.len() < 12 {
            continue;
        }
        for w in f.windows(12) {
            out.push((format!("canary {name}"), w.to_vec()));
        }
    }
    out
}

fn digests(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    vec![
        ("sha256".into(), sha2::Sha256::digest(data).to_vec()),
        (
            "sha1".into(),
            <sha1::Sha1 as sha1::Digest>::digest(data).to_vec(),
        ),
        (
            "md5".into(),
            <md5::Md5 as md5::Digest>::digest(data).to_vec(),
        ),
    ]
}

/// Derived needles (step 7): the digests of the canary, the resolved label document, the
/// record, the chunk data and a data file, in raw, hex (both cases) and base64 forms, and the
/// 8-byte prefix of each (a longer prefix contains it).
fn derived_needles(parts: &[(&str, Vec<u8>)]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for (what, data) in parts {
        for (alg, d) in digests(data) {
            for (form, f) in forms(&d).into_iter().chain(forms(&d[..8])) {
                if matches!(form.as_str(), "utf16le" | "pct" | "pct-lower") {
                    continue;
                }
                out.push((format!("{alg}({what}) {form}"), f));
            }
        }
    }
    out
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        // A transient file can vanish between the listing and the read: skip what is gone.
        let Ok(entries) = std::fs::read_dir(d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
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

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// Findings over every file under `dir`: the journal, its write-ahead log and shared-memory
/// files, the spool and anything else.
fn scan(dir: &Path, needles: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut found = Vec::new();
    for path in files_under(dir) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) if held_lock_file(&path, &e) => continue,
            Err(e) => panic!("{}: {e}", path.display()),
        };
        let name = path.strip_prefix(dir).unwrap().display().to_string();
        for (what, n) in needles {
            if contains(&bytes, n) {
                found.push(format!("{name}: {what}"));
                break;
            }
        }
    }
    found
}

/// The 64-digit hexadecimal runs of `bytes`: the shape of any SHA-256.
fn digest_runs(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, b) in bytes
        .iter()
        .enumerate()
        .chain(std::iter::once((bytes.len(), &0u8)))
    {
        match (b.is_ascii_hexdigit(), start) {
            (true, None) => start = Some(i),
            (false, Some(st)) => {
                if i - st >= 64 {
                    out.push(String::from_utf8_lossy(&bytes[st..i]).to_lowercase());
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// The scan plus the digest-shaped check of core's scan: a 64-digit hex run anywhere in the
/// data directory is a finding unless it is a digest the run itself legitimately stores (the
/// hash of its snapshot, its plan digest), which `allowed` lists.
fn scan_full(
    dir: &Path,
    needles: &[(String, Vec<u8>)],
    allowed: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    let mut found = scan(dir, needles);
    for path in files_under(dir) {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        for run in digest_runs(&bytes) {
            if !allowed.contains(&run) {
                found.push(format!(
                    "{}: a 64-digit hex run (digest shaped)",
                    path.strip_prefix(dir).unwrap().display()
                ));
                break;
            }
        }
    }
    found
}

/// The digests a pack run stores about itself: the snapshot and records hashes and the plan
/// digest (which covers a placeholder, never a secret).
async fn allowed_digests(rig: &Rig, ids: &[String]) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for id in ids {
        let info = rig.manager.batch_log().info(id).await.unwrap();
        out.insert(info.template_sha256.clone());
        out.extend(info.records_sha256.clone());
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&info.options_json)
            && let Some(d) = v["planDigest"].as_str()
        {
            out.insert(d.to_owned());
        }
    }
    out
}

/// The resolved label document of the private member exactly as core builds it, and the
/// record and chunk data around it.
fn material() -> Vec<(&'static str, Vec<u8>)> {
    let mut record = reyin_data::Record::new();
    record.insert("key_name".into(), "ci-signing".into());
    record.insert("key_type".into(), "Ed25519".into());
    record.insert("fingerprint".into(), "SHA256:abc".into());
    record.insert("key_text".into(), CANARY.into());
    material_of(record)
}

/// The label of the queue tests: the private template with a smaller record.
fn label_record() -> reyin_data::Record {
    let mut record = reyin_data::Record::new();
    record.insert("key_name".into(), "k".into());
    record.insert("key_text".into(), CANARY.into());
    record
}

fn material_of(record: reyin_data::Record) -> Vec<(&'static str, Vec<u8>)> {
    let members = key_members();
    let private = &members[0].template;
    let mut ctx = reyin_templates::RenderContext::fixed();
    ctx.now = time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
    ctx.timezone = reyin_templates::local_timezone();
    let outcome = reyin_templates::Engine::new()
        .resolve(private, std::slice::from_ref(&record), &mut ctx)
        .unwrap();
    let docs: Vec<_> = outcome.labels.iter().map(|l| &l.document).collect();
    vec![
        ("canary", CANARY.as_bytes().to_vec()),
        ("document", serde_json::to_vec(&docs).unwrap()),
        ("record", serde_json::to_vec(&record).unwrap()),
        ("chunk-data", serde_json::to_vec(&[&record]).unwrap()),
    ]
}

fn needles() -> Vec<(String, Vec<u8>)> {
    let mut n = canary_windows();
    n.extend(derived_needles(&material()));
    n.extend(derived_needles(&material_of(label_record())));
    n
}

mod pack {
    use super::*;

    #[test]
    fn scan_detects_every_form_and_every_derived_hash() {
        // Positive controls of the scan itself: plant each needle among noise.
        let all = needles();
        assert!(all.len() > 500);
        for (what, n) in all.iter().step_by(7) {
            let dir = tempfile::tempdir().unwrap();
            let mut bytes = b"noise\x00\x01".to_vec();
            bytes.extend_from_slice(n);
            bytes.extend_from_slice(b"\xffnoise");
            std::fs::write(dir.path().join("planted.bin"), &bytes).unwrap();
            assert!(!scan(dir.path(), &all).is_empty(), "{what} not detected");
        }
        // The careless case of the defect: the SHA-256 of the document, in hex, in a file.
        let doc = &material()[1].1;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("careless.txt"),
            format!(
                "source_sha256={}",
                String::from_utf8(hex(&sha2::Sha256::digest(doc), false)).unwrap()
            ),
        )
        .unwrap();
        assert!(!scan(dir.path(), &all).is_empty());
    }

    // ---- the canary over a whole run -------------------------------------------------------

    async fn key_run(rig: &Rig, start: StartOptions) -> reyin_batch::pack_run::PackRun {
        let plan = plan_keys(rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        runs(rig).start_pack(plan, start).await.unwrap()
    }

    /// Everything the bus said, as text.
    fn drain(events: &mut tokio::sync::broadcast::Receiver<reyin_core::Event>) -> String {
        let mut out = String::new();
        while let Ok(e) = events.try_recv() {
            out.push_str(&format!("{e:?}\n"));
        }
        out
    }

    /// Decode the QR code of every page a printer printed and count those that carry the canary:
    /// the one place the canary may appear is the label itself, once per secret label (step 5).
    fn pages_carrying_canary(dev: &reyin_sim::SimDevice) -> usize {
        let mut n = 0;
        for page in dev.printed() {
            let (w, h) = (page.width as usize, page.length as usize);
            let stride = w.div_ceil(8);
            let mut luma = vec![255u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    if page.raster[y * stride + x / 8] & (0x80 >> (x % 8)) != 0 {
                        luma[y * w + x] = 0;
                    }
                }
            }
            let mut dec = quircs::Quirc::default();
            let hit = dec
                .identify(w, h, &luma)
                .filter_map(Result::ok)
                .filter_map(|c| c.decode().ok())
                .any(|d| d.payload == CANARY.as_bytes());
            if hit {
                n += 1;
            }
        }
        n
    }

    /// A faulty store, through the real journal: a batch whose title is `text`.
    async fn leak_through_the_store(rig: &Rig, text: &str) {
        use reyin_core::batch_log::{
            BatchKind, BatchState, NewBatch, NewRow, RowState, TemplateBlob,
        };
        let new = NewBatch {
            id: ulid::Ulid::new().to_string(),
            title: text.chars().take(200).collect(),
            kind: BatchKind::Pack,
            template_id: None,
            printer: rig.p1.clone(),
            state: BatchState::Pending,
            pause_reason: None,
            chunk_size: 10,
            copies: 1,
            render_time: time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap(),
            options_json: "{}".into(),
            idempotency_key: None,
            label_total: 1,
            source_sha256: None,
            mapping_sha256: None,
            resumable: false,
            contains_secrets: false,
            queue_seq: None,
        };
        let rows = vec![NewRow {
            row_no: 1,
            state: RowState::Pending,
            error_code: None,
            skip_reason: None,
            source_line: None,
            issue_kind: None,
            member: None,
            group_no: None,
        }];
        rig.manager
            .batch_log()
            .create(
                new,
                rows,
                None,
                TemplateBlob(bytes::Bytes::from_static(b"{}")),
            )
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plan_and_journal_never_contain_secret_value() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let mut events = rig.manager.events();
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        // Step 2: the plan shows the mask and never the value, in every surface.
        let preview = format!("{:?}", plan.preview());
        let entries = format!("{:?}", plan.entries(reyin_batch::pack::Page::new(0, 100)));
        assert!(
            plan.preview()
                .members
                .iter()
                .flat_map(|m| &m.sample)
                .flat_map(|e| &e.texts)
                .any(|t| t.masked && t.text.is_empty()),
            "the preview withholds the secret element"
        );
        for surface in [&preview, &entries, &format!("{plan:?}")] {
            assert!(!surface.contains(CANARY));
        }
        assert!(plan.contains_secrets());
        // Errors never carry it either: Debug and Display of each refusal.
        let errors = [
            plan_keys(
                &rig,
                person(),
                &format!("keys {CANARY}"),
                None,
                Some(CANARY),
            )
            .await
            .unwrap_err(),
            plan_keys(
                &rig,
                reyin_batch::PlanOrigin::unattended(),
                "keys",
                None,
                Some(CANARY),
            )
            .await
            .unwrap_err(),
            runs(&rig)
                .start_pack(
                    plan_keys(&rig, person(), "keys", None, Some(CANARY))
                        .await
                        .unwrap(),
                    StartOptions::default(),
                )
                .await
                .unwrap_err(),
        ];
        for e in &errors {
            let text = format!("{e:?} {e}");
            assert!(!text.contains(CANARY), "{text}");
        }
        let runs = runs(&rig);
        let run = runs.start_pack(plan, ack()).await.unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        // The run handle, every event on the bus and the job list.
        assert!(!format!("{run:?} {runs:?}").contains(CANARY));
        assert!(!drain(&mut events).contains(CANARY));
        let jobs = rig
            .manager
            .jobs(reyin_core::JobFilter {
                limit: 200,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            jobs.len(),
            3,
            "one job per chunk, the secret chunk apart (LP-K1)"
        );
        assert!(!format!("{jobs:?}").contains(CANARY));
        // Step 5: the canary reached the printer once, on the one secret label; and not on
        // any other label.
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 3);
        assert_eq!(
            pages_carrying_canary(&rig.dev1) + pages_carrying_canary(&rig.dev2),
            1
        );
        // Step 4 and 7: nothing of it, or of anything derived, on disk.
        let allowed = allowed_digests(&rig, &[run.id().to_string()]).await;
        let found = scan_full(dir.path(), &needles(), &allowed);
        assert!(found.is_empty(), "leaks: {found:?}");
        // Zeroed after the terminal state.
        assert_eq!(run.secret_entries_for_tests(), 1);
        assert!(run.secret_records_wiped_for_tests());
        // Positive controls, through the store: a faulty store that keeps the canary, or the
        // hash of the document the way the defect did, makes the scan fail.
        leak_through_the_store(&rig, CANARY).await;
        assert!(!scan_full(dir.path(), &needles(), &allowed).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plan_and_journal_never_contain_secret_value_positive_control_careless_hash() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let doc = material().remove(1).1;
        let careless: String = sha2::Sha256::digest(&doc)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        leak_through_the_store(&rig, &careless).await;
        let found = scan_full(dir.path(), &needles(), &Default::default());
        assert!(!found.is_empty(), "the hash of the document is found");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plan_and_journal_never_contain_secret_value_after_process_death() {
        // The process dies after the chunks were submitted; new engine and store objects open the
        // same data directory and recovery runs.
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path()).await;
            let run = key_run(&rig, ack()).await;
            id = run.id().clone();
            run.drive().await.unwrap();
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let rec = runs.recover().await.unwrap();
        assert!(rec.failed.is_empty(), "{:?}", rec.failed);
        let run = rec.loaded.into_iter().find(|r| r.id() == &id).unwrap();
        // Not resumable: unfinished entries are Interrupted and the run ended.
        assert!(run.state().await.is_finished());
        let states: Vec<RowState> = run.entries().await.into_iter().map(|(_, s)| s).collect();
        assert!(
            states
                .iter()
                .all(|s| matches!(s, RowState::Printed | RowState::Interrupted))
        );
        let allowed = allowed_digests(&rig, &[id.to_string()]).await;
        let found = scan_full(dir.path(), &needles(), &allowed);
        assert!(found.is_empty(), "leaks: {found:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_run_not_resumable() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let run = key_run(&rig, ack_pending()).await;
        let info = rig
            .manager
            .batch_log()
            .info(run.id().as_str())
            .await
            .unwrap();
        assert!(info.contains_secrets && !info.resumable);
        assert_eq!(info.source_sha256, None);
        assert_eq!(info.records_sha256, None);
        assert!(
            !dir.path()
                .join("spool")
                .join(format!("batch-{}", run.id()))
                .join("records.jsonl")
                .exists()
        );
        // Only names of prompts are stored, no label text, no value (LP-822).
        assert!(info.options_json.contains("\"prompts\""));
        assert!(!info.options_json.contains(CANARY));
    }

    // ---- the link rule (LP-830, V-LP-11) ---------------------------------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_transport_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        // The simulator cannot report its link: unknown needs the confirmation.
        let err = runs
            .start_pack(plan, StartOptions::default())
            .await
            .unwrap_err();
        match err {
            BatchError::PackSecretTransport { printers } => {
                assert!(printers.contains(&rig.p1.0) && printers.contains("simulator"));
                assert!(!printers.contains(CANARY));
            }
            other => panic!("{other:?}"),
        }
        // Nothing was created.
        assert!(
            rig.manager
                .batch_log()
                .load_unfinished()
                .await
                .unwrap()
                .is_empty()
        );
        // The same start with the confirmation goes; the next start asks again.
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        runs.start_pack(plan, ack_pending()).await.unwrap();
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        assert!(
            runs.start_pack(plan, StartOptions::default())
                .await
                .is_err()
        );
    }

    struct Bonded;
    impl LinkProbe for Bonded {
        fn link(&self, _: &reyin_model::ids::PrinterId, _: TransportKind) -> LinkSecurity {
            LinkSecurity::EncryptedAuthenticated
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_transport_protected_link_no_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig).with_link_probe(std::sync::Arc::new(Bonded));
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        let mut o = StartOptions::default();
        o.start_mode = StartMode::Pending;
        runs.start_pack(plan, o).await.unwrap();
    }

    use SecretLinkVerdict::{Allowed, NeedsConfirmation, Refused};

    const ALL_LINKS: [LinkSecurity; 3] = [
        LinkSecurity::EncryptedAuthenticated,
        LinkSecurity::NotProtected,
        LinkSecurity::Unknown,
    ];

    fn judged(kind: LinkKind, link: LinkSecurity, flagged: bool) -> Result<(), BatchError> {
        judge_secret_links(
            &[(
                "p1 (net)".to_string(),
                secret_link_verdict(kind, link, flagged),
            )],
            true,
        )
    }

    #[test]
    fn secret_transport_local_no_prompt() {
        // USB is local and IPPS is encrypted: no confirmation, whatever is reported.
        for link in ALL_LINKS {
            for flagged in [false, true] {
                assert_eq!(secret_link_verdict(LinkKind::Usb, link, flagged), Allowed);
                assert_eq!(secret_link_verdict(LinkKind::Ipps, link, flagged), Allowed);
            }
        }
        judge_secret_links(
            &[("u".to_string(), Allowed), ("i".to_string(), Allowed)],
            false,
        )
        .unwrap();
    }

    #[test]
    fn secret_member_raw_tcp_refused_without_flag() {
        // Raw TCP is refused whatever a probe claims and whatever the run confirms.
        for link in ALL_LINKS {
            assert_eq!(secret_link_verdict(LinkKind::Tcp, link, false), Refused);
            assert_eq!(
                secret_link_verdict(TransportKind::Tcp.into(), link, false),
                Refused
            );
        }
        let err = judged(LinkKind::Tcp, LinkSecurity::EncryptedAuthenticated, false).unwrap_err();
        match err {
            BatchError::PackSecretLinkRefused { printers } => assert!(printers.contains("p1")),
            other => panic!("{other:?}"),
        }
        // A refusal wins over a confirmation needed elsewhere in the same run.
        let err = judge_secret_links(
            &[
                ("a".to_string(), NeedsConfirmation),
                ("b".to_string(), Refused),
            ],
            true,
        )
        .unwrap_err();
        assert!(matches!(err, BatchError::PackSecretLinkRefused { .. }));
    }

    #[test]
    fn secret_member_flag_still_needs_run_ack() {
        for link in ALL_LINKS {
            assert_eq!(
                secret_link_verdict(LinkKind::Tcp, link, true),
                NeedsConfirmation
            );
        }
        let v = [("p1 (tcp)".to_string(), NeedsConfirmation)];
        let err = judge_secret_links(&v, false).unwrap_err();
        assert!(matches!(err, BatchError::PackSecretTransport { .. }));
        judge_secret_links(&v, true).unwrap();
    }

    #[test]
    fn secret_member_lpd_plain_ipp_unknown_refused_without_flag() {
        for kind in [LinkKind::Lpd, LinkKind::Ipp, LinkKind::Unknown] {
            for link in ALL_LINKS {
                assert_eq!(secret_link_verdict(kind, link, false), Refused, "{kind:?}");
                assert_eq!(
                    secret_link_verdict(kind, link, true),
                    NeedsConfirmation,
                    "{kind:?}"
                );
            }
            assert!(matches!(
                judged(kind, LinkSecurity::Unknown, false),
                Err(BatchError::PackSecretLinkRefused { .. })
            ));
        }
    }

    #[test]
    fn secret_transport_ble_unbonded_refused() {
        for kind in [TransportKind::Ble, TransportKind::BtClassic] {
            for flagged in [false, true] {
                // Not bonded, or unable to say: refused, and the host flag does not help.
                for link in [LinkSecurity::NotProtected, LinkSecurity::Unknown] {
                    assert_eq!(secret_link_verdict(kind.into(), link, flagged), Refused);
                }
                assert_eq!(
                    secret_link_verdict(kind.into(), LinkSecurity::EncryptedAuthenticated, flagged),
                    Allowed
                );
            }
        }
    }

    #[test]
    fn secret_transport_simulator_unknown_confirms() {
        // The simulator (loopback only) cannot report its link: it keeps the confirmation.
        assert_eq!(
            secret_link_verdict(TransportKind::Sim.into(), LinkSecurity::Unknown, false),
            NeedsConfirmation
        );
    }

    #[test]
    fn secret_member_flag_not_settable_from_input() {
        // The flag has no field in the start options, and the confirmation itself is never
        // read from input.
        let o: StartOptions = serde_json::from_str(
            r#"{"accept_invalid":false,"start_mode":"Immediate","secret_transport_ack":true,
                "plaintext_secret":true,"plaintext_secret_printers":["p1"],
                "allow_plaintext":true}"#,
        )
        .unwrap();
        assert!(!o.secret_transport_ack);
        assert_eq!(o, StartOptions::default());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_member_host_flag_keeps_run_ack_on_simulator() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig).with_plaintext_secret_printers([rig.p1.clone()]);
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        let err = runs
            .start_pack(plan, StartOptions::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, BatchError::PackSecretTransport { .. }),
            "{err:?}"
        );
    }

    // ---- the wiring of the link rule in start_pack and the queue (Q11 B) -----------------

    async fn net_printer(rig: &Rig, kind: TransportKind, address: &str) -> PrinterId {
        rig.manager
            .add_manual(
                reyin_model::transport::DeviceAddress {
                    kind,
                    address: address.into(),
                },
                PROFILE,
            )
            .await
            .unwrap()
            .id
    }

    async fn keys_on(
        rig: &Rig,
        card: &PrinterId,
        small: &PrinterId,
    ) -> reyin_batch::pack::PackPlan {
        plan_keys_on(
            rig,
            (card, small),
            person(),
            "keys",
            None,
            Some(CANARY),
            entered("ci-signing"),
        )
        .await
        .unwrap()
    }

    /// The same plan as a local-file plan: the kind a queue may hold (a typed plan never queues).
    async fn keys_on_queued(
        rig: &Rig,
        card: &PrinterId,
        small: &PrinterId,
    ) -> reyin_batch::pack::PackPlan {
        plan_keys_on(
            rig,
            (card, small),
            file_origin(),
            "keys",
            None,
            Some(CANARY),
            filed("ci-signing"),
        )
        .await
        .unwrap()
    }

    fn only_pending() -> StartOptions {
        let mut o = StartOptions::default();
        o.start_mode = StartMode::Pending;
        o
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_member_start_pack_tcp_wiring() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let a = net_printer(&rig, TransportKind::Tcp, "127.0.0.1:9").await;
        // No host flag: refused, even with the run acknowledgement.
        let plain = runs(&rig);
        let err = plain
            .start_pack(keys_on(&rig, &a, &rig.p2).await, ack_pending())
            .await
            .unwrap_err();
        match err {
            BatchError::PackSecretLinkRefused { printers } => {
                assert!(printers.contains(&a.0) && printers.contains("tcp"));
                assert!(!printers.contains(&rig.p2.0));
            }
            other => panic!("{other:?}"),
        }
        // With the host flag the acknowledgement is still needed; then it passes.
        let flagged = runs(&rig).with_plaintext_secret_printers([a.clone()]);
        let err = flagged
            .start_pack(keys_on(&rig, &a, &rig.p2).await, only_pending())
            .await
            .unwrap_err();
        assert!(
            matches!(err, BatchError::PackSecretTransport { .. }),
            "{err:?}"
        );
        flagged
            .start_pack(keys_on(&rig, &a, &rig.p2).await, ack_pending())
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_member_queue_add_tcp_wiring() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let a = net_printer(&rig, TransportKind::Tcp, "127.0.0.1:9").await;
        let q = QueueService::with_runs(&rig.manager, runs(&rig)).unwrap();
        let err = q
            .add(keys_on_queued(&rig, &a, &rig.p2).await, ack())
            .await
            .unwrap_err();
        assert!(
            matches!(err, BatchError::PackSecretLinkRefused { .. }),
            "{err:?}"
        );
        let flagged = runs(&rig).with_plaintext_secret_printers([a.clone()]);
        let q = QueueService::with_runs(&rig.manager, flagged).unwrap();
        let err = q
            .add(
                keys_on_queued(&rig, &a, &rig.p2).await,
                StartOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, BatchError::PackSecretTransport { .. }),
            "{err:?}"
        );
        q.add(keys_on_queued(&rig, &a, &rig.p2).await, ack())
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_member_flag_on_one_printer_does_not_lift_another() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let a = net_printer(&rig, TransportKind::Tcp, "127.0.0.1:9").await;
        let b = net_printer(&rig, TransportKind::Tcp, "127.0.0.2:9").await;
        // The secret member sits on B; only A is flagged.
        let flagged = runs(&rig).with_plaintext_secret_printers([a.clone()]);
        let err = flagged
            .start_pack(keys_on_queued(&rig, &b, &a).await, ack_pending())
            .await
            .unwrap_err();
        match err {
            BatchError::PackSecretLinkRefused { printers } => {
                assert!(
                    printers.contains(&b.0) && !printers.contains(&a.0),
                    "{printers}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_member_bluetooth_default_probe_refused_via_start_pack() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        for (kind, addr) in [
            (TransportKind::Ble, "ble:rig-ble"),
            (TransportKind::BtClassic, "bt:AA:BB:CC:DD:EE:FF"),
        ] {
            let bt = net_printer(&rig, kind, addr).await;
            // Default probe (unknown), the acknowledgement and the host flag do not help.
            let r = runs(&rig).with_plaintext_secret_printers([bt.clone()]);
            let err = r
                .start_pack(keys_on_queued(&rig, &bt, &rig.p2).await, ack_pending())
                .await
                .unwrap_err();
            assert!(
                matches!(err, BatchError::PackSecretLinkRefused { .. }),
                "{err:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_member_unknown_printer_refused_without_flag() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let gone = net_printer(&rig, TransportKind::Tcp, "127.0.0.3:9").await;
        let plan = keys_on_queued(&rig, &gone, &rig.p2).await;
        rig.manager.forget(&gone).await.unwrap();
        let err = runs(&rig)
            .start_pack(plan, ack_pending())
            .await
            .unwrap_err();
        assert!(
            matches!(err, BatchError::PackSecretLinkRefused { .. }),
            "{err:?}"
        );
    }

    // ---- idempotency, metadata, retry ------------------------------------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn idempotency_secret_mac_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let mk = |s: &'static str| plan_keys(&rig, person(), "keys", Some("pack:keys-1"), Some(s));
        let a = runs
            .start_pack(mk(CANARY).await.unwrap(), ack_pending())
            .await
            .unwrap();
        // The same secret: the same run.
        let b = runs
            .start_pack(mk(CANARY).await.unwrap(), ack_pending())
            .await
            .unwrap();
        assert_eq!(a.id(), b.id());
        // Another secret, same plan digest (the digest covers a placeholder only): a conflict.
        let other = runs
            .start_pack(
                mk("CANARY-other-0000000000000000000").await.unwrap(),
                ack_pending(),
            )
            .await;
        assert!(matches!(other, Err(BatchError::IdempotencyConflict)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn idempotency_secret_run_gone_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let rig = open(dir.path()).await;
            let plan = plan_keys(&rig, person(), "keys", Some("pack:keys-2"), Some(CANARY))
                .await
                .unwrap();
            runs(&rig).start_pack(plan, ack_pending()).await.unwrap();
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let plan = plan_keys(&rig, person(), "keys", Some("pack:keys-2"), Some(CANARY))
            .await
            .unwrap();
        assert!(matches!(
            runs(&rig).start_pack(plan, ack_pending()).await,
            Err(BatchError::IdempotencyConflict)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn metadata_never_derived_from_secret() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        // A title, a key or an option text that holds the secret is refused at plan time.
        assert!(matches!(
            plan_keys(
                &rig,
                person(),
                &format!("keys {CANARY}"),
                None,
                Some(CANARY)
            )
            .await,
            Err(BatchError::PackSecretInMetadata)
        ));
        assert!(matches!(
            plan_keys(&rig, person(), "keys", Some(CANARY), Some(CANARY)).await,
            Err(BatchError::PackSecretInMetadata)
        ));
        // What a run stores comes from non-secret inputs only.
        let run = key_run(&rig, ack_pending()).await;
        let info = rig
            .manager
            .batch_log()
            .info(run.id().as_str())
            .await
            .unwrap();
        for text in [&info.title, &info.options_json] {
            assert!(!text.contains(CANARY));
        }
        assert_eq!(info.idempotency_key, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_retry_asks_again() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        // The private chunk (chunk 1) is refused once.
        let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        runs.refuse_chunk_for_tests(1, on.clone());
        let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
            .await
            .unwrap();
        let run = runs.start_pack(plan, ack()).await.unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::CompletedWithFailures
        );
        on.store(false, std::sync::atomic::Ordering::SeqCst);
        let r = run
            .retry_failed(RetryOptions::with_scope(RetryScope::Failed))
            .await;
        assert!(matches!(r, Err(BatchError::PackNeedsSecret)), "{r:?}");
        assert!(run.secret_records_wiped_for_tests());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_paused_run_expires() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let run = key_run(&rig, ack()).await;
        run.pause().await.unwrap();
        run.drive().await.unwrap();
        let t0 = std::time::Instant::now();
        // Not yet: the wait began just now.
        assert!(!run.expire_secrets(t0).await.unwrap());
        let later = t0 + reyin_batch::pack_run::SECRET_EXPIRY + std::time::Duration::from_secs(1);
        assert!(run.expire_secrets(later).await.unwrap());
        assert!(run.state().await.is_finished());
        assert!(run.secret_records_wiped_for_tests());
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }

    // ---- logging ---------------------------------------------------------------------------

    #[test]
    fn log_capture_has_no_secret() {
        // A structural guarantee in place of a log capture (LP-824): no logging dependency and no
        // logging or printing macro in the library sources. A future logging call fails here and
        // must come with a capture test.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let deps = manifest.split("[dev-dependencies]").next().unwrap();
        for name in ["tracing", "log ", "log=", "env_logger"] {
            assert!(!deps.contains(name), "logging dependency {name}");
        }
        for f in files_under(&root.join("src")) {
            if f.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&f).unwrap();
                let code: String = text
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect::<Vec<_>>()
                    .join("\n");
                // A path segment named exactly `log` or `tracing` (not `batch_log`), or a macro.
                let ident = |c: char| c.is_alphanumeric() || c == '_';
                for m in ["tracing::", "log::"] {
                    for (at, _) in code.match_indices(m) {
                        let before = code[..at].chars().next_back();
                        assert!(before.is_some_and(ident), "{} uses {m}", f.display());
                    }
                }
                for m in ["println!", "eprintln!", "dbg!", "print!(", "eprint!("] {
                    assert!(!code.contains(m), "{} uses {m}", f.display());
                }
            }
        }
    }

    // ---- a secret bound to a data column (LP-829, step 6 of the canary) ---------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_column_run_not_resumable() {
        use reyin_batch::pack::{MemberSpec, PackSpec, plan_pack};
        use reyin_data::pack::LabelPack;
        use serde_json::json;
        let json = r#"{
  "format": "reyin-label-pack", "version": 1, "id": "cols", "name": "Cols",
  "created": "2026-11-17T09:00:00Z", "updated": "2026-11-17T09:00:00Z",
  "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
  "data": { "shape": "rows", "order": "member", "onInvalid": "skipEntry" },
  "members": [
    { "id": "card", "title": "Card", "required": true, "template": { "id": "tpl-card" },
      "printerRole": "p", "repeat": "perRow", "copies": { "const": 1 },
      "columns": [
        { "key": "name", "column": { "by-header": "name" } },
        { "key": "pw", "column": { "by-header": "pw" } } ] }
  ]
}"#;
        let pack = LabelPack::parse(json.as_bytes()).unwrap();
        let secret = json!({"key": "pw", "kind": {"type": "secret", "multiline": false},
                        "label": "pw", "required": true});
        let members = vec![MemberSpec::new(
            "card",
            template(
                json!([tvar("name", true), secret]),
                vec![
                    text_el("t", "{{name}}", 40000, 20000),
                    qr_el_for("pw", 30000),
                ],
                50000,
                40000,
            ),
        )];
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let csv = format!("name,pw\nrow1,{CANARY}\n");
        let mut t = table(&["name", "pw"], &[vec!["row1".into(), CANARY.into()]]);
        t.source.byte_len = csv.len() as u64;
        t.source.sha256 = format!("{:x}", sha2::Sha256::digest(csv.as_bytes()));
        let mut printers = std::collections::BTreeMap::new();
        printers.insert("p".to_owned(), rig.p1.clone());
        let spec = PackSpec::new(pack, members, printers, t);
        let plan = plan_pack(
            &reyin_batch::CorePlanHost::new(&rig.manager),
            &reyin_templates::Engine::new(),
            spec,
            &BatchConfig::default(),
            reyin_batch::PlanOrigin::local_file(reyin_batch::LocalFileProof::for_tests()),
            &reyin_data::Budget::default(),
        )
        .await
        .unwrap();
        assert!(plan.contains_secrets());
        assert!(
            plan.preview()
                .notices
                .iter()
                .any(|n| n.slug == "secret-from-data-file")
        );
        let run = runs(&rig).start_pack(plan, ack()).await.unwrap();
        assert!(run.contains_secrets());
        let info = rig
            .manager
            .batch_log()
            .info(run.id().as_str())
            .await
            .unwrap();
        assert!(!info.resumable && info.source_sha256.is_none());
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        let mut n = needles();
        n.extend(derived_needles(&[("data file", csv.into_bytes())]));
        let found = scan(dir.path(), &n);
        assert!(found.is_empty(), "leaks: {found:?}");
        assert!(run.secret_records_wiped_for_tests());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_in_title_or_key_refused() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        for (title, key) in [
            (format!("t {CANARY}"), None),
            ("t".to_owned(), Some(CANARY)),
        ] {
            assert!(matches!(
                plan_keys(&rig, person(), &title, key, Some(CANARY)).await,
                Err(BatchError::PackSecretInMetadata)
            ));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_zeroized_after_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let run = key_run(&rig, ack()).await;
        assert!(
            !run.secret_records_wiped_for_tests(),
            "held while it waits to print"
        );
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        assert!(run.secret_records_wiped_for_tests());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_pending_run_expires() {
        // A secret run started `Pending` through the API waits for a release: it expires too.
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let run = key_run(&rig, ack_pending()).await;
        let t0 = std::time::Instant::now();
        assert!(!run.expire_secrets(t0).await.unwrap());
        assert!(!run.secret_records_wiped_for_tests());
        let later = t0 + reyin_batch::pack_run::SECRET_EXPIRY + std::time::Duration::from_secs(1);
        assert!(run.expire_secrets(later).await.unwrap());
        assert!(run.state().await.is_finished());
        assert!(run.secret_records_wiped_for_tests(), "zeroized at expiry");
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }
    /// The queue paths (step 8 of the canary, on the product side): a secret label released
    /// from the queue, a secret pack released from the queue, a supplied secret that expires
    /// unreleased, and a pending secret run that expires with its cancel.
    #[tokio::test(flavor = "multi_thread")]
    async fn queue_path_never_contains_secret_value() {
        use reyin_batch::queue::{ItemState, LabelRequest, PrintScope, QueueService};
        use reyin_data::pack::SecretText;
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let mut events = rig.manager.events();
        let q = QueueService::with_runs(&rig.manager, runs(&rig)).unwrap();
        let mut allowed = std::collections::BTreeSet::new();
        // 1. A secret label.
        let members = key_members();
        let mut r = LabelRequest::new(rig.p1.clone(), members[0].template.clone(), "secret label");
        r.contains_secrets = true;
        r.data = vec![label_record()];
        q.add_label(r).await.unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        // 2. A secret pack from the queue.
        let mut o = ack();
        o.start_mode = StartMode::Immediate;
        let plan = plan_keys_filed(&rig, "keys", None, None).await.unwrap();
        let item = q.add(plan, o).await.unwrap();
        // A release covers the items listed when it is made: this one is listed now.
        q.print_all(PrintScope::All).await.unwrap();
        q.supply_secret(
            &item,
            "private",
            "key_text",
            SecretText::from_prompt(CANARY, false).unwrap(),
        )
        .await
        .unwrap();
        q.settle().await.unwrap();
        for run in q.runs().runs() {
            allowed.extend(allowed_digests(&rig, &[run.id().to_string()]).await);
        }
        let states: Vec<ItemState> = q
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|i| i.state)
            .collect();
        assert!(
            states.iter().all(|s| *s == ItemState::Completed),
            "{states:?}"
        );
        // 3. A supplied secret of a queued item expires before it is released.
        let q2 = QueueService::with_runs(&rig.manager, runs(&rig)).unwrap();
        let plan = plan_keys_filed(&rig, "keys", None, None).await.unwrap();
        let item = q2.add(plan, ack()).await.unwrap();
        q2.supply_secret(
            &item,
            "private",
            "key_text",
            SecretText::from_prompt(CANARY, false).unwrap(),
        )
        .await
        .unwrap();
        let later = std::time::Instant::now()
            + reyin_batch::pack_run::SECRET_EXPIRY
            + std::time::Duration::from_secs(1);
        q2.pump_at(later).await.unwrap();
        assert_eq!(q2.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        // 4. A pending secret run expires with its cancel.
        let run = key_run(&rig, ack_pending()).await;
        allowed.extend(allowed_digests(&rig, &[run.id().to_string()]).await);
        assert!(run.expire_secrets(later).await.unwrap());
        // Every surface of the queue, and the bus.
        let surfaces = format!(
            "{:?} {:?} {:?}",
            q.list().await.unwrap(),
            q2.list().await.unwrap(),
            q.groups().await.unwrap()
        );
        assert!(!surfaces.contains(CANARY));
        assert!(!drain(&mut events).contains(CANARY));
        let found = scan_full(dir.path(), &needles(), &allowed);
        assert!(found.is_empty(), "leaks: {found:?}");
        // And the scan would have seen a leak that went through the store.
        leak_through_the_store(&rig, CANARY).await;
        assert!(!scan_full(dir.path(), &needles(), &allowed).is_empty());
    }
}
