// Tests of the id text the Flutter plugin sends to Rust. A copy of the plugin file is compiled
// here (`ReyinPluginUuid/`), because the rest of the plugin needs Flutter.
import XCTest
@testable import ReyinPluginUuid

final class PluginUuidTests: XCTestCase {
    private let nordic = "6e400001-b5a3-f393-e0a9-e50e24dcca9e"

    func testShortIdsAreExpandedWithTheBluetoothBaseId() {
        XCTAssertEqual(fullBluetoothUuidText("180F"), "0000180f-0000-1000-8000-00805f9b34fb")
        XCTAssertEqual(fullBluetoothUuidText("12345678"), "12345678-0000-1000-8000-00805f9b34fb")
    }

    func testFullIdsKeepTheirValueAndLowerCase() {
        XCTAssertEqual(fullBluetoothUuidText(nordic.uppercased()), nordic)
    }

    func testTextThatIsNotAnIdIsLeftForRustToRefuse() {
        for text in ["", "18", "xyzw", "12345", "0000180f-0000-1000-8000-00805f9b34fb0"] {
            XCTAssertEqual(fullBluetoothUuidText(text), text.lowercased(), text)
        }
    }

    func testAShortAndAFullIdMatchWhateverTheCase() {
        XCTAssertTrue(sameBluetoothUuid("180F", "0000180F-0000-1000-8000-00805F9B34FB"))
        XCTAssertTrue(sameBluetoothUuid("0000180f-0000-1000-8000-00805f9b34fb", "180f"))
        XCTAssertFalse(sameBluetoothUuid("180F", "180A"))
        XCTAssertFalse(sameBluetoothUuid("180F", nordic))
    }

    /// The iOS and macOS plugins and this package each carry the file: they must not drift apart.
    func testEveryCopyIsTheSameFile() throws {
        let repository = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
        let copies = try [
            "bindings/dart/reyin/ios/Classes", "bindings/dart/reyin/macos/Classes",
            "packaging/ios/ReyinPluginUuid",
        ].map { folder in
            try Data(contentsOf: repository.appendingPathComponent(folder + "/BluetoothUuidText.swift"))
        }
        XCTAssertEqual(Set(copies).count, 1)
    }
}
