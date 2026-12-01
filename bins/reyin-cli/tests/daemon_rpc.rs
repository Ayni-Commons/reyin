//! `reyin daemon` against a real `reyind` control socket.
//!
//! The daemon control surface is Unix-only, so this test is too (linking `reyind`
//! from the CLI's Windows test build would trip its `compile_error!`). It starts an
//! in-process daemon with the simulator print engine, then drives the CLI client
//! binary against the real JSON-RPC socket and token file.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;
use common::*;

use std::path::Path;
use std::process::Output;

fn cli(data_dir: &Path, args: &[&str]) -> Output {
    run(data_dir, args)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_commands_talk_to_the_real_control_socket() {
    let dir = tempfile::tempdir().unwrap();
    let config = reyind::config::Config {
        data_dir: dir.path().to_path_buf(),
        ipp: reyind::config::IppSection {
            bind: vec!["127.0.0.1:0".parse().unwrap()],
            tls: reyind::config::TlsSection {
                mode: "disabled".to_string(),
                cert: None,
                key: None,
            },
            ..Default::default()
        },
        control: reyind::config::ControlSection {
            socket: Some(dir.path().join("reyind.sock")),
            require_token: true,
            ..Default::default()
        },
        // Automation on, so `status` carries the optional `automation` object and the
        // schema check below covers it (a status change must not break this client).
        automation: reyind::config::AutomationSection {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let daemon = reyind::daemon::start(&config, true, false)
        .await
        .expect("daemon start");
    let data_dir = dir.path().to_path_buf();

    // status
    let run_dir = data_dir.clone();
    let status =
        tokio::task::spawn_blocking(move || cli(&run_dir, &["--json", "daemon", "status"]))
            .await
            .unwrap();
    assert_exit(&status, 0);
    let value = json(&status);
    assert_schema("daemon.schema.json", &value);
    assert_eq!(value["mode"], "print-server");
    assert_eq!(value["automation"]["paused"], false);
    assert_eq!(value["automation"]["listening"], false);
    assert_eq!(value["printers"], 1);
    assert!(!value["ipp_addrs"].as_array().unwrap().is_empty());

    // printers
    let run_dir = data_dir.clone();
    let printers =
        tokio::task::spawn_blocking(move || cli(&run_dir, &["--json", "daemon", "printers"]))
            .await
            .unwrap();
    assert_exit(&printers, 0);
    let value = json(&printers);
    assert_schema("daemon.schema.json", &value);
    let printers = value.as_array().unwrap();
    assert_eq!(printers.len(), 1);
    let printer = printers[0]["id"].as_str().unwrap().to_string();

    // add / forget a manual printer through the daemon RPC
    let run_dir = data_dir.clone();
    let added = tokio::task::spawn_blocking(move || {
        cli(
            &run_dir,
            &[
                "--json",
                "daemon",
                "add",
                "--transport",
                "tcp",
                "--address",
                "10.0.0.9:9100",
                "--profile",
                "generic-zpl-203",
            ],
        )
    })
    .await
    .unwrap();
    assert_exit(&added, 0);
    let added = json(&added);
    assert_schema("setup-apply.schema.json", &added);
    let manual = added["printer"]["id"].as_str().unwrap().to_owned();
    let run_dir = data_dir.clone();
    let manual_for_forget = manual.clone();
    let forgotten = tokio::task::spawn_blocking(move || {
        cli(
            &run_dir,
            &["--json", "daemon", "forget", &manual_for_forget],
        )
    })
    .await
    .unwrap();
    assert_exit(&forgotten, 0);
    assert_schema("forget.schema.json", &json(&forgotten));
    assert_eq!(json(&forgotten)["forgotten"], manual);

    // share on / off
    let run_dir = data_dir.clone();
    let printer_on = printer.clone();
    let shared = tokio::task::spawn_blocking(move || {
        cli(&run_dir, &["--json", "daemon", "share", &printer_on, "on"])
    })
    .await
    .unwrap();
    assert_exit(&shared, 0);
    assert_schema("daemon.schema.json", &json(&shared));
    assert_eq!(json(&shared)["shared"], true);

    let run_dir = data_dir.clone();
    let printer_off = printer.clone();
    let unshared = tokio::task::spawn_blocking(move || {
        cli(
            &run_dir,
            &["--json", "daemon", "share", &printer_off, "off"],
        )
    })
    .await
    .unwrap();
    assert_exit(&unshared, 0);
    assert_eq!(json(&unshared)["shared"], false);

    // pair is an explicit unsupported error for now (exit 1)
    let run_dir = data_dir.clone();
    let pair = tokio::task::spawn_blocking(move || cli(&run_dir, &["--json", "daemon", "pair"]))
        .await
        .unwrap();
    assert_exit(&pair, 1);
    assert_eq!(json(&pair)["error"]["code"], 1);

    // A wrong control token is a permission error (exit 5).
    std::fs::write(dir.path().join("control.token"), "not-the-token").unwrap();
    let run_dir = data_dir.clone();
    let denied =
        tokio::task::spawn_blocking(move || cli(&run_dir, &["--json", "daemon", "printers"]))
            .await
            .unwrap();
    assert_exit(&denied, 5);
    assert_eq!(json(&denied)["error"]["code"], 5);

    daemon.shutdown().await;
}
