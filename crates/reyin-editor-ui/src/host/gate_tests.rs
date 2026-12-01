//! The gate of the dialogs is wired into the product: the port and the file
//! pickers the host gives its adapters go through the one shared gate, and nothing else makes a
//! real window.

use super::confirm::{self, ConfirmKind, ConfirmPort, ConfirmSummary, Operation};
use super::pick;

#[test]
fn the_hosts_port_and_pickers_go_through_one_gate() {
    // `port()` is what `Host::native` hands to every adapter (the daemon's calls, the start of a
    // batch, the resolve and release of a batch): it is gated, on the thread's shared gate, and the
    // default file picker is on the same gate.
    let shared = confirm::shared_gate().id();
    assert_eq!(super::port().gate_id(), Some(shared), "the port is gated");
    assert_eq!(
        super::port().gate_id(),
        super::port().gate_id(),
        "every call gives the same gate"
    );
    assert_eq!(
        pick::default_picker().gate_id(),
        Some(shared),
        "the file dialogs share the gate"
    );
}

#[test]
fn the_hosts_port_refuses_a_second_dialog_inside_the_wait() {
    // `confirm::gated` is what `port()` puts around the real window, on the real clock and the
    // thread's shared gate: the first ask reaches the window, the second inside the wait does not.
    let window = std::rc::Rc::new(confirm::TestPort::person(true));
    let port = confirm::gated(window.clone());
    let ask = |port: &dyn ConfirmPort| {
        port.ask(ConfirmSummary::new(Operation::target_only(
            ConfirmKind::ConfirmRun,
            "run-1",
        )))
    };
    assert!(ask(port.as_ref()).is_some(), "the first dialog opens");
    assert!(
        ask(port.as_ref()).is_none(),
        "the second inside the wait is refused"
    );
    assert_eq!(window.asked.get(), 1, "and never shown");
    // A second port on the same gate (another adapter, a file dialog) waits too.
    let other_window = std::rc::Rc::new(confirm::TestPort::person(true));
    let other = confirm::gated(other_window.clone());
    assert!(ask(other.as_ref()).is_none());
    assert_eq!(other_window.asked.get(), 0);
}

#[test]
fn no_real_window_is_made_outside_the_gated_constructors() {
    // The native port and the native picker are named in production code only where the gate is put
    // around them: `host/mod.rs` (`port()`), `host/pick.rs` (`default_picker()`) and the files that
    // define them.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bare = Vec::new();
    let mut stack = vec![dir.clone()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).expect("dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let rel = path
                .strip_prefix(&dir)
                .expect("under src")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("read");
            // Code before the first test module only.
            let code = text.split("#[cfg(test)]").next().unwrap_or("");
            for name in ["NativeDialogPort", "NativeFilePicker"] {
                let allowed = ["host/confirm.rs", "host/pick.rs", "host/mod.rs"];
                if code.contains(name) && !allowed.contains(&rel.as_str()) {
                    bare.push(format!("{rel}: {name}"));
                }
            }
        }
    }
    assert!(bare.is_empty(), "{bare:?}");
    let host = std::fs::read_to_string(dir.join("host/mod.rs")).expect("mod.rs");
    assert!(
        host.contains("confirm::gated(inner)"),
        "port() must put the gate around the real port"
    );
    let picks = std::fs::read_to_string(dir.join("host/pick.rs")).expect("pick.rs");
    assert!(
        picks.contains("GatedPicker::on(inner, super::confirm::shared_gate())"),
        "default_picker() must put the gate around the real picker"
    );
}
