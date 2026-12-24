import Foundation

/// The text of a Bluetooth id in the one form Rust reads: all 128 bits, lowercase.
///
/// CoreBluetooth prints an id from the Bluetooth base range (a 16-bit or 32-bit id such as
/// `180F`) in its short form, and the Rust side parses only the full form, so a short id sent
/// as it is makes a scan or a discovery fail. Text that is not an id comes back only lower-cased,
/// so Rust, not this plugin, decides what to refuse.
func fullBluetoothUuidText(_ text: String) -> String {
  let lower = text.lowercased()
  guard lower.allSatisfy({ $0.isASCII && $0.isHexDigit }) else { return lower }
  switch lower.count {
  case 4: return "0000" + lower + "-0000-1000-8000-00805f9b34fb"
  case 8: return lower + "-0000-1000-8000-00805f9b34fb"
  default: return lower
  }
}

/// Whether two ids name the same attribute, whichever form (short or full, any case) each is in.
func sameBluetoothUuid(_ left: String, _ right: String) -> Bool {
  fullBluetoothUuidText(left) == fullBluetoothUuidText(right)
}
