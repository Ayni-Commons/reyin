//! The runnable facade examples end on the simulator: each is built and run, and must exit
//! cleanly with its summary line. The nested `cargo run` reuses this build's target directory.
#![cfg(all(
    feature = "blocking",
    feature = "sim",
    feature = "batch",
    feature = "templates"
))]
#![allow(clippy::unwrap_used, missing_docs)]

use std::process::Command;

fn run_example(name: &str, expect: &str) {
    let out = Command::new(env!("CARGO"))
        .args(["run", "--quiet", "-p", "reyin", "--example", name])
        .args(["--features", "blocking,sim,drivers-zpl,templates,batch"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{name} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains(expect), "{name} printed: {stdout}");
}

#[test]
fn sim_print_example_runs() {
    run_example("sim-print", "1 label printed on the simulator");
}

#[test]
fn template_print_example_runs() {
    run_example("template-print", "2 labels printed on the simulator");
}

#[test]
fn batch_print_example_runs() {
    run_example("batch-print", "3 rows printed on the simulator");
}
