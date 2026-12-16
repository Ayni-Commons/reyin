// The iOS side of the Reyin native host. Rust calls `reyin_host_request` with a request number
// and a small JSON text; this code answers once through `reyin_host_complete` (any thread).
// It holds no Reyin state beyond the presentations it has on screen, keyed by Rust's request
// number (and, in `Ble.swift`, the live radio sessions), and decides nothing about printing,
// storage or the queue.
import UIKit
import UniformTypeIdentifiers

@_silgen_name("reyin_host_complete")
private func rustComplete(_ id: UInt64, _ status: Int32, _ json: UnsafePointer<UInt8>?, _ len: Int)

@_silgen_name("reyin_host_notify")
private func rustNotify(_ connection: UInt64, _ data: UnsafePointer<UInt8>?, _ len: Int)

@_silgen_name("reyin_host_disconnected")
private func rustLinkDown(_ connection: UInt64)

/// The version of the bridge this code speaks. Rust asks for it at launch (`reyin_host_version`)
/// and refuses a host that answers another number; nothing here checks it.
private let bridgeVersion: UInt32 = 1

// Status codes of an answer. Zero is success; the rest are fixed categories.
enum Status: Int32 {
    case ok = 0, timeout = 1, gone = 2, busy = 3, permission = 4, cancelled = 5, internalError = 6
}

func finish(_ id: UInt64, _ status: Status, _ body: Any = [String: Any]()) {
    guard status == .ok,
          let data = try? JSONSerialization.data(withJSONObject: body) else {
        rustComplete(id, status.rawValue, nil, 0)
        return
    }
    data.withUnsafeBytes { raw in
        rustComplete(id, 0, raw.bindMemory(to: UInt8.self).baseAddress, data.count)
    }
}

/// The view controller a new presentation goes on: the top of the active window scene.
@MainActor
private func topController() -> UIViewController? {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    let scene = scenes.first { $0.activationState == .foregroundActive } ?? scenes.first
    var top = scene?.windows.first { $0.isKeyWindow }?.rootViewController
        ?? scene?.windows.first?.rootViewController
    while let next = top?.presentedViewController { top = next }
    return top
}

/// The folder the picker's copies are moved into (the app's temporary folder).
private func picksFolder() -> URL {
    URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("reyin-picks")
}

/// The app's folders. This runs on the calling thread and answers before it returns: Rust asks
/// once at launch, before the main loop runs, and must not wait for the main queue.
private func answerPaths(_ id: UInt64) {
    let fm = FileManager.default
    do {
        let support = try fm.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                 appropriateFor: nil, create: true).appendingPathComponent("Reyin")
        try fm.createDirectory(at: support, withIntermediateDirectories: true)
        let documents = try fm.url(for: .documentDirectory, in: .userDomainMask,
                                   appropriateFor: nil, create: true)
        let picks = picksFolder()
        try fm.createDirectory(at: picks, withIntermediateDirectories: true)
        finish(id, .ok, ["support": support.resolvingSymlinksInPath().path,
                         "documents": documents.resolvingSymlinksInPath().path,
                         "picks": picks.resolvingSymlinksInPath().path])
    } catch {
        finish(id, .internalError)
    }
}

/// One picker on screen. The system copies the chosen file; this moves the copy into the
/// folder Rust named and answers with its path.
@MainActor
private final class PickerDelegate: NSObject, UIDocumentPickerDelegate,
                                    UIAdaptivePresentationControllerDelegate {
    let id: UInt64
    let picks: URL
    var done = false

    init(id: UInt64, picks: URL) {
        self.id = id
        self.picks = picks
    }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        guard let source = urls.first else { return answer(.ok, ["path": NSNull()]) }
        // Rust may have cancelled between the pick and this call: nothing is moved into the
        // picks folder for an answer nobody will read, and the system's copy is removed.
        guard !done else {
            try? FileManager.default.removeItem(at: source)
            return
        }
        let name = UUID().uuidString + "-" + source.lastPathComponent
        let target = picks.appendingPathComponent(name)
        do {
            try FileManager.default.createDirectory(at: picks, withIntermediateDirectories: true)
            try FileManager.default.moveItem(at: source, to: target)
            answer(.ok, ["path": target.path])
        } catch {
            try? FileManager.default.removeItem(at: source)
            answer(.internalError)
        }
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        answer(.ok, ["path": NSNull()])
    }

    /// The person swiped the picker down: that is a cancel, and the host is free again.
    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        answer(.ok, ["path": NSNull()])
    }

    func answer(_ status: Status, _ body: [String: Any] = [:]) {
        guard !done else { return }
        done = true
        Host.shared.pickerDone(id)
        finish(id, status, body)
    }
}

@MainActor
private final class Host {
    static let shared = Host()
    var picker: (UIDocumentPickerViewController, PickerDelegate)?
    var alert: (UIAlertController, UInt64)?

    func pickerDone(_ id: UInt64) {
        if picker?.1.id == id { picker = nil }
    }

    func pickFile(_ id: UInt64, types: [String]) {
        guard picker == nil, let top = topController() else {
            return finish(id, picker == nil ? .gone : .busy)
        }
        let kinds: [UTType] = types.compactMap {
            switch $0 {
            case "label_json": return .json
            case "csv": return .commaSeparatedText
            case "png": return .png
            case "jpeg": return .jpeg
            default: return nil
            }
        }
        guard !kinds.isEmpty else { return finish(id, .internalError) }
        let picks = picksFolder()
        let controller = UIDocumentPickerViewController(forOpeningContentTypes: kinds, asCopy: true)
        controller.allowsMultipleSelection = false
        let delegate = PickerDelegate(id: id, picks: picks)
        controller.delegate = delegate
        controller.presentationController?.delegate = delegate
        picker = (controller, delegate)
        top.present(controller, animated: true)
    }

    func confirm(_ id: UInt64, _ body: [String: Any]) {
        guard alert == nil, let top = topController(),
              let title = body["title"] as? String, let text = body["text"] as? String,
              let yes = body["confirm"] as? String, let no = body["cancel"] as? String else {
            return finish(id, alert == nil ? .gone : .busy)
        }
        let controller = UIAlertController(title: title, message: text, preferredStyle: .alert)
        var answered = false
        let reply: (Bool) -> Void = { [weak self] value in
            guard !answered else { return }
            answered = true
            self?.alert = nil
            finish(id, .ok, ["yes": value])
        }
        controller.addAction(UIAlertAction(title: no, style: .cancel) { _ in reply(false) })
        controller.addAction(UIAlertAction(title: yes, style: .default) { _ in reply(true) })
        alert = (controller, id)
        top.present(controller, animated: true)
    }

    func cancel(target: UInt64) {
        if let (controller, delegate) = picker, delegate.id == target {
            delegate.done = true
            picker = nil
            controller.dismiss(animated: true)
            finish(target, .cancelled)
        } else if let (controller, id) = alert, id == target {
            alert = nil
            controller.dismiss(animated: true)
            finish(target, .cancelled)
        }
    }

    func openURL(_ id: UInt64, _ text: String) {
        guard let url = URL(string: text), let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https", url.host != nil else {
            return finish(id, .internalError)
        }
        UIApplication.shared.open(url, options: [:]) { ok in
            finish(id, ok ? .ok : .internalError)
        }
    }
}

/// The Bluetooth side, over CoreBluetooth. Its radio is made at the first Bluetooth request.
@MainActor
private let bluetooth = BleHost(
    makeRadio: { CoreBluetoothRadio() },
    reply: finish,
    notify: { token, data in
        data.withUnsafeBytes { rustNotify(token, $0.bindMemory(to: UInt8.self).baseAddress, data.count) }
    },
    linkDown: rustLinkDown,
    after: { delay, work in
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { MainActor.assumeIsolated(work) }
    })

private let bluetoothOps: Set<String> = [
    "scan", "connect", "discover", "subscribe", "unsubscribe", "mtu", "write", "read",
    "high_priority", "disconnect",
]

@_cdecl("reyin_host_version")
public func reyinHostVersion() -> UInt32 { bridgeVersion }

/// The one entry Rust calls. `json` is valid only during the call, so it is copied first.
@_cdecl("reyin_host_request")
public func reyinHostRequest(_ host: UnsafeMutableRawPointer?, _ id: UInt64,
                             _ json: UnsafePointer<UInt8>?, _ len: Int) {
    guard let json, len > 0, len <= 64 * 1024,
          let object = try? JSONSerialization.jsonObject(with: Data(bytes: json, count: len)),
          let body = object as? [String: Any], let op = body["op"] as? String else {
        return finish(id, .internalError)
    }
    if op == "paths" { return answerPaths(id) }
    DispatchQueue.main.async {
        MainActor.assumeIsolated {
            let host = Host.shared
            switch op {
            case "pick_file": host.pickFile(id, types: body["types"] as? [String] ?? [])
            case "confirm": host.confirm(id, body)
            case "cancel":
                if let target = (body["target"] as? NSNumber)?.uint64Value {
                    host.cancel(target: target)
                    bluetooth.cancel(target: target)
                }
            case "open_url": host.openURL(id, body["url"] as? String ?? "")
            case _ where bluetoothOps.contains(op): bluetooth.handle(id, body)
            default: finish(id, .internalError)
            }
        }
    }
}
