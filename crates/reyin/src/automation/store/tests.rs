#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use rusqlite::Connection;

use super::*;

const KEY: &str = "order-1042-print-0001";
const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn db_path(d: &tempfile::TempDir) -> PathBuf {
    d.path().join(FILE_NAME)
}

fn fp(s: &str) -> String {
    fingerprint_of_canonical(s.as_bytes())
}

fn raw(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

/// Database file plus write-ahead log and shared-memory bytes.
fn all_bytes(path: &Path) -> Vec<u8> {
    let mut out = std::fs::read(path).unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        if let Ok(b) = std::fs::read(PathBuf::from(p)) {
            out.extend(b);
        }
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn entry<'a>(at: i64, target: &'a str) -> AuditEntry<'a> {
    AuditEntry {
        at,
        method: "flow.set_enabled",
        actor: "control",
        target,
        result: "ok",
    }
}

fn tables(path: &Path) -> Vec<String> {
    let c = raw(path);
    let mut s = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    s.query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

mod store {
    use super::*;

    #[test]
    fn fresh_file_is_version_one_and_tables_are_planned() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        assert_eq!(db.user_version().unwrap(), 4);
        assert_eq!(SCHEMA_VERSION, 4);
        for t in tables(&db_path(&d)) {
            if t == "sqlite_sequence" {
                continue;
            }
            assert!(
                PLANNED_TABLES.contains(&t.as_str()) || SUPPORT_TABLES.contains(&t.as_str()),
                "unplanned table {t}"
            );
        }
        let t = tables(&db_path(&d));
        assert!(t.contains(&"api_idempotency".into()) && t.contains(&"audit_log".into()));
    }

    #[test]
    fn reopen_keeps_version_and_data() {
        let d = dir();
        AutomationDb::open_in(d.path())
            .unwrap()
            .audit_append(&entry(NOW, "flow-1"))
            .unwrap();
        let db = AutomationDb::open_in(d.path()).unwrap();
        assert_eq!(db.user_version().unwrap(), 4);
        assert_eq!(db.audit_list(0, 10).unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn files_and_new_directory_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir();
        let sub = d.path().join("data");
        let db = AutomationDb::open_in(&sub).unwrap();
        db.audit_append(&entry(NOW, "flow-1")).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&sub), 0o700);
        let main = sub.join(FILE_NAME);
        assert_eq!(mode(&main), 0o600);
        for suffix in ["-wal", "-shm"] {
            let mut p = main.as_os_str().to_owned();
            p.push(suffix);
            let p = PathBuf::from(p);
            if p.exists() {
                assert_eq!(mode(&p) & 0o077, 0, "{suffix} is not owner-only");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn group_readable_file_and_symlink_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir();
        let p = db_path(&d);
        drop(AutomationDb::open(&p).unwrap());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(matches!(
            AutomationDb::open(&p),
            Err(StoreError::UnsafeFile(_))
        ));
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = d.path().join("link.db");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(matches!(
            AutomationDb::open(&link),
            Err(StoreError::UnsafeFile(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn directory_writable_by_others_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(matches!(
            AutomationDb::open_in(d.path()),
            Err(StoreError::UnsafeFile(_))
        ));
    }

    #[test]
    fn newer_schema_is_refused_without_changes() {
        let d = dir();
        let p = db_path(&d);
        drop(AutomationDb::open(&p).unwrap());
        raw(&p).pragma_update(None, "user_version", 5).unwrap();
        let before = all_bytes(&p);
        match AutomationDb::open(&p) {
            Err(StoreError::NewerSchema {
                found: 5,
                supported: 4,
            }) => {}
            other => panic!("expected NewerSchema, got {other:?}"),
        }
        assert_eq!(before, all_bytes(&p));
    }

    #[test]
    fn foreign_database_is_not_adopted() {
        let d = dir();
        let p = db_path(&d);
        raw(&p).execute_batch("CREATE TABLE other (x);").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(matches!(
            AutomationDb::open(&p),
            Err(StoreError::ForeignFile)
        ));
        assert_eq!(tables(&p), vec!["other".to_string()]);
    }

    #[test]
    fn forward_migration_runs_once_and_failed_migration_rolls_back() {
        let d = dir();
        let p = db_path(&d);
        drop(AutomationDb::open(&p).unwrap());
        let v5 = [
            MIGRATIONS[0],
            MIGRATIONS[1],
            MIGRATIONS[2],
            MIGRATIONS[3],
            "CREATE TABLE later (x INTEGER);",
        ];
        drop(AutomationDb::open_with(&p, &v5).unwrap());
        assert!(tables(&p).contains(&"later".to_string()));
        assert_eq!(
            raw(&p)
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            5
        );
        // A build that knows only version 4 now refuses the file.
        assert!(matches!(
            AutomationDb::open(&p),
            Err(StoreError::NewerSchema { .. })
        ));

        let d2 = dir();
        let p2 = db_path(&d2);
        drop(AutomationDb::open(&p2).unwrap());
        let bad = [
            MIGRATIONS[0],
            MIGRATIONS[1],
            MIGRATIONS[2],
            MIGRATIONS[3],
            "CREATE TABLE half (x INTEGER); THIS IS NOT SQL;",
        ];
        assert!(AutomationDb::open_with(&p2, &bad).is_err());
        assert!(!tables(&p2).contains(&"half".to_string()));
        assert_eq!(AutomationDb::open(&p2).unwrap().user_version().unwrap(), 4);
    }

    #[test]
    fn database_size_is_bounded() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let max: i64 = db
            .lock()
            .query_row("PRAGMA max_page_count", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max, i64::from(MAX_PAGES));
    }

    #[test]
    fn error_text_holds_no_values() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let canary = "CANARY secret/9917?x=1";
        let e = db
            .idempotency_begin("flow.put", canary, &fp("x"), NOW)
            .unwrap_err();
        assert!(!format!("{e} {e:?}").contains(canary));
    }
}

mod idem {
    use super::*;

    #[test]
    fn first_use_then_in_progress_then_replay() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("params-a");
        assert_eq!(
            db.idempotency_begin("batch.start", KEY, &f, NOW).unwrap(),
            Begin::Started
        );
        assert_eq!(
            db.idempotency_begin("batch.start", KEY, &f, NOW + 1)
                .unwrap(),
            Begin::InProgress
        );
        db.idempotency_complete("batch.start", KEY, &f, r#"{"batch_id":"b1"}"#)
            .unwrap();
        assert_eq!(
            db.idempotency_begin("batch.start", KEY, &f, NOW + 2)
                .unwrap(),
            Begin::Replay(r#"{"batch_id":"b1"}"#.into())
        );
    }

    #[test]
    fn different_fingerprint_is_a_mismatch_in_every_state() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let (a, b) = (fp("a"), fp("b"));
        db.idempotency_begin("batch.start", KEY, &a, NOW).unwrap();
        assert_eq!(
            db.idempotency_begin("batch.start", KEY, &b, NOW).unwrap(),
            Begin::Mismatch
        );
        db.idempotency_complete("batch.start", KEY, &a, "{}")
            .unwrap();
        assert_eq!(
            db.idempotency_begin("batch.start", KEY, &b, NOW).unwrap(),
            Begin::Mismatch
        );
    }

    #[test]
    fn key_is_scoped_to_the_method() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        assert_eq!(
            db.idempotency_begin("batch.start", KEY, &f, NOW).unwrap(),
            Begin::Started
        );
        assert_eq!(
            db.idempotency_begin("flow.run", KEY, &f, NOW).unwrap(),
            Begin::Started
        );
    }

    #[test]
    fn key_expires_after_24_hours() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
        db.idempotency_complete("m.x", KEY, &f, "{}").unwrap();
        let before = NOW + IDEMPOTENCY_TTL_SECS - 1;
        assert!(matches!(
            db.idempotency_begin("m.x", KEY, &f, before).unwrap(),
            Begin::Replay(_)
        ));
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &fp("other"), NOW + IDEMPOTENCY_TTL_SECS)
                .unwrap(),
            Begin::Started
        );
    }

    #[test]
    fn abandon_frees_the_key_and_never_a_finished_one() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
        db.idempotency_abandon("m.x", KEY, &f).unwrap();
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &f, NOW).unwrap(),
            Begin::Started
        );
        db.idempotency_complete("m.x", KEY, &f, "{}").unwrap();
        assert!(matches!(
            db.idempotency_abandon("m.x", KEY, &f),
            Err(StoreError::NotInProgress)
        ));
        assert!(matches!(
            db.idempotency_complete("m.x", KEY, &f, "{}"),
            Err(StoreError::NotInProgress)
        ));
    }

    #[test]
    fn complete_with_wrong_fingerprint_changes_nothing() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        db.idempotency_begin("m.x", KEY, &fp("a"), NOW).unwrap();
        assert!(db.idempotency_complete("m.x", KEY, &fp("b"), "{}").is_err());
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &fp("a"), NOW).unwrap(),
            Begin::InProgress
        );
    }

    #[test]
    fn inputs_are_validated_and_results_capped() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        for bad in [
            "short",
            "has space in the key....",
            "slash/in/the/key/xxxx",
            &"k".repeat(129),
        ] {
            assert!(matches!(
                db.idempotency_begin("m.x", bad, &f, NOW),
                Err(StoreError::Invalid(_))
            ));
        }
        assert!(
            db.idempotency_begin("m.x", KEY, "NOT-A-DIGEST", NOW)
                .is_err()
        );
        db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
        let big = "x".repeat(MAX_RESULT_BYTES + 1);
        assert!(matches!(
            db.idempotency_complete("m.x", KEY, &f, &big),
            Err(StoreError::Invalid(_))
        ));
        let ok = "x".repeat(MAX_RESULT_BYTES);
        db.idempotency_complete("m.x", KEY, &f, &ok).unwrap();
    }

    #[test]
    fn row_count_is_bounded() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        db.transaction(|tx| {
            for i in 0..MAX_IDEMPOTENCY_ROWS {
                let key = format!("key-{i:016}");
                assert_eq!(tx.idempotency_begin("m.x", &key, &f, NOW)?, Begin::Started);
            }
            Ok(())
        })
        .unwrap();
        assert!(matches!(
            db.idempotency_begin("m.x", "one-key-too-many-0", &f, NOW),
            Err(StoreError::Full)
        ));
        // In-progress keys never expire by time, so time alone makes no room.
        assert!(matches!(
            db.idempotency_begin("m.x", "one-key-too-many-0", &f, NOW + 30 * DAY),
            Err(StoreError::Full)
        ));
        // Releasing them (daemon start) does.
        assert_eq!(
            db.idempotency_release_in_progress().unwrap(),
            MAX_IDEMPOTENCY_ROWS as usize
        );
        assert_eq!(
            db.idempotency_begin("m.x", "one-key-too-many-0", &f, NOW)
                .unwrap(),
            Begin::Started
        );
    }

    #[test]
    fn reopen_after_dropped_handle_keeps_finished_and_in_progress_keys() {
        let d = dir();
        let f = fp("a");
        {
            let db = AutomationDb::open_in(d.path()).unwrap();
            // Finished request.
            db.idempotency_begin("m.x", "finished-key-000001", &f, NOW)
                .unwrap();
            db.idempotency_complete("m.x", "finished-key-000001", &f, r#"{"id":"r1"}"#)
                .unwrap();
            // Request in flight when the process dies: no complete, no abandon.
            db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
            // The handle is dropped without any shutdown step.
        }
        let db = AutomationDb::open_in(d.path()).unwrap();
        assert_eq!(
            db.idempotency_begin("m.x", "finished-key-000001", &f, NOW + 5)
                .unwrap(),
            Begin::Replay(r#"{"id":"r1"}"#.into())
        );
        // Not terminal: a retry is told to wait, never given a made-up result.
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &f, NOW + 5).unwrap(),
            Begin::InProgress
        );
        // Daemon start releases it; finished keys stay.
        assert_eq!(db.idempotency_release_in_progress().unwrap(), 1);
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &f, NOW + 6).unwrap(),
            Begin::Started
        );
        assert!(matches!(
            db.idempotency_begin("m.x", "finished-key-000001", &f, NOW + 6)
                .unwrap(),
            Begin::Replay(_)
        ));
    }

    /// Child half of `killed_process_leaves_a_consistent_file`: does its work,
    /// then dies without any shutdown (abort), so nothing is flushed or closed
    /// by the program. Does nothing unless the parent sets the directory.
    #[test]
    #[ignore = "run only as a child of killed_process_leaves_a_consistent_file"]
    fn child_begin_then_abort() {
        let Ok(dir) = std::env::var("AUTOMATION_DB_CHILD_DIR") else {
            return;
        };
        let db = AutomationDb::open_in(Path::new(&dir)).unwrap();
        let f = fp("a");
        db.idempotency_begin("m.x", "finished-key-000001", &f, NOW)
            .unwrap();
        db.idempotency_complete("m.x", "finished-key-000001", &f, r#"{"id":"r1"}"#)
            .unwrap();
        db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
        db.audit_append(&entry(NOW, "flow-1")).unwrap();
        std::process::abort();
    }

    #[cfg(unix)]
    #[test]
    fn killed_process_leaves_a_consistent_file() {
        use std::os::unix::process::ExitStatusExt;
        let d = dir();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "automation::store::tests::idem::child_begin_then_abort",
                "--ignored",
                "--test-threads=1",
            ])
            .env("AUTOMATION_DB_CHILD_DIR", d.path())
            .status()
            .unwrap();
        assert_eq!(
            status.signal(),
            Some(6),
            "the child did not abort: {status:?}"
        );
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        assert_eq!(
            db.idempotency_begin("m.x", "finished-key-000001", &f, NOW + 5)
                .unwrap(),
            Begin::Replay(r#"{"id":"r1"}"#.into())
        );
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &f, NOW + 5).unwrap(),
            Begin::InProgress
        );
        assert_eq!(db.audit_verify().unwrap(), 1);
        assert_eq!(db.idempotency_release_in_progress().unwrap(), 1);
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &f, NOW + 6).unwrap(),
            Begin::Started
        );
    }

    #[test]
    fn in_progress_key_is_not_reclaimed_by_time() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
        // A request that runs for days, or a clock that jumped forward.
        for later in [NOW + IDEMPOTENCY_TTL_SECS, NOW + 30 * DAY] {
            assert_eq!(
                db.idempotency_begin("m.x", KEY, &f, later).unwrap(),
                Begin::InProgress
            );
            assert_eq!(
                db.idempotency_begin("m.x", KEY, &fp("b"), later).unwrap(),
                Begin::Mismatch
            );
            assert_eq!(db.idempotency_purge_expired(later).unwrap(), 0);
        }
        // It still completes, and then expires like any finished key.
        db.idempotency_complete("m.x", KEY, &f, "{}").unwrap();
        assert_eq!(
            db.idempotency_begin("m.x", KEY, &f, NOW + 30 * DAY)
                .unwrap(),
            Begin::Started
        );
    }

    #[test]
    fn times_outside_1970_to_2100_are_rejected() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        for t in [-1, 4_102_444_801, i64::MAX, i64::MIN] {
            assert!(matches!(
                db.idempotency_begin("m.x", KEY, &fp("a"), t),
                Err(StoreError::Invalid(_))
            ));
            assert!(matches!(
                db.audit_append(&entry(t, "flow-1")),
                Err(StoreError::Invalid(_))
            ));
        }
    }

    #[test]
    fn effect_result_and_audit_commit_or_roll_back_together() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        let f = fp("a");
        db.idempotency_begin("flow.set_enabled", KEY, &f, NOW)
            .unwrap();
        let failed: Result<()> = db.transaction(|tx| {
            tx.audit_append(&entry(NOW, "flow-1"))?;
            tx.idempotency_complete("flow.set_enabled", KEY, &f, "{}")?;
            Err(StoreError::Busy)
        });
        assert!(failed.unwrap_err().is_transient());
        assert!(db.audit_list(0, 10).unwrap().is_empty());
        assert_eq!(
            db.idempotency_begin("flow.set_enabled", KEY, &f, NOW)
                .unwrap(),
            Begin::InProgress
        );
        db.transaction(|tx| {
            tx.audit_append(&entry(NOW, "flow-1"))?;
            tx.idempotency_complete("flow.set_enabled", KEY, &f, "{}")
        })
        .unwrap();
        assert_eq!(db.audit_list(0, 10).unwrap().len(), 1);
        assert!(matches!(
            db.idempotency_begin("flow.set_enabled", KEY, &f, NOW)
                .unwrap(),
            Begin::Replay(_)
        ));
    }

    #[test]
    fn canary_scan_has_a_positive_control_and_purge_removes_results() {
        let d = dir();
        let p = db_path(&d);
        let db = AutomationDb::open_in(d.path()).unwrap();
        // The parameters never reach the store: only their digest does.
        let params_canary = "BUYER-CANARY-ann@example.test";
        let f = fp(params_canary);
        db.idempotency_begin("m.x", KEY, &f, NOW).unwrap();
        // Positive control: this marker is stored as the result, so the scan
        // must find it. A scanner that cannot find it proves nothing.
        let result_canary = "RESULT-CANARY-77aa";
        db.idempotency_complete("m.x", KEY, &f, &format!(r#"{{"id":"{result_canary}"}}"#))
            .unwrap();
        let bytes = all_bytes(&p);
        assert!(
            contains(&bytes, result_canary.as_bytes()),
            "scanner is blind"
        );
        assert!(!contains(&bytes, params_canary.as_bytes()));
        assert!(!contains(&bytes, b"ann@example.test"));

        assert_eq!(
            db.idempotency_purge_expired(NOW + IDEMPOTENCY_TTL_SECS)
                .unwrap(),
            1
        );
        assert!(!contains(&all_bytes(&p), result_canary.as_bytes()));
    }
}

mod audit {
    use super::*;

    #[test]
    fn rows_are_listed_in_order_and_chain_verifies() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        assert_eq!(db.audit_verify().unwrap(), 0);
        for i in 0..5 {
            assert_eq!(db.audit_append(&entry(NOW + i, "flow-1")).unwrap(), i + 1);
        }
        let rows = db.audit_list(2, 10).unwrap();
        assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [3, 4, 5]);
        assert_eq!(rows[0].method, "flow.set_enabled");
        assert_eq!(db.audit_verify().unwrap(), 5);
        assert_eq!(db.audit_list(0, 1_000_000).unwrap().len(), 5);
    }

    #[test]
    fn free_text_paths_queries_and_bodies_are_rejected() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        for bad in [
            "/home/user/orders.csv",
            "path?token=abc",
            "a b",
            "{\"k\":1}",
            "x\n",
            "ünï",
            &"t".repeat(129),
        ] {
            assert!(
                matches!(
                    db.audit_append(&entry(NOW, bad)),
                    Err(StoreError::Invalid(_))
                ),
                "accepted {bad:?}"
            );
        }
        let mut e = entry(NOW, "ok-target");
        e.actor = "";
        assert!(db.audit_append(&e).is_err());
        e = entry(NOW, "");
        db.audit_append(&e).unwrap();
        assert_eq!(db.audit_list(0, 10).unwrap().len(), 1);
    }

    #[test]
    fn canary_scan_positive_control_and_no_payload() {
        let d = dir();
        let p = db_path(&d);
        let db = AutomationDb::open_in(d.path()).unwrap();
        let marker = "TARGET-CANARY-5521";
        db.audit_append(&entry(NOW, marker)).unwrap();
        assert!(
            contains(&all_bytes(&p), marker.as_bytes()),
            "scanner is blind"
        );
        // A hostile request marker cannot be written at all.
        let hostile = "/hook/PATHTOKEN-CANARY-31?sig=BODY-CANARY";
        assert!(db.audit_append(&entry(NOW, hostile)).is_err());
        let bytes = all_bytes(&p);
        assert!(!contains(&bytes, b"PATHTOKEN-CANARY"));
        assert!(!contains(&bytes, b"BODY-CANARY"));
    }

    #[test]
    fn update_and_unpruned_delete_are_blocked() {
        let d = dir();
        let p = db_path(&d);
        let db = AutomationDb::open_in(d.path()).unwrap();
        db.audit_append(&entry(NOW, "flow-1")).unwrap();
        let c = raw(&p);
        assert!(c.execute("UPDATE audit_log SET result = 'x'", []).is_err());
        assert!(c.execute("DELETE FROM audit_log", []).is_err());
        assert_eq!(db.audit_verify().unwrap(), 1);
    }

    /// Defeat the triggers to model a writer with file access, then check the
    /// chain notices.
    fn tamper(p: &Path, sql: &str) {
        let c = raw(p);
        c.execute_batch(
            "DROP TRIGGER audit_log_no_update; DROP TRIGGER audit_log_delete_only_pruned;",
        )
        .unwrap();
        c.execute_batch(sql).unwrap();
    }

    fn seeded() -> (tempfile::TempDir, AutomationDb) {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        for i in 0..6 {
            db.audit_append(&entry(NOW + i, &format!("flow-{i}")))
                .unwrap();
        }
        (d, db)
    }

    #[test]
    fn edit_is_detected() {
        let (d, db) = seeded();
        tamper(
            &db_path(&d),
            "UPDATE audit_log SET result = 'forged' WHERE seq = 3;",
        );
        assert!(matches!(
            db.audit_verify(),
            Err(StoreError::AuditChainBroken(3))
        ));
    }

    #[test]
    fn removal_from_the_middle_is_detected() {
        let (d, db) = seeded();
        tamper(&db_path(&d), "DELETE FROM audit_log WHERE seq = 3;");
        assert!(matches!(
            db.audit_verify(),
            Err(StoreError::AuditChainBroken(3))
        ));
    }

    #[test]
    fn reorder_is_detected() {
        let (d, db) = seeded();
        tamper(
            &db_path(&d),
            "UPDATE audit_log SET seq = 99 WHERE seq = 2; \
             UPDATE audit_log SET seq = 2 WHERE seq = 3; \
             UPDATE audit_log SET seq = 3 WHERE seq = 99;",
        );
        assert!(db.audit_verify().is_err());
    }

    #[test]
    fn truncation_from_the_end_is_detected_and_append_refuses() {
        let (d, db) = seeded();
        tamper(&db_path(&d), "DELETE FROM audit_log WHERE seq > 4;");
        assert!(matches!(
            db.audit_verify(),
            Err(StoreError::AuditChainBroken(5))
        ));
        assert!(db.audit_append(&entry(NOW, "flow-x")).is_err());
    }

    #[test]
    fn prune_keeps_the_chain_verifiable_and_extendable_across_reopen() {
        let d = dir();
        {
            let db = AutomationDb::open_in(d.path()).unwrap();
            for i in 0..6 {
                db.audit_append(&entry(NOW + i * DAY, &format!("flow-{i}")))
                    .unwrap();
            }
            // Rows at day 0, 1 and 2 are older than the cutoff (day 2.5).
            let n = db.audit_prune(NOW + 3 * DAY + DAY / 2, DAY).unwrap();
            assert_eq!(n, 3);
            assert_eq!(db.audit_verify().unwrap(), 3);
        }
        let db = AutomationDb::open_in(d.path()).unwrap();
        assert_eq!(db.audit_append(&entry(NOW + 7 * DAY, "flow-9")).unwrap(), 7);
        assert_eq!(db.audit_verify().unwrap(), 4);
        assert_eq!(db.audit_list(0, 10).unwrap()[0].seq, 4);
        // Age never removes the newest row, so the chain always has its tip.
        db.audit_prune(NOW + 100 * DAY, DAY).unwrap();
        assert_eq!(db.audit_verify().unwrap(), 1);
        assert_eq!(
            db.audit_append(&entry(NOW + 101 * DAY, "flow-10")).unwrap(),
            8
        );
        assert_eq!(db.audit_verify().unwrap(), 2);
        // Retention below the floor is refused.
        assert!(matches!(
            db.audit_prune(NOW + 200 * DAY, 100),
            Err(StoreError::Invalid(_))
        ));
    }

    #[test]
    fn prune_removes_old_rows_from_the_file() {
        let d = dir();
        let p = db_path(&d);
        let db = AutomationDb::open_in(d.path()).unwrap();
        let marker = "OLDROW-CANARY-4410";
        db.audit_append(&entry(NOW, marker)).unwrap();
        db.audit_append(&entry(NOW + 2 * DAY, "flow-new")).unwrap();
        assert!(
            contains(&all_bytes(&p), marker.as_bytes()),
            "scanner is blind"
        );
        db.audit_prune(NOW + 2 * DAY, DAY).unwrap();
        assert!(!contains(&all_bytes(&p), marker.as_bytes()));
    }

    #[test]
    fn a_clock_moving_backwards_cannot_punch_a_hole() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        db.audit_append(&entry(NOW, "a-1")).unwrap();
        db.audit_append(&entry(NOW + 5 * DAY, "a-2")).unwrap();
        db.audit_append(&entry(NOW, "a-3")).unwrap(); // clock stepped back
        db.audit_prune(NOW + 5 * DAY + 50, DAY).unwrap();
        // Only the leading run (row 1) is old enough to go.
        assert_eq!(db.audit_verify().unwrap(), 2);
        assert_eq!(db.audit_list(0, 10).unwrap()[0].seq, 2);
    }

    #[test]
    fn checkpoint_bypass_cannot_erase_rows() {
        let (d, db) = seeded();
        let c = raw(&db_path(&d));
        // The one-statement bypass: move the checkpoint, then delete the prefix.
        let hash: Vec<u8> = c
            .query_row("SELECT hash FROM audit_log WHERE seq = 4", [], |r| r.get(0))
            .unwrap();
        let move_checkpoint = c.execute(
            "UPDATE audit_meta SET pruned_through = 4, pruned_hash = ?1",
            [&hash],
        );
        let delete_prefix = c.execute("DELETE FROM audit_log WHERE seq <= 4", []);
        assert!(
            move_checkpoint.is_err() && delete_prefix.is_err(),
            "rows were erased without a trace"
        );
        assert_eq!(db.audit_verify().unwrap(), 6);
        // Other writes to the checkpoint are refused as well.
        assert!(c.execute("DELETE FROM audit_meta", []).is_err());
        assert!(
            c.execute("INSERT INTO audit_meta VALUES (2, 1, zeroblob(32))", [])
                .is_err()
        );
        assert!(
            c.execute("UPDATE audit_meta SET pruned_through = 0", [])
                .is_err()
        );
        assert!(
            c.execute(
                "UPDATE audit_meta SET pruned_through = 3, pruned_hash = zeroblob(32)",
                []
            )
            .is_err()
        );
        assert_eq!(db.audit_verify().unwrap(), 6);
    }

    #[test]
    fn checkpoint_may_pass_rows_only_by_the_cap() {
        // The cap path of the guard: rows beyond MAX_AUDIT_ROWS may go even
        // when they are not a day old (append prunes them itself).
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        db.transaction(|tx| {
            for _ in 0..(MAX_AUDIT_ROWS + 1) {
                tx.audit_append(&entry(NOW, "flow-1"))?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(db.audit_verify().unwrap(), MAX_AUDIT_ROWS);
    }

    #[test]
    fn guard_constants_match_the_sql() {
        let sql = include_str!("v1.sql");
        assert!(sql.contains(&format!("- {MIN_AUDIT_RETENTION_SECS}")));
        assert!(sql.contains(&format!(">= {MAX_AUDIT_ROWS}")));
    }

    #[test]
    fn dropped_trigger_or_foreign_schema_is_refused_at_open() {
        let d = dir();
        let p = db_path(&d);
        drop(AutomationDb::open(&p).unwrap());
        raw(&p)
            .execute_batch("DROP TRIGGER audit_meta_guarded_update;")
            .unwrap();
        assert!(matches!(
            AutomationDb::open(&p),
            Err(StoreError::SchemaMismatch)
        ));

        // A foreign file that claims version 1 is not adopted either.
        let d2 = dir();
        let p2 = db_path(&d2);
        raw(&p2)
            .execute_batch("CREATE TABLE other (x); PRAGMA user_version = 1;")
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p2, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(matches!(
            AutomationDb::open(&p2),
            Err(StoreError::SchemaMismatch)
        ));
    }

    #[test]
    fn reads_do_not_take_the_write_lock() {
        let (d, db) = seeded();
        let c = raw(&db_path(&d));
        c.execute_batch("BEGIN IMMEDIATE").unwrap(); // another writer holds the lock
        assert_eq!(db.audit_list(0, 10).unwrap().len(), 6);
        assert_eq!(db.audit_verify().unwrap(), 6);
        c.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn row_count_is_bounded_on_append() {
        let d = dir();
        let db = AutomationDb::open_in(d.path()).unwrap();
        db.transaction(|tx| {
            for _ in 0..(MAX_AUDIT_ROWS + 5) {
                tx.audit_append(&entry(NOW, "flow-1"))?;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(db.audit_verify().unwrap(), MAX_AUDIT_ROWS);
        assert_eq!(db.audit_list(0, 1).unwrap()[0].seq, 6);
    }
}
