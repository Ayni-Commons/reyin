// Tests of the Bluetooth logic of the iOS host against a fake radio. The simulator has no
// Bluetooth, so no CoreBluetooth object is created here: `BleHost` only sees `BleRadio`.
import XCTest
@testable import ReyinHost

// The Rust side the host links against in the app. The tests inject their own recorders, so these
// only satisfy the linker.
@_cdecl("reyin_host_complete")
func stubComplete(_ id: UInt64, _ status: Int32, _ json: UnsafePointer<UInt8>?, _ len: Int) {}
@_cdecl("reyin_host_notify")
func stubNotify(_ connection: UInt64, _ data: UnsafePointer<UInt8>?, _ len: Int) {}
@_cdecl("reyin_host_disconnected")
func stubDisconnected(_ connection: UInt64) {}

/// The wire the Rust crates pin once (`reyin-transport-ble/host-wire.json`): the requests Rust
/// sends, the replies it accepts and the limits both sides keep.
private let wire: [String: Any] = {
    let url = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        .deletingLastPathComponent().appendingPathComponent("crates/reyin-transport-ble/host-wire.json")
    guard let data = try? Data(contentsOf: url),
          let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
    else { fatalError("cannot read \(url.path)") }
    return json
}()

private func wireRequest(_ name: String) -> [String: Any] {
    (wire["requests"] as! [String: Any])[name] as! [String: Any]
}

private func wireReply(_ name: String) -> Any { (wire["replies"] as! [String: Any])[name]! }

private let nordic = "6e400001-b5a3-f393-e0a9-e50e24dcca9e"
private let writeUUID = "6e400002-b5a3-f393-e0a9-e50e24dcca9e"
private let notifyUUID = "6e400003-b5a3-f393-e0a9-e50e24dcca9e"

@MainActor
private final class FakeRadio: BleRadio {
    var state: RadioState
    var onEvent: (@MainActor (RadioEvent) -> Void)?
    var calls: [String] = []
    var writes: [(characteristic: String, data: Data, withResponse: Bool)] = []
    var canSend = true
    var maxWrite = 182
    var known: Set<String> = ["P1", "P2"]
    var disconnected = true

    init(state: RadioState) { self.state = state }

    func emit(_ event: RadioEvent) { onEvent?(event) }
    func startScan(services: [String]) { calls.append("scan:\(services.count)") }
    func stopScan() { calls.append("stopScan") }
    func connect(_ id: String) -> Bool {
        calls.append("connect:\(id)")
        return known.contains(id)
    }
    func cancelConnection(_ id: String) { calls.append("cancelConnection:\(id)") }
    func isDisconnected(_ id: String) -> Bool { disconnected }
    func discoverServices(_ id: String) { calls.append("discover:\(id)") }
    func setNotify(_ id: String, characteristic: String, on: Bool) -> Bool {
        calls.append("notify:\(on)")
        return true
    }
    func write(_ id: String, characteristic: String, data: Data, withResponse: Bool) -> Bool {
        writes.append((characteristic, data, withResponse))
        return true
    }
    func canSendWithoutResponse(_ id: String) -> Bool { canSend }
    func read(_ id: String, characteristic: String) -> Bool {
        calls.append("read")
        return true
    }
    func maxWriteLength(_ id: String) -> Int { maxWrite }
}

@MainActor
private final class Rig {
    var radio: FakeRadio
    var made = 0
    var replies: [(id: UInt64, status: Status, body: Any)] = []
    var notifications: [(token: UInt64, data: Data)] = []
    var linksDown: [UInt64] = []
    var timers: [@MainActor () -> Void] = []
    var host: BleHost!

    init(state: RadioState = .poweredOn) {
        radio = FakeRadio(state: state)
        host = BleHost(
            makeRadio: { [unowned self] in made += 1; return radio },
            reply: { [unowned self] id, status, body in replies.append((id, status, body)) },
            notify: { [unowned self] token, data in notifications.append((token, data)) },
            linkDown: { [unowned self] token in linksDown.append(token) },
            after: { [unowned self] _, work in timers.append(work) })
    }

    func send(_ id: UInt64, _ body: [String: Any]) { host.handle(id, body) }

    func status(of id: UInt64) -> Status? { replies.last { $0.id == id }?.status }
    func body(of id: UInt64) -> Any? { replies.last { $0.id == id }?.body }
    func answered(_ id: UInt64) -> Bool { replies.contains { $0.id == id } }

    /// Opens connection `token` to "P1": the request numbers are 100 (connect) upward.
    func open(token: UInt64 = 1, id: UInt64 = 100, device: String = "P1") {
        send(id, ["op": "connect", "device_id": device, "connection": token])
        radio.emit(.connected(device))
    }
}

@MainActor
final class BleHostTests: XCTestCase {
    func testTheLimitsAreThePinnedOnes() {
        let limits = wire["limits"] as? [String: Int]
        XCTAssertEqual(limits?["max_items"], maxItems)
        XCTAssertEqual(limits?["max_payload"], maxPayload)
        XCTAssertEqual(limits?["max_id_bytes"], maxIdBytes)
        XCTAssertEqual(limits?["max_name_chars"], maxNameCharacters)
        XCTAssertEqual(limits?["scan_max_ms"], maxScanMs)
    }

    func testShortUUIDsAreExpandedAndJunkIsRefused() {
        XCTAssertEqual(canonicalUUID("180A"), "0000180a-0000-1000-8000-00805f9b34fb")
        XCTAssertEqual(canonicalUUID("0000180A"), "0000180a-0000-1000-8000-00805f9b34fb")
        XCTAssertEqual(canonicalUUID(nordic.uppercased()), nordic)
        for bad in ["", "18", "zzzz", "6e400001-b5a3-f393-e0a9", String(repeating: "a", count: 36),
                    nordic + "0"] {
            XCTAssertNil(canonicalUUID(bad), bad)
        }
    }

    func testNothingTouchesTheRadioUntilBluetoothIsFirstAsked() {
        let rig = Rig()
        rig.host.cancel(target: 99)
        XCTAssertEqual(rig.made, 0, "a cancel must not raise the permission prompt")
        rig.send(2, ["op": "scan", "services": [nordic], "timeout_ms": 1000])
        XCTAssertEqual(rig.made, 1)
    }

    func testAnUnknownRadioWaitsAndThenAnswersWithItsState() {
        let rig = Rig(state: .unknown)
        rig.send(1, ["op": "scan", "services": [], "timeout_ms": 1000])
        rig.send(2, ["op": "scan", "services": [], "timeout_ms": 1000])
        XCTAssertFalse(rig.answered(1))
        rig.radio.state = .unauthorized
        rig.radio.emit(.state(.unauthorized))
        XCTAssertEqual(rig.status(of: 1), .permission)
        XCTAssertEqual(rig.status(of: 2), .permission)
        rig.send(3, ["op": "scan", "services": [], "timeout_ms": 1000])
        XCTAssertEqual(rig.status(of: 3), .permission)
        rig.radio.state = .unavailable
        rig.send(4, ["op": "connect", "device_id": "P1", "connection": 1])
        XCTAssertEqual(rig.status(of: 4), .gone)

        let ready = Rig(state: .unknown)
        ready.send(1, ["op": "scan", "services": [], "timeout_ms": 1000])
        ready.radio.state = .poweredOn
        ready.radio.emit(.state(.poweredOn))
        XCTAssertEqual(ready.radio.calls, ["scan:0"])
        // Rust giving up while the radio is still unknown removes the request.
        let slow = Rig(state: .unknown)
        slow.send(1, ["op": "scan", "services": [], "timeout_ms": 1000])
        slow.host.cancel(target: 1)
        XCTAssertEqual(slow.status(of: 1), .cancelled)
        slow.radio.state = .poweredOn
        slow.radio.emit(.state(.poweredOn))
        XCTAssertEqual(slow.radio.calls, [])
    }

    func testAScanAnswersWithBoundedCleanResultsWhenItsTimeIsUp() throws {
        let rig = Rig()
        rig.send(1, wireRequest("scan"))
        XCTAssertEqual(rig.radio.calls, ["scan:1"])
        let long = String(repeating: "n", count: 200)
        rig.radio.emit(.discovered(id: "A", name: "First", rssi: -40, services: [nordic]))
        rig.radio.emit(.discovered(id: "A", name: "Renamed", rssi: -42, services: [nordic]))
        rig.radio.emit(.discovered(id: "B", name: long, rssi: 127, services: []))
        for n in 0..<400 { rig.radio.emit(.discovered(id: "id\(n)", name: nil, rssi: -70, services: [])) }
        rig.send(2, ["op": "scan", "services": [], "timeout_ms": 1000])
        XCTAssertEqual(rig.status(of: 2), .busy, "one scan at a time")
        XCTAssertFalse(rig.answered(1))
        rig.timers[0]()
        XCTAssertEqual(rig.radio.calls.last, "stopScan")
        XCTAssertEqual(rig.status(of: 1), .ok)
        let found = try XCTUnwrap(rig.body(of: 1) as? [[String: Any]])
        XCTAssertEqual(found.count, 256, "no more than the cap")
        let pinned = try XCTUnwrap((wireReply("scan") as? [[String: Any]])?.first)
        XCTAssertEqual(Set(found[0].keys), Set(pinned.keys), "an entry has the pinned fields")
        XCTAssertEqual(found[0]["name"] as? String, "Renamed")
        XCTAssertEqual(found[0]["rssi"] as? Int, -42)
        XCTAssertEqual((found[1]["name"] as? String)?.count, 64)
        XCTAssertNil(found[1]["rssi"], "127 means no reading")
        // The timer of an answered scan does nothing a second time.
        rig.timers[0]()
        XCTAssertEqual(rig.replies.filter { $0.id == 1 }.count, 1)
    }

    func testBadScanRequestsAreRefused() {
        let rig = Rig()
        rig.send(1, ["op": "scan", "services": ["nope"], "timeout_ms": 1000])
        rig.send(2, ["op": "scan", "services": [], "timeout_ms": 0])
        rig.send(3, ["op": "scan", "services": [], "timeout_ms": 30_001])
        rig.send(4, ["op": "scan", "services": Array(repeating: nordic, count: 257), "timeout_ms": 10])
        rig.send(5, ["op": "scan"])
        rig.send(6, ["services": []])
        for id: UInt64 in 1...6 { XCTAssertEqual(rig.status(of: id), .internalError, "\(id)") }
        XCTAssertEqual(rig.radio.calls, [])
    }

    func testConnectDiscoverSubscribeWriteReadAndMtu() throws {
        let rig = Rig()
        rig.send(100, wireRequest("connect"))
        XCTAssertFalse(rig.answered(100), "answered when the radio connects")
        rig.radio.emit(.connected("P1"))
        XCTAssertEqual(rig.status(of: 100), .ok)

        rig.send(101, wireRequest("discover"))
        rig.radio.emit(.services("P1", [RadioService(uuid: nordic, characteristics: [
            RadioCharacteristic(uuid: writeUUID, read: false, write: true, writeWithoutResponse: true,
                                notify: false, indicate: false),
            RadioCharacteristic(uuid: notifyUUID, read: false, write: false, writeWithoutResponse: false,
                                notify: true, indicate: false),
        ])]))
        let table = try XCTUnwrap(rig.body(of: 101) as? [[String: Any]])
        XCTAssertEqual(table[0]["uuid"] as? String, nordic)
        let characteristics = try XCTUnwrap(table[0]["characteristics"] as? [[String: Any]])
        XCTAssertEqual(characteristics[0]["write_without_response"] as? Bool, true)
        XCTAssertEqual(characteristics[1]["notify"] as? Bool, true)
        let pinnedService = try XCTUnwrap((wireReply("discover") as? [[String: Any]])?.first)
        let pinnedCharacteristic = try XCTUnwrap((pinnedService["characteristics"] as? [[String: Any]])?.first)
        XCTAssertEqual(Set(table[0].keys), Set(pinnedService.keys))
        XCTAssertEqual(Set(characteristics[0].keys), Set(pinnedCharacteristic.keys))

        rig.send(102, wireRequest("subscribe"))
        XCTAssertFalse(rig.answered(102))
        rig.radio.emit(.notifyState("P1", characteristic: notifyUUID, ok: true))
        XCTAssertEqual(rig.status(of: 102), .ok)
        rig.radio.emit(.value("P1", characteristic: notifyUUID, data: Data([1, 2, 3])))
        XCTAssertEqual(rig.notifications.count, 1)
        XCTAssertEqual(rig.notifications[0].token, 7)
        XCTAssertEqual(rig.notifications[0].data, Data([1, 2, 3]))

        rig.send(103, wireRequest("mtu"))
        XCTAssertEqual((rig.body(of: 103) as? [String: Any])?["mtu"] as? Int, 185)
        let pinnedMtu = try XCTUnwrap(wireReply("mtu") as? [String: Any])
        XCTAssertEqual(Set(((rig.body(of: 103) as? [String: Any]) ?? [:]).keys), Set(pinnedMtu.keys))

        rig.send(104, wireRequest("write"))
        XCTAssertEqual(rig.radio.writes.count, 1)
        XCTAssertEqual(rig.radio.writes[0].characteristic, writeUUID)
        XCTAssertEqual(rig.radio.writes[0].data, Data([0, 255]))
        XCTAssertTrue(rig.radio.writes[0].withResponse)
        XCTAssertFalse(rig.answered(104), "a write with response is answered by the peripheral")
        rig.radio.emit(.wrote("P1", ok: true))
        XCTAssertEqual(rig.status(of: 104), .ok)

        rig.send(105, wireRequest("read"))
        rig.radio.emit(.value("P1", characteristic: writeUUID, data: Data([1, 2, 3])))
        let pinnedRead = try XCTUnwrap(wireReply("read") as? [String: Any])
        XCTAssertEqual(rig.body(of: 105) as? NSDictionary, pinnedRead as NSDictionary)
        // A short UUID is expanded.
        var short = wireRequest("read")
        short["characteristic"] = "2A25"
        rig.send(108, short)
        rig.radio.emit(.value("P1", characteristic: "00002a25-0000-1000-8000-00805f9b34fb",
                              data: Data([65, 66])))
        XCTAssertEqual((rig.body(of: 108) as? [String: Any])?["data"] as? [Int], [65, 66])
        XCTAssertEqual(rig.notifications.count, 1, "a read reply is not a notification")

        rig.send(106, wireRequest("disconnect"))
        XCTAssertEqual(rig.status(of: 106), .ok)
        XCTAssertEqual(rig.radio.calls.last, "cancelConnection:P1")
        XCTAssertTrue(rig.linksDown.isEmpty, "Rust asked for it and ends the link itself")
        rig.send(107, wireRequest("read"))
        XCTAssertEqual(rig.status(of: 107), .gone)
    }

    func testTheOtherPinnedRequestsAreUnderstood() {
        let rig = Rig()
        rig.open(token: 7)
        for name in ["unsubscribe", "high_priority"] {
            rig.send(200, wireRequest(name))
            XCTAssertNotEqual(rig.status(of: 200), .internalError, name)
        }
    }

    func testAWriteWithoutResponseWaitsUntilTheRadioCanTakeIt() {
        let rig = Rig()
        rig.open(token: 3)
        rig.radio.canSend = false
        rig.send(10, ["op": "write", "connection": 3, "characteristic": writeUUID,
                      "data": [1], "with_response": false])
        XCTAssertTrue(rig.radio.writes.isEmpty, "the radio would drop it")
        XCTAssertFalse(rig.answered(10))
        rig.send(11, ["op": "write", "connection": 3, "characteristic": writeUUID,
                      "data": [2], "with_response": false])
        XCTAssertEqual(rig.status(of: 11), .busy)
        rig.radio.canSend = true
        rig.radio.emit(.readyToWrite("P1"))
        XCTAssertEqual(rig.radio.writes.map(\.data), [Data([1])])
        XCTAssertEqual(rig.status(of: 10), .ok)
        rig.send(12, ["op": "write", "connection": 3, "characteristic": writeUUID,
                      "data": [3], "with_response": false])
        XCTAssertEqual(rig.status(of: 12), .ok, "answered at once when the radio is ready")
        XCTAssertEqual(rig.radio.writes.count, 2)
    }

    func testADisconnectInTheMiddleOfAWriteFailsWhatIsOwedAndTellsRust() {
        let rig = Rig()
        rig.open(token: 5)
        rig.send(20, ["op": "write", "connection": 5, "characteristic": writeUUID,
                      "data": [1], "with_response": true])
        rig.send(21, ["op": "discover", "connection": 5])
        rig.radio.emit(.disconnected("P1"))
        XCTAssertEqual(rig.status(of: 20), .gone)
        XCTAssertEqual(rig.status(of: 21), .gone)
        XCTAssertEqual(rig.linksDown, [5])
        // A late answer from the radio finds nothing.
        rig.radio.emit(.wrote("P1", ok: true))
        XCTAssertEqual(rig.replies.filter { $0.id == 20 }.count, 1)
        rig.send(22, ["op": "write", "connection": 5, "characteristic": writeUUID,
                      "data": [1], "with_response": true])
        XCTAssertEqual(rig.status(of: 22), .gone)
        XCTAssertEqual(rig.radio.writes.count, 1)
    }

    func testALinkLostWhileConnectingIsAnsweredThroughTheConnect() {
        let rig = Rig()
        rig.send(30, ["op": "connect", "device_id": "P1", "connection": 9])
        rig.radio.emit(.connectFailed("P1"))
        XCTAssertEqual(rig.status(of: 30), .gone)
        XCTAssertTrue(rig.linksDown.isEmpty)
        rig.send(31, ["op": "connect", "device_id": "P1", "connection": 10])
        rig.radio.emit(.disconnected("P1"))
        XCTAssertEqual(rig.status(of: 31), .gone)
        XCTAssertTrue(rig.linksDown.isEmpty)
    }

    func testCancellingStopsTheNativeWorkAndLateAnswersAreIgnored() {
        let rig = Rig()
        rig.send(40, ["op": "connect", "device_id": "P1", "connection": 2])
        rig.host.cancel(target: 40)
        XCTAssertEqual(rig.radio.calls.last, "cancelConnection:P1")
        XCTAssertEqual(rig.status(of: 40), .cancelled)
        rig.radio.emit(.connected("P1"))
        XCTAssertEqual(rig.replies.filter { $0.id == 40 }.count, 1)
        rig.send(42, ["op": "read", "connection": 2, "characteristic": writeUUID])
        XCTAssertEqual(rig.status(of: 42), .gone, "the token ended with the cancel")

        rig.send(43, ["op": "scan", "services": [], "timeout_ms": 5000])
        rig.host.cancel(target: 43)
        XCTAssertEqual(rig.radio.calls.last, "stopScan")
        XCTAssertEqual(rig.status(of: 43), .cancelled)
        rig.timers[0]()
        XCTAssertEqual(rig.replies.filter { $0.id == 43 }.count, 1)
        rig.host.cancel(target: 12345)
    }

    func testACancelledWriteResetsTheLinkSoItsLateAnswerCannotMislead() {
        let rig = Rig()
        rig.open(token: 4)
        rig.send(50, ["op": "write", "connection": 4, "characteristic": writeUUID,
                      "data": [1], "with_response": true])
        rig.host.cancel(target: 50)
        XCTAssertEqual(rig.status(of: 50), .cancelled)
        XCTAssertEqual(rig.radio.calls.last, "cancelConnection:P1")
        XCTAssertEqual(rig.linksDown, [4], "Rust is told the link is gone")
        rig.send(52, ["op": "write", "connection": 4, "characteristic": writeUUID,
                      "data": [2], "with_response": true])
        XCTAssertEqual(rig.status(of: 52), .gone)
        rig.radio.emit(.wrote("P1", ok: true))
        XCTAssertEqual(rig.replies.filter { $0.id == 50 }.count, 1)
    }

    func testADisconnectWhileConnectingFailsTheConnectAndCancelsTheAttempt() {
        let rig = Rig()
        rig.send(110, ["op": "connect", "device_id": "P1", "connection": 11])
        rig.send(111, ["op": "disconnect", "connection": 11])
        XCTAssertEqual(rig.status(of: 110), .gone)
        XCTAssertEqual(rig.status(of: 111), .ok)
        XCTAssertEqual(rig.radio.calls.last, "cancelConnection:P1")
        rig.radio.emit(.connected("P1"))
        XCTAssertEqual(rig.replies.filter { $0.id == 110 }.count, 1, "a late connect is ignored")
        rig.send(112, ["op": "read", "connection": 11, "characteristic": writeUUID])
        XCTAssertEqual(rig.status(of: 112), .gone)
    }

    func testALargeScanStaysUnderRustsReplyLimit() throws {
        let rig = Rig()
        rig.send(1, ["op": "scan", "services": [], "timeout_ms": 1000])
        let services = Array(repeating: nordic, count: 200)
        let name = String(repeating: "\u{1F600}", count: 64)
        for n in 0..<300 {
            rig.radio.emit(.discovered(id: "peripheral-\(n)-" + String(repeating: "x", count: 60),
                                       name: name, rssi: -50, services: services))
        }
        rig.timers[0]()
        XCTAssertEqual(rig.status(of: 1), .ok)
        let found = try XCTUnwrap(rig.body(of: 1) as? [[String: Any]])
        XCTAssertFalse(found.isEmpty)
        XCTAssertLessThan(found.count, 256, "the byte budget stops the list first")
        XCTAssertEqual((found[0]["services"] as? [String])?.count, 32)
        let data = try JSONSerialization.data(withJSONObject: found)
        XCTAssertLessThanOrEqual(data.count, 64 * 1024)
    }

    func testLosingTheRadioFailsEveryOpenLinkAndTellsRustForEach() {
        let rig = Rig()
        rig.radio.known = ["P1", "P2", "P3"]
        rig.open(token: 1, id: 100, device: "P1")
        rig.open(token: 2, id: 101, device: "P2")
        rig.send(102, ["op": "connect", "device_id": "P3", "connection": 3])
        rig.send(103, ["op": "discover", "connection": 1])
        rig.radio.state = .unavailable
        rig.radio.emit(.state(.unavailable))
        XCTAssertEqual(rig.status(of: 103), .gone)
        XCTAssertEqual(rig.status(of: 102), .gone, "the connect in flight fails through its answer")
        XCTAssertEqual(Set(rig.linksDown), [1, 2])
        rig.send(104, ["op": "read", "connection": 1, "characteristic": writeUUID])
        XCTAssertEqual(rig.status(of: 104), .gone)
    }

    func testAReconnectWaitsForTheOldLinksDisconnectEvent() {
        let rig = Rig()
        rig.open(token: 1)
        rig.radio.disconnected = false
        rig.send(120, ["op": "disconnect", "connection": 1])
        rig.send(121, ["op": "connect", "device_id": "P1", "connection": 2])
        XCTAssertEqual(rig.radio.calls.filter { $0 == "connect:P1" }.count, 1, "the second connect waits")
        // The old link's event arrives: it must not end the new link, and the connect goes on.
        rig.radio.emit(.disconnected("P1"))
        XCTAssertEqual(rig.radio.calls.filter { $0 == "connect:P1" }.count, 2)
        XCTAssertFalse(rig.answered(121))
        XCTAssertTrue(rig.linksDown.isEmpty)
        rig.radio.emit(.connected("P1"))
        XCTAssertEqual(rig.status(of: 121), .ok)
        // A real loss of the new link is told to Rust.
        rig.radio.emit(.disconnected("P1"))
        XCTAssertEqual(rig.linksDown, [2])
        // If the radio is already disconnected, a connect does not wait.
        rig.radio.disconnected = true
        rig.send(122, ["op": "connect", "device_id": "P1", "connection": 3])
        XCTAssertEqual(rig.radio.calls.filter { $0 == "connect:P1" }.count, 3)
    }

    func testAReconnectWaitingForTheOldLinkEndsWhenRustGivesUp() {
        // Rust bounds a connect at 30 s and then cancels it: a connect still waiting for the
        // old link's event must end there, and the late event must not start it again.
        let rig = Rig()
        rig.open(token: 1)
        rig.radio.disconnected = false
        rig.send(130, ["op": "disconnect", "connection": 1])
        rig.send(131, ["op": "connect", "device_id": "P1", "connection": 2])
        XCTAssertFalse(rig.answered(131))
        rig.host.cancel(target: 131)
        XCTAssertEqual(rig.status(of: 131), .cancelled)
        rig.radio.emit(.disconnected("P1"))
        XCTAssertEqual(rig.radio.calls.filter { $0 == "connect:P1" }.count, 1, "no connect after the cancel")
        XCTAssertEqual(rig.replies.filter { $0.id == 131 }.count, 1)
        XCTAssertTrue(rig.linksDown.isEmpty)
        rig.send(132, ["op": "read", "connection": 2, "characteristic": writeUUID])
        XCTAssertEqual(rig.status(of: 132), .gone, "the waiting link's token ended with the cancel")
    }

    func testHostileInputIsRefusedAndBounded() {
        let rig = Rig()
        rig.open(token: 6)
        let big = Array(repeating: 0, count: 513)
        rig.send(60, ["op": "write", "connection": 6, "characteristic": writeUUID, "data": big])
        rig.send(61, ["op": "write", "connection": 6, "characteristic": writeUUID, "data": [256]])
        rig.send(62, ["op": "write", "connection": 6, "characteristic": writeUUID, "data": [-1]])
        rig.send(63, ["op": "write", "connection": 6, "characteristic": "zz", "data": [1]])
        rig.send(64, ["op": "write", "connection": 6, "characteristic": writeUUID, "data": [1, "x"]])
        rig.send(65, ["op": "write", "connection": 6, "characteristic": writeUUID,
                      "data": Array(repeating: 0, count: 183), "with_response": false])
        rig.send(66, ["op": "subscribe", "connection": 6, "characteristic": "not a uuid"])
        for id: UInt64 in 60...66 { XCTAssertEqual(rig.status(of: id), .internalError, "\(id)") }
        XCTAssertTrue(rig.radio.writes.isEmpty)
        rig.send(67, ["op": "frobnicate", "connection": 6])
        XCTAssertEqual(rig.status(of: 67), .internalError)
        rig.send(68, ["op": "read", "connection": "six"])
        XCTAssertEqual(rig.status(of: 68), .gone)

        // Notifications only for a subscribed characteristic, never empty, never longer than 512.
        rig.send(69, ["op": "subscribe", "connection": 6, "characteristic": notifyUUID])
        rig.radio.emit(.notifyState("P1", characteristic: notifyUUID, ok: true))
        rig.radio.emit(.value("P1", characteristic: notifyUUID, data: Data(repeating: 1, count: 513)))
        rig.radio.emit(.value("P1", characteristic: notifyUUID, data: Data()))
        rig.radio.emit(.value("P1", characteristic: notifyUUID, data: nil))
        rig.radio.emit(.value("P1", characteristic: writeUUID, data: Data([1])))
        XCTAssertTrue(rig.notifications.isEmpty)
        rig.radio.emit(.value("P1", characteristic: notifyUUID, data: Data(repeating: 1, count: 512)))
        XCTAssertEqual(rig.notifications.count, 1)

        // A read that returns too much, or fails, is an error and not data.
        rig.send(70, ["op": "read", "connection": 6, "characteristic": writeUUID])
        rig.radio.emit(.value("P1", characteristic: writeUUID, data: Data(repeating: 1, count: 513)))
        XCTAssertEqual(rig.status(of: 70), .internalError)
        rig.send(71, ["op": "read", "connection": 6, "characteristic": writeUUID])
        rig.radio.emit(.value("P1", characteristic: writeUUID, data: nil))
        XCTAssertEqual(rig.status(of: 71), .internalError)
    }

    func testAServiceTableLongerThanRustTakesIsAnErrorAndLimitsHold() {
        let rig = Rig()
        rig.open(token: 8)
        rig.send(80, ["op": "discover", "connection": 8])
        let service = RadioService(uuid: nordic, characteristics: [])
        rig.radio.emit(.services("P1", Array(repeating: service, count: 257)))
        XCTAssertEqual(rig.status(of: 80), .internalError)
        rig.send(81, ["op": "discover", "connection": 8])
        rig.radio.emit(.services("P1", nil))
        XCTAssertEqual(rig.status(of: 81), .internalError)

        // The same token, the same peripheral twice, an unknown peripheral, and the ninth link.
        rig.send(82, ["op": "connect", "device_id": "P2", "connection": 8])
        XCTAssertEqual(rig.status(of: 82), .internalError)
        rig.send(83, ["op": "connect", "device_id": "P1", "connection": 9])
        XCTAssertEqual(rig.status(of: 83), .busy)
        rig.send(84, ["op": "connect", "device_id": "unseen", "connection": 9])
        XCTAssertEqual(rig.status(of: 84), .gone)
        rig.radio.known = Set((0..<10).map { "Q\($0)" })
        for n in 0..<7 { rig.send(UInt64(90 + n), ["op": "connect", "device_id": "Q\(n)", "connection": UInt64(20 + n)]) }
        rig.send(98, ["op": "connect", "device_id": "Q8", "connection": 40])
        XCTAssertEqual(rig.status(of: 98), .busy, "eight links at most")
    }
}
