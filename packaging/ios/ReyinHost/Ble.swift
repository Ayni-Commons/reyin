// The Bluetooth LE side of the iOS host. Rust sends scan, connect, discover, subscribe, read,
// write and disconnect requests (the shapes of `reyin-ffi`'s host Bluetooth vtable); this code
// drives the radio and answers each request once through `reyin_host_complete`.
//
// It holds no Reyin state beyond the live radio sessions, keyed by the connection tokens Rust
// reserved, and the requests in flight, keyed by Rust's request numbers. It decides nothing about
// printing, chunking or pacing: the transport core in Rust does all of that.
//
// The logic is written against `BleRadio`, a small face of CoreBluetooth made of strings and
// bytes, so the tests drive it with a fake radio (the simulator has no Bluetooth).
// `CoreBluetoothRadio` is the one real implementation.
import Foundation

enum RadioState { case unknown, poweredOn, unauthorized, unavailable }

struct RadioCharacteristic {
    let uuid: String
    let read: Bool
    let write: Bool
    let writeWithoutResponse: Bool
    let notify: Bool
    let indicate: Bool
}

struct RadioService {
    let uuid: String
    let characteristics: [RadioCharacteristic]
}

/// What the radio reports. Peripherals are named by their platform id (a UUID text); UUIDs are
/// canonical (see `canonicalUUID`).
enum RadioEvent {
    case state(RadioState)
    case discovered(id: String, name: String?, rssi: Int, services: [String])
    case connected(String)
    case connectFailed(String)
    case disconnected(String)
    case services(String, [RadioService]?)
    case wrote(String, ok: Bool)
    case notifyState(String, characteristic: String, ok: Bool)
    case value(String, characteristic: String, data: Data?)
    case readyToWrite(String)
}

@MainActor
protocol BleRadio: AnyObject {
    var state: RadioState { get }
    var onEvent: (@MainActor (RadioEvent) -> Void)? { get set }
    func startScan(services: [String])
    func stopScan()
    /// False when the peripheral was not seen by a scan.
    func connect(_ id: String) -> Bool
    func cancelConnection(_ id: String)
    /// Whether the peripheral is already disconnected (so no `disconnected` event is still due).
    func isDisconnected(_ id: String) -> Bool
    func discoverServices(_ id: String)
    /// False when the peripheral or characteristic is unknown.
    func setNotify(_ id: String, characteristic: String, on: Bool) -> Bool
    func write(_ id: String, characteristic: String, data: Data, withResponse: Bool) -> Bool
    func canSendWithoutResponse(_ id: String) -> Bool
    func read(_ id: String, characteristic: String) -> Bool
    /// The longest write without response the link takes (the ATT MTU minus 3).
    func maxWriteLength(_ id: String) -> Int
}

/// The canonical text of a UUID: 128 bits, lowercase, hyphenated. The 16 and 32 bit forms
/// CoreBluetooth prints are expanded with the Bluetooth base UUID. Anything else is `nil`.
func canonicalUUID(_ text: String) -> String? {
    let lower = text.lowercased()
    let hex = Set("0123456789abcdef")
    guard lower.allSatisfy({ hex.contains($0) || $0 == "-" }) else { return nil }
    switch lower.count {
    case 4: return "0000" + lower + "-0000-1000-8000-00805f9b34fb"
    case 8: return lower + "-0000-1000-8000-00805f9b34fb"
    case 36:
        let groups = lower.split(separator: "-", omittingEmptySubsequences: false)
        return groups.map(\.count) == [8, 4, 4, 4, 12] ? lower : nil
    default: return nil
    }
}

let maxItems = 256
let maxScanMs = 30_000
let maxPayload = 512
private let maxLinks = 8
private let maxDeferred = 16
/// A scan answer must fit Rust's 64 KiB reply limit: entries are counted generously (JSON escapes
/// and quotes included) against this budget, and each peripheral lists at most this many services.
private let maxScanBytes = 60_000
private let maxServicesPerPeripheral = 32
let maxNameCharacters = 64
let maxIdBytes = 128

@MainActor
final class BleHost {
    /// One connection. The request numbers are the answers still owed to Rust.
    private final class Link {
        let token: UInt64
        let peripheral: String
        var connect: UInt64?
        /// The connect waits for the `disconnected` event of an earlier link to the same peripheral.
        var connectWaits = false
        var discover: UInt64?
        var notify: [String: (id: UInt64, on: Bool)] = [:]
        var reads: [String: UInt64] = [:]
        /// The write with response in flight. Cancelling it fails the whole link: its late answer
        /// could otherwise be given to the next write.
        var write: UInt64?
        /// A write without response waiting until the radio can take it.
        var parked: (id: UInt64, characteristic: String, data: Data)?
        var subscribed: Set<String> = []

        init(token: UInt64, peripheral: String, connect: UInt64) {
            self.token = token
            self.peripheral = peripheral
            self.connect = connect
        }
    }

    private struct Scan {
        let id: UInt64
        var found: [String: [String: Any]] = [:]
        var order: [String] = []
        var sizes: [String: Int] = [:]
        var bytes = 0
    }

    typealias Reply = (UInt64, Status, Any) -> Void

    private let makeRadio: () -> BleRadio
    private let reply: Reply
    private let notify: (UInt64, Data) -> Void
    private let linkDown: (UInt64) -> Void
    private let after: (TimeInterval, @escaping @MainActor () -> Void) -> Void

    private var radio: BleRadio?
    private var scan: Scan?
    private var deferred: [(id: UInt64, body: [String: Any])] = []
    private var links: [UInt64: Link] = [:]
    /// Peripherals this host asked to disconnect whose `disconnected` event has not come yet: the
    /// event belongs to the old link and must not end a new one to the same peripheral.
    private var awaitingDisconnect: Set<String> = []

    init(makeRadio: @escaping () -> BleRadio,
         reply: @escaping Reply,
         notify: @escaping (UInt64, Data) -> Void,
         linkDown: @escaping (UInt64) -> Void,
         after: @escaping (TimeInterval, @escaping @MainActor () -> Void) -> Void) {
        self.makeRadio = makeRadio
        self.reply = reply
        self.notify = notify
        self.linkDown = linkDown
        self.after = after
    }

    // MARK: requests

    func handle(_ id: UInt64, _ body: [String: Any]) {
        guard let op = body["op"] as? String else { return reply(id, .internalError, [:]) }
        // The radio (and with it the system's Bluetooth permission prompt) exists only once
        // Rust first asks for Bluetooth.
        let radio = ensureRadio()
        switch radio.state {
        case .unknown:
            if deferred.count >= maxDeferred { return reply(id, .busy, [:]) }
            deferred.append((id, body))
        case .unauthorized: reply(id, .permission, [:])
        case .unavailable: reply(id, .gone, [:])
        case .poweredOn: run(id, op, body, radio)
        }
    }

    private func ensureRadio() -> BleRadio {
        if let radio { return radio }
        let made = makeRadio()
        made.onEvent = { [weak self] event in self?.event(event) }
        radio = made
        return made
    }

    private func run(_ id: UInt64, _ op: String, _ body: [String: Any], _ radio: BleRadio) {
        switch op {
        case "scan": startScan(id, body, radio)
        case "connect": connect(id, body, radio)
        default: onLink(id, op, body, radio)
        }
    }

    private func startScan(_ id: UInt64, _ body: [String: Any], _ radio: BleRadio) {
        guard scan == nil else { return reply(id, .busy, [:]) }
        guard let raw = body["services"] as? [String], raw.count <= maxItems,
              let millis = (body["timeout_ms"] as? NSNumber)?.intValue, (1...maxScanMs).contains(millis)
        else { return reply(id, .internalError, [:]) }
        let services = raw.compactMap(canonicalUUID)
        guard services.count == raw.count else { return reply(id, .internalError, [:]) }
        scan = Scan(id: id)
        radio.startScan(services: services)
        after(Double(millis) / 1000) { [weak self] in self?.finishScan(id) }
    }

    private func finishScan(_ id: UInt64) {
        guard let current = scan, current.id == id else { return }
        scan = nil
        radio?.stopScan()
        reply(id, .ok, current.order.compactMap { current.found[$0] })
    }

    private func connect(_ id: UInt64, _ body: [String: Any], _ radio: BleRadio) {
        guard let device = body["device_id"] as? String,
              !device.isEmpty, device.utf8.count <= maxIdBytes,
              let token = (body["connection"] as? NSNumber)?.uint64Value, links[token] == nil
        else { return reply(id, .internalError, [:]) }
        guard links.count < maxLinks, !links.values.contains(where: { $0.peripheral == device })
        else { return reply(id, .busy, [:]) }
        // A connect right after a disconnect waits for the old link's event (see `awaitingDisconnect`).
        let waits = awaitingDisconnect.contains(device) && !radio.isDisconnected(device)
        if !waits {
            awaitingDisconnect.remove(device)
            guard radio.connect(device) else { return reply(id, .gone, [:]) }
        }
        let link = Link(token: token, peripheral: device, connect: id)
        link.connectWaits = waits
        links[token] = link
    }

    /// The operations on an open connection.
    private func onLink(_ id: UInt64, _ op: String, _ body: [String: Any], _ radio: BleRadio) {
        guard let token = (body["connection"] as? NSNumber)?.uint64Value, let link = links[token]
        else { return reply(id, .gone, [:]) }
        if op == "disconnect" {
            // Also while connecting: the connect fails and the attempt is cancelled, so Rust
            // giving up on a connect never leaves a link held for nobody.
            links[token] = nil
            fail(link, .gone)
            if !link.connectWaits { release(link) }
            return reply(id, .ok, [:])
        }
        guard link.connect == nil else { return reply(id, .gone, [:]) }
        let characteristic = (body["characteristic"] as? String).flatMap(canonicalUUID)
        let peripheral = link.peripheral
        switch op {
        case "discover":
            guard link.discover == nil else { return reply(id, .busy, [:]) }
            link.discover = id
            radio.discoverServices(peripheral)
        case "subscribe", "unsubscribe":
            guard let characteristic else { return reply(id, .internalError, [:]) }
            guard link.notify[characteristic] == nil else { return reply(id, .busy, [:]) }
            let on = op == "subscribe"
            guard radio.setNotify(peripheral, characteristic: characteristic, on: on)
            else { return reply(id, .gone, [:]) }
            link.notify[characteristic] = (id, on)
        case "read":
            guard let characteristic else { return reply(id, .internalError, [:]) }
            guard link.reads[characteristic] == nil else { return reply(id, .busy, [:]) }
            guard radio.read(peripheral, characteristic: characteristic)
            else { return reply(id, .gone, [:]) }
            link.reads[characteristic] = id
        case "write":
            write(id, body, characteristic, link, radio)
        case "mtu":
            let mtu = min(maxPayload, max(23, radio.maxWriteLength(peripheral) + 3))
            reply(id, .ok, ["mtu": mtu])
        case "high_priority":
            reply(id, .ok, [:])
        default:
            reply(id, .internalError, [:])
        }
    }

    private func write(_ id: UInt64, _ body: [String: Any], _ characteristic: String?,
                       _ link: Link, _ radio: BleRadio) {
        guard let characteristic, let numbers = body["data"] as? [Int],
              numbers.count <= maxPayload, numbers.allSatisfy({ (0...255).contains($0) })
        else { return reply(id, .internalError, [:]) }
        let data = Data(numbers.map { UInt8($0) })
        let peripheral = link.peripheral
        if body["with_response"] as? Bool ?? true {
            guard link.write == nil else { return reply(id, .busy, [:]) }
            guard radio.write(peripheral, characteristic: characteristic, data: data, withResponse: true)
            else { return reply(id, .gone, [:]) }
            link.write = id
            return
        }
        guard link.parked == nil else { return reply(id, .busy, [:]) }
        guard data.count <= radio.maxWriteLength(peripheral) else { return reply(id, .internalError, [:]) }
        // Without response the radio drops what it cannot send yet: wait until it can.
        guard radio.canSendWithoutResponse(peripheral) else {
            link.parked = (id, characteristic, data)
            return
        }
        let sent = radio.write(peripheral, characteristic: characteristic, data: data, withResponse: false)
        reply(id, sent ? .ok : .gone, [:])
    }

    /// Closes the radio link of `link` and remembers that its `disconnected` event is still due.
    private func release(_ link: Link) {
        awaitingDisconnect.insert(link.peripheral)
        radio?.cancelConnection(link.peripheral)
    }

    // MARK: cancel

    /// Rust gave up on request `target`: nothing is left running for it.
    func cancel(target: UInt64) {
        if let current = scan, current.id == target {
            scan = nil
            radio?.stopScan()
            return reply(target, .cancelled, [:])
        }
        if let index = deferred.firstIndex(where: { $0.id == target }) {
            deferred.remove(at: index)
            return reply(target, .cancelled, [:])
        }
        for link in links.values {
            if link.connect == target {
                links[link.token] = nil
                if !link.connectWaits { release(link) }
                return reply(target, .cancelled, [:])
            }
            var found = false
            if link.discover == target { link.discover = nil; found = true }
            for (key, pending) in link.notify where pending.id == target {
                link.notify[key] = nil
                found = true
            }
            for (key, request) in link.reads where request == target {
                link.reads[key] = nil
                found = true
            }
            if link.write == target {
                // The radio may still answer this write later: the link is reset instead.
                links[link.token] = nil
                link.write = nil
                fail(link, .gone)
                release(link)
                linkDown(link.token)
                return reply(target, .cancelled, [:])
            }
            if link.parked?.id == target { link.parked = nil; found = true }
            if found { return reply(target, .cancelled, [:]) }
        }
    }

    // MARK: radio events

    private func event(_ event: RadioEvent) {
        switch event {
        case .state(let state): stateChanged(state)
        case .discovered(let id, let name, let rssi, let services):
            discovered(id, name, rssi, services)
        case .connected(let id):
            guard let link = link(for: id), let request = link.connect else { return }
            link.connect = nil
            reply(request, .ok, [:])
        case .connectFailed(let id):
            guard let link = link(for: id), let request = link.connect else { return }
            links[link.token] = nil
            reply(request, .gone, [:])
        case .disconnected(let id):
            if awaitingDisconnect.remove(id) != nil {
                // The echo of a disconnect Rust asked for. A connect that waited for it goes on.
                if let link = link(for: id), link.connectWaits, let radio {
                    link.connectWaits = false
                    if !radio.connect(id), let request = link.connect {
                        links[link.token] = nil
                        reply(request, .gone, [:])
                    }
                }
                return
            }
            guard let link = link(for: id) else { return }
            links[link.token] = nil
            let connecting = link.connect != nil
            fail(link, .gone)
            // A link that was still connecting is told through its connect answer.
            if !connecting { linkDown(link.token) }
        case .services(let id, let services):
            guard let link = link(for: id), let request = link.discover else { return }
            link.discover = nil
            reply(request, services.flatMap(table) == nil ? .internalError : .ok,
                  services.flatMap(table) ?? [])
        case .wrote(let id, let ok):
            guard let link = link(for: id), let request = link.write else { return }
            link.write = nil
            reply(request, ok ? .ok : .internalError, [:])
        case .notifyState(let id, let characteristic, let ok):
            guard let link = link(for: id), let pending = link.notify[characteristic] else { return }
            link.notify[characteristic] = nil
            if ok {
                if pending.on { link.subscribed.insert(characteristic) } else { link.subscribed.remove(characteristic) }
            }
            reply(pending.id, ok ? .ok : .internalError, [:])
        case .value(let id, let characteristic, let data):
            value(id, characteristic, data)
        case .readyToWrite(let id):
            guard let link = link(for: id), let parked = link.parked, let radio else { return }
            link.parked = nil
            let sent = radio.write(link.peripheral, characteristic: parked.characteristic,
                                   data: parked.data, withResponse: false)
            reply(parked.id, sent ? .ok : .gone, [:])
        }
    }

    private func link(for peripheral: String) -> Link? {
        links.values.first { $0.peripheral == peripheral }
    }

    private func stateChanged(_ state: RadioState) {
        switch state {
        case .unknown: return
        case .poweredOn:
            let waiting = deferred
            deferred = []
            for item in waiting { handle(item.id, item.body) }
        case .unauthorized, .unavailable:
            let status: Status = state == .unauthorized ? .permission : .gone
            let waiting = deferred
            deferred = []
            for item in waiting { reply(item.id, status, [:]) }
            // Every open link is lost with the radio: Rust is told for each, none is kept.
            let open = Array(links.values)
            links = [:]
            awaitingDisconnect = []
            for link in open {
                let connecting = link.connect != nil
                fail(link, status)
                if !connecting { linkDown(link.token) }
            }
            if let current = scan {
                scan = nil
                radio?.stopScan()
                reply(current.id, status, [:])
            }
        }
    }

    private func discovered(_ id: String, _ name: String?, _ rssi: Int, _ services: [String]) {
        guard var current = scan, !id.isEmpty, id.utf8.count <= maxIdBytes else { return }
        let listed = Array(services.prefix(maxServicesPerPeripheral))
        let shown = name.flatMap { $0.isEmpty ? nil : String($0.prefix(maxNameCharacters)) }
        // Generous: every character may need a six byte JSON escape, a UUID text is 36 bytes plus
        // quotes and a comma, and an entry has its keys and braces.
        let size = 64 + id.utf8.count * 6 + (shown?.utf8.count ?? 0) * 6 + listed.count * 40
        let before = current.sizes[id] ?? 0
        if before == 0 {
            guard current.order.count < maxItems else { return }
        }
        // A full budget drops this peripheral and every later new one (those already listed keep
        // being updated): the scan answers with what fit, and Rust never sees the rest.
        guard current.bytes - before + size <= maxScanBytes else { return }
        if before == 0 { current.order.append(id) }
        var entry: [String: Any] = ["id": id, "services": listed]
        if let shown { entry["name"] = shown }
        // 127 is CoreBluetooth's "no reading".
        if rssi != 127 { entry["rssi"] = rssi }
        current.found[id] = entry
        current.sizes[id] = size
        current.bytes += size - before
        scan = current
    }

    private func value(_ id: String, _ characteristic: String, _ data: Data?) {
        guard let link = link(for: id) else { return }
        // CoreBluetooth reports a read reply and a notification through the same callback: while a
        // read of this characteristic is pending, the next value is taken as its reply.
        if let request = link.reads.removeValue(forKey: characteristic) {
            guard let data, data.count <= maxPayload else { return reply(request, .internalError, [:]) }
            return reply(request, .ok, ["data": data.map { Int($0) }])
        }
        // A notification: only for a characteristic Rust subscribed to, and bounded.
        guard link.subscribed.contains(characteristic), let data,
              !data.isEmpty, data.count <= maxPayload else { return }
        notify(link.token, data)
    }

    /// The service table, or `nil` when it is longer than Rust takes.
    private func table(_ services: [RadioService]) -> [[String: Any]]? {
        guard services.count <= maxItems,
              services.allSatisfy({ $0.characteristics.count <= maxItems }) else { return nil }
        return services.map { service in
            ["uuid": service.uuid,
             "characteristics": service.characteristics.map { c in
                 ["uuid": c.uuid, "read": c.read, "write": c.write,
                  "write_without_response": c.writeWithoutResponse,
                  "notify": c.notify, "indicate": c.indicate] as [String: Any]
             }]
        }
    }

    /// Fails everything a link still owes Rust.
    private func fail(_ link: Link, _ status: Status) {
        var owed: [UInt64] = [link.connect, link.discover, link.parked?.id].compactMap { $0 }
        owed += link.notify.values.map(\.id)
        owed += link.reads.values
        if let write = link.write { owed.append(write) }
        for request in owed { reply(request, status, [:]) }
    }
}
