import FlutterMacOS
import Foundation
import CoreBluetooth

#if canImport(UIKit)
import UIKit
#endif

/// Flutter host backend for Reyin on iOS and macOS.
///
/// Rust runs the printer transports and the IPP server; this plugin provides the
/// pieces Apple requires from the app process:
///
///  - BLE through CoreBluetooth (Rust's host backend forwards scan/connect/GATT)
///  - DNS-SD registration through NetService for the optional in-app IPP server
///  - a background task hint while a long job prints (iOS)
///
/// Requests arrive on MethodChannel("dev.reyin.reyin/host"); native events are pushed
/// on MethodChannel("dev.reyin.reyin/host_events"). No printing logic lives in Swift.
public class ReyinPlugin: NSObject, FlutterPlugin, CBCentralManagerDelegate,
  CBPeripheralDelegate, NetServiceDelegate
{
  private var channel: FlutterMethodChannel?
  private var events: FlutterMethodChannel?
  private var central: CBCentralManager?
  private var peripherals: [String: CBPeripheral] = [:]
  private var connections: [Int: Connection] = [:]
  private var scanResult: FlutterResult?
  private var scanFound: [String: [String: Any]] = [:]
  private var registrationResult: FlutterResult?
  private var netService: NetService?
  private var backgroundTask: UInt64 = 0

  private final class Connection {
    let id: Int
    let peripheral: CBPeripheral
    var result: FlutterResult?
    var pendingRead: CBUUID?
    var pendingServices: Int = 0
    init(id: Int, peripheral: CBPeripheral) {
      self.id = id
      self.peripheral = peripheral
    }
  }

  public static func register(with registrar: FlutterPluginRegistrar) {
    let instance = ReyinPlugin()
    let messenger = registrar.messenger
    let channel = FlutterMethodChannel(
      name: "dev.reyin.reyin/host",
      binaryMessenger: messenger
    )
    let events = FlutterMethodChannel(
      name: "dev.reyin.reyin/host_events",
      binaryMessenger: messenger
    )
    registrar.addMethodCallDelegate(instance, channel: channel)
    instance.channel = channel
    instance.events = events
  }

  public func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
    let arguments = call.arguments as? [String: Any] ?? [:]
    switch call.method {
    case "host.start":
      result(nil)
    case "host.stop":
      stopHost()
      result(nil)
    case "service.start":
      beginBackgroundTask()
      result(nil)
    case "service.stop":
      endBackgroundTask()
      result(nil)
    case "host.cancel":
      central?.stopScan()
      for connection in connections.values {
        connection.result?(FlutterError(
          code: "E_TRANSPORT_TIMEOUT",
          message: "Host request timed out",
          details: nil
        ))
        connection.result = nil
      }
      if let pending = scanResult {
        scanResult = nil
        scanFound = [:]
        pending([])
      }
      if let pending = registrationResult {
        registrationResult = nil
        netService?.stop()
        netService = nil
        pending(FlutterError(
          code: "E_TRANSPORT_TIMEOUT",
          message: "Host request timed out",
          details: nil
        ))
      }
      result(nil)
    default:
      if call.method.hasPrefix("ble.") {
        handleBle(call.method, arguments: arguments, result: result)
      } else if call.method.hasPrefix("nsd.") {
        handleNsd(call.method, arguments: arguments, result: result)
      } else {
        result(FlutterError(code: "E_UNSUPPORTED_OPTION", message: "unknown host method", details: nil))
      }
    }
  }

  private func ensureCentral() -> CBCentralManager? {
    if let central = central { return central }
    central = CBCentralManager(delegate: self, queue: nil)
    return central
  }

  private func emit(_ method: String, _ payload: [String: Any]) {
    DispatchQueue.main.async { [weak self] in
      self?.events?.invokeMethod(method, arguments: payload)
    }
  }

  // MARK: - CBCentralManagerDelegate

  public func centralManagerDidUpdateState(_ central: CBCentralManager) {
    // CoreBluetooth has no request API: a denied permission is surfaced as
    // .unauthorized. Link errors stay distinct from permission errors.
  }

  /// Whether the central is usable, or the contract error to return.
  private func bluetoothError() -> FlutterError? {
    guard let central = central else { return nil }
    switch central.state {
    case .poweredOn:
      return nil
    case .unauthorized:
      return FlutterError(
        code: "E_PERMISSION_REQUIRED",
        message: "Bluetooth permission is missing",
        details: nil
      )
    case .poweredOff, .resetting, .unsupported:
      return FlutterError(
        code: "E_TRANSPORT_GONE",
        message: "Bluetooth is not available",
        details: nil
      )
    default:
      return FlutterError(
        code: "E_TRANSPORT_GONE",
        message: "Bluetooth is still initialising",
        details: nil
      )
    }
  }

  public func centralManager(
    _ central: CBCentralManager,
    didDiscover peripheral: CBPeripheral,
    advertisementData: [String: Any],
    rssi RSSI: NSNumber
  ) {
    let id = peripheral.identifier.uuidString
    let advertised = (advertisementData[CBAdvertisementDataServiceUUIDsKey] as? [CBUUID] ?? [])
      .map { fullBluetoothUuidText($0.uuidString) }
    peripherals[id] = peripheral
    scanFound[id] = [
      "id": id,
      "name": advertisementData[CBAdvertisementDataLocalNameKey] as? String
        ?? peripheral.name ?? "",
      "rssi": RSSI.intValue,
      "services": advertised,
    ]
  }

  public func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
    for connection in connections.values
    where connection.peripheral.identifier == peripheral.identifier {
      connection.result?(nil)
      connection.result = nil
    }
  }

  public func centralManager(
    _ central: CBCentralManager,
    didDisconnectPeripheral peripheral: CBPeripheral,
    error: Error?
  ) {
    for (id, connection) in connections
    where connection.peripheral.identifier == peripheral.identifier {
      connections.removeValue(forKey: id)
      emit("ble.disconnect", ["connection": id])
    }
  }

  public func centralManager(
    _ central: CBCentralManager,
    didFailToConnect peripheral: CBPeripheral,
    error: Error?
  ) {
    for (id, connection) in connections
    where connection.peripheral.identifier == peripheral.identifier {
      connection.result?(FlutterError(
        code: "E_TRANSPORT_GONE",
        message: error?.localizedDescription ?? "BLE connection failed",
        details: nil
      ))
      connection.result = nil
      connections.removeValue(forKey: id)
    }
  }

  // MARK: - BLE requests

  private func handleBle(_ method: String, arguments: [String: Any], result: @escaping FlutterResult) {
    switch method {
    case "ble.scan":
      scan(arguments: arguments, result: result)
    case "ble.connect":
      connect(arguments: arguments, result: result)
    case "ble.discover":
      guard let connection = connection(arguments: arguments, result: result) else { return }
      connection.result = result
      connection.peripheral.discoverServices(nil)
    case "ble.subscribe", "ble.unsubscribe":
      guard let connection = connection(arguments: arguments, result: result),
            let characteristic = characteristic(connection, arguments: arguments)
      else {
        result(FlutterError(code: "E_TRANSPORT_GONE", message: "no such characteristic", details: nil))
        return
      }
      connection.result = result
      connection.peripheral.setNotifyValue(method == "ble.subscribe", for: characteristic)
    case "ble.mtu":
      // Apple negotiates ATT MTU automatically; report the common usable maximum.
      result(["mtu": 247])
    case "ble.write":
      guard let connection = connection(arguments: arguments, result: result),
            let characteristic = characteristic(connection, arguments: arguments),
            let text = arguments["data"] as? String,
            let data = Data(base64Encoded: text)
      else {
        result(FlutterError(code: "E_INVALID_DOCUMENT", message: "invalid write", details: nil))
        return
      }
      let withResponse = arguments["withResponse"] as? Bool ?? true
      if withResponse {
        connection.result = result
        connection.peripheral.writeValue(data, for: characteristic, type: .withResponse)
      } else {
        // CoreBluetooth never calls didWriteValueFor for write-without-response.
        connection.peripheral.writeValue(data, for: characteristic, type: .withoutResponse)
        result(nil)
      }
    case "ble.read":
      guard let connection = connection(arguments: arguments, result: result),
            let characteristic = characteristic(connection, arguments: arguments)
      else {
        result(FlutterError(code: "E_TRANSPORT_GONE", message: "no such characteristic", details: nil))
        return
      }
      connection.result = result
      connection.pendingRead = characteristic.uuid
      connection.peripheral.readValue(for: characteristic)
    case "ble.highPriority":
      result(nil)
    case "ble.disconnect":
      guard let connection = connection(arguments: arguments, result: result) else { return }
      central?.cancelPeripheralConnection(connection.peripheral)
      connections.removeValue(forKey: connection.id)
      emit("ble.disconnect", ["connection": connection.id])
      result(nil)
    default:
      result(FlutterError(code: "E_UNSUPPORTED_OPTION", message: "unknown BLE method", details: nil))
    }
  }

  private func scan(arguments: [String: Any], result: @escaping FlutterResult) {
    guard let central = ensureCentral() else {
      result(FlutterError(code: "E_UNSUPPORTED_OPTION", message: "CoreBluetooth is unavailable", details: nil))
      return
    }
    if let error = bluetoothError() {
      result(error)
      return
    }
    let serviceTexts = arguments["services"] as? [String] ?? []
    let services = serviceTexts.map { CBUUID(string: $0) }
    let timeoutMs = arguments["timeoutMs"] as? Int ?? 5000
    scanFound = [:]
    scanResult = result
    central.scanForPeripherals(withServices: services.isEmpty ? nil : services, options: nil)
    DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(timeoutMs)) { [weak self] in
      guard let self = self else { return }
      central.stopScan()
      let pending = self.scanResult
      self.scanResult = nil
      pending?(Array(self.scanFound.values))
      self.scanFound = [:]
    }
  }

  private func connect(arguments: [String: Any], result: @escaping FlutterResult) {
    guard let central = ensureCentral() else {
      result(FlutterError(code: "E_UNSUPPORTED_OPTION", message: "CoreBluetooth is unavailable", details: nil))
      return
    }
    if let error = bluetoothError() {
      result(error)
      return
    }
    guard let id = arguments["deviceId"] as? String,
          let connectionId = arguments["connection"] as? Int,
          let peripheral = peripherals[id]
    else {
      result(FlutterError(code: "E_TRANSPORT_GONE", message: "unknown BLE device", details: nil))
      return
    }
    let connection = Connection(id: connectionId, peripheral: peripheral)
    connections[connectionId] = connection
    peripheral.delegate = self
    connection.result = result
    central.connect(peripheral, options: nil)
  }

  private func connection(arguments: [String: Any], result: FlutterResult) -> Connection? {
    guard let id = arguments["connection"] as? Int, let connection = connections[id] else {
      result(FlutterError(code: "E_TRANSPORT_GONE", message: "no live BLE connection", details: nil))
      return nil
    }
    return connection
  }

  private func characteristic(_ connection: Connection, arguments: [String: Any]) -> CBCharacteristic? {
    guard let text = arguments["characteristic"] as? String else { return nil }
    for service in connection.peripheral.services ?? [] {
      for characteristic in service.characteristics ?? []
      where sameBluetoothUuid(characteristic.uuid.uuidString, text) {
        return characteristic
      }
    }
    return nil
  }

  // MARK: - CBPeripheralDelegate

  public func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
    guard error == nil else {
      complete(peripheral, error: error)
      return
    }
    let connection = connections.values.first { $0.peripheral.identifier == peripheral.identifier }
    connection?.pendingServices = peripheral.services?.count ?? 0
    if connection?.pendingServices == 0 {
      complete(peripheral, error: nil)
      return
    }
    for service in peripheral.services ?? [] {
      peripheral.discoverCharacteristics(nil, for: service)
    }
  }

  public func peripheral(
    _ peripheral: CBPeripheral,
    didDiscoverCharacteristicsFor service: CBService,
    error: Error?
  ) {
    guard error == nil else {
      complete(peripheral, error: error)
      return
    }
    guard let connection = connections.values.first(where: {
      $0.peripheral.identifier == peripheral.identifier
    }) else { return }
    connection.pendingServices -= 1
    if connection.pendingServices > 0 { return }
    let services: [[String: Any]] = (peripheral.services ?? []).map { service in
      let characteristics: [[String: Any]] = (service.characteristics ?? []).map { characteristic in
        [
          "uuid": fullBluetoothUuidText(characteristic.uuid.uuidString),
          "read": characteristic.properties.contains(.read),
          "write": characteristic.properties.contains(.write),
          "writeWithoutResponse": characteristic.properties.contains(.writeWithoutResponse),
          "notify": characteristic.properties.contains(.notify),
          "indicate": characteristic.properties.contains(.indicate),
        ]
      }
      return [
        "uuid": fullBluetoothUuidText(service.uuid.uuidString),
        "characteristics": characteristics,
      ]
    }
    let pending = connection.result
    connection.result = nil
    pending?(services)
  }

  public func peripheral(
    _ peripheral: CBPeripheral,
    didUpdateValueFor characteristic: CBCharacteristic,
    error: Error?
  ) {
    guard error == nil, let value = characteristic.value else {
      complete(peripheral, error: error)
      return
    }
    guard let connection = connections.values.first(where: {
      $0.peripheral.identifier == peripheral.identifier
    }) else { return }
    if connection.pendingRead == characteristic.uuid {
      connection.pendingRead = nil
      let pending = connection.result
      connection.result = nil
      pending?(["data": value.base64EncodedString()])
      return
    }
    emit("ble.notify", [
      "connection": connection.id,
      "data": value.base64EncodedString(),
    ])
  }

  public func peripheral(
    _ peripheral: CBPeripheral,
    didWriteValueFor characteristic: CBCharacteristic,
    error: Error?
  ) {
    complete(peripheral, error: error)
  }

  public func peripheral(
    _ peripheral: CBPeripheral,
    didUpdateNotificationStateFor characteristic: CBCharacteristic,
    error: Error?
  ) {
    complete(peripheral, error: error)
  }

  private func complete(_ peripheral: CBPeripheral, error: Error?) {
    for connection in connections.values
    where connection.peripheral.identifier == peripheral.identifier {
      let pending = connection.result
      connection.result = nil
      if let error = error {
        pending?(FlutterError(
          code: "E_TRANSPORT_PIPE",
          message: error.localizedDescription,
          details: nil
        ))
      } else {
        pending?(nil)
      }
    }
  }

  // MARK: - DNS-SD

  private func handleNsd(_ method: String, arguments: [String: Any], result: @escaping FlutterResult) {
    switch method {
    case "nsd.register":
      let name = arguments["instance"] as? String ?? "Reyin"
      var type = arguments["serviceType"] as? String ?? "_ipp._tcp."
      if type.hasSuffix(".local.") {
        type = String(type.dropLast(".local.".count))
      }
      if type.hasSuffix(".") == false {
        type += "."
      }
      let port = arguments["port"] as? Int ?? 0
      let service = NetService(domain: "local.", type: type, name: name, port: Int32(port))
      service.delegate = self
      service.setTXTRecord(NetService.data(fromTXTRecord: txtRecord(arguments)))
      registrationResult = result
      netService = service
      service.publish()
    case "nsd.update":
      if let service = netService {
        service.setTXTRecord(NetService.data(fromTXTRecord: txtRecord(arguments)))
      }
      result(nil)
    case "nsd.unregister":
      netService?.stop()
      netService = nil
      result(nil)
    default:
      result(FlutterError(code: "E_UNSUPPORTED_OPTION", message: "unknown NSD method", details: nil))
    }
  }

  private func txtRecord(_ arguments: [String: Any]) -> [String: Data] {
    var txt: [String: Data] = [:]
    for entry in arguments["txt"] as? [[String]] ?? [] where entry.count == 2 {
      txt[entry[0]] = Data(entry[1].utf8)
    }
    return txt
  }

  public func netServiceDidPublish(_ sender: NetService) {
    let pending = registrationResult
    registrationResult = nil
    pending?(nil)
  }

  public func netService(_ sender: NetService, didNotPublish errorDict: [String: NSNumber]) {
    let pending = registrationResult
    registrationResult = nil
    pending?(FlutterError(
      code: "E_INTERNAL",
      message: "DNS-SD registration failed",
      details: nil
    ))
  }

  // MARK: - lifecycle

  private func stopHost() {
    central?.stopScan()
    for connection in connections.values {
      central?.cancelPeripheralConnection(connection.peripheral)
    }
    connections.removeAll()
    netService?.stop()
    netService = nil
    endBackgroundTask()
  }

  private func beginBackgroundTask() {
    #if canImport(UIKit)
    if backgroundTask != 0 { return }
    backgroundTask = UInt64(
      UIApplication.shared.beginBackgroundTask(withName: "dev.reyin.reyin.print") {
        [weak self] in
        self?.endBackgroundTask()
      }.rawValue
    )
    #endif
  }

  private func endBackgroundTask() {
    #if canImport(UIKit)
    if backgroundTask != 0 {
      UIApplication.shared.endBackgroundTask(
        UIBackgroundTaskIdentifier(rawValue: Int(backgroundTask))
      )
      backgroundTask = 0
    }
    #endif
  }
}
