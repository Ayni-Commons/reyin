//! Builds the Swift side of the iOS host (`packaging/ios/ReyinHost/`) into a static library and
//! links it. Other targets (the Mac, where the host tests run, and Android) build nothing here.

use std::path::{Path, PathBuf};
use std::process::Command;

fn run(cmd: &mut Command) -> String {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("cannot run {cmd:?}: {e}"));
    assert!(
        out.status.success(),
        "{cmd:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let sources = Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("manifest dir"))
        .join("../../packaging/ios/ReyinHost");
    println!("cargo::rerun-if-changed={}", sources.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("ios") {
        return;
    }
    let simulator = std::env::var("CARGO_CFG_TARGET_ABI").as_deref() == Ok("sim");
    let (sdk, triple) = if simulator {
        ("iphonesimulator", "arm64-apple-ios17.0-simulator")
    } else {
        ("iphoneos", "arm64-apple-ios17.0")
    };
    let sdk_path = run(Command::new("xcrun").args(["--sdk", sdk, "--show-sdk-path"]));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("out dir"));
    let mut files: Vec<PathBuf> = std::fs::read_dir(&sources)
        .expect("packaging/ios/ReyinHost")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "swift"))
        .collect();
    files.sort();
    let object = out.join("ReyinHost.o");
    // `-wmo` (whole module): swiftc refuses one `-o` for several files otherwise.
    run(Command::new("xcrun")
        .args([
            "--sdk",
            sdk,
            "swiftc",
            "-c",
            "-parse-as-library",
            "-O",
            "-wmo",
        ])
        .args(["-module-name", "ReyinHost", "-target", triple, "-sdk"])
        .arg(&sdk_path)
        .arg("-o")
        .arg(&object)
        .args(&files));
    let archive = out.join("libReyinHost.a");
    let _ = std::fs::remove_file(&archive);
    run(Command::new("xcrun")
        .args(["--sdk", sdk, "ar", "crs"])
        .arg(&archive)
        .arg(&object));
    println!("cargo::rustc-link-search=native={}", out.display());
    println!("cargo::rustc-link-lib=static:+whole-archive=ReyinHost");
    println!("cargo::rustc-link-search=native={sdk_path}/usr/lib/swift");
    for framework in [
        "UIKit",
        "Foundation",
        "UniformTypeIdentifiers",
        "CoreBluetooth",
    ] {
        println!("cargo::rustc-link-lib=framework={framework}");
    }
}
