# Mobile editor guide (iOS, simulator only)

The Reyin editor also runs as an iPhone and iPad app. This page says what that app does, what was
tried, and what was **not**. Read the limits first: the app has only ever run on iOS simulators.
Nobody has run it on a physical iPhone or iPad, and nobody has printed from a phone over Bluetooth.

Every claim carries a tag such as [E1]. The tags are explained in [Evidence](#evidence) at the end.
A statement without a tag is a pointer to another page. The app is a development build: it is not
in the App Store, and you build it yourself. This page is for the developer or tester who wants to
try it, not yet for a shopkeeper who wants to print labels from a phone. For that, use the
[editor](editor.md) on a computer.

## Limits

| Limit | Status |
| --- | --- |
| Physical iPhone or iPad | not tested. Simulators only [E3] [E5] |
| Printing over Bluetooth from a phone | not tested. The simulator has no Bluetooth; the code was checked against a scripted fake radio and the simulator showed only the "Bluetooth is off" answer [E2] [E4] |
| iPhone Duo (dual screen) in its closed, half-open and open postures | not tested. The device was in use by another session [E5] |
| Android | not built, not run. Do not plan on it for this release [E6] |
| Intel Mac simulators | not supported by the build scripts [E7] |
| Real printers of any kind from the app | not tested. The one print that was compared ran through a print server on the Mac [E1] |

The first four rows repeat the known issues
page; if the two ever disagree, that page wins. The Intel-simulator and print-server-only rows are
this guide's own additions and are not on the known issues page.

## What the iOS editor does

All of this was seen on a simulator running iOS 27.

- **It is the same editor.** The app is the web editor running in the system web view, with a small
  native layer for folders, the file picker, alerts and Bluetooth [E1]. The Welcome, Presets,
  Design and Print screens of the [editor guide](editor.md) are there, in light and dark themes [E1] [E5].
- **Layout.** On the 11 simulators checked (five iPhones and six iPads) the Welcome, canvas,
  Element Properties and Print screens fitted and could be reached by touch, with no Blocker, High
  or Medium finding. On a phone the panels are sheets; on an iPad they are docked or drawers [E5].
- **Touch.** The canvas takes pointer events, and only the pointer that pressed owns a drag; this is
  covered by unit tests, not by a recorded finger test [E1]. On a phone, Return in the canvas text box adds a line and a tap
  outside applies the text (seen on an iPhone 17e simulator) [E8].
- **Typing.** Fast typing into a field no longer loses characters: 77 characters typed at full
  speed were all kept on an iPhone 17 and an iPad Air 11-inch simulator, where before about half were lost [E9].
- **Files.** Labels are saved in the app's own folders. Opening a label uses the iOS file picker, which has unit tests behind a fake host and no
  recorded simulator walk of its own [E1].
- **Printing to a print server.** The Print screen can send the label to a print server on your
  local network. In the one test, `reyin-server` ran on the Mac and the app on an iPhone 17
  simulator; the page it received matched a `reyin render` of the same label with zero differing
  dots [E1]. The client's tests (`only_local_addresses_are_judged_connectable` and its neighbours in
  `crates/reyin-editor-ui/src/mobile_net.rs`) refuse a public address, `https`, an address with a
  password, and a redirect [E1].
- **Bluetooth.** In the printer chooser, "Look for Bluetooth printers" is the only thing that asks for
  Bluetooth, so the permission question never appears at launch [E4]. It lists printers that the
  catalogue identifies by a sure Bluetooth name and that use the TSPL driver [E4]. If Bluetooth is off
  or refused, the chooser says so in one sentence and the print server stays usable [E4]. Everything
  past that answer was checked with a scripted fake radio, not a real printer: scan, connect, writes in
  chunks of 182 bytes, a link dropped mid-write, and a malformed advertisement [E2] [E4].

## Which printers and connections were tried

| Connection | What was tried | Result |
| --- | --- | --- |
| Print server on the Mac (`reyin-server`) | Printer list and one print from an iPhone 17 simulator | Worked; the page matched `reyin render` [E1]. A direct print from the same simulator reported "Completed." [E9] |
| Bluetooth LE, simulator | The chooser on an iPhone 17 simulator | "Bluetooth is off. Turn it on, then look again." No system pop-up appeared [E4] |
| Bluetooth LE, scripted fake radio | Rust tests of the bridge, Swift tests on an iPhone 17 simulator, the Print screen over a scripted backend | Passed [E2] [E4] |
| Bluetooth LE, a real printer | Not run [E2] [E4] | not tested |
| USB, network printers by name, IPP from the phone | Not tried | not tested |
| Any printer driven by a physical phone | Not run | not tested |

The [supported printers](supported-printers.md) page says how far each printer model has been
checked. It does not list any result that came from a phone.

## Try it on a simulator

None of the steps below was run for this page; they are the steps the build script and the tests name.

You need a Mac with full Xcode and the pinned Rust toolchain. Apple Silicon only [E7].

1. From the repository root, run `packaging/ios/build.sh`. It builds the app for the simulator with
   an ad hoc signature and prints the path of the `.app`. No Apple account or certificate is used [E1].
2. Install that `.app` on a booted simulator with `xcrun simctl install booted <path>`, then open it [E1].
3. To print, start `reyin-server --serve 127.0.0.1:9102` on the Mac, then enter `http://127.0.0.1:9102` in the
   chooser's print server field under Advanced [E1] [E9]. Use a printer port (9100 to 9109, 515 or 631):
   the app accepts a loopback address only on those ports. On a real phone the print server is another machine's
   address on the network, so this loopback setup is for simulator testing only. The field starts empty on the phone,
   with a network address as its example; type the address of the computer running the print server.

Each step is marked "not run here": the evidence tags show where it was run [E1] [E9].

## Known small problems

The device pass found six Low problems (focus rings after a tap, a Print bar that hid the printer
chooser on small phones, keyboard wording on touch screens, an internal id in a hint, a rotation
handle and ruler labels at the edges, and a wrapped Print header on an iPhone 17e). A follow-up
fixed them and was re-checked on one iPhone and one iPad simulator [E5] [E8]. Still open:

- Two quick taps on a Text element on the iPhone simulator did not start the in-place edit; the menu
  item "Edit text" did. Whether a double tap should open it on touch is undecided [E8].
- The rotation handle near the top edge was not seen again on a simulator after the fix [E8].

## Evidence

The tags above point to this table. Each row says what was done and where you can check it in this
repository. The run notes and captures of the simulator sessions are kept by the maintainers and are
not part of the repository; the code and tests are. The `cargo test` commands in the last column
were not run for this page; they are the commands that run those tests.

| Tag | What was done | Where to check |
| --- | --- | --- |
| E1 | The app was built with `packaging/ios/build.sh` and run on an iPhone 17 simulator (iOS 27). A label was printed through `reyin-server` on the Mac, and the page it received was compared with `reyin render` of the same label: same size, zero differing dots. Unit tests cover the bridge, the app storage, the print server client and the canvas pointer rules | `packaging/ios/`, `crates/reyin-mobile-host`, `crates/reyin-editor-ui` (`cargo test -p reyin-mobile-host`; `cargo test -p reyin-editor-ui --no-default-features --features mobile`); the mobile host page |
| E2 | The Bluetooth bridge was tested against a scripted fake radio: Rust tests for scan, connect, writes in chunks, a drop mid-write and malformed data, and Swift tests on an iPhone 17 simulator. No physical iPhone with a Bluetooth printer was used | `crates/reyin-mobile-host` (`cargo test -p reyin-mobile-host`), `packaging/ios/ReyinHostTests` |
| E3 | The simulator has no Bluetooth, so nothing real can be scanned on it | the same tests as E2 |
| E4 | On an iPhone 17 simulator the printer chooser showed "Bluetooth is off. Turn it on, then look again.", with no system question at launch. Tests over a scripted backend cover found, sent in 182-byte chunks, closed, and the refusal, off and timeout reasons | `crates/reyin-editor-ui` (`cargo test -p reyin-editor-ui --no-default-features --features mobile`) |
| E5 | A layout and touch pass on 11 simulators (iPhone 17, 17e, Air, 18 Pro, 18 Pro Max; iPad mini, iPad (A16), iPad Air 11 and 13, iPad Pro 11 and 13), light and dark, on the Welcome, canvas, Element Properties and Print screens. Printing was not part of that pass. The iPhone Duo was in use and was not checked | not reproducible from the repository; run the app on a simulator to repeat it |
| E6 | The Android app was never built or run | known issues |
| E7 | The iOS library script builds arm64 device and simulator slices only | `scripts/build-ios-xcframework.sh` |
| E8 | Fixes for the six Low findings of the layout pass, re-checked on an iPhone 17e and an iPad mini simulator; the Return key in the canvas text box adds a line on a phone and a tap outside applies it (iPhone 17e) | `crates/reyin-editor-ui` tests (`cargo test -p reyin-editor-ui`) |
| E9 | Fast typing was fixed: 77 characters typed at full speed were all kept on an iPhone 17 and an iPad Air 11-inch simulator, where about half were lost before. A direct print from the iPhone 17 simulator reported "Completed." | `crates/reyin-editor-ui` (`src/input_echo_guard.js` and its tests) |

The mobile toolkit for app developers (Flutter on iOS and Android) is a separate thing, described in
[binding-mobile](binding-mobile.md).
