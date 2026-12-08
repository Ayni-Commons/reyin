//! The build kinds of the editor, so a browser-only or mobile-only site reads as
//! what it means instead of as a target architecture:
//!
//! - `kind_browser`: the editor compiled to WASM for a browser (the `web` and `wasm-public`
//!   builds). It is exactly `target_arch = "wasm32"` without `desktop`.
//! - `kind_mobile`: the editor compiled natively with the `mobile` feature and without
//!   `desktop` (the iOS and Android app, and its host tests on the Mac).
//!
//! Neither is set for the desktop build or a headless host build. The two never hold together.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(kind_browser)");
    println!("cargo::rustc-check-cfg=cfg(kind_mobile)");
    println!("cargo::rerun-if-changed=build.rs");
    let feature = |name: &str| std::env::var_os(format!("CARGO_FEATURE_{name}")).is_some();
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch == "wasm32");
    let desktop = feature("DESKTOP");
    if wasm && !desktop {
        println!("cargo::rustc-cfg=kind_browser");
    } else if feature("MOBILE") && !desktop {
        println!("cargo::rustc-cfg=kind_mobile");
        // The native host is written in Swift; its runtime libraries live in the system on iOS.
        // A link argument of a dependency does not reach this binary, so the search path is set here.
        if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "ios") {
            println!("cargo::rustc-link-arg-bins=-Wl,-rpath,/usr/lib/swift");
        }
    }
}
