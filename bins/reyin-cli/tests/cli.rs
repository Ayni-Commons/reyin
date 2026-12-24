//! CLI black-box tests against the simulator.
#![allow(clippy::unwrap_used)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;

#[test]
fn discover_returns_the_simulator_printer_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "discover"]);
    assert_exit(&output, 0);
    let value = json(&output);
    assert!(!value["printers"].as_array().unwrap().is_empty());
}

#[test]
fn add_and_forget_a_manual_tcp_printer() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "add",
            "--transport",
            "tcp",
            "--address",
            "10.0.0.5:9100",
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&output, 0);
    let added = json(&output);
    assert_schema("setup-apply.schema.json", &added);
    let id = added["printer"]["id"].as_str().unwrap().to_owned();
    assert!(!id.is_empty());
    let output = run(dir.path(), &["--json", "forget", &id]);
    assert_exit(&output, 0);
    assert_schema("forget.schema.json", &json(&output));
    assert_eq!(json(&output)["forgotten"], id);
}

#[test]
fn pdf_worker_mode_is_a_hidden_child_mode() {
    // The CLI spawns itself for untrusted PDFs; with no protocol input it must
    // exit cleanly rather than fall through to clap.
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_reyin"))
        .arg("--pdf-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pdf worker");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait pdf worker");
    assert!(
        output.status.success(),
        "worker stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// PDF input is off by default: without `--pdf-input` a PDF is refused with a
/// reason that names the switch, and nothing reaches the printer.
#[test]
fn print_pdf_is_refused_by_default_and_names_the_switch() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/raster_2pages_4x6in.pdf");
    // The CLI reads no environment switch for PDF input: only the flag counts.
    let output = run_with_env(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
        ],
        &[("REYIN_PDF_INPUT", Some("1"))],
    );
    assert_ne!(output.status.code(), Some(0));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("PDF input is off"), "{text}");
    assert!(text.contains("--pdf-input"), "{text}");
}

#[test]
fn print_pdf_uses_the_worker_backend() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/raster_2pages_4x6in.pdf");
    let output = run(
        dir.path(),
        &[
            "--json",
            "--pdf-input",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
        ],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output).as_array().unwrap().len(), 1);
}

#[test]
fn a_later_pdf_worker_flag_stays_a_normal_argument() {
    let dir = tempfile::tempdir().unwrap();
    // argv[1] is --json, so --pdf-worker in a later position must be parsed by
    // clap (and rejected as an unknown print option), never enter worker mode.
    let output = run(dir.path(), &["--json", "print", "--pdf-worker"]);
    assert_exit(&output, 1);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("missing file"));
}

#[test]
fn a_missing_pdf_worker_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/raster_2pages_4x6in.pdf");
    let output = run_with_env(
        dir.path(),
        &[
            "--json",
            "--pdf-input",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
        ],
        &[("REYIN_PDF_WORKER", Some("/nonexistent/reyin-pdf-worker"))],
    );
    // A failed PDF job exits 3 (job failed), with the typed EInternal in JSON.
    assert_exit(&output, 3);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("\"code\":10"),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn discover_filters_by_transport() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "discover", "--transport", "sim"]);
    assert_exit(&output, 0);
    assert!(!json(&output)["printers"].as_array().unwrap().is_empty());

    let output = run(dir.path(), &["--json", "discover", "--transport", "usb"]);
    assert_exit(&output, 1);
    assert_eq!(json(&output)["error"]["code"], 1);

    let output = run(dir.path(), &["--json", "discover", "--transport", "nope"]);
    assert_exit(&output, 1);
}

#[test]
fn status_prints_a_printer_in_json() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "status"]);
    assert_exit(&output, 0);
    let value = json(&output);
    assert!(!value["printers"].as_array().unwrap().is_empty());
}

#[test]
fn print_job_reaches_a_terminal_state() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    let jobs = value.as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["state"], "completed");
}

#[test]
fn print_data_reads_dot_decimals_and_refuses_a_comma_before_queueing() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = work.path().join("price.rylabel");
    assert_exit(
        &run(
            dir.path(),
            &[
                "template",
                "new",
                "--from",
                "builtin:product-price",
                "--out",
                template.to_str().unwrap(),
            ],
        ),
        0,
    );
    let print = |price: &str| {
        let csv = work.path().join("data.csv");
        std::fs::write(&csv, format!("product,price,sku\nTea,\"{price}\",T-1\n")).unwrap();
        run(
            dir.path(),
            &[
                "--json",
                "print",
                template.to_str().unwrap(),
                "--data",
                csv.to_str().unwrap(),
                "--media",
                "4x6",
                "--wait",
            ],
        )
    };
    let ok = print("1.50");
    assert_exit(&ok, 0);
    assert_eq!(json(&ok)[0]["state"], "completed");
    let refused = print("1,50");
    assert_exit(&refused, 1);
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        message.contains("price") && message.contains("1,50"),
        "{message}"
    );
    // Only the first print queued a job.
    let jobs = run(dir.path(), &["--json", "jobs", "--all"]);
    assert_eq!(json(&jobs).as_array().unwrap().len(), 1);
}

#[test]
fn print_hold_queues_the_job_held_and_job_release_prints_it() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--hold",
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    let jobs = value.as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["state"], "held");
    let id = jobs[0]["id"].as_str().unwrap().to_string();

    // A held job cannot reach a terminal state; the CLI rejects --hold --wait.
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--hold",
            "--wait",
        ],
    );
    assert_exit(&output, 1);

    // The held job is listable and can be released to print.
    let output = run(dir.path(), &["--json", "job", "show", &id]);
    assert_exit(&output, 0);
    assert_eq!(json(&output)["state"], "held");
    let output = run(dir.path(), &["--json", "job", "release", &id]);
    assert_exit(&output, 0);
}

#[test]
fn print_applies_copies_speed_label_mode_dither_and_scaling() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--copies",
            "2",
            "--speed",
            "4",
            "--darkness",
            "70",
            "--label-mode",
            "tear-off",
            "--dither",
            "threshold:128",
            "--scaling",
            "fit",
            "--wait",
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    assert_eq!(value[0]["state"], "completed");
    assert_eq!(value[0]["labels_total"], 2);
    // The result echoes the requested options, so the flags are observable.
    let options = &value[0]["options"];
    assert_eq!(options["copies"], 2);
    assert_eq!(options["speedIpsX10"], 40);
    assert_eq!(options["darknessPct"], 70);
    assert_eq!(options["labelMode"], "tear-off");
    assert_eq!(options["dither"]["threshold"]["level"], 128);
    assert_eq!(options["scaling"], "fit");
    assert_eq!(options["mediaSize"]["width"], 101_600);
    assert_eq!(options["mediaSize"]["length"], 152_400);
    assert!(options.get("roll").is_none(), "unset options are omitted");
}

#[test]
fn print_label_document_with_data_completes() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let template = shipping_template(work.path(), data_dir);
    let csv = shipping_csv(work.path());
    let output = run(
        data_dir,
        &[
            "--json",
            "print",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    assert_eq!(value[0]["state"], "completed");
    assert_eq!(value[0]["labels_total"], 2);
}

#[test]
fn print_paused_job_exits_four() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let template = shipping_template(work.path(), data_dir);
    let csv = shipping_csv(work.path());
    let output = reyin()
        .arg("--sim-fault")
        .arg("paper-out-after-labels=1")
        .arg("--data-dir")
        .arg(data_dir)
        .args([
            "--json",
            "print",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "10",
        ])
        .output()
        .unwrap();
    assert_exit(&output, 4);
    let value = json(&output);
    assert_eq!(value[0]["state"], "paused");
    assert_eq!(value[0]["pause_reason"]["kind"], "printer");
}

#[test]
fn print_wait_timeout_exits_ten() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let data_dir = dir.path();
    let template = shipping_template(work.path(), data_dir);
    let csv = shipping_csv(work.path());
    let output = reyin()
        .arg("--sim-fault")
        .arg("unplug-at-bytes=0")
        .arg("--data-dir")
        .arg(data_dir)
        .args([
            "--json",
            "print",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "2",
        ])
        .output()
        .unwrap();
    assert_exit(&output, 10);
    let value = json(&output);
    assert_eq!(value[0]["state"], "timeout");
    assert_eq!(value[0]["job_continues"], true);
}

#[test]
fn print_raw_commands_do_not_need_media() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let raw = work.path().join("raw.zpl");
    std::fs::write(&raw, b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ").unwrap();
    let output = run(
        dir.path(),
        &["--json", "print", raw.to_str().unwrap(), "--raw", "--wait"],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)[0]["state"], "completed");
}

#[test]
fn print_raw_commands_complete() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let raw = work.path().join("raw.zpl");
    std::fs::write(&raw, b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ").unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            raw.to_str().unwrap(),
            "--raw",
            "--media",
            "4x6",
            "--wait",
        ],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)[0]["state"], "completed");
}

/// `cli::raw_refusal_is_reported`: a raw file the driver's allow-list refuses fails with a
/// non-zero exit and a message that names the kind and byte offset, never a payload byte.
#[test]
fn raw_refusal_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let raw = work.path().join("raw.zpl");
    std::fs::write(&raw, b"^XA^FDsecret-sentinel^FS^PQ5^XZ").unwrap();
    let output = run(
        dir.path(),
        &["--json", "print", raw.to_str().unwrap(), "--raw", "--wait"],
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("raw payload refused"), "{text}");
    assert!(text.contains("at byte 24"), "{text}");
    assert!(!text.contains("secret-sentinel"), "{text}");
}

#[test]
fn print_rejects_raw_with_data() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let raw = work.path().join("raw.zpl");
    std::fs::write(&raw, b"^XA^XZ").unwrap();
    let csv = shipping_csv(work.path());
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            raw.to_str().unwrap(),
            "--raw",
            "--data",
            csv.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn print_invalid_dither_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--dither",
            "bogus",
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn print_zero_copies_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--copies",
            "0",
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn jobs_list_contains_the_recent_job() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let printed = run(
        dir.path(),
        &[
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
        ],
    );
    assert_exit(&printed, 0);
    let output = run(dir.path(), &["--json", "jobs", "--all"]);
    assert_exit(&output, 0);
    let value = json(&output);
    assert!(!value.as_array().unwrap().is_empty());
}

#[test]
fn missing_file_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["print", "/definitely/missing.png"]);
    assert_exit(&output, 1);
}

#[test]
fn unknown_job_id_exits_two() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["job", "show", "00000000000000000000000000"]);
    assert_exit(&output, 2);
}

#[test]
fn invalid_media_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &["print", fixture.to_str().unwrap(), "--media", "bogus"],
    );
    assert_exit(&output, 1);
}

#[test]
fn missing_second_file_submits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "print",
            fixture.to_str().unwrap(),
            "/definitely/missing.png",
            "--media",
            "4x6",
        ],
    );
    assert_exit(&output, 1);
    let jobs = run(dir.path(), &["--json", "jobs", "--all"]);
    assert_eq!(json(&jobs).as_array().unwrap().len(), 0);
}

#[test]
fn clap_usage_error_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["not-a-command"]);
    assert_exit(&output, 1);
}

#[test]
fn json_usage_errors_are_machine_readable() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "not-a-command"]);
    assert_exit(&output, 1);
    let value = json(&output);
    assert_eq!(value["error"]["code"], 1);
    assert!(value["error"]["message"].as_str().is_some());
}

#[test]
fn json_help_stays_human_readable() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "--help"]);
    assert_exit(&output, 0);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Usage: reyin"));
}

#[test]
fn discover_accepts_second_suffix_timeouts() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "discover",
            "--timeout",
            "2s",
            "--transport",
            "sim",
        ],
    );
    assert_exit(&output, 0);
    assert!(!json(&output)["printers"].as_array().unwrap().is_empty());
    let output = run(dir.path(), &["--json", "discover", "--timeout", "soon"]);
    assert_exit(&output, 1);
}

#[test]
fn json_errors_are_machine_readable() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "print", "/definitely/missing.png"]);
    assert_exit(&output, 1);
    let value = json(&output);
    assert!(value["error"]["message"].as_str().is_some());
    assert!(value["error"]["code"].is_number());
}

#[test]
fn serve_rejects_an_invalid_bind_as_usage() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["serve", "--bind", "not-an-address"]);
    assert_exit(&output, 1);
}

#[test]
fn serve_hub_requires_a_root_key() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "serve",
            "--hub",
            "--bind",
            "127.0.0.1:0",
            "--hub-bind",
            "127.0.0.1:0",
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn serve_hub_starts_and_reports_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let child = reyin()
        .args(["--json", "serve", "--hub", "--hub-root-key"])
        .arg("ab".repeat(32))
        .args(["--bind", "127.0.0.1:0", "--hub-bind", "127.0.0.1:0"])
        .arg("--data-dir")
        .arg(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let value = first_line_then_kill(child);
    assert_eq!(value["ipp_addrs"].as_array().unwrap().len(), 1);
    assert_eq!(value["hub_addrs"].as_array().unwrap().len(), 1);
    assert!(value["workspace_id"].as_str().is_some());
}

#[test]
fn image_print_without_media_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(dir.path(), &["print", fixture.to_str().unwrap()]);
    assert_exit(&output, 1);
}

#[test]
fn calibrate_and_identify_succeed() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "calibrate", SIM_PRINTER]);
    assert_exit(&output, 0);
    assert_eq!(json(&output)["printer"], SIM_PRINTER);

    let output = run(dir.path(), &["--json", "identify", SIM_PRINTER]);
    assert_exit(&output, 0);
    assert_eq!(json(&output)["identified"], true);
}

#[test]
fn a_paused_job_can_be_cancelled_and_shown() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = shipping_template(work.path(), dir.path());
    let csv = shipping_csv(work.path());
    let paused = reyin()
        .arg("--sim-fault")
        .arg("paper-out-after-labels=1")
        .arg("--data-dir")
        .arg(dir.path())
        .args([
            "--json",
            "print",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "10",
        ])
        .output()
        .unwrap();
    assert_exit(&paused, 4);
    let id = json(&paused)[0]["id"].as_str().unwrap().to_string();

    let shown = run(dir.path(), &["--json", "job", "show", &id]);
    assert_exit(&shown, 0);
    assert_eq!(json(&shown)["state"], "paused");
    assert_eq!(json(&shown)["pause_reason"]["kind"], "printer");

    let cancelled = run(dir.path(), &["--json", "job", "cancel", &id]);
    assert_exit(&cancelled, 0);
    assert_eq!(json(&cancelled)["action"], "cancel");

    let shown = run(dir.path(), &["--json", "job", "show", &id]);
    assert_exit(&shown, 0);
    assert_eq!(json(&shown)["state"], "canceled");
}

#[test]
fn settings_applies_tracking_darkness_and_speed() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "settings",
            SIM_PRINTER,
            "--tracking",
            "gap",
            "--darkness",
            "70",
            "--speed",
            "4",
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    assert_eq!(value["applied"]["media_tracking"], "gap");
    assert_eq!(value["applied"]["darkness_pct"], 70);
    assert_eq!(value["applied"]["speed_ips_x10"], 40);
    assert!(value["applied"]["media"]["width_um"].as_i64().unwrap() > 0);
}

#[test]
fn settings_records_an_explicit_media_profile() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "settings",
            SIM_PRINTER,
            "--media",
            "01JWP04MEDAT00000000000001",
            "--tracking",
            "mark",
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    assert_eq!(value["applied"]["media_tracking"], "mark");
    assert_eq!(value["applied"]["media"]["width_um"], 101_600);
}

#[test]
fn settings_unknown_printer_exits_two() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &["settings", "no-such-printer", "--darkness", "5"],
    );
    assert_exit(&output, 2);
}

#[test]
fn render_writes_one_png_per_record_with_data() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = shipping_template(work.path(), dir.path());
    let csv = shipping_csv(work.path());
    let out = work.path().join("out.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "render",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--dpi",
            "203",
            "--width",
            "4in",
            "--length",
            "6in",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    let pages = value["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    let first = std::fs::read(&out).unwrap();
    let (width, height) = png_size(&first);
    assert_eq!((width, height), (812, 1218));
    // The preview is an 8-bit RGB PNG of the 1-bit print raster (not a 1-bit file).
    assert_eq!(first[24], 8, "bit depth");
    assert_eq!(first[25], 2, "colour type RGB");
    let second = work.path().join("out-0002.png");
    assert!(is_png(&std::fs::read(&second).unwrap()));
}

#[test]
fn print_without_the_data_a_template_needs_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = work.path().join("tag.rylabel");
    assert_exit(
        &run(
            dir.path(),
            &[
                "template",
                "new",
                "--from",
                "builtin:asset-tag",
                "--out",
                template.to_str().unwrap(),
            ],
        ),
        0,
    );
    let output = run(dir.path(), &["print", "--wait", template.to_str().unwrap()]);
    assert_exit(&output, 1);
    let text = stderr(&output);
    assert!(text.contains("tag.rylabel"), "stderr: {text}");
    assert!(text.contains("asset_id"), "stderr: {text}");
    assert!(
        output.stdout.is_empty(),
        "no blank result line: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn render_reads_dot_decimals_for_number_variables_and_names_a_refused_value() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = work.path().join("price.rylabel");
    assert_exit(
        &run(
            dir.path(),
            &[
                "template",
                "new",
                "--from",
                "builtin:product-price",
                "--out",
                template.to_str().unwrap(),
            ],
        ),
        0,
    );
    let render = |price: &str, name: &str| {
        let csv = work.path().join(format!("{name}.csv"));
        std::fs::write(&csv, format!("product,price,sku\nTea,\"{price}\",T-1\n")).unwrap();
        let out = work.path().join(format!("{name}.png"));
        run(
            dir.path(),
            &[
                "render",
                template.to_str().unwrap(),
                "--data",
                csv.to_str().unwrap(),
                "--dpi",
                "203",
                "--out",
                out.to_str().unwrap(),
            ],
        )
    };
    for (index, price) in ["1.50", "-2", "1e3"].into_iter().enumerate() {
        assert_exit(&render(price, &format!("ok{index}")), 0);
    }
    let refused = render("1,50", "comma");
    assert_exit(&refused, 1);
    let message = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(
        message.contains("price") && message.contains("1,50") && message.contains("1.50"),
        "{message}"
    );
}

#[test]
fn render_now_pins_the_date() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = work.path().join("food.rylabel");
    assert_exit(
        &run(
            dir.path(),
            &[
                "template",
                "new",
                "--from",
                "builtin:food-prep",
                "--out",
                template.to_str().unwrap(),
            ],
        ),
        0,
    );
    let csv = work.path().join("data.csv");
    std::fs::write(&csv, "item,use_by\nWidget,2026-12-31\n").unwrap();
    let render = |now: &str, out: &std::path::Path| {
        run(
            dir.path(),
            &[
                "render",
                template.to_str().unwrap(),
                "--data",
                csv.to_str().unwrap(),
                "--dpi",
                "203",
                "--now",
                now,
                "--out",
                out.to_str().unwrap(),
            ],
        )
    };
    let a = work.path().join("a.png");
    let b = work.path().join("b.png");
    let c = work.path().join("c.png");
    assert_exit(&render("2026-01-02T03:04:05Z", &a), 0);
    assert_exit(&render("2026-01-02T03:04:05Z", &b), 0);
    assert_exit(&render("2026-06-15T10:30:00Z", &c), 0);
    assert_eq!(
        std::fs::read(&a).unwrap(),
        std::fs::read(&b).unwrap(),
        "the same pinned time must render deterministically"
    );
    assert_ne!(
        std::fs::read(&a).unwrap(),
        std::fs::read(&c).unwrap(),
        "a different pinned date must change the render"
    );

    let bad = render("not-a-date", &work.path().join("bad.png"));
    assert_exit(&bad, 1);
}

#[test]
fn render_reports_bad_rows_and_keeps_good_ones() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = work.path().join("food.rylabel");
    assert_exit(
        &run(
            dir.path(),
            &[
                "template",
                "new",
                "--from",
                "builtin:food-prep",
                "--out",
                template.to_str().unwrap(),
            ],
        ),
        0,
    );
    let csv = work.path().join("data.csv");
    std::fs::write(&csv, "item,use_by\nGood,2026-12-31\nBad,not-a-date\n").unwrap();
    let out = work.path().join("out.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "render",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--dpi",
            "203",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    // The good row still renders; the bad row is reported by number.
    assert_exit(&output, 1);
    let value = json(&output);
    assert_eq!(value["pages"].as_array().unwrap().len(), 1);
    let failed = value["failed_records"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["record"], 2);
    assert!(
        failed[0]["error"].as_str().unwrap().contains("record 2"),
        "{failed:?}"
    );
    assert!(is_png(&std::fs::read(&out).unwrap()));
}

#[test]
fn render_without_required_data_is_an_invalid_document() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = shipping_template(work.path(), dir.path());
    let out = work.path().join("out.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "render",
            template.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn render_rejects_a_file_that_is_not_a_label() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("not-a-label.rylabel");
    std::fs::write(&file, b"{}").unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "render",
            file.to_str().unwrap(),
            "--out",
            work.path().join("out.png").to_str().unwrap(),
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn qr_builds_and_verifies_a_png() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("qr.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "qr",
            "url",
            "url=https://example.com/labels",
            "--size",
            "25mm",
            "--dpi",
            "203",
            "--check",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    let value = json(&output);
    assert_eq!(value["format"], "url");
    assert_eq!(value["ecc"], "M");
    assert_eq!(value["checked"], true);
    assert!(value["version"].as_u64().unwrap() >= 1);
    assert!(value["module_dots"].as_u64().unwrap() >= 3);
    let (width, height) = png_size(&std::fs::read(&out).unwrap());
    assert_eq!(width, height);
}

#[test]
fn qr_does_not_fit_exits_six() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(600);
    let field = format!("text={long}");
    let output = run(
        dir.path(),
        &[
            "--json", "qr", "text", &field, "--size", "10mm", "--dpi", "203",
        ],
    );
    assert_exit(&output, 6);
    assert_eq!(json(&output)["error"]["code"], 6);
}

#[test]
fn qr_area_limit_rejects_oversized_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "qr",
            "text",
            "text=hello",
            "--size",
            "2000mm",
            "--dpi",
            "300",
        ],
    );
    assert_exit(&output, 1);
    assert!(
        json(&output)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("8192")
    );
}

#[test]
fn oversized_documents_are_rejected_before_reading() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let big = work.path().join("big.rylabel");
    std::fs::write(&big, vec![b'{'; 9 * 1024 * 1024]).unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "render",
            big.to_str().unwrap(),
            "--out",
            work.path().join("out.png").to_str().unwrap(),
        ],
    );
    assert_exit(&output, 1);
    assert!(
        json(&output)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("larger than")
    );
}

#[test]
fn qr_invalid_payload_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "qr", "not-a-format"]);
    assert_exit(&output, 1);
}

#[test]
fn qr_writes_svg() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let out = work.path().join("qr.svg");
    let output = run(
        dir.path(),
        &[
            "--json",
            "qr",
            "text",
            "text=hello",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    let svg = String::from_utf8(std::fs::read(&out).unwrap()).unwrap();
    assert!(svg.starts_with("<svg "));
}

#[test]
fn profile_list_carries_devices_and_media() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "profile", "list"]);
    assert_exit(&output, 0);
    let value = json(&output);
    assert!(!value["devices"].as_array().unwrap().is_empty());
    assert!(!value["media"].as_array().unwrap().is_empty());
    assert_eq!(value["issues"].as_array().unwrap().len(), 0);
}

#[test]
fn profile_show_reads_devices_and_media() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &["--json", "profile", "show", "zebra-zd421-203"],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)["driver"], "zpl");

    let output = run(
        dir.path(),
        &[
            "--json",
            "profile",
            "show",
            "01JWP04MEDAT00000000000001",
            "--media",
        ],
    );
    assert_exit(&output, 0);
    assert!(json(&output)["size"]["width"].as_i64().unwrap() > 0);

    let output = run(dir.path(), &["--json", "profile", "show", "nope"]);
    assert_exit(&output, 1);
}

#[test]
fn profile_validate_accepts_the_repository_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let profiles = repo_profiles();
    let output = run(
        dir.path(),
        &["--json", "profile", "validate", profiles.to_str().unwrap()],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)["ok"], true);
}

#[test]
fn profile_validate_rejects_an_invalid_file() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let bad = work.path().join("bad.toml");
    std::fs::write(&bad, "schema_version = 1\nid = 1\n").unwrap();
    let output = run(
        dir.path(),
        &["--json", "profile", "validate", bad.to_str().unwrap()],
    );
    assert_exit(&output, 1);
    let value = json(&output);
    assert_eq!(value["ok"], false);
    assert!(!value["issues"].as_array().unwrap().is_empty());
}

#[test]
fn profile_import_and_export_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let source = repo_profiles().join("devices/lab/zebra-zd421-203.toml");
    let text = std::fs::read_to_string(&source).unwrap();
    let custom = text.replace("id = \"zebra-zd421-203\"", "id = \"cli-test-device\"");
    let file = work.path().join("cli-test-device.toml");
    std::fs::write(&file, custom).unwrap();
    let output = run(
        dir.path(),
        &["--json", "profile", "import", file.to_str().unwrap()],
    );
    assert_exit(&output, 0);
    assert!(json(&output)["imported"].as_str().is_some());

    // The imported override is now visible to the catalog.
    let output = run(
        dir.path(),
        &["--json", "profile", "show", "cli-test-device"],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)["id"], "cli-test-device");

    // A device export is importable TOML, not JSON.
    let exported = work.path().join("exported.toml");
    let output = run(
        dir.path(),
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
    let text = std::fs::read_to_string(&exported).unwrap();
    assert!(text.contains("id = \"zebra-zd421-203\""), "{text}");
    // Round-trip: the exported TOML imports again under a fresh id.
    let reimport = work.path().join("reimport.toml");
    std::fs::write(
        &reimport,
        text.replace("id = \"zebra-zd421-203\"", "id = \"cli-export-roundtrip\""),
    )
    .unwrap();
    let output = run(
        dir.path(),
        &["--json", "profile", "import", reimport.to_str().unwrap()],
    );
    assert_exit(&output, 0);
    assert!(json(&output)["imported"].as_str().is_some());
    let output = run(
        dir.path(),
        &["--json", "profile", "show", "cli-export-roundtrip"],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)["id"], "cli-export-roundtrip");

    // Media exports are one-element JSON arrays, ready to import again.
    let exported = work.path().join("media.json");
    let output = run(
        dir.path(),
        &[
            "--json",
            "profile",
            "export",
            "01JWP04MEDAT00000000000001",
            "--media",
            "--out",
            exported.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    let value: Value = serde_json::from_slice(&std::fs::read(&exported).unwrap()).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 1);
}

#[test]
fn profile_import_rejects_an_invalid_file() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let bad = work.path().join("bad.toml");
    std::fs::write(&bad, "this is not toml").unwrap();
    let output = run(
        dir.path(),
        &["--json", "profile", "import", bad.to_str().unwrap()],
    );
    assert_exit(&output, 1);
    let value = json(&output);
    assert_eq!(value["ok"], false);
    // Validation issues are reported against the source file, not the staging copy.
    assert_eq!(value["issues"][0]["path"], bad.to_str().unwrap());
    let imported = dir.path().join("profiles").join("bad.toml");
    assert!(
        !imported.exists(),
        "a rejected import must not stay on disk"
    );
}

#[test]
fn template_list_and_show() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "template", "list"]);
    assert_exit(&output, 0);
    let value = json(&output);
    let templates = value["templates"].as_array().unwrap();
    assert!(!templates.is_empty());
    assert!(templates[0]["id"].as_str().unwrap().starts_with("builtin:"));

    let output = run(
        dir.path(),
        &["--json", "template", "show", "builtin:shipping-4x6"],
    );
    assert_exit(&output, 0);
    assert!(!json(&output)["elements"].as_array().unwrap().is_empty());

    let output = run(dir.path(), &["--json", "template", "show", "builtin:nope"]);
    assert_exit(&output, 1);
}

#[test]
fn template_new_from_builtin_and_from_file() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let first = work.path().join("first.rylabel");
    let output = run(
        dir.path(),
        &[
            "--json",
            "template",
            "new",
            "--from",
            "builtin:shipping-4x6",
            "--out",
            first.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    let document: Value = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();

    let second = work.path().join("second.rylabel");
    let output = run(
        dir.path(),
        &[
            "--json",
            "template",
            "new",
            "--from",
            first.to_str().unwrap(),
            "--out",
            second.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 0);
    let copy: Value = serde_json::from_slice(&std::fs::read(&second).unwrap()).unwrap();
    assert_ne!(document["id"], copy["id"]);
    assert_eq!(document["name"], copy["name"]);
}

#[test]
fn log_level_controls_stderr_logs() {
    let dir = tempfile::tempdir().unwrap();
    // The harness environment sets NO_COLOR; remove it so colors are testable
    // and the default logging path is not affected by the host configuration.
    let quiet = run_with_env(
        dir.path(),
        &["discover"],
        &[("NO_COLOR", None), ("TERM", Some("xterm-256color"))],
    );
    assert_exit(&quiet, 0);
    assert!(!stderr(&quiet).contains("building manager"));

    let debug = run_with_env(
        dir.path(),
        &["--log-level", "debug", "discover"],
        &[("NO_COLOR", None), ("TERM", Some("xterm-256color"))],
    );
    assert_exit(&debug, 0);
    assert!(stderr(&debug).contains("building manager"));
}

#[test]
fn no_color_removes_ansi_logs() {
    let dir = tempfile::tempdir().unwrap();
    let colored = run_with_env(
        dir.path(),
        &["--log-level", "debug", "discover"],
        &[("NO_COLOR", None), ("TERM", Some("xterm-256color"))],
    );
    assert!(stderr(&colored).contains("\u{1b}["), "expected ANSI colors");

    let plain = run_with_env(
        dir.path(),
        &["--log-level", "debug", "--no-color", "discover"],
        &[("NO_COLOR", None), ("TERM", Some("xterm-256color"))],
    );
    assert!(!stderr(&plain).contains("\u{1b}["));
}

#[test]
fn invalid_log_level_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--log-level", "bogus=high", "discover"]);
    assert_exit(&output, 1);
}

#[cfg(unix)]
#[test]
fn daemon_without_a_daemon_exits_five() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "daemon", "status"]);
    assert_exit(&output, 5);
    assert_eq!(json(&output)["error"]["code"], 5);
}

/// Until the named-pipe control channel exists, the daemon commands say so and exit 1 (usage).
#[cfg(windows)]
#[test]
fn daemon_commands_say_named_pipes_are_not_implemented() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["daemon", "status"][..],
        &["--json", "daemon", "status"][..],
    ] {
        let output = run(dir.path(), args);
        assert_exit(&output, 1);
        let said = text(&output.stdout) + &text(&output.stderr);
        assert!(said.contains("named pipes are not implemented"), "{said}");
    }
}

#[test]
fn sim_serves_a_zpl_client() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = reyin()
        .args(["--json", "sim", "--emulator", "zpl", "--listen"])
        .arg("127.0.0.1:0")
        .arg("--data-dir")
        .arg(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let value = first_line_of(&mut child);
    let listening = value["listening"].as_str().expect("listen address");
    let mut stream = TcpStream::connect(listening).expect("connect to the simulator");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ~HS")
        .unwrap();
    let mut reply = vec![0u8; 256];
    let count = stream.read(&mut reply).expect("simulator reply");
    let _ = child.kill();
    let _ = child.wait();
    assert!(count > 0, "the simulator should answer ~HS");
    assert_eq!(reply[0], 0x02);
}
#[test]
fn huge_wait_timeout_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "18446744073709551615",
        ],
    );
    assert_exit(&output, 1);
    let value = json(&output);
    assert_eq!(value["error"]["code"], 1);
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("too large")
    );
}

#[test]
fn negative_wait_timeout_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "-1",
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn zero_wait_timeout_still_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = shipping_template(work.path(), dir.path());
    let csv = shipping_csv(work.path());
    let output = reyin()
        .arg("--sim-fault")
        .arg("unplug-at-bytes=0")
        .arg("--data-dir")
        .arg(dir.path())
        .args([
            "--json",
            "print",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--media",
            "4x6",
            "--wait",
            "--timeout",
            "0s",
        ])
        .output()
        .unwrap();
    assert_exit(&output, 10);
    assert_eq!(json(&output)[0]["state"], "timeout");
}

#[test]
fn timeout_without_wait_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = repo().join("tests/fixtures/inputs/grey16_400x300.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "print",
            fixture.to_str().unwrap(),
            "--media",
            "4x6",
            "--timeout",
            "5",
        ],
    );
    assert_exit(&output, 1);
    assert!(
        json(&output)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--wait")
    );
}

#[test]
fn rejected_import_preserves_the_existing_override() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let valid = work.path().join("device.toml");
    std::fs::write(&valid, device_toml("cli-preserved-device")).unwrap();
    let imported = run(
        dir.path(),
        &["--json", "profile", "import", valid.to_str().unwrap()],
    );
    assert_exit(&imported, 0);
    let shown = run(
        dir.path(),
        &["--json", "profile", "show", "cli-preserved-device"],
    );
    assert_exit(&shown, 0);

    // A broken file with the same name must fail without deleting the override.
    let broken = work.path().join("broken").join("device.toml");
    std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
    std::fs::write(&broken, "this is not toml").unwrap();
    let rejected = run(
        dir.path(),
        &["--json", "profile", "import", broken.to_str().unwrap()],
    );
    assert_exit(&rejected, 1);
    assert_eq!(json(&rejected)["ok"], false);
    let shown = run(
        dir.path(),
        &["--json", "profile", "show", "cli-preserved-device"],
    );
    assert_exit(&shown, 0);
    assert_eq!(json(&shown)["id"], "cli-preserved-device");
}

#[test]
fn duplicate_import_ids_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let first = work.path().join("first.toml");
    let second = work.path().join("second.toml");
    std::fs::write(&first, device_toml("cli-duplicate-device")).unwrap();
    std::fs::write(&second, device_toml("cli-duplicate-device")).unwrap();
    let imported = run(
        dir.path(),
        &["--json", "profile", "import", first.to_str().unwrap()],
    );
    assert_exit(&imported, 0);
    let rejected = run(
        dir.path(),
        &["--json", "profile", "import", second.to_str().unwrap()],
    );
    assert_exit(&rejected, 1);
    let value = json(&rejected);
    assert_eq!(value["ok"], false);
    assert!(
        value["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("duplicate")
    );
    assert!(
        !dir.path().join("profiles/second.toml").exists(),
        "a rejected duplicate import must not stay on disk"
    );
    // The directory still validates as a whole.
    let validated = run(
        dir.path(),
        &[
            "--json",
            "profile",
            "validate",
            dir.path().join("profiles").to_str().unwrap(),
        ],
    );
    assert_exit(&validated, 0);
}

#[test]
fn render_rejects_a_header_only_data_file() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let template = shipping_template(work.path(), dir.path());
    let csv = work.path().join("header-only.csv");
    std::fs::write(
        &csv,
        "recipient,order_no,service,fragile,note,tracking_url\n",
    )
    .unwrap();
    let out = work.path().join("out.png");
    let output = run(
        dir.path(),
        &[
            "--json",
            "render",
            template.to_str().unwrap(),
            "--data",
            csv.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_exit(&output, 1);
    assert!(!out.exists(), "no page is written for an empty merge");
}

#[test]
fn json_logging_setup_errors_are_machine_readable() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &["--json", "--log-level", "bogus=high", "discover"],
    );
    assert_exit(&output, 1);
    let value = json(&output);
    assert_eq!(value["error"]["code"], 1);
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--log-level")
    );
}

#[test]
fn profile_list_reports_override_issues_on_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let profiles = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("bad.toml"), "not toml").unwrap();
    let output = run(dir.path(), &["profile", "list"]);
    assert_exit(&output, 0);
    assert!(stderr(&output).contains("warning:"), "{}", stderr(&output));
    assert!(stderr(&output).contains("bad.toml"));

    let output = run(dir.path(), &["--json", "profile", "list"]);
    assert_exit(&output, 0);
    assert!(!json(&output)["issues"].as_array().unwrap().is_empty());
}

#[test]
fn serve_rejects_a_non_loopback_bind_as_usage() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "serve", "--bind", "0.0.0.0:0"]);
    assert_exit(&output, 1);
    assert_eq!(json(&output)["error"]["code"], 1);
}

#[test]
fn serve_reports_a_bind_conflict_as_a_transport_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &["--json", "serve", "--bind", &address.to_string()],
    );
    assert_exit(&output, 5);
    assert_eq!(json(&output)["error"]["code"], 5);
    drop(listener);
}

#[cfg(unix)]
#[test]
fn serve_hub_restricts_data_and_store_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("hubdata");
    let child = reyin()
        .args(["--json", "serve", "--hub", "--hub-root-key"])
        .arg("ab".repeat(32))
        .args(["--bind", "127.0.0.1:0", "--hub-bind", "127.0.0.1:0"])
        .arg("--data-dir")
        .arg(&data_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let value = first_line_then_kill(child);
    assert_eq!(value["hub_addrs"].as_array().unwrap().len(), 1);
    let mode =
        |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&data_dir), 0o700, "data directory");
    let database = data_dir.join("hub.sqlite");
    assert_eq!(mode(&database), 0o600, "hub database");
    for side in ["hub.sqlite-wal", "hub.sqlite-shm"] {
        let path = data_dir.join(side);
        if path.exists() {
            assert_eq!(mode(&path), 0o600, "{side}");
        }
    }
}

#[test]
fn serve_hub_refuses_a_postgres_url_without_echoing_it() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("hubdata");
    let output = reyin()
        .current_dir(dir.path())
        .args(["--json", "serve", "--hub", "--hub-root-key"])
        .arg("ab".repeat(32))
        .args(["--bind", "127.0.0.1:0", "--hub-bind", "127.0.0.1:0"])
        .args(["--hub-database", "postgres://u:secret@h/db"])
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("no PostgreSQL hub store"), "{text}");
    assert!(!text.contains("secret"), "error leaked the URL: {text}");
    assert!(!dir.path().join("postgres:").exists());
    assert!(!data_dir.join("hub.sqlite").exists());
}

#[test]
fn unrelated_preexisting_duplicates_do_not_block_imports() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let profiles = dir.path().join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    // Two hand-edited overrides with the same id, plus a leftover staging file
    // from an interrupted older import that carries another id.
    std::fs::write(
        profiles.join("duplicate-a.toml"),
        device_toml("hand-edited-duplicate"),
    )
    .unwrap();
    std::fs::write(
        profiles.join("duplicate-b.toml"),
        device_toml("hand-edited-duplicate"),
    )
    .unwrap();
    std::fs::write(
        profiles.join(".import-123-456.toml"),
        device_toml("leftover-staging-id"),
    )
    .unwrap();

    // profile validate reports the duplicate; profile list surfaces the stale
    // staging file (with_overrides skips duplicates silently).
    let validated = run(
        dir.path(),
        &["--json", "profile", "validate", &profiles.to_string_lossy()],
    );
    assert_exit(&validated, 1);
    assert!(
        json(&validated)["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["message"].as_str().unwrap().contains("duplicate")),
        "duplicate issue missing: {}",
        json(&validated)
    );
    let listed = run(dir.path(), &["--json", "profile", "list"]);
    assert_exit(&listed, 0);
    let issues = json(&listed)["issues"].as_array().unwrap().clone();
    assert!(
        issues.iter().any(|issue| issue["message"]
            .as_str()
            .unwrap()
            .contains("stale profile-import staging file")),
        "staging warning missing: {issues:?}"
    );

    // A pre-existing duplicate of another id must not block a new import.
    let source = work.path().join("after-duplicates.toml");
    std::fs::write(&source, device_toml("cli-after-duplicates")).unwrap();
    let imported = run(
        dir.path(),
        &["--json", "profile", "import", source.to_str().unwrap()],
    );
    assert_exit(&imported, 0);
    let shown = run(
        dir.path(),
        &["--json", "profile", "show", "cli-after-duplicates"],
    );
    assert_exit(&shown, 0);
    assert_eq!(json(&shown)["id"], "cli-after-duplicates");
}

#[test]
fn import_lowercases_the_destination_extension() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("UPPER.TOML");
    std::fs::write(&source, device_toml("cli-upper-device")).unwrap();
    let imported = run(
        dir.path(),
        &["--json", "profile", "import", source.to_str().unwrap()],
    );
    assert_exit(&imported, 0);
    let destination = dir.path().join("profiles").join("UPPER.toml");
    assert!(
        destination.exists(),
        "the destination extension must be lowercase so the catalog loads it"
    );
    let shown = run(
        dir.path(),
        &["--json", "profile", "show", "cli-upper-device"],
    );
    assert_exit(&shown, 0);
    assert_eq!(json(&shown)["id"], "cli-upper-device");
}

#[test]
fn setup_list_starts_empty_and_shows_an_applied_printer() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert!(json(&output)["printers"].as_array().unwrap().is_empty());

    let output = run(
        dir.path(),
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
    let applied = json(&output);
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["printer"]["profile"], "zebra-zd421-203");

    // A later process reads the same data dir, so the registration persisted.
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    let printers = json(&output)["printers"].as_array().unwrap().clone();
    assert_eq!(printers.len(), 1);
    assert_eq!(printers[0]["profile"], "zebra-zd421-203");
}

#[test]
fn setup_inspect_matches_discover_and_adds_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let discovered = run(dir.path(), &["--json", "discover"]);
    assert_exit(&discovered, 0);
    let discovered = json(&discovered);
    let discovered_ids = discovered["printers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|printer| printer["id"].clone())
        .collect::<Vec<_>>();

    let inspected = run(
        dir.path(),
        &["--json", "setup", "inspect", "--timeout", "1s"],
    );
    assert_exit(&inspected, 0);
    let inspected = json(&inspected);
    let printers = inspected["printers"].as_array().unwrap();
    assert_eq!(
        printers
            .iter()
            .map(|printer| printer["id"].clone())
            .collect::<Vec<_>>(),
        discovered_ids
    );
    assert!(
        printers
            .iter()
            .all(|printer| printer["candidates"].is_array())
    );
    // The setup documents carry the exact transport address that apply needs.
    assert!(printers.iter().all(|printer| {
        printer["transport"].is_string()
            && printer["address"]
                .as_str()
                .is_some_and(|address| !address.is_empty())
    }));
}

#[test]
fn setup_list_does_not_start_discovery() {
    // common::run passes --sim, so the simulator provider is available; the
    // journal-only manager must still list nothing without discovering it.
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert!(json(&output)["printers"].as_array().unwrap().is_empty());
}

#[test]
fn setup_apply_updates_the_discovered_printer_for_the_same_address() {
    let dir = tempfile::tempdir().unwrap();
    let inspected = run(
        dir.path(),
        &["--json", "setup", "inspect", "--timeout", "1s"],
    );
    assert_exit(&inspected, 0);
    let inspected = json(&inspected);
    let printer = inspected["printers"][0].clone();
    let id = printer["id"].clone();
    let transport = printer["transport"].as_str().unwrap().to_string();
    let address = printer["address"].as_str().unwrap().to_string();

    let applied = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            &transport,
            "--address",
            &address,
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&applied, 0);
    assert_eq!(json(&applied)["printer"]["id"], id);

    // The discovered row was updated, not duplicated.
    let listed = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&listed, 0);
    let printers = json(&listed)["printers"].as_array().unwrap().clone();
    assert_eq!(printers.len(), 1);
    assert_eq!(printers[0]["id"], id);
    assert_eq!(printers[0]["profile"], "generic-zpl-203");
}

#[test]
fn setup_apply_rejects_a_bare_usb_serial_address() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "usb",
            "--address",
            "SERIAL123",
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn setup_inspect_human_output_names_the_transport_and_address() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(dir.path(), &["setup", "inspect", "--timeout", "1s"]);
    assert_exit(&output, 0);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("sim:"), "stdout: {text}");
    // The stored simulator address already carries its prefix.
    assert!(!text.contains("sim:sim:"), "stdout: {text}");
}

#[test]
fn a_later_inspect_keeps_the_applied_profile_and_one_row() {
    let dir = tempfile::tempdir().unwrap();
    let inspected = run(
        dir.path(),
        &["--json", "setup", "inspect", "--timeout", "1s"],
    );
    assert_exit(&inspected, 0);
    let printer = json(&inspected)["printers"][0].clone();
    let transport = printer["transport"].as_str().unwrap().to_string();
    let address = printer["address"].as_str().unwrap().to_string();
    let applied = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            &transport,
            "--address",
            &address,
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&applied, 0);

    // A later discovery must not revert the applied profile or add a row.
    let again = run(
        dir.path(),
        &["--json", "setup", "inspect", "--timeout", "1s"],
    );
    assert_exit(&again, 0);
    let listed = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&listed, 0);
    let printers = json(&listed)["printers"].as_array().unwrap().clone();
    assert_eq!(printers.len(), 1);
    assert_eq!(printers[0]["profile"], "generic-zpl-203");
}

#[test]
fn setup_apply_rejects_a_bare_bluetooth_address() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "bt",
            "--address",
            "AA:BB:CC:DD:EE:FF",
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&output, 1);
}

#[test]
fn setup_apply_rejects_an_unknown_profile_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "sim",
            "--address",
            "sim:cli-sim:0",
            "--profile",
            "no-such-profile",
        ],
    );
    assert_exit(&output, 1);
    assert_eq!(json(&output)["error"]["kind"], "EUnsupportedOption");
    // The rejection happens before the journal write.
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert!(json(&output)["printers"].as_array().unwrap().is_empty());
}

#[test]
fn setup_apply_requires_one_transport_and_a_non_empty_address() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "all",
            "--address",
            "sim:cli-sim:0",
            "--profile",
            "zebra-zd421-203",
        ],
    );
    assert_exit(&output, 1);

    let output = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "sim",
            "--address",
            " ",
            "--profile",
            "zebra-zd421-203",
        ],
    );
    assert_exit(&output, 1);
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert!(json(&output)["printers"].as_array().unwrap().is_empty());
}

#[test]
fn setup_apply_accepts_a_profile_from_a_user_override() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("profiles")).unwrap();
    std::fs::write(
        dir.path().join("profiles").join("override.toml"),
        device_toml("cli-override-device"),
    )
    .unwrap();
    let output = run(
        dir.path(),
        &[
            "--json",
            "setup",
            "apply",
            "--transport",
            "sim",
            "--address",
            "sim:cli-sim:0",
            "--profile",
            "cli-override-device",
        ],
    );
    assert_exit(&output, 0);
    assert_eq!(json(&output)["printer"]["profile"], "cli-override-device");
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert_eq!(
        json(&output)["printers"][0]["profile"],
        "cli-override-device"
    );
}

#[test]
fn setup_apply_updates_an_existing_address_instead_of_duplicating_it() {
    let dir = tempfile::tempdir().unwrap();
    for profile in ["zebra-zd421-203", "generic-zpl-203"] {
        let output = run(
            dir.path(),
            &[
                "--json",
                "setup",
                "apply",
                "--transport",
                "sim",
                "--address",
                "sim:cli-sim:0",
                "--profile",
                profile,
            ],
        );
        assert_exit(&output, 0);
    }
    // The same address keeps one row; applying a profile again updates it.
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    let printers = json(&output)["printers"].as_array().unwrap().clone();
    assert_eq!(printers.len(), 1);
    assert_eq!(printers[0]["profile"], "generic-zpl-203");

    // Re-applying the same address/profile stays idempotent.
    let output = run(
        dir.path(),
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
    let output = run(dir.path(), &["--json", "setup", "list"]);
    assert_exit(&output, 0);
    assert_eq!(json(&output)["printers"].as_array().unwrap().len(), 1);
}

// ---- batch ------------------------------------------------------------------------------------

mod batch_cli {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const TEMPLATE: &str = "builtin:asset-tag";

    fn data_file(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn three_rows(dir: &Path) -> PathBuf {
        data_file(
            dir,
            "d.csv",
            "asset_id,owner\nNB-2026-014,Ann\nNB-2026-015,Bob\nNB-2026-016,Cy\n",
        )
    }

    fn batch(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut all = vec!["--json", "batch"];
        all.extend_from_slice(args);
        run(&dir.join("data"), &all)
    }

    fn run_args<'a>(file: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
        let mut v = vec!["run", file, "--template", TEMPLATE, "--accept-proposal"];
        v.extend_from_slice(extra);
        v
    }

    fn batch_count(dir: &Path) -> usize {
        let out = batch(dir, &["list"]);
        assert_exit(&out, 0);
        json(&out)["batches"].as_array().unwrap().len()
    }

    #[test]
    fn batch_match_json() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let out = batch(dir.path(), &["match", file.to_str().unwrap()]);
        assert_exit(&out, 0);
        let v = json(&out);
        let first = &v["matches"][0];
        assert_eq!(first["template"], TEMPLATE);
        assert_eq!(first["band"], "strong");
        assert!(first["proposal"]["columns"].as_array().unwrap().len() >= 2);
    }

    #[test]
    fn plan_without_mapping_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let out = batch(
            dir.path(),
            &["plan", file.to_str().unwrap(), "--template", TEMPLATE],
        );
        assert_exit(&out, 1);
        assert!(
            json(&out)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--accept-proposal")
        );
        assert_eq!(batch_count(dir.path()), 0);
    }

    #[test]
    fn batch_plan_json() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let out = batch(
            dir.path(),
            &[
                "plan",
                file.to_str().unwrap(),
                "--template",
                TEMPLATE,
                "--accept-proposal",
                "--copies",
                "2",
            ],
        );
        assert_exit(&out, 0);
        let v = json(&out);
        assert_eq!(v["ready"], 3);
        assert_eq!(v["physical_labels"], 6);
        assert_eq!(v["origin"], "unattended");
        assert_eq!(v["startable"], true);
        assert!(v["sample"].is_array() && v["notices"].is_array());
        // Planning writes nothing to the journal.
        assert_eq!(batch_count(dir.path()), 0);
    }

    /// A file whose every row is refused still gets a plan that names the rows (it used to
    /// end with the field name `rows` and nothing else).
    #[test]
    fn plan_of_unreadable_rows_names_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = data_file(
            dir.path(),
            "bad.csv",
            "asset_id,owner\n\"NB\u{1}1\",Ann\n\"NB\u{1}2\",Bob\n",
        );
        let f = file.to_str().unwrap();
        let args = ["plan", f, "--template", TEMPLATE, "--accept-proposal"];
        let out = batch(dir.path(), &args);
        assert_exit(&out, 1);
        let v = json(&out);
        assert_eq!(v["ready"], 0, "{v}");
        assert_eq!(v["invalid"], 2, "{v}");
        assert_eq!(v["startable"], false, "{v}");
        let rows: Vec<u64> = v["invalid_rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["row_no"].as_u64().unwrap())
            .collect();
        assert_eq!(rows, [1, 2]);
        // The text form lists each row with its code and reason.
        let out = run(
            &dir.path().join("data"),
            &[
                "batch",
                "plan",
                f,
                "--template",
                TEMPLATE,
                "--accept-proposal",
            ],
        );
        assert_exit(&out, 1);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("row 1: "), "{text}");
        assert!(text.contains("row 2: "), "{text}");
        assert!(text.contains("no row can be printed"), "{text}");
        assert_eq!(batch_count(dir.path()), 0);
    }

    /// Decimal prices with no locale: each row is listed with the data code and the variable,
    /// the text says what to add, and a `source.locale` in the mapping file now works.
    #[test]
    fn decimal_prices_say_which_locale_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let file = data_file(
            dir.path(),
            "t2.csv",
            "product,price,sku\nWidget,1.50,SKU1\nGadget,2.00,SKU2\n",
        );
        let f = file.to_str().unwrap();
        let mapping = |locale: &str| {
            format!(
                r#"{{"format":"reyin-mapping","version":1,"id":"stock","name":"Stock","created":"2026-12-07T00:00:00Z","updated":"2026-12-07T00:00:00Z","source":{{"format":"csv","header":"present"{locale}}},"columns":[{{"key":"product","column":{{"by-header":"product"}}}},{{"key":"sku","column":{{"by-header":"sku"}}}},{{"key":"price","column":{{"by-header":"price"}}}}]}}"#
            )
        };
        let none = data_file(dir.path(), "none.json", &mapping(""));
        let args = |m: &Path| {
            vec![
                "plan".to_owned(),
                f.to_owned(),
                "--template".to_owned(),
                "builtin:product-price".to_owned(),
                "--mapping".to_owned(),
                m.to_str().unwrap().to_owned(),
            ]
        };
        let a = args(&none);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        let out = batch(dir.path(), &a);
        assert_exit(&out, 1);
        let v = json(&out);
        assert_eq!(v["ready"], 0, "{v}");
        let first = &v["invalid_rows"][0];
        assert_eq!(first["row_no"], 1, "{v}");
        assert_eq!(first["data_code"], "E-LOCALE-REQUIRED", "{v}");
        assert_eq!(first["variable"], "price", "{v}");
        let mut all = vec!["batch"];
        all.extend_from_slice(&a);
        let out = run(&dir.path().join("data"), &all);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains("row 1: E-LOCALE-REQUIRED"), "{text}");
        assert!(text.contains("\"locale\": \"en\""), "{text}");
        // The file's default locale, said under `source`, is honoured.
        let en = data_file(dir.path(), "en.json", &mapping(r#","locale":"en""#));
        let a = args(&en);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        let out = batch(dir.path(), &a);
        assert_exit(&out, 0);
        assert_eq!(json(&out)["ready"], 2);
    }

    /// After a paper-out the batch names the paused job and what to do; `batch resume` on its
    /// own does not continue it.
    #[test]
    fn paused_batch_names_the_job_to_resume() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let f = file.to_str().unwrap();
        let data = dir.path().join("data");
        let out = reyin()
            .args(["--sim-fault", "paper-out-after-labels=1", "--data-dir"])
            .arg(&data)
            .args(["--json", "batch"])
            .args(run_args(f, &["--yes"]))
            .output()
            .unwrap();
        assert_exit(&out, 4);
        let v = json(&out);
        let id = v["batch"].as_str().unwrap().to_owned();
        let paused = v["paused_jobs"].as_array().unwrap();
        assert_eq!(paused.len(), 1, "{v}");
        let job = paused[0]["job"].as_str().unwrap();
        assert!(paused[0]["why"].as_str().unwrap().contains("out of labels"));
        let next = paused[0]["next"].as_str().unwrap();
        assert!(next.contains(&format!("reyin job resume {job}")), "{next}");
        assert!(next.contains(&format!("reyin batch resume {id}")), "{next}");
        // The text form says the same.
        let out = run(&data, &["batch", "resume", &id]);
        assert_exit(&out, 4);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(text.contains(&format!("job {job} is paused")), "{text}");
        assert!(text.contains("only pauses it again"), "{text}");
        // The step it names does continue the batch: every row ends up printed, none twice.
        let out = run(&data, &["--json", "job", "resume", job]);
        assert_exit(&out, 0);
        let out = batch(dir.path(), &["resume", &id]);
        assert_exit(&out, 0);
        let v = json(&out);
        assert_eq!(v["state"], "completed", "{v}");
        assert_eq!(v["counts"]["printed"], 3, "{v}");
        assert_eq!(v["counts"]["failed"], 0, "{v}");
        // No row twice: the three rows sit at 1..=3 once each in the journal.
        let rows = batch(dir.path(), &["rows", &id]);
        let numbers: Vec<u64> = json(&rows)["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["row_no"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, [1, 2, 3]);
    }

    #[test]
    fn range_uses_row_no() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let out = batch(
            dir.path(),
            &run_args(file.to_str().unwrap(), &["--yes", "--range", "2-3"]),
        );
        assert_exit(&out, 0);
        let v = json(&out);
        assert_eq!(v["counts"]["printed"], 2);
        let id = v["batch"].as_str().unwrap();
        let rows = batch(dir.path(), &["rows", id]);
        assert_exit(&rows, 0);
        let numbers: Vec<u64> = json(&rows)["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["row_no"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, [2, 3]);
        let bad = batch(
            dir.path(),
            &[
                "plan",
                file.to_str().unwrap(),
                "--template",
                TEMPLATE,
                "--accept-proposal",
                "--range",
                "0-2",
            ],
        );
        assert_exit(&bad, 1);
    }

    #[test]
    fn batch_run_sim_wait_and_status_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let out = batch(
            dir.path(),
            &run_args(file.to_str().unwrap(), &["--yes", "--wait"]),
        );
        assert_exit(&out, 0);
        let v = json(&out);
        assert_eq!(v["state"], "completed");
        let id = v["batch"].as_str().unwrap().to_owned();
        let status = batch(dir.path(), &["status", &id]);
        assert_exit(&status, 0);
        assert_eq!(json(&status)["state"], "completed");
        assert_eq!(json(&status)["counts"]["printed"], 3);
        let missing = batch(dir.path(), &["status", "01M7S67QM4XTQAGK1K1ZKA21GF"]);
        assert_exit(&missing, 2);
        let del = batch(dir.path(), &["delete", &id]);
        assert_exit(&del, 0);
    }

    #[test]
    fn batch_exit_codes() {
        let dir = tempfile::tempdir().unwrap();
        // Row 2 has a control character: invalid. The others print.
        let file = data_file(
            dir.path(),
            "bad.csv",
            "asset_id,owner\nNB-2026-014,Ann\nNB-2026-015,\"B\u{7}ob\"\nNB-2026-016,Cy\n",
        );
        let out = batch(dir.path(), &run_args(file.to_str().unwrap(), &["--yes"]));
        assert_exit(&out, 1);
        let v = json(&out);
        assert_eq!(
            v["counts"]["printed"], 2,
            "one bad row does not stop the rest"
        );
        let rows = v["rows"].as_array().unwrap();
        assert_eq!(rows[0]["row_no"], 2);
        let text = rows[0]["code"].as_str().unwrap();
        assert!(!text.contains("ob"), "reports carry codes, never values");
    }

    #[test]
    fn hostile_values_never_reach_the_terminal_unescaped() {
        let dir = tempfile::tempdir().unwrap();
        let file = data_file(
            dir.path(),
            "h.csv",
            "asset_id,owner\u{1b}[2J\u{1b}]0;pwned\u{7}\nNB-2026-014,A\u{202E}B\u{9b}31m\n",
        );
        for args in [
            vec!["match", file.to_str().unwrap()],
            vec!["plan", file.to_str().unwrap(), "--template", TEMPLATE],
        ] {
            let out = run(
                &dir.path().join("data"),
                &[&["batch"][..], &args[..]].concat(),
            );
            for stream in [&out.stdout, &out.stderr] {
                let text = String::from_utf8_lossy(stream);
                assert!(
                    !text.chars().any(|c| c.is_control() && c != '\n')
                        && !text.contains('\u{202E}'),
                    "unescaped output: {text:?}"
                );
            }
        }
        // Text quoted back in an error is escaped too.
        let out = run(
            &dir.path().join("data"),
            &[
                "batch",
                "match",
                file.to_str().unwrap(),
                "--template",
                "builtin:\u{1b}[2J",
            ],
        );
        assert_exit(&out, 1);
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            text.contains("\\u{1b}[2J") && !text.contains('\u{1b}'),
            "{text:?}"
        );
    }

    #[test]
    fn data_files_must_be_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let out = batch(dir.path(), &["match", dir.path().to_str().unwrap()]);
        assert_exit(&out, 1);
        #[cfg(unix)]
        {
            let target = three_rows(dir.path());
            let link = dir.path().join("link.csv");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let out = batch(dir.path(), &["match", link.to_str().unwrap()]);
            assert_exit(&out, 1);
        }
    }

    #[test]
    fn preset_save_list_show_delete() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.json");
        std::fs::write(
            &file,
            reyin_data::MappingPreset::new("shop", "Shop export").to_bytes(),
        )
        .unwrap();
        let p = file.to_str().unwrap();
        assert_exit(&batch(dir.path(), &["preset", "save", p]), 0);
        let list = batch(dir.path(), &["preset", "list"]);
        assert_eq!(json(&list)["presets"][0]["id"], "shop");
        assert_exit(&batch(dir.path(), &["preset", "show", "shop"]), 0);
        assert_exit(&batch(dir.path(), &["preset", "save", p]), 1);
        assert_exit(&batch(dir.path(), &["preset", "save", p, "--replace"]), 0);
        assert_exit(&batch(dir.path(), &["preset", "delete", "shop"]), 0);
        assert_exit(&batch(dir.path(), &["preset", "show", "shop"]), 1);
    }

    // The data folder is held through the lock file on every platform: `try_lock` reports a held
    // lock as "would block" on Windows as on Unix, so the sentence naming the daemon is the same.
    #[test]
    fn batch_daemon_lock_message() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(data.join("manager.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let out = batch(dir.path(), &run_args(file.to_str().unwrap(), &["--yes"]));
        assert_exit(&out, 2);
        assert!(
            json(&out)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("daemon")
        );
    }

    // ---- the local-origin proof (BAT-78) ------------------------------------------------------

    fn reyin_batch_cmd(dir: &Path, args: &[&str]) -> Command {
        let mut c = reyin();
        c.arg("--data-dir")
            .arg(dir.join("data"))
            .arg("--json")
            .arg("batch")
            .args(args);
        c
    }

    #[test]
    fn batch_start_non_tty_is_unattended() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let f = file.to_str().unwrap();
        // Standard input is a pipe that even holds the right answer: nothing asks, nothing starts.
        let mut child = reyin_batch_cmd(dir.path(), &run_args(f, &[]))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The command may refuse and exit before it reads: a broken pipe is the expected outcome.
        let _ = child.stdin.take().unwrap().write_all(b"PRINT 3\n");
        let out = child.wait_with_output().unwrap();
        assert_exit(&out, 1);
        assert_eq!(batch_count(dir.path()), 0, "nothing was started");
        // No environment variable and no flag turns a pipe into a terminal.
        for var in [
            "REYIN_ASSUME_TTY",
            "REYIN_INTERACTIVE",
            "REYIN_TTY",
            "TERM",
            "CI",
        ] {
            let out = reyin_batch_cmd(dir.path(), &run_args(f, &[]))
                .env(var, "1")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert_exit(&out, 1);
        }
        let out = reyin_batch_cmd(dir.path(), &run_args(f, &["--tty"]))
            .output()
            .unwrap();
        assert_exit(&out, 1);
        assert_eq!(batch_count(dir.path()), 0);
    }

    #[cfg(unix)]
    struct Pty {
        master: std::fs::File,
        output: std::sync::mpsc::Receiver<Vec<u8>>,
        child: std::process::Child,
    }

    #[derive(Clone, Copy, PartialEq)]
    #[cfg(unix)]
    enum Streams {
        All,
        StdinOnly,
        StdoutOnly,
    }

    /// Run the command with the chosen standard streams on a pseudo-terminal; the others
    /// are pipes (standard input a closed pipe, standard output a captured one).
    #[cfg(unix)]
    fn spawn_on_pty_with(mut command: Command, streams: Streams) -> Pty {
        use rustix::fs::{Mode, OFlags, open};
        use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let slave: std::fs::File = open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY,
            Mode::empty(),
        )
        .unwrap()
        .into();
        let on_tty = || Stdio::from(slave.try_clone().unwrap());
        let tty_in = matches!(streams, Streams::All | Streams::StdinOnly);
        let tty_out = matches!(streams, Streams::All | Streams::StdoutOnly);
        command.stdin(if tty_in { on_tty() } else { Stdio::piped() });
        command.stdout(if tty_out { on_tty() } else { Stdio::piped() });
        command.stderr(on_tty());
        let child = command.spawn().unwrap();
        drop(command);
        drop(slave);
        let master: std::fs::File = master.into();
        let mut reader = master.try_clone().unwrap();
        let (tx, output) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Pty {
            master,
            output,
            child,
        }
    }

    #[cfg(unix)]
    fn spawn_on_pty(command: Command) -> Pty {
        spawn_on_pty_with(command, Streams::All)
    }

    #[cfg(unix)]
    impl Pty {
        /// Read until `needle` shows up, the child's output ends, or 30 seconds pass.
        fn read_until(&mut self, needle: &str, seen: &mut String) -> bool {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !seen.contains(needle) {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match self.output.recv_timeout(left) {
                    Ok(chunk) => seen.push_str(&String::from_utf8_lossy(&chunk)),
                    Err(_) => break,
                }
            }
            seen.contains(needle)
        }

        /// Collect the rest of the output and the exit code; a child that does not end
        /// within 30 seconds is killed and the test fails.
        fn finish(mut self, mut seen: String) -> (i32, String) {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    while let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(200)) {
                        seen.push_str(&String::from_utf8_lossy(&chunk));
                    }
                    return (status.code().unwrap(), seen);
                }
                if std::time::Instant::now() >= deadline {
                    self.child.kill().ok();
                    panic!("the command did not end within 30 seconds: {seen:?}");
                }
                while let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(50)) {
                    seen.push_str(&String::from_utf8_lossy(&chunk));
                }
            }
        }
    }

    #[cfg(unix)]
    fn result_line(text: &str) -> Value {
        let line = text
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with('{') && l.contains("\"batch\""))
            .unwrap_or_else(|| panic!("no result in {text:?}"));
        serde_json::from_str(line).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn batch_start_interactive_confirm_is_local_user() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let f = file.to_str().unwrap();
        let mut pty = spawn_on_pty(reyin_batch_cmd(dir.path(), &run_args(f, &[])));
        let mut seen = String::new();
        assert!(pty.read_until("cancels:", &mut seen), "no prompt: {seen:?}");
        assert!(seen.contains("PRINT 3"));
        pty.master.write_all(b"PRINT 3\n").unwrap();
        let (code, text) = pty.finish(seen);
        assert_eq!(code, 0, "{text}");
        let v = result_line(&text);
        assert_eq!(v["origin"], "local_user");
        assert_eq!(v["counts"]["printed"], 3);
    }

    #[cfg(unix)]
    #[test]
    fn batch_start_wrong_confirmation_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let f = file.to_str().unwrap();
        let mut pty = spawn_on_pty(reyin_batch_cmd(dir.path(), &run_args(f, &[])));
        let mut seen = String::new();
        assert!(pty.read_until("cancels:", &mut seen));
        pty.master.write_all(b"yes\n").unwrap();
        let (code, _) = pty.finish(seen);
        assert_eq!(code, 1);
        assert_eq!(batch_count(dir.path()), 0);
    }

    #[cfg(unix)]
    #[test]
    fn batch_start_yes_flag_is_unattended() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let f = file.to_str().unwrap();
        // On a pipe.
        let out = batch(dir.path(), &run_args(f, &["--yes"]));
        assert_exit(&out, 0);
        assert_eq!(json(&out)["origin"], "unattended");
        // And on a real terminal: `--yes` still means unattended, and nothing is asked.
        let pty = spawn_on_pty(reyin_batch_cmd(dir.path(), &run_args(f, &["--yes"])));
        let (code, text) = pty.finish(String::new());
        assert_eq!(code, 0, "{text}");
        assert!(!text.contains("cancels:"));
        assert_eq!(result_line(&text)["origin"], "unattended");
    }

    /// One stream on a terminal and the other not is still unattended: both must be terminals.
    #[cfg(unix)]
    #[test]
    fn batch_start_mixed_terminals_are_unattended() {
        for streams in [Streams::StdinOnly, Streams::StdoutOnly] {
            let dir = tempfile::tempdir().unwrap();
            let file = three_rows(dir.path());
            let f = file.to_str().unwrap();
            let mut pty =
                spawn_on_pty_with(reyin_batch_cmd(dir.path(), &run_args(f, &[])), streams);
            if streams == Streams::StdinOnly {
                // Even a typed answer waiting on the terminal is never read.
                pty.master.write_all(b"PRINT 3\n").unwrap();
            }
            let (code, text) = pty.finish(String::new());
            assert_eq!(code, 1, "{text}");
            assert!(!text.contains("cancels:"), "a prompt was shown: {text}");
            assert_eq!(batch_count(dir.path()), 0, "nothing was started");
        }
    }

    /// `resume` and `retry` never carry the start of the batch's person: after a start
    /// confirmed at a terminal, a later `resume` is reported unattended.
    #[cfg(unix)]
    #[test]
    fn resume_and_retry_are_unattended() {
        let dir = tempfile::tempdir().unwrap();
        let file = three_rows(dir.path());
        let f = file.to_str().unwrap();
        let mut command = reyin();
        command
            .args(["--sim-fault", "paper-out-after-labels=1"])
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .arg("--json")
            .arg("batch")
            .args(run_args(f, &[]));
        let mut pty = spawn_on_pty(command);
        let mut seen = String::new();
        assert!(pty.read_until("cancels:", &mut seen));
        pty.master.write_all(b"PRINT 3\n").unwrap();
        let (code, text) = pty.finish(seen);
        assert_eq!(code, 4, "{text}");
        let started = result_line(&text);
        assert_eq!(started["origin"], "local_user");
        let id = started["batch"].as_str().unwrap().to_owned();
        let out = batch(dir.path(), &["resume", &id]);
        let v = json(&out);
        assert_eq!(v["origin"], "unattended", "{v}");
        // `retry` of a batch with nothing failed is refused, and also never local-user.
        let out = batch(dir.path(), &["retry", &id]);
        if out.status.success() || v["state"] == "completed" {
            assert_eq!(
                json(&out)
                    .get("origin")
                    .map_or("unattended", |o| o.as_str().unwrap()),
                "unattended"
            );
        }
    }
}

/// Listing commands whose reader has gone away (`| head`) end quietly: no panic, no error text.
#[test]
fn listing_commands_into_a_closed_pipe_do_not_panic() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["template", "list"][..],
        &["--json", "discover"],
        &["--json", "jobs", "--all"],
    ] {
        let mut child = reyin()
            .arg("--data-dir")
            .arg(dir.path())
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Close the reading end before the command has written anything.
        drop(child.stdout.take());
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    }
}

fn has_entries(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// The command line reads `REYIN_DATA_DIR` after the flag, as the service and the editor do.
/// `HOME` points at a scratch folder so a program that ignored the variable would write there,
/// never in the real home of whoever runs the tests.
#[test]
fn the_data_dir_variable_names_the_folder_and_the_flag_wins() {
    let from_variable = tempfile::tempdir().unwrap();
    let from_flag = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let list_jobs = |flag: Option<&std::path::Path>| {
        let mut command = reyin();
        command
            .env("HOME", home.path())
            .env("REYIN_DATA_DIR", from_variable.path());
        if let Some(flag) = flag {
            command.arg("--data-dir").arg(flag);
        }
        command.args(["--json", "jobs", "--all"]).output().unwrap()
    };

    assert_exit(&list_jobs(None), 0);
    assert!(
        has_entries(from_variable.path()),
        "the variable's folder was not used"
    );
    assert!(!has_entries(home.path()), "the default folder was used");

    let before = std::fs::read_dir(from_variable.path()).unwrap().count();
    assert_exit(&list_jobs(Some(from_flag.path())), 0);
    assert!(
        has_entries(from_flag.path()),
        "the flag's folder was not used"
    );
    assert_eq!(
        std::fs::read_dir(from_variable.path()).unwrap().count(),
        before,
        "the variable's folder was used although the flag was given"
    );
}

/// With neither the flag nor the variable, the command line still keeps its data where it always
/// did (the literal folders of each platform), whatever else the rule now serves.
#[cfg(not(windows))]
#[test]
fn without_flag_or_variable_the_cli_keeps_its_old_folder() {
    let home = tempfile::tempdir().unwrap();
    let output = reyin()
        .env("HOME", home.path())
        .env_remove("REYIN_DATA_DIR")
        .args(["--json", "jobs", "--all"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    let expected = if cfg!(target_os = "macos") {
        home.path().join("Library/Application Support/Reyin")
    } else {
        home.path().join(".local/share/reyin")
    };
    assert!(has_entries(&expected), "nothing in {}", expected.display());
}

/// An empty variable is the same as none: the default applies (as it does in the editor).
/// Not on Windows: the default there comes from the system, not from `HOME`, so this would write
/// to the real folder of whoever runs the tests. The unit tests of `reyin-paths` cover the rule.
#[cfg(not(windows))]
#[test]
fn an_empty_data_dir_variable_is_ignored() {
    let home = tempfile::tempdir().unwrap();
    let output = reyin()
        .env("HOME", home.path())
        .env("REYIN_DATA_DIR", "")
        .args(["--json", "jobs", "--all"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    assert!(has_entries(home.path()), "the default folder was not used");
}

/// Any write error other than a closed pipe is reported and exits 1 (`/dev/full` is Linux only).
#[cfg(target_os = "linux")]
#[test]
fn a_full_stdout_is_reported_and_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    let output = reyin()
        .arg("--data-dir")
        .arg(dir.path())
        .args(["template", "list"])
        .stdout(
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot write the output"));
}

/// `reyin` without `--sim`, so a saved TCP printer is really dialled, with one saved at `address`.
fn reyin_with_tcp_printer(data_dir: &std::path::Path, address: &str) -> std::process::Command {
    let added = run_plain(
        data_dir,
        &[
            "add",
            "--transport",
            "tcp",
            "--address",
            address,
            "--profile",
            "generic-zpl-203",
        ],
    );
    assert_exit(&added, 0);
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reyin"));
    command.arg("--data-dir").arg(data_dir);
    command
}

fn run_plain(data_dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_reyin"))
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .unwrap()
}

/// `print --raw --wait` of a one-line file. A printer nobody answers is retried for about half a
/// minute before the job pauses, so the wait is longer than that.
fn print_raw_wait(
    mut command: std::process::Command,
    work: &std::path::Path,
) -> std::process::Output {
    let file = work.join("one.zpl");
    std::fs::write(&file, "^XA^FDhi^FS^XZ").unwrap();
    command
        .args(["print", "--raw", "--wait", "--timeout", "90"])
        .arg(&file)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A printer on this computer at a port that is not a printer port is refused before any
/// connection; the person is told why, in `print` and in `status`, and nothing says "internal".
#[test]
fn a_refused_loopback_port_is_named_in_print_and_status() {
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let command = reyin_with_tcp_printer(dir.path(), "127.0.0.1:19102");
    let printed = print_raw_wait(command, work.path());
    assert_exit(&printed, 3);
    let said = text(&printed.stderr);
    assert!(said.contains("9100 to 9109, 515 and 631"), "{said}");
    assert!(
        !said.to_lowercase().contains("internal") && !text(&printed.stdout).contains("internal"),
        "{said}"
    );
    assert!(text(&printed.stdout).trim_end().ends_with("\tfailed"));

    let status = run_plain(dir.path(), &["status"]);
    assert_exit(&status, 0);
    assert!(text(&status.stderr).contains("9100 to 9109, 515 and 631"));
    // The lines scripts read stay as they were.
    assert!(text(&status.stdout).starts_with("tcp:127.0.0.1:19102\t"));

    // The JSON documents carry no new text: a caller reading them sees what it always saw.
    let status = run_plain(dir.path(), &["--json", "status"]);
    assert!(!text(&status.stderr).contains("9100 to 9109"));
}

/// The refusal is the same for every port outside the printer ports, and a printer port is not
/// called refused.
#[test]
fn only_ports_outside_the_printer_ports_are_called_refused() {
    let dir = tempfile::tempdir().unwrap();
    for port in [9099u16, 9110, 514, 632, 80, 65535] {
        reyin_with_tcp_printer(dir.path(), &format!("127.0.0.1:{port}"));
    }
    let said = text(&run_plain(dir.path(), &["status"]).stderr);
    assert_eq!(
        said.matches("9100 to 9109, 515 and 631").count(),
        6,
        "{said}"
    );

    let other = tempfile::tempdir().unwrap();
    for address in [
        "127.0.0.1:9100",
        "127.0.0.1:9109",
        "127.0.0.1:515",
        "127.0.0.1:631",
        "10.0.0.5:8080",
    ] {
        reyin_with_tcp_printer(other.path(), address);
    }
    let said = text(&run_plain(other.path(), &["status"]).stderr);
    assert!(!said.contains("9100 to 9109"), "{said}");
}

/// `status PRINTER` names the refusal too, although the printer then answers offline (exit 5 as
/// before, and the same JSON error). The note carries the printer's id, so two printers of one
/// profile can be told apart, and `--sim` (no connection is made) writes no refusal sentence.
#[test]
fn status_of_a_named_printer_says_why_and_keeps_its_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    reyin_with_tcp_printer(dir.path(), "127.0.0.1:19102");
    reyin_with_tcp_printer(dir.path(), "127.0.0.1:19103");
    let named = run_plain(dir.path(), &["status", "tcp:127.0.0.1:19102"]);
    assert_exit(&named, 5);
    let said = text(&named.stderr);
    assert!(said.contains("9100 to 9109, 515 and 631"), "{said}");
    assert!(said.contains("tcp:127.0.0.1:19102: "), "{said}");
    assert!(!said.contains("19103"), "{said}");
    assert!(text(&named.stdout).is_empty());

    let json = run_plain(dir.path(), &["--json", "status", "tcp:127.0.0.1:19102"]);
    assert_exit(&json, 5);
    assert!(!text(&json.stderr).contains("9100 to 9109"));

    let sim = run_plain(dir.path(), &["--sim", "status"]);
    assert!(!text(&sim.stderr).contains("9100 to 9109"));
}

/// A paused job's reason reaches the text output of `print --wait` and `status`, not only
/// `--json` and the journal.
#[test]
fn a_paused_jobs_reason_is_in_the_text_of_print_and_status() {
    // Nobody may answer on this printer port, or the print would complete.
    if std::net::TcpStream::connect("127.0.0.1:9107").is_ok() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let command = reyin_with_tcp_printer(dir.path(), "127.0.0.1:9107");
    let printed = print_raw_wait(command, work.path());
    assert_exit(&printed, 4);
    assert!(text(&printed.stdout).trim_end().ends_with("\tpaused"));
    let said = text(&printed.stderr);
    assert!(
        said.contains("is paused: the printer could not be reached"),
        "{said}"
    );

    let said = text(&run_plain(dir.path(), &["status"]).stderr);
    assert!(
        said.contains("is paused: the printer could not be reached"),
        "{said}"
    );
    let named = run_plain(dir.path(), &["status", "tcp:127.0.0.1:9107"]);
    let said = text(&named.stderr);
    assert!(
        said.contains("is paused: the printer could not be reached"),
        "{said}"
    );
}
