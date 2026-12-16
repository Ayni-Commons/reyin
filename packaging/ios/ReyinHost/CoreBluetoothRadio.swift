// The one real `BleRadio`: CoreBluetooth in the central role. It translates calls and delegate
// callbacks into the strings, bytes and `RadioEvent`s `BleHost` works with, and keeps nothing
// else: no policy, no queue. It is created the first time Rust asks for Bluetooth, which is what
// makes the system show its permission prompt.
//
// Everything it reports comes from a nearby device and is untrusted; `BleHost` bounds it.
import CoreBluetooth
import Foundation

@MainActor
final class CoreBluetoothRadio: NSObject, BleRadio, CBCentralManagerDelegate, CBPeripheralDelegate {
    var onEvent: (@MainActor (RadioEvent) -> Void)?
    private(set) var state: RadioState = .unknown

    private var central: CBCentralManager?
    private var peripherals: [String: CBPeripheral] = [:]
    /// Characteristic discovery in progress: services still to answer, and whether one failed.
    private var discovering: [String: (left: Int, failed: Bool)] = [:]

    override init() {
        super.init()
        // The main queue: every delegate callback arrives on the main thread.
        central = CBCentralManager(delegate: self, queue: nil)
    }

    private nonisolated static func map(_ state: CBManagerState) -> RadioState {
        switch state {
        case .poweredOn: return .poweredOn
        case .unauthorized: return .unauthorized
        case .unknown: return .unknown
        default: return .unavailable
        }
    }

    private func emit(_ event: RadioEvent) { onEvent?(event) }

    private func key(_ peripheral: CBPeripheral) -> String { peripheral.identifier.uuidString }

    private func uuid(_ value: CBUUID) -> String {
        canonicalUUID(value.uuidString) ?? value.uuidString.lowercased()
    }

    private func characteristic(_ id: String, _ text: String) -> (CBPeripheral, CBCharacteristic)? {
        guard let peripheral = peripherals[id] else { return nil }
        for service in peripheral.services ?? [] {
            for candidate in service.characteristics ?? [] where uuid(candidate.uuid) == text {
                return (peripheral, candidate)
            }
        }
        return nil
    }

    // MARK: BleRadio

    func startScan(services: [String]) {
        // Forget what was seen before, except the peripherals still in use.
        peripherals = peripherals.filter { $0.value.state != .disconnected }
        central?.scanForPeripherals(withServices: services.isEmpty ? nil : services.map { CBUUID(string: $0) },
                                    options: nil)
    }

    func stopScan() { central?.stopScan() }

    func connect(_ id: String) -> Bool {
        guard let peripheral = peripherals[id] else { return false }
        peripheral.delegate = self
        central?.connect(peripheral, options: nil)
        return true
    }

    func isDisconnected(_ id: String) -> Bool {
        peripherals[id].map { $0.state == .disconnected } ?? true
    }

    func cancelConnection(_ id: String) {
        if let peripheral = peripherals[id] { central?.cancelPeripheralConnection(peripheral) }
    }

    func discoverServices(_ id: String) {
        guard let peripheral = peripherals[id] else { emit(.services(id, nil)); return }
        discovering[id] = nil
        peripheral.discoverServices(nil)
    }

    func setNotify(_ id: String, characteristic text: String, on: Bool) -> Bool {
        guard let (peripheral, found) = characteristic(id, text) else { return false }
        peripheral.setNotifyValue(on, for: found)
        return true
    }

    func write(_ id: String, characteristic text: String, data: Data, withResponse: Bool) -> Bool {
        guard let (peripheral, found) = characteristic(id, text) else { return false }
        peripheral.writeValue(data, for: found, type: withResponse ? .withResponse : .withoutResponse)
        return true
    }

    func canSendWithoutResponse(_ id: String) -> Bool {
        peripherals[id]?.canSendWriteWithoutResponse ?? false
    }

    func read(_ id: String, characteristic text: String) -> Bool {
        guard let (peripheral, found) = characteristic(id, text) else { return false }
        peripheral.readValue(for: found)
        return true
    }

    func maxWriteLength(_ id: String) -> Int {
        peripherals[id]?.maximumWriteValueLength(for: .withoutResponse) ?? 20
    }

    // MARK: CBCentralManagerDelegate

    nonisolated func centralManagerDidUpdateState(_ central: CBCentralManager) {
        let mapped = Self.map(central.state)
        MainActor.assumeIsolated {
            state = mapped
            onEvent?(.state(mapped))
        }
    }

    nonisolated func centralManager(_ central: CBCentralManager, didDiscover peripheral: CBPeripheral,
                                    advertisementData: [String: Any], rssi RSSI: NSNumber) {
        let services = (advertisementData[CBAdvertisementDataServiceUUIDsKey] as? [CBUUID] ?? [])
        let name = advertisementData[CBAdvertisementDataLocalNameKey] as? String ?? peripheral.name
        MainActor.assumeIsolated {
            let id = key(peripheral)
            // Bounded: a crowd of advertisers cannot grow the table without end.
            guard peripherals[id] != nil || peripherals.count < maxItems else { return }
            peripherals[id] = peripheral
            onEvent?(.discovered(id: id, name: name, rssi: RSSI.intValue,
                                 services: services.prefix(maxItems).map { uuid($0) }))
        }
    }

    nonisolated func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        MainActor.assumeIsolated { onEvent?(.connected(key(peripheral))) }
    }

    nonisolated func centralManager(_ central: CBCentralManager,
                                    didFailToConnect peripheral: CBPeripheral, error: Error?) {
        MainActor.assumeIsolated { onEvent?(.connectFailed(key(peripheral))) }
    }

    nonisolated func centralManager(_ central: CBCentralManager,
                                    didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        MainActor.assumeIsolated {
            discovering[key(peripheral)] = nil
            onEvent?(.disconnected(key(peripheral)))
        }
    }

    // MARK: CBPeripheralDelegate

    nonisolated func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        MainActor.assumeIsolated {
            let id = key(peripheral)
            let services = peripheral.services ?? []
            guard error == nil, services.count <= maxItems else { emit(.services(id, nil)); return }
            if services.isEmpty { emit(.services(id, [])); return }
            discovering[id] = (services.count, false)
            for service in services { peripheral.discoverCharacteristics(nil, for: service) }
        }
    }

    nonisolated func peripheral(_ peripheral: CBPeripheral,
                                didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        MainActor.assumeIsolated {
            let id = key(peripheral)
            guard var progress = discovering[id] else { return }
            progress.left -= 1
            if error != nil { progress.failed = true }
            discovering[id] = progress
            guard progress.left == 0 else { return }
            discovering[id] = nil
            guard !progress.failed else { emit(.services(id, nil)); return }
            let table = (peripheral.services ?? []).map { service in
                RadioService(uuid: uuid(service.uuid),
                             characteristics: (service.characteristics ?? []).map { c in
                                 RadioCharacteristic(
                                     uuid: uuid(c.uuid),
                                     read: c.properties.contains(.read),
                                     write: c.properties.contains(.write),
                                     writeWithoutResponse: c.properties.contains(.writeWithoutResponse),
                                     notify: c.properties.contains(.notify),
                                     indicate: c.properties.contains(.indicate))
                             })
            }
            onEvent?(.services(id, table))
        }
    }

    nonisolated func peripheral(_ peripheral: CBPeripheral,
                                didUpdateNotificationStateFor characteristic: CBCharacteristic,
                                error: Error?) {
        MainActor.assumeIsolated {
            onEvent?(.notifyState(key(peripheral), characteristic: uuid(characteristic.uuid),
                                  ok: error == nil))
        }
    }

    nonisolated func peripheral(_ peripheral: CBPeripheral,
                                didWriteValueFor characteristic: CBCharacteristic, error: Error?) {
        MainActor.assumeIsolated { onEvent?(.wrote(key(peripheral), ok: error == nil)) }
    }

    nonisolated func peripheral(_ peripheral: CBPeripheral,
                                didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        let value = error == nil ? characteristic.value : nil
        MainActor.assumeIsolated {
            onEvent?(.value(key(peripheral), characteristic: uuid(characteristic.uuid), data: value))
        }
    }

    nonisolated func peripheralIsReady(toSendWriteWithoutResponse peripheral: CBPeripheral) {
        MainActor.assumeIsolated { onEvent?(.readyToWrite(key(peripheral))) }
    }
}
