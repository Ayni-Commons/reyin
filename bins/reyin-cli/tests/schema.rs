//! Every `--json` output validates against `schemas/cli/*.schema.json`.
//!
//! The schemas are the machine-output contract named by the crate spec's
//! acceptance criteria. This suite also compiles each schema as a standard
//! JSON Schema and proves the schemas are not vacuous with negative controls.
#![allow(clippy::unwrap_used)]

mod common;
use common::*;

use std::process::Stdio;

use serde_json::{Value, json};

fn schema_files() -> Vec<String> {
    let directory = repo().join("schemas/cli");
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".schema.json"))
        .collect();
    names.sort();
    names
}

#[test]
fn every_schema_is_a_valid_json_schema_document() {
    let schemas = schema_files();
    assert_eq!(
        schemas.len(),
        48,
        "expected the full CLI schema set, found {schemas:?}"
    );
    for name in schemas {
        let schema = cli_schema(&name);
        jsonschema::meta::validate(&schema)
            .unwrap_or_else(|error| panic!("{name} is not a valid JSON Schema: {error}"));
        jsonschema::validator_for(&schema)
            .unwrap_or_else(|error| panic!("{name} cannot be compiled: {error}"));
    }
}

#[test]
fn command_json_validates_against_the_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let fixture = fixture.to_str().unwrap();

    // discover / setup list printers list
    let output = run(data_dir, &["--json", "discover"]);
    assert_exit(&output, 0);
    assert_schema("printer-list.schema.json", &json(&output));

    // add / forget: add reuses the setup-apply document, forget has its own.
    let output = run(
        data_dir,
        &[
            "--json",
            "add",
            "--transport",
            "tcp",
            "--address",
            "10.0.0.7:9100",
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&output, 0);
    assert_schema("setup-apply.schema.json", &json(&output));
    let id = json(&output)["printer"]["id"].as_str().unwrap().to_owned();
    let output = run(data_dir, &["--json", "forget", &id]);
    assert_exit(&output, 0);
    assert_schema("forget.schema.json", &json(&output));

    let output = run(data_dir, &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert_schema("setup-list.schema.json", &json(&output));

    // setup inspect: discovery with ranked candidates (the simulator device)
    let output = run(data_dir, &["--json", "setup", "inspect", "--timeout", "1s"]);
    assert_exit(&output, 0);
    assert_schema("setup-inspect.schema.json", &json(&output));

    // setup apply: explicit address + profile, in its own data dir so the
    // registered printer cannot change the other documents
    let applied = tempfile::tempdir().unwrap();
    let output = run(
        applied.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "sim",
            "--address",
            "sim:cli-sim:0",
            "--profile",
            "zebra-zd421-203",
        ],
    );
    assert_exit(&output, 0);
    assert_schema("setup-apply.schema.json", &json(&output));
    let output = run(applied.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert_schema("setup-list.schema.json", &json(&output));

    // status for one printer
    let output = run(data_dir, &["--json", "status", SIM_PRINTER]);
    assert_exit(&output, 0);
    assert_schema("status.schema.json", &json(&output));

    // print (a terminal job)
    let output = run(
        data_dir,
        &["--json", "print", fixture, "--media", "4x6", "--wait"],
    );
    assert_exit(&output, 0);
    assert_schema("print.schema.json", &json(&output));

    // print (a submitted job without --wait); the requested options are echoed
    let output = run(data_dir, &["--json", "print", fixture, "--media", "4x6"]);
    assert_exit(&output, 0);
    let submitted = json(&output);
    assert_eq!(submitted[0]["options"]["mediaSize"]["width"], 101_600);
    assert_schema("print.schema.json", &submitted);

    // jobs and job show
    let output = run(data_dir, &["--json", "jobs", "--all"]);
    assert_exit(&output, 0);
    let jobs = json(&output);
    assert_schema("job-list.schema.json", &jobs);
    let id = jobs[0]["id"].as_str().unwrap().to_string();
    let output = run(data_dir, &["--json", "job", "show", &id]);
    assert_exit(&output, 0);
    assert_schema("job.schema.json", &json(&output));

    // The submitted job (no --wait) keeps the printer busy, and the core refuses
    // device settings and calibration while a job is active: cancel it first.
    let output = run(data_dir, &["--json", "job", "cancel", &id]);
    assert_exit(&output, 0);

    // settings
    let output = run(
        data_dir,
        &[
            "--json",
            "settings",
            SIM_PRINTER,
            "--media",
            "4x6",
            "--darkness",
            "60",
            "--tracking",
            "gap",
        ],
    );
    assert_exit(&output, 0);
    assert_schema("settings.schema.json", &json(&output));

    // qr
    let output = run(
        data_dir,
        &[
            "--json",
            "qr",
            "url",
            "url=https://example.com/labels",
            "--check",
            "--out",
            work.path().join("qr.png").to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    assert_schema("qr.schema.json", &json(&output));

    // render
    let template = shipping_template(work.path(), data_dir);
    let csv = shipping_csv(work.path());
    let output = run(
        data_dir,
        &[
            "--json",
            "render",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--out",
            work.path().join("out.png").to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    assert_schema("render.schema.json", &json(&output));

    // calibrate / identify
    let output = run(data_dir, &["--json", "calibrate", SIM_PRINTER]);
    assert_exit(&output, 0);
    assert_schema("calibrate.schema.json", &json(&output));
    let output = run(data_dir, &["--json", "identify", SIM_PRINTER]);
    assert_exit(&output, 0);
    assert_schema("identify.schema.json", &json(&output));

    // profile list / show / validate / import
    let output = run(data_dir, &["--json", "profile", "list"]);
    assert_exit(&output, 0);
    assert_schema("profile-list.schema.json", &json(&output));

    let output = run(data_dir, &["--json", "profile", "show", "zebra-zd421-203"]);
    assert_exit(&output, 0);
    assert_schema("profile-show.schema.json", &json(&output));

    let output = run(
        data_dir,
        &[
            "--json",
            "profile",
            "show",
            "01JWP04MEDAT00000000000001",
            "--media",
        ],
    );
    assert_exit(&output, 0);
    assert_schema("profile-show.schema.json", &json(&output));

    let output = run(
        data_dir,
        &[
            "--json",
            "profile",
            "validate",
            repo_profiles().to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    assert_schema("profile-issues.schema.json", &json(&output));
    let bad_profile = work.path().join("bad-profile.toml");
    std::fs::write(&bad_profile, "not toml").unwrap();
    let output = run(
        data_dir,
        &[
            "--json",
            "profile",
            "validate",
            bad_profile.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 1);
    assert_schema("profile-issues.schema.json", &json(&output));

    let source = repo_profiles().join("devices/lab/zebra-zd421-203.toml");
    let text = std::fs::read_to_string(&source).unwrap();
    let file = work.path().join("schema-test-profile.toml");
    std::fs::write(
        &file,
        text.replace("id = \"zebra-zd421-203\"", "id = \"schema-test-profile\""),
    )
    .unwrap();
    let output = run(
        data_dir,
        &["--json", "profile", "import", file.to_str().unwrap()],
    );
    assert_exit(&output, 0);
    assert_schema("profile-import.schema.json", &json(&output));

    // profile export: stdout device object, stdout media array, and --out results
    let output = run(
        data_dir,
        &["--json", "profile", "export", "zebra-zd421-203"],
    );
    assert_exit(&output, 0);
    assert_schema("profile-show.schema.json", &json(&output));
    let output = run(
        data_dir,
        &[
            "--json",
            "profile",
            "export",
            "01JWP04MEDAT00000000000001",
            "--media",
        ],
    );
    assert_exit(&output, 0);
    assert_schema("profile-show.schema.json", &json(&output));
    let exported = work.path().join("exported-device.toml");
    let output = run(
        data_dir,
        &[
            "--json",
            "profile",
            "export",
            "zebra-zd421-203",
            "--out",
            exported.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    assert_schema("file-output.schema.json", &json(&output));
    // The --out device file is the importable TOML catalog format, not JSON;
    // profile_import_and_export_round_trip covers the round-trip.
    let text = std::fs::read_to_string(&exported).unwrap();
    assert!(text.contains("id = \"zebra-zd421-203\""), "{text}");

    // template list / show / new
    let output = run(data_dir, &["--json", "template", "list"]);
    assert_exit(&output, 0);
    assert_schema("template-list.schema.json", &json(&output));

    let output = run(
        data_dir,
        &["--json", "template", "show", "builtin:shipping-4x6"],
    );
    assert_exit(&output, 0);
    assert_schema("template-document.schema.json", &json(&output));

    let output = run(
        data_dir,
        &[
            "--json",
            "template",
            "new",
            "--from",
            "builtin:shipping-4x6",
        ],
    );
    assert_exit(&output, 0);
    assert_schema("template-document.schema.json", &json(&output));
    let created = work.path().join("created.rylabel");
    let output = run(
        data_dir,
        &[
            "--json",
            "template",
            "new",
            "--from",
            "builtin:shipping-4x6",
            "--out",
            created.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    assert_schema("file-output.schema.json", &json(&output));

    // job action (a paused job can be cancelled)
    let job_dir = tempfile::tempdir().unwrap();
    let job_template = shipping_template(work.path(), job_dir.path());
    let job_csv = shipping_csv(work.path());
    let paused = reyin()
        .arg("--sim-fault")
        .arg("paper-out-after-labels=1")
        .arg("--data-dir")
        .arg(job_dir.path())
        .args([
            "--json",
            "print",
            job_template.to_str().unwrap(),
            "--data",
            job_csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "10",
        ])
        .output()
        .unwrap();
    assert_exit(&paused, 4);
    let job_id = json(&paused)[0]["id"].as_str().unwrap().to_string();
    let output = run(job_dir.path(), &["--json", "job", "cancel", &job_id]);
    assert_exit(&output, 0);
    assert_schema("job-action.schema.json", &json(&output));

    // a --wait timeout (exit 10) still produces a valid print document
    let timeout_dir = tempfile::tempdir().unwrap();
    let timeout_template = shipping_template(work.path(), timeout_dir.path());
    let timeout_csv = shipping_csv(work.path());
    let output = reyin()
        .arg("--sim-fault")
        .arg("unplug-at-bytes=0")
        .arg("--data-dir")
        .arg(timeout_dir.path())
        .args([
            "--json",
            "print",
            timeout_template.to_str().unwrap(),
            "--data",
            timeout_csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "1s",
        ])
        .output()
        .unwrap();
    assert_exit(&output, 10);
    assert_schema("print.schema.json", &json(&output));

    // errors
    let output = run(data_dir, &["--json", "print", "/definitely/missing.png"]);
    assert_exit(&output, 1);
    assert_schema("error.schema.json", &json(&output));

    // serve --hub startup document
    let child = reyin()
        .args(["--json", "serve", "--hub", "--hub-root-key"])
        .arg("ab".repeat(32))
        .args(["--bind", "127.0.0.1:0", "--hub-bind", "127.0.0.1:0"])
        .arg("--data-dir")
        .arg(data_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let value = first_line_then_kill(child);
    assert_schema("serve.schema.json", &value);

    // sim startup document
    let mut child = reyin()
        .args(["--json", "sim", "--emulator", "zpl", "--listen"])
        .arg("127.0.0.1:0")
        .arg("--data-dir")
        .arg(data_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let value = first_line_of(&mut child);
    let _ = child.kill();
    let _ = child.wait();
    assert_schema("sim.schema.json", &value);
}

#[test]
fn schemas_reject_wrong_shapes() {
    // Every schema enforces its top-level type, so a boolean is rejected.
    for name in schema_files() {
        assert_schema_rejects(&name, &json!(true));
    }
    // Targeted negative controls.
    assert_schema_rejects(
        "error.schema.json",
        &json!({"error": {"code": 1, "kind": "CLI"}}),
    );
    assert_schema_rejects(
        "printer-list.schema.json",
        &json!({"printers": [{"id": 7, "name": "x", "profile": "p", "state": "idle", "needs_setup": false}]}),
    );
    assert_schema_rejects(
        "qr.schema.json",
        &json!({"format": "url", "module_dots": 3}),
    );
    assert_schema_rejects(
        "serve.schema.json",
        &json!({"ipp_addrs": [1], "hub_addrs": [], "workspace_id": null}),
    );
    assert_schema_rejects(
        "job.schema.json",
        &json!({
            "id": "j", "printer": "p", "state": "completed", "title": "t",
            "labels_total": 1, "labels_sent": "many", "labels_confirmed": 1
        }),
    );
    assert_schema_rejects(
        "profile-issues.schema.json",
        &json!({"ok": "yes", "issues": []}),
    );
    // A media catalog export must use the camelCase serde shape, also in the
    // one-element array form.
    assert_schema_rejects(
        "profile-show.schema.json",
        &json!([{"schema_version": 1, "id": "m", "name": "n", "size": {"width": 100}}]),
    );
    assert_schema_rejects(
        "profile-show.schema.json",
        &json!([{"schemaVersion": 1, "id": "m", "size": {"width": 100}}]),
    );
    assert_schema_rejects(
        "daemon.schema.json",
        &json!({"version": "1", "mode": "print-server"}),
    );
    assert_schema_rejects(
        "template-document.schema.json",
        &json!({"schema_version": 1, "id": "x", "name": "n"}),
    );
    assert_schema_rejects(
        "calibrate.schema.json",
        &json!({"printer": 7, "tear_offset_um": null}),
    );
    assert_schema_rejects(
        "identify.schema.json",
        &json!({"printer": "p", "identified": false}),
    );
    assert_schema_rejects(
        "setup-inspect.schema.json",
        &json!({"printers": [{"id": "p", "name": "n", "profile": "x", "state": "idle", "needs_setup": false, "transport": "usb", "address": "usb:1:2:3", "candidates": [{"profile": 7, "evidence": []}]}]}),
    );
    // catalog_match must carry its score.
    assert_schema_rejects(
        "setup-inspect.schema.json",
        &json!({"printers": [{"id": "p", "name": "n", "profile": "x", "state": "idle", "needs_setup": false, "transport": "usb", "address": "usb:1:2:3", "candidates": [{"profile": "z", "evidence": [{"kind": "catalog_match"}]}]}]}),
    );
    // identity uses the camelCase CandidateIdentity shape.
    assert_schema_rejects(
        "setup-inspect.schema.json",
        &json!({"printers": [{"id": "p", "name": "n", "profile": "x", "state": "idle", "needs_setup": false, "transport": "usb", "address": "usb:1:2:3", "candidates": [{"profile": "z", "identity": {"model_id": "m"}, "evidence": []}]}]}),
    );
    // setup list is not the bare printer shape: transport/address are required.
    assert_schema_rejects(
        "setup-list.schema.json",
        &json!({"printers": [{"id": "p", "name": "n", "profile": "x", "state": "idle", "needs_setup": false}]}),
    );
    assert_schema_rejects(
        "setup-apply.schema.json",
        &json!({"applied": false, "printer": {"id": "p", "name": "n", "profile": "x", "state": "idle", "needs_setup": false, "transport": "usb", "address": "usb:1:2:3"}}),
    );
    assert_schema_rejects(
        "job-action.schema.json",
        &json!({"id": "j", "action": "explode", "ok": true}),
    );
    assert_schema_rejects("file-output.schema.json", &json!({"out": ""}));
    // The print timeout fallback (no job snapshot at the deadline) is covered.
    assert_schema(
        "print.schema.json",
        &json!([{"id": "j", "state": "timeout", "job_continues": true, "options": {"copies": 2}}]),
    );
    assert_schema_rejects(
        "print.schema.json",
        &json!([{"id": "j", "state": "timeout"}]),
    );
    // The automation and hooks documents. A delivery row has metadata only, so a
    // body or a header member is refused; a count is not a value; types are enforced.
    assert_schema_rejects(
        "hooks-deliveries.schema.json",
        &json!({"deliveries": [{"delivery_id": "d", "topic": "t", "received_at": 1, "state": "pending",
                 "body_bytes": 1, "body_sha256": "ab", "body": "x"}], "next_cursor": null}),
    );
    assert_schema_rejects(
        "hooks-deliveries.schema.json",
        &json!({"deliveries": [{"delivery_id": "d", "topic": "t", "received_at": 1, "state": "exploded",
                 "body_bytes": 1, "body_sha256": "ab"}], "next_cursor": null}),
    );
    assert_schema_rejects(
        "hooks-check-secret.schema.json",
        &json!({"resolvable": true, "values": 1, "secret": "x"}),
    );
    assert_schema_rejects(
        "hooks-check-secret.schema.json",
        &json!({"resolvable": "yes", "values": 1}),
    );
    assert_schema_rejects("automation-change.schema.json", &json!({"paused": "no"}));
    assert_schema_rejects("automation-change.schema.json", &json!({}));
    assert_schema_rejects(
        "automation-status.schema.json",
        &json!({"paused": false, "quarantined": -1, "connections": 0, "listening": false, "queued_runs": 0}),
    );
    assert_schema_rejects("hooks-purge.schema.json", &json!({"purged": 1}));
    assert_schema_rejects(
        "hooks-connection-state.schema.json",
        &json!({"connection": "", "quarantined": true}),
    );
    assert_schema_rejects(
        "hooks-connection.schema.json",
        &json!({"connection": "shop", "preset": "shopify", "route": "r", "topics": [],
                "secret_present": {"k": "yes"}, "quarantined": false}),
    );
    assert_schema_rejects(
        "hooks-connections.schema.json",
        &json!({"connections": [{"connection": "shop", "preset": "shopify", "secret_present": true}],
                "next_cursor": null}),
    );
    assert_schema_rejects("hooks-poll.schema.json", &json!({"started": true}));
    assert_schema_rejects(
        "hooks-status.schema.json",
        &json!({"listener": {"state": "listening", "tls": "no", "allow_non_loopback": false},
                "connections": [], "open_connections": 0, "connections_refused": 0,
                "tls_handshake_failures": 0, "warnings": []}),
    );
    // The flow documents. A summary hash is 64 hex digits, an import is stored
    // disabled, a history row carries no payload member, and the run documents keep their types.
    assert_schema_rejects(
        "flow-import.schema.json",
        &json!({"flow_id": "f", "revision": 1, "enabled": true, "summary": {}, "summary_hash": "ab"}),
    );
    // An import is held (`state` is `imported_inactive`), and an approval says so.
    assert_schema_rejects(
        "flow-import.schema.json",
        &json!({"flow_id": "f", "revision": 1, "state": "active_revision", "enabled": false,
                "summary": {}, "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-import.schema.json",
        &json!({"flow_id": "f", "revision": 1, "enabled": false, "summary": {},
                "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-approve.schema.json",
        &json!({"flow_id": "f", "revision": 1, "state": "inactive", "enabled": false,
                "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-approve.schema.json",
        &json!({"flow_id": "f", "revision": 1, "state": "inactive", "enabled": false,
                "approved": false, "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-approve.schema.json",
        &json!({"flow_id": "f", "revision": 1, "state": "active", "enabled": false,
                "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-approve.schema.json",
        &json!({"flow_id": "f", "revision": 1, "state": "inactive", "enabled": true,
                "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-history.schema.json",
        &json!({"runs": [{"run_id": "r", "state": "failed", "trigger_kind": "event",
                "payload": {"customer": "x"}}], "next_cursor": null}),
    );
    assert_schema_rejects(
        "flow-history.schema.json",
        &json!({"runs": [{"run_id": "r", "state": "failed"}], "next_cursor": null}),
    );
    assert_schema_rejects(
        "flow-run.schema.json",
        &json!({"run_id": "r", "state": "queued"}),
    );
    assert_schema_rejects(
        "flow-run.schema.json",
        &json!({"run_id": "r", "state": "queued", "seq": "1"}),
    );
    assert_schema_rejects(
        "flow-status.schema.json",
        &json!({"changed": true, "seq": 1}),
    );
    assert_schema_rejects(
        "flow-status.schema.json",
        &json!({"state": "running", "steps": [{"step": "s", "state": "x"}], "batches": [], "seq": 1}),
    );
    assert_schema_rejects(
        "flow-delete.schema.json",
        &json!({"flow_id": "f", "deleted": false}),
    );
    assert_schema_rejects(
        "flow-enable.schema.json",
        &json!({"flow_id": "f", "enabled": "yes", "revision": 1}),
    );
    assert_schema_rejects(
        "flow-put.schema.json",
        &json!({"flow_id": "f", "revision": 1, "state": "stored"}),
    );
    assert_schema_rejects(
        "flow-validate.schema.json",
        &json!({"valid": "yes", "issues": [], "required_connections": [], "required_hosts": []}),
    );
    assert_schema_rejects("flow-export.schema.json", &json!({"flow": {}}));
    assert_schema_rejects(
        "flow-get.schema.json",
        &json!({"flow": {}, "revision": 1, "enabled": false,
        "state": "imported_inactive", "summary": {}, "summary_hash": "short"}),
    );
    // A stored flow names what was approved: the member is there (null when nothing was).
    assert_schema_rejects(
        "flow-get.schema.json",
        &json!({"flow": {}, "revision": 1, "enabled": false, "state": "active_revision",
                "approved": true, "summary": {}, "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-get.schema.json",
        &json!({"flow": {}, "revision": 1, "enabled": false, "state": "active_revision",
                "approved": true, "approval_hash": "short", "summary": {},
                "summary_hash": "ab".repeat(32)}),
    );
    assert_schema_rejects(
        "flow-list.schema.json",
        &json!({"flows": [{"flow_id": "f", "name": "n", "revision": 1, "enabled": false,
                "updated_at": 0, "triggers": [], "held": false, "body": "x"}], "next_cursor": null}),
    );
    let _: Option<Value> = None;
}
