// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The command line against the real daemon parts: the real `reyin` binary, the real control
//! socket, the real webhook listener, the printer emulator the scenario counts labels on.
//!
//! The binary is found next to the test executable (`target/<profile>/reyin`). It is built by
//! `cargo build -p reyin-cli --bin reyin`; a missing binary fails the scenario loudly (never a
//! skip, so a suite that cannot reach the command line cannot pass). Everything a person has to
//! type (resume, release, approve, confirm a run, resolve a run, purge) runs on a
//! pseudo-terminal; everything a script may do runs on pipes.
//!
//! `reyin batch` is not forwarded to the daemon (it runs in the process and refuses while the
//! daemon holds the data directory), so the batch scenarios drive it on its own simulator and
//! the daemon scenarios start and release a flow's batch over the control socket.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use reyin_e2e_batch_automation::*;
use serde_json::{Value, json};

use crate::m6::{SETTLE, loop_until_state};
use crate::pty::{self, Streams};

// ---- the binary and how to run it ------------------------------------------------------------

/// The `reyin` binary built next to this test executable; panics with the build command when it
/// is missing.
fn binary() -> PathBuf {
    let exe = std::env::current_exe().expect("the path of the test executable");
    let profile_dir = exe
        .parent()
        .and_then(Path::parent)
        .expect("the target profile directory");
    let name = if cfg!(windows) { "reyin.exe" } else { "reyin" };
    let path = profile_dir.join(name);
    assert!(
        path.is_file(),
        "the reyin binary is missing at {}: build it with `cargo build -p reyin-cli --bin reyin` \
         (the same profile as this test) and run the scenario again; it is never skipped",
        path.display()
    );
    path
}

/// A `reyin` command for the data directory of `w` (the daemon's own).
fn reyin(w: &World, args: &[&str]) -> Command {
    let mut c = Command::new(binary());
    c.arg("--data-dir").arg(&w.data).args(args);
    c
}

/// Runs the command on pipes (standard input closed): what a script does.
async fn cli(w: &World, args: &[&str]) -> Output {
    let mut c = reyin(w, args);
    c.stdin(Stdio::null());
    tokio::task::spawn_blocking(move || c.output().expect("run the reyin binary"))
        .await
        .unwrap()
}

/// Runs the command with standard input a pipe that already holds `typed`: a script that knows
/// the right word. The command may refuse and exit before it reads, so a broken pipe is ignored.
async fn piped(w: &World, args: &[&str], typed: &str) -> Output {
    let mut c = reyin(w, args);
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let typed = typed.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut child = c.spawn().expect("run the reyin binary");
        let _ = child.stdin.take().unwrap().write_all(typed.as_bytes());
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

/// Runs the command on a pseudo-terminal. `typed` is sent once the prompt shows `wait_for`;
/// returns the exit code and what the terminal showed.
async fn on_terminal(w: &World, args: &[&str], wait_for: &str, typed: &str) -> (i32, String) {
    let command = reyin(w, args);
    let (wait_for, typed) = (wait_for.to_owned(), typed.to_owned());
    tokio::task::spawn_blocking(move || {
        let mut terminal = pty::spawn(command, Streams::All);
        let mut seen = String::new();
        assert!(
            terminal.read_until(&wait_for, &mut seen),
            "no prompt {wait_for:?} in {seen:?}"
        );
        terminal.master.write_all(typed.as_bytes()).unwrap();
        terminal.finish(seen)
    })
    .await
    .unwrap()
}

/// A person types `typed` at the confirmation prompt of the command.
async fn typed(w: &World, args: &[&str], typed: &str) -> (i32, String) {
    on_terminal(w, args, "to continue", typed).await
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("the command ended by itself")
}

fn text(out: &Output) -> String {
    format!(
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The command has no `--yes`: the parser refuses the flag by name (a refusal, not a prompt).
fn assert_unknown_yes(out: &Output) {
    assert_ne!(code(out), 0, "{}", text(out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unexpected argument '--yes'"),
        "there is no --yes: {}",
        text(out)
    );
}

/// A script was refused because the command needs a person at a terminal (not for another
/// reason, such as a quarantine): the refusal says so.
fn assert_needs_a_terminal(out: &Output) {
    assert_ne!(code(out), 0, "{}", text(out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("terminal"),
        "the refusal names the terminal: {}",
        text(out)
    );
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", text(out)))
}

/// Writes a flow file the command line can read.
fn flow_file(w: &World, name: &str, flow: &Value) -> String {
    let path = w.root.join(name);
    std::fs::write(&path, flow.to_string()).unwrap();
    path.to_str().unwrap().to_owned()
}

/// The bindings of the example flow, as flags.
const BIND: [&str; 6] = [
    "--bind",
    "connection:shop=shop",
    "--bind",
    "printer:label-printer=label-printer",
    "--bind",
    "template:shipping-label=shipping-label",
];

fn with<'a>(head: &[&'a str], tail: &[&'a str]) -> Vec<&'a str> {
    head.iter().chain(tail).copied().collect()
}

async fn flow_get(w: &World, flow: &str) -> Value {
    let out = cli(w, &["--json", "flow", "get", flow]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    json_of(&out)
}

async fn paused(w: &World) -> bool {
    let out = cli(w, &["--json", "automation", "status"]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    let v = json_of(&out);
    v["paused"]
        .as_bool()
        .unwrap_or_else(|| panic!("`automation status` does not say whether it is paused: {v}"))
}

async fn quarantined(w: &World, connection: &str) -> bool {
    w.ok("connection.get", json!({"connection": connection}))
        .await["quarantined"]
        == true
}

/// A person releases the quarantined connection and confirms the run that waits, at a terminal.
/// The release can wake the waiting run, which hits its cap again and quarantines the connection
/// once more before the confirmation arrives; the daemon then refuses the confirmation and the
/// person releases again (the open engine question recorded in the checklist). Bounded.
async fn release_and_confirm_run_at_a_terminal(w: &World, run: &str) {
    w.await_quarantine("shop").await;
    for _ in 0..20 {
        let (c, shown) = typed(w, &["hooks", "release", "shop"], "RELEASE shop\n").await;
        assert_eq!(c, 0, "release: {shown}");
        let (c, shown) = typed(w, &["flow", "confirm-run", run], &format!("{run}\n")).await;
        if c == 0 {
            return;
        }
        assert!(
            quarantined(w, "shop").await,
            "a confirmation may be refused only by a new quarantine: {shown}"
        );
        w.await_quarantine("shop").await;
    }
    panic!("the run {run} could not be confirmed at a terminal");
}

// ---- batch (in this process, on the simulator) ----------------------------------------------

const CSV: &str = "asset_id,owner\nNB-2026-014,Ann\nNB-2026-015,Bob\nNB-2026-016,Cy\n";

fn batch_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("d.csv"), CSV).unwrap();
    dir
}

/// `reyin --sim [--sim-fault SPEC] --json batch run ... --copies 2 --yes --wait` on its own data
/// directory (the printer is the in-process simulator, which stops after `paper_out` labels).
fn batch_run(dir: &Path, paper_out: Option<u32>) -> Output {
    let mut c = Command::new(binary());
    c.arg("--sim");
    if let Some(n) = paper_out {
        c.arg("--sim-fault")
            .arg(format!("paper-out-after-labels={n}"));
    }
    c.arg("--data-dir")
        .arg(dir.join("data"))
        .args(["--json", "batch", "run"])
        .arg(dir.join("d.csv"))
        .args([
            "--template",
            "builtin:asset-tag",
            "--accept-proposal",
            "--copies",
            "2",
            "--yes",
            "--wait",
        ])
        .stdin(Stdio::null());
    c.output().expect("run the reyin binary")
}

#[test]
fn cli_batch_run_prints_rows_times_copies_on_the_simulator() {
    let dir = batch_dir();
    // The plan says 3 rows times 2 copies is 6 physical labels.
    let plan = Command::new(binary())
        .args(["--sim", "--data-dir"])
        .arg(dir.path().join("data"))
        .args(["--json", "batch", "plan"])
        .arg(dir.path().join("d.csv"))
        .args(["--template", "builtin:asset-tag", "--accept-proposal"])
        .args(["--copies", "2"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(code(&plan), 0, "{}", text(&plan));
    let plan = json_of(&plan);
    assert_eq!(
        (plan["ready"].as_u64(), plan["physical_labels"].as_u64()),
        (Some(3), Some(6))
    );

    // The simulator trips its paper-out fault after N labels reach it. Seven labels of room: the
    // run completes, so fewer than seven labels were sent. Six: the fault trips, so at least six
    // were sent. Together: exactly rows times copies, not rows (3) and not more.
    let done = batch_run(dir.path(), Some(7));
    assert_eq!(code(&done), 0, "{}", text(&done));
    let done = json_of(&done);
    assert_eq!(done["state"], "completed");
    assert_eq!(done["counts"]["printed"], 3);
    assert_eq!(
        done["origin"], "unattended",
        "--yes is a script, never a person"
    );

    let tight = tempfile::tempdir().unwrap();
    std::fs::write(tight.path().join("d.csv"), CSV).unwrap();
    let out = batch_run(tight.path(), Some(6));
    assert_eq!(
        code(&out),
        4,
        "the sixth label trips the fault: {}",
        text(&out)
    );
    assert_eq!(json_of(&out)["state"], "paused");

    // The same batch with three labels of room stops after two rows (two copies each).
    let short = tempfile::tempdir().unwrap();
    std::fs::write(short.path().join("d.csv"), CSV).unwrap();
    let out = batch_run(short.path(), Some(5));
    assert_eq!(code(&out), 4, "{}", text(&out));
    let v = json_of(&out);
    assert_eq!(
        (v["state"].clone(), v["counts"]["printed"].clone()),
        (json!("paused"), json!(2))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_batch_refused_while_the_daemon_holds_the_lock() {
    let mut w = World::plain().await;
    std::fs::write(w.root.join("d.csv"), CSV).unwrap();
    let run = |w: &World| {
        let mut c = Command::new(binary());
        c.arg("--sim")
            .arg("--data-dir")
            .arg(&w.data)
            .args(["--json", "batch", "run"])
            .arg(w.root.join("d.csv"))
            .args([
                "--template",
                "builtin:asset-tag",
                "--accept-proposal",
                "--yes",
                "--wait",
            ])
            .stdin(Stdio::null());
        c
    };
    let mut c = run(&w);
    let out = tokio::task::spawn_blocking(move || c.output().unwrap())
        .await
        .unwrap();
    assert_eq!(code(&out), 2, "{}", text(&out));
    let message = json_of(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    // The command line cuts a long message (the data directory of a temporary world is long), so
    // the end of the sentence can be missing; the start names the directory and the daemon. A
    // wording point for the product, not a defect of the refusal (exit 2, nothing started).
    assert!(
        message.contains("is in use by the reyin daemo"),
        "the message says a daemon holds the directory: {message}"
    );
    assert_eq!(w.labels(), 0);
    assert!(
        w.batches().await.is_empty(),
        "nothing was started in the daemon either"
    );

    // The positive control: it is the daemon's hold that refuses. With the daemon stopped, the
    // same command on the same directory is no longer refused: it starts a batch. (It stops at
    // once, exit 4, because the printer the daemon had registered is not the in-process
    // simulator; that is not what is under test.)
    w.stop().await;
    let mut c = run(&w);
    let out = tokio::task::spawn_blocking(move || c.output().unwrap())
        .await
        .unwrap();
    assert_ne!(code(&out), 2, "{}", text(&out));
    assert!(
        json_of(&out)["batch"].is_string(),
        "a batch was started: {}",
        text(&out)
    );
    w.finish().await;
}

// ---- flows: put or import, approve, enable, deliver ------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_import_bind_approve_enable_then_signed_delivery_prints_once() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    let file = flow_file(&w, "example.reyinflow.json", &example_versioned());

    // `put` holds content that is not a continuation: nothing is stored, nothing can be enabled.
    let out = cli(&w, &["--json", "flow", "put", &file]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert_eq!(json_of(&out)["state"], "imported_inactive");
    let out = cli(&w, &["flow", "enable", EXAMPLE_ID]).await;
    assert_ne!(
        code(&out),
        0,
        "a held revision cannot be enabled: {}",
        text(&out)
    );
    let held = flow_get(&w, EXAMPLE_ID).await;
    assert_eq!(held["state"], "imported_inactive", "{held}");

    // Approval is a person's act, with the bindings in the same command.
    let approve = with(&["flow", "approve", EXAMPLE_ID], &BIND);
    let out = cli(&w, &approve).await;
    assert_needs_a_terminal(&out);
    let (c, shown) = typed(&w, &approve, "yes\n").await;
    assert_ne!(c, 0, "the wrong text approves nothing: {shown}");
    assert!(
        shown.contains("connection") || shown.contains("shop"),
        "the person is shown what the flow can do: {shown}"
    );
    assert_eq!(flow_get(&w, EXAMPLE_ID).await["state"], "imported_inactive");
    let (c, shown) = typed(&w, &approve, &format!("{EXAMPLE_ID}\n")).await;
    assert_eq!(c, 0, "{shown}");
    let got = flow_get(&w, EXAMPLE_ID).await;
    assert_eq!(got["state"], "active_revision", "{got}");
    assert_eq!(
        got["enabled"], false,
        "approval stores the flow disabled: {got}"
    );

    // Disabled: a signed delivery is recorded and prints nothing.
    assert_eq!(
        shop.deliver("a-disabled", &order_rev(1)).await.status(),
        200
    );
    w.drained().await;
    w.expect_labels(0, SETTLE).await.unwrap();
    assert!(w.history(EXAMPLE_ID).await.is_empty());

    let out = cli(&w, &["--json", "flow", "enable", EXAMPLE_ID]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert_eq!(shop.deliver("a-1", &order_rev(2)).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    // A resend of the same delivery makes no second label.
    assert_eq!(shop.deliver("a-1", &order_rev(2)).await.status(), 200);
    w.drained().await;
    assert_eq!(w.history(EXAMPLE_ID).await.len(), 1);
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;
}

/// CA-19 and CA-29 as built: `flow import` only holds the flow (`imported_inactive`), nothing is
/// stored, and `flow enable` is refused until a person approves it at a terminal. A script that
/// holds the token cannot put an author's file live through the command line: approval needs the
/// typed flow id, and the daemon refuses to enable a revision that was never approved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_import_then_enable_is_refused_until_approved() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    let file = flow_file(&w, "example.reyinflow.json", &example_versioned());

    let out = cli(&w, &with(&["--json", "flow", "import", &file], &BIND)).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    let imported = json_of(&out);
    assert_eq!(imported["enabled"], false, "{imported}");
    assert_eq!(
        imported["state"], "imported_inactive",
        "an import is held: {imported}"
    );
    let got = flow_get(&w, EXAMPLE_ID).await;
    assert_eq!(
        got["state"], "imported_inactive",
        "nothing is stored: {got}"
    );
    assert_eq!(got["approved"], false, "{got}");

    // Enabling is refused, and the refusal names the command that goes on.
    let out = cli(&w, &["flow", "enable", EXAMPLE_ID]).await;
    assert_ne!(code(&out), 0, "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("approval_required"), "{shown}");
    assert!(
        shown.contains(&format!("reyin flow approve {EXAMPLE_ID}")),
        "{shown}"
    );
    assert_eq!(flow_get(&w, EXAMPLE_ID).await["enabled"], false);
    // A delivery for the held flow starts nothing (another order, so the later one is not a
    // repeat of it).
    assert_eq!(
        shop.deliver("i-0", &order_with_id(9500)).await.status(),
        200
    );
    w.expect_labels(0, SETTLE).await.unwrap();

    // A script cannot approve it, and a wrong answer at a terminal does not either.
    let approve = with(&["flow", "approve", EXAMPLE_ID], &BIND);
    let out = piped(&w, &approve, &format!("{EXAMPLE_ID}\n")).await;
    assert_needs_a_terminal(&out);
    let (c, shown) = typed(&w, &approve, "yes\n").await;
    assert_ne!(c, 0, "{shown}");
    assert!(!shown.contains("approved\t"), "{shown}");
    assert_eq!(flow_get(&w, EXAMPLE_ID).await["state"], "imported_inactive");

    // The person types the flow id: stored, approved, still disabled.
    let (c, shown) = typed(&w, &approve, &format!("{EXAMPLE_ID}\n")).await;
    assert_eq!(c, 0, "{shown}");
    assert!(shown.contains("approved\t"), "{shown}");
    let got = flow_get(&w, EXAMPLE_ID).await;
    assert_eq!(
        (
            got["state"].clone(),
            got["approved"].clone(),
            got["enabled"].clone()
        ),
        (json!("active_revision"), json!(true), json!(false)),
        "{got}"
    );

    // Now enabling works, and a signed delivery prints once.
    let out = cli(&w, &["--json", "flow", "enable", EXAMPLE_ID]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert_eq!(flow_get(&w, EXAMPLE_ID).await["enabled"], true);
    assert_eq!(shop.deliver("i-1", &order_rev(1)).await.status(), 200);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    w.finish().await;
}

/// `flow import` and the approval at a terminal, as a person does it from the command line.
async fn import_and_approve_at_a_terminal(w: &World, file: &str) {
    assert_eq!(
        code(&cli(w, &with(&["flow", "import", file], &BIND)).await),
        0
    );
    let (c, shown) = typed(
        w,
        &with(&["flow", "approve", EXAMPLE_ID], &BIND),
        &format!("{EXAMPLE_ID}\n"),
    )
    .await;
    assert_eq!(c, 0, "{shown}");
}

// ---- an over-cap run --------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_over_cap_run_waits_then_confirm_run_prints_once() {
    // Without `auto_start`: even a confirmed run only queues a batch that a person releases.
    let w = World::plain().await;
    let shop = w.shop();
    let file = flow_file(&w, "big.reyinflow.json", &example_copies(5));
    import_and_approve_at_a_terminal(&w, &file).await;
    assert_eq!(code(&cli(&w, &["flow", "enable", EXAMPLE_ID]).await), 0);
    assert_eq!(shop.deliver("big-1", &order_body()).await.status(), 200);
    let runs = loop_until_state(&w, "awaiting_confirmation").await;
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();
    w.expect_labels(0, SETTLE).await.unwrap();
    assert!(w.batches().await.is_empty());

    // The state is visible from the command line.
    let out = cli(&w, &["--json", "flow", "status", &run]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert_eq!(json_of(&out)["state"], "awaiting_confirmation");

    // A script cannot confirm it, and a wrong answer at a terminal does not either.
    let out = cli(&w, &["flow", "confirm-run", &run]).await;
    assert_needs_a_terminal(&out);
    let out = piped(&w, &["flow", "confirm-run", &run], &format!("{run}\n")).await;
    assert_needs_a_terminal(&out);
    w.await_quarantine("shop").await;
    let (c, shown) = typed(&w, &["flow", "confirm-run", &run], "ok\n").await;
    assert_ne!(c, 0, "{shown}");
    assert_eq!(
        w.history(EXAMPLE_ID).await[0]["state"],
        "awaiting_confirmation"
    );
    w.expect_labels(0, SETTLE).await.unwrap();

    // The cap hit quarantined the connection (FL-65): a person releases it, then confirms.
    release_and_confirm_run_at_a_terminal(&w, &run).await;
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(0, SETTLE).await.unwrap();
    // `reyin batch` is not forwarded to the daemon: the batch the run queued is released over the
    // control socket, and its five labels print once.
    w.release_all().await;
    w.expect_labels(5, SETTLE).await.unwrap();
    w.finish().await;
}

// ---- the kill switch, quarantine and their release ---------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_kill_switch_and_release_need_a_terminal() {
    let w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;

    // The kill switch needs no terminal and no confirmation.
    let out = cli(&w, &["--json", "automation", "pause"]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert!(paused(&w).await);
    assert_eq!(shop.deliver("k-1", &order_rev(1)).await.status(), 200);
    stays(
        std::time::Duration::from_millis(800),
        "nothing prints while paused",
        || w.labels() == 0,
    )
    .await;
    assert_eq!(w.pending_deliveries().await, 1);

    // Resume is a person's act: no flag, no pipe, no wrong word.
    let out = cli(&w, &["automation", "resume"]).await;
    assert_needs_a_terminal(&out);
    // A pipe that holds the right word is still not a person.
    let out = piped(&w, &["automation", "resume"], "RESUME\n").await;
    assert_needs_a_terminal(&out);
    assert!(paused(&w).await, "a piped RESUME did not resume");
    let out = cli(&w, &["automation", "resume", "--yes"]).await;
    assert_unknown_yes(&out);
    let (c, shown) = typed(&w, &["automation", "resume"], "resume\n").await;
    assert_eq!(c, 1, "{shown}");
    assert!(paused(&w).await, "still paused");
    w.expect_labels(0, SETTLE).await.unwrap();
    let (c, shown) = typed(&w, &["automation", "resume"], "RESUME\n").await;
    assert_eq!(c, 0, "{shown}");
    assert!(!paused(&w).await);
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();

    // Quarantine is as easy as pause; release is a person's act.
    let out = cli(&w, &["--json", "hooks", "quarantine", "shop"]).await;
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert!(quarantined(&w, "shop").await);
    assert_eq!(shop.deliver("k-2", &order_rev(2)).await.status(), 200);
    w.drained().await;
    w.expect_labels(1, SETTLE).await.unwrap();
    let out = cli(&w, &["hooks", "release", "shop"]).await;
    assert_needs_a_terminal(&out);
    let out = piped(&w, &["hooks", "release", "shop"], "RELEASE shop\n").await;
    assert_needs_a_terminal(&out);
    assert!(
        quarantined(&w, "shop").await,
        "a piped RELEASE did not release"
    );
    let out = cli(&w, &["hooks", "release", "shop", "--yes"]).await;
    assert_unknown_yes(&out);
    let (c, shown) = typed(&w, &["hooks", "release", "shop"], "RELEASE\n").await;
    assert_eq!(c, 1, "{shown}");
    assert!(quarantined(&w, "shop").await, "still quarantined");
    let (c, shown) = typed(&w, &["hooks", "release", "shop"], "RELEASE shop\n").await;
    assert_eq!(c, 0, "{shown}");
    assert!(!quarantined(&w, "shop").await);
    // The delivery recorded during the quarantine is not replayed; a new order prints once.
    w.drained().await;
    w.expect_labels(1, SETTLE).await.unwrap();
    assert_eq!(shop.deliver("k-3", &order_rev(3)).await.status(), 200);
    w.settled(EXAMPLE_ID, 2).await;
    w.expect_labels(2, SETTLE).await.unwrap();
    w.finish().await;
}

// ---- purge ------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_purge_then_pending_delivery_never_prints() {
    const BODY_CANARY: &str = "E2E-CLI-PURGE-BODY-CANARY-4408";
    let mut w = World::start(Options {
        auto_start: true,
        ..Options::default()
    })
    .await;
    let shop = w.shop();
    w.import(&example_versioned()).await;
    w.enable(EXAMPLE_ID).await;
    assert_eq!(code(&cli(&w, &["automation", "pause"]).await), 0);
    assert_eq!(
        shop.deliver("pg-1", &order_with_note(BODY_CANARY))
            .await
            .status(),
        200
    );
    assert_eq!(w.pending_deliveries().await, 1);
    assert!(
        !scan::hits(&w.data, BODY_CANARY, &[w.data.join("secrets")]).is_empty(),
        "the scan can see a held body"
    );

    // Without a terminal and without --yes: refused, nothing changes.
    let out = cli(&w, &["hooks", "purge", "shop"]).await;
    assert_ne!(code(&out), 0, "{}", text(&out));
    assert_eq!(w.pending_deliveries().await, 1);
    // At a terminal the person is told the pending delivery will not print; the wrong word
    // declines.
    let (c, shown) = typed(&w, &["hooks", "purge", "shop"], "purge\n").await;
    assert_eq!(c, 1, "{shown}");
    assert!(shown.contains("will not print"), "{shown}");
    assert!(
        shown.contains("1 pending"),
        "the prompt counts the pending delivery: {shown}"
    );
    assert_eq!(w.pending_deliveries().await, 1);
    // The typed word purges.
    let (c, shown) = typed(&w, &["hooks", "purge", "shop"], "PURGE shop\n").await;
    assert_eq!(c, 0, "{shown}");
    assert_eq!(w.pending_deliveries().await, 0);
    let states: Vec<_> = w
        .deliveries()
        .await
        .iter()
        .map(|d| d["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(states, vec!["dropped_operator"]);

    // Resume, restart: the purged delivery never prints.
    let (c, shown) = typed(&w, &["automation", "resume"], "RESUME\n").await;
    assert_eq!(c, 0, "{shown}");
    w.restart().await;
    w.drained().await;
    stays(
        std::time::Duration::from_millis(800),
        "a purged delivery does not print",
        || w.labels() == 0,
    )
    .await;
    assert!(w.history(EXAMPLE_ID).await.is_empty());
    // The positive control: a new order prints once.
    assert_eq!(
        w.shop()
            .deliver("pg-2", &order_with_id(9400))
            .await
            .status(),
        200
    );
    w.settled(EXAMPLE_ID, 1).await;
    w.expect_labels(1, SETTLE).await.unwrap();
    let data = w.data.clone();
    w.stop().await;
    let hits = scan::hits(&data, BODY_CANARY, &[data.join("secrets")]);
    assert!(hits.is_empty(), "a purged body is still in {hits:?}");
    w.finish().await;
}

// ---- resolve after a restart -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_resolve_retry_after_restart() {
    let mut w = World::plain().await;
    let file = flow_file(&w, "big.reyinflow.json", &example_copies(5));
    import_and_approve_at_a_terminal(&w, &file).await;
    assert_eq!(code(&cli(&w, &["flow", "enable", EXAMPLE_ID]).await), 0);
    assert_eq!(
        w.shop()
            .deliver("rs-1", &order_with_id(9501))
            .await
            .status(),
        200
    );
    let runs = loop_until_state(&w, "awaiting_confirmation").await;
    let run = runs[0]["run_id"].as_str().unwrap().to_owned();
    w.await_quarantine("shop").await;
    w.restart().await;
    for _ in 0..200 {
        let out = cli(&w, &["--json", "flow", "status", &run]).await;
        if code(&out) == 0 && json_of(&out)["state"] == "interrupted" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let out = cli(&w, &["--json", "flow", "status", &run]).await;
    assert_eq!(json_of(&out)["state"], "interrupted", "{}", text(&out));
    w.expect_labels(0, SETTLE).await.unwrap();

    // A script cannot decide it; a wrong answer decides nothing.
    let out = cli(&w, &["flow", "resolve", &run, "retry"]).await;
    assert_needs_a_terminal(&out);
    let (c, shown) = typed(&w, &["flow", "resolve", &run, "retry"], "no\n").await;
    assert_ne!(c, 0, "{shown}");
    assert!(
        shown.contains("print twice") || shown.contains("twice"),
        "the person is warned: {shown}"
    );
    let out = cli(&w, &["--json", "flow", "status", &run]).await;
    assert_eq!(json_of(&out)["state"], "interrupted");

    // The cap hit quarantined the connection (FL-65): a person releases it, then retries.
    let (c, shown) = typed(&w, &["hooks", "release", "shop"], "RELEASE shop\n").await;
    assert_eq!(c, 0, "{shown}");
    let (c, shown) = typed(&w, &["flow", "resolve", &run, "retry"], &format!("{run}\n")).await;
    assert_eq!(c, 0, "{shown}");
    // The retry is over the cap again, so a person confirms it, and the count is exact.
    let mut state = Value::Null;
    for _ in 0..200 {
        state = w.ok("flow.run_status", json!({"run_id": run})).await["state"].clone();
        if state == "awaiting_confirmation" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state, "awaiting_confirmation");
    w.expect_labels(0, SETTLE).await.unwrap();
    release_and_confirm_run_at_a_terminal(&w, &run).await;
    w.settled(EXAMPLE_ID, 1).await;
    w.release_all().await;
    w.expect_labels(5, SETTLE).await.unwrap();
    // A restart adds nothing: five labels, once.
    w.restart().await;
    w.expect_labels(5, SETTLE).await.unwrap();
    w.finish().await;
}
