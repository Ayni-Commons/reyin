//! napi build script.
fn main() {
    napi_build::setup();
    // On macOS the linker records the dylib's own path (its install name) in the
    // binary, which by default is the absolute build folder. A fixed relative name
    // keeps build paths out of the shipped addon; Node loads it by file path, so
    // the name is never used to find it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/reyin_node.node");
    }
}
