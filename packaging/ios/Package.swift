// swift-tools-version:5.9
// Builds the Swift side of the iOS host for `xcodebuild test` only. The app gets these sources
// through `crates/reyin-mobile-host/build.rs`, which compiles the files of `ReyinHost/` itself.
//
//   xcodebuild test -scheme ReyinHost -destination 'platform=iOS Simulator,name=<a device>'
import PackageDescription

let package = Package(
    name: "ReyinHost",
    platforms: [.iOS(.v17)],
    products: [.library(name: "ReyinHost", targets: ["ReyinHost"])],
    targets: [
        .target(name: "ReyinHost", path: "ReyinHost"),
        .testTarget(name: "ReyinHostTests", dependencies: ["ReyinHost"], path: "ReyinHostTests"),
    ]
)
