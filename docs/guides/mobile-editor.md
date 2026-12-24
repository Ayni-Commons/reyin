# Mobile editor guide (iPhone, iPad and Android: simulators and emulators only)

The Reyin editor also runs as an iPhone, iPad and Android app. This page says what those apps do,
what was tried, and what was **not**. Read the limits first: the apps have only ever run on iOS
simulators and on an Android emulator. Nobody has run either on a physical phone or tablet, and
nobody has printed from a phone to a real printer, over Bluetooth or over the network.

Every claim carries a tag such as [E1]. The tags are explained in [Evidence](#evidence) at the end.
A statement without a tag is a pointer to another page. **No phone app file is attached to
version 0.1.0-alpha.4.** You build the app yourself from the source: it is a development build, not in
the App Store or Google Play, and on Android it is signed with the debug key every Android build
tool makes [E6]. This page is for the developer or tester who wants to try it, not yet for a
shopkeeper who wants to print labels from a phone. For that, use the [editor](editor.md) on a
computer.

## Limits

| Limit | Status |
| --- | --- |
| Physical iPhone, iPad, Android phone or Android tablet | not tested. Simulators and one Android emulator only [E3] [E5] [E6] |
| Printing over Bluetooth from a phone | not tested. The iOS simulator has no Bluetooth; the Android emulator has an adapter but no printer to find. The code was checked against scripted fake radios, and the permission questions and the "Bluetooth is off" and "no printer found" answers were seen [E2] [E4] [E15] |
| Real printers of any kind from a phone, over the network or Bluetooth | not tested. The pages that were compared went through a print server or a simulated printer on the computer [E1] [E12] [E13] |
| Android version | Android 12 or later (API 31); the app is built for 64-bit Arm only; the target level is 35. Tried on Android 15 only [E6] |
| Android USB printers | not offered. A phone editor has no USB printing on either system [E6] |
| Android release build | none. The build script makes a debug build; a release build, signing and a store listing are not done [E6] |
| iPhone Duo (dual screen) | walked on the simulator in its three postures: usable, with open Low problems listed on the known issues page [E16] |
| Intel Mac simulators | not supported by the build scripts [E7] |
| A print server on another computer | not offered: the only print server Reyin ships answers its own computer [E12] |

The rows repeat the known issues page; if the two
ever disagree, that page wins.

## What the editor does on a phone

Seen on a simulator running iOS 27 and on an Android 15 emulator.

- **It is the same editor.** The app is the web editor running in the system web view, with a small
  native layer for folders, the file picker, alerts and Bluetooth [E1] [E6]. The Welcome, Presets,
  Design and Print screens of the [editor guide](editor.md) are there, in light and dark themes [E1] [E5] [E15].
  On Android the page follows the phone's dark mode and the status and navigation bars take the page's colour: this was changed after
  the emulator walk and checked on the emulator by itself, with the theme on System, Light and Dark; a start in dark mode can show a light
  flash until the page first reports its colour [E10].
- **Layout.** On the 11 iOS simulators checked (five iPhones and six iPads) the Welcome, canvas,
  Element Properties and Print screens fitted and could be reached by touch, with no Blocker, High
  or Medium finding. On a phone the panels are sheets; on a tablet they are docked or drawers [E5].
  On the Android emulator the screens were checked in portrait and landscape at four sizes (from 360 by 640 to 1280 by 800
  dp): no screen scrolls sideways or has a control under a bar or the keyboard. Dark mode, a larger font and three-button
  navigation were checked together at 360 by 640 only, and a later walk at the largest font size found the text grows and
  nothing is cut, but the small icons do not grow [E10] [E15]. Only one phone width (412 dp) was walked by hand; the 360 by 640 dp size was checked by a script, and there was no phone narrower than that and no folding screen [E10] [E15].
- **Touch.** The canvas takes pointer events, and only the pointer that pressed owns a drag; this is
  covered by unit tests, not by a recorded finger test [E1]. On a phone, Return in the canvas text box adds a line and a tap
  outside applies the text (seen on an iPhone 17e simulator) [E8].
- **Typing.** Fast typing into a field no longer loses characters: 77 characters typed at full
  speed were all kept on an iPhone 17 and an iPad Air 11-inch simulator, and on an Android emulator, where
  before about half were lost on iOS [E9] [E10].
- **Files on iOS.** Labels are saved in the app's own folders. Opening a label uses the iOS file picker, which has unit tests behind a fake host and no
  recorded simulator walk of its own [E1].
- **Files on Android.** Save opens Android's own save window and writes the label where you choose; Open uses the system
  picker; "Add image" uses the system picker for PNG and JPEG. A label saved this way keeps the values typed into its variables,
  except secret, counter, QR code and image values, which are not saved (see the [label format](label-format.md)); this is checked by tests, with no emulator check of it recorded [E18]. On the emulator these were seen: a save, a closed save window, a save
  over an existing file (the file ended up whole, with no old tail), a failed write (no document left behind), Open after a restart and
  a PNG and a JPEG import [E11].
- **Back.** The system Back button and gesture close the topmost window, menu or question, one at a time; on Design
  they move the app to the background and never end it. Back never confirms, prints, saves or discards anything [E14].
- **Restarts.** If Android ends the app while it is in the background, the next start reads the saved print queue, lists what
  was waiting and sends nothing until you press Print all or Continue. A copy that was on its way when the app ended is never
  shown as printed [E14].
- **Printing to a print server.** The Print screen can send the label to a print server on your
  computer, as a developer's check. In the iOS test, `reyin-server` ran on the Mac and the app on an iPhone 17
  simulator; the page it received matched a `reyin render` of the same label with zero differing
  dots [E1]. The Android emulator did the same, through a forwarded port or a small proxy on the computer [E12]. The client's tests
  (`only_local_addresses_are_judged_connectable` and its neighbours in
  `crates/reyin-editor-ui/src/mobile_net.rs`) refuse a public address, `https`, an address with a
  password, and a redirect [E1].
- **Printing to a network printer.** "A network printer by its address" takes a number address and a port (9100 to start with), a
  printer model you choose, and sends the label over raw port 9100. On the Android emulator the page that reached a simulated
  printer equalled `reyin render`, with zero differing dots [E13]. The result says "sent", never "printed", because a printer on this port
  does not answer [E13].
- **Bluetooth.** In the printer chooser, "Look for Bluetooth printers" is the only thing that asks for
  Bluetooth, so the permission question never appears at launch [E4] [E15]. It lists printers that the
  catalogue identifies by a sure Bluetooth name and that use the TSPL driver [E4]. If Bluetooth is off
  or refused, the chooser says so in one sentence and the print server stays usable [E4] [E15]. Everything
  past that answer was checked with a scripted fake radio, not a real printer: scan, connect, writes in
  chunks of 182 bytes, a link dropped mid-write, and a malformed advertisement [E2] [E4] [E15]. On Android the app
  asks for the "Nearby devices" permission, and for no location permission, when you first look for a printer [E15].

## Which printers and connections were tried

| Connection | What was tried | Result |
| --- | --- | --- |
| Print server on the Mac (`reyin-server`) | Printer list and one print from an iPhone 17 simulator | Worked; the page matched `reyin render` [E1]. A direct print from the same simulator reported "Completed." [E9] |
| Print server on the Mac (`reyin-server`), Android | Printer list, one print and a queue of three from an Android 15 emulator, through a forwarded port and through a proxy | Worked; the page matched `reyin render` [E12] |
| Network printer by its address, Android | A label to a simulated printer on the Mac from the emulator; a port nothing listens on; a refused port | Worked; the page matched `reyin render`; the refusals were plain [E13] |
| Bluetooth LE, iOS simulator | The chooser on an iPhone 17 simulator | "Bluetooth is off. Turn it on, then look again." No system pop-up appeared [E4] |
| Bluetooth LE, Android emulator | The permission question, a refusal, "Bluetooth is off", "No Bluetooth printer found" | As described; no printer exists on the emulator to choose [E15] |
| Bluetooth LE, scripted fake radio | Rust tests of the bridge, Swift tests on an iPhone 17 simulator, Kotlin tests on the JVM, the Print screen over a scripted backend | Passed [E2] [E4] [E15] |
| Bluetooth LE, a real printer | Not run [E2] [E4] [E15] | not tested |
| USB, IPP from the phone, a printer by name | Not tried; USB is not offered on a phone | not tested |
| Any printer driven by a physical phone | Not run | not tested |

The [supported printers](supported-printers.md) page says how far each printer model has been
checked. It does not list any result that came from a phone.

## What happens to unsaved work

A label you have not saved lives in the page only. It stays through a turn of the phone, dark mode, a change of font size,
display size, bold text or language [E14]. It is **lost** when Android ends the app: the app keeps no draft. That happens when the
system needs the memory while the app is in the background, and also, in a developer setting called "Don't keep
activities", when the save or open window opens. In that case the answer of the window reaches a new copy of the app on the
Welcome screen: an unsaved label is gone, a file you chose to open is not opened, and a save can leave an empty file where you chose
[E14]. What to do: save the label before you leave the app, and look in the folder you chose for an empty file if a save was interrupted.

The print queue is kept: after a restart it lists what was waiting, idle, and a copy that was on its way when the app ended can
print again if you press Print all, so the queue says to check the last label [E14].

## Which way to print from a real phone

The one print server Reyin ships, `reyin-server`, is a demo: it listens only on its own computer, answers only a request that names
that computer, and prints only on simulated printers [E12]. So no program of Reyin's answers a phone on your network at a print server
address. A phone reaches a real printer in two ways: "A network printer by its address" (a printer that takes raw port 9100) and
Bluetooth. Neither has been tried with a real printer [E13] [E15].

On Android every app shares the phone's own loopback address. A printer or print-server address on the phone itself
(`127.0.0.1`), on a printer port, reaches whatever app listens there, not a service of Reyin's. The app keeps such addresses
because the emulator tests use them; type the printer's own address on your network [E17]. The check looks at the address, not the path to it: a VPN that
routes a private range, or a mobile network that uses one, can carry a label to a network that is not yours [E13].

## Try it on a simulator or an emulator

None of the steps below was run for this page; they are the steps the build scripts and the tests name.

**iPhone and iPad.** You need a Mac with full Xcode and the pinned Rust toolchain. Apple Silicon only [E7].

1. From the repository root, run `packaging/ios/build.sh`. It builds the app for the simulator with
   an ad hoc signature and prints the path of the `.app`. No Apple account or certificate is used [E1].
2. Install that `.app` on a booted simulator with `xcrun simctl install booted <path>`, then open it [E1].
3. To print, start `reyin-server --serve 127.0.0.1:9102` on the Mac, then enter `http://127.0.0.1:9102` in the
   chooser's print server field under Advanced [E1] [E9]. Use a printer port (9100 to 9109, 515 or 631):
   the app accepts a loopback address only on those ports.

**Android.** You need the Android SDK and NDK, Java, the pinned Rust toolchain with its Android target and the build tool the
script names; the script's default paths are those of an Apple-silicon Mac, where it has been run, and nowhere else [E6].

1. From the repository root, run `packaging/android/build.sh`. It makes a debug build for the emulator, signed with the debug key, and prints the
   path of the app file [E6].
2. Install it on an Android 12 or later arm64 emulator with `adb install`, then open it [E6].
3. To print, start `reyin-server --serve 127.0.0.1:9102` on the computer, forward the port with `adb reverse tcp:9102 tcp:9102`, and
   enter `http://127.0.0.1:9102` in the chooser's print server field. The emulator's own name for the computer, `10.0.2.2`,
   does not work with `reyin-server`: it answers 403, and the app says so [E12].

A phone with a real printer is not covered by these steps.

## Known small problems

The device pass on the iOS simulators found six Low problems (focus rings after a tap, a Print bar that hid the printer
chooser on small phones, keyboard wording on touch screens, an internal id in a hint, a rotation
handle and ruler labels at the edges, and a wrapped Print header on an iPhone 17e). A follow-up
fixed them and was re-checked on one iPhone and one iPad simulator [E5] [E8]. The walk on the Android emulator then found more
small problems on the screens, which are listed on the known issues
page with what to do about each [E15]. Still open from the iOS passes:

- Two quick taps on a Text element on the iPhone simulator did not start the in-place edit; the menu
  item "Edit text" did. Whether a double tap should open it on touch is undecided [E8].
- The rotation handle sits under the quick tools of an element near the top of the label, on iPhone and on Android [E15].
- The time in a print result is the phone's local time. The time zone is read again each time the app comes back into view; a change
  while it stays in view is followed only after you leave the app and return [E19].
- With the phone on its side, the printer list opens mostly behind the pinned Print bar and has to be scrolled (seen in a browser at a phone's size) [E20].

## Evidence

The tags above point to this table. Each row says what was done and where you can check it in this
repository. The run notes and captures of the simulator and emulator sessions are kept by the maintainers and are
not part of the repository; the code and tests are. The `cargo test` commands in the last column
were not run for this page; they are the commands that run those tests.

| Tag | What was done | Where to check |
| --- | --- | --- |
| E1 | The app was built with `packaging/ios/build.sh` and run on an iPhone 17 simulator (iOS 27). A label was printed through `reyin-server` on the Mac, and the page it received was compared with `reyin render` of the same label: same size, zero differing dots. Unit tests cover the bridge, the app storage, the print server client and the canvas pointer rules | `packaging/ios/`, `crates/reyin-mobile-host`, `crates/reyin-editor-ui` (`cargo test -p reyin-mobile-host`; `cargo test -p reyin-editor-ui --no-default-features --features mobile`); the mobile host page |
| E2 | The Bluetooth bridge was tested against a scripted fake radio: Rust tests for scan, connect, writes in chunks, a drop mid-write and malformed data, and Swift tests on an iPhone 17 simulator. No physical iPhone with a Bluetooth printer was used | `crates/reyin-mobile-host` (`cargo test -p reyin-mobile-host`), `packaging/ios/ReyinHostTests` |
| E3 | The simulator has no Bluetooth, so nothing real can be scanned on it | the same tests as E2 |
| E4 | On an iPhone 17 simulator the printer chooser showed "Bluetooth is off. Turn it on, then look again.", with no system question at launch. Tests over a scripted backend cover found, sent in 182-byte chunks, closed, and the refusal, off and timeout reasons | `crates/reyin-editor-ui` (`cargo test -p reyin-editor-ui --no-default-features --features mobile`) |
| E5 | A layout and touch pass on 11 simulators (iPhone 17, 17e, Air, 18 Pro, 18 Pro Max; iPad mini, iPad (A16), iPad Air 11 and 13, iPad Pro 11 and 13), light and dark, on the Welcome, canvas, Element Properties and Print screens. Printing was not part of that pass | not reproducible from the repository; run the app on a simulator to repeat it |
| E6 | The Android app was built with `packaging/android/build.sh` (a debug build, minimum Android 12, target 35, 64-bit Arm only, debug key, a development application id) and run on an Android 15 arm64 emulator: it starts, draws and edits. `packaging/android/check-apk.sh` reads the built app's manifest and checks the permissions (the network permission and the two Bluetooth ones), that only the launcher is exported, and that the page may use clear text for `127.0.0.1` only. A release build, signing and Google Play were not done | `packaging/android/`; the crate page Mobile Android status |
| E7 | The iOS library script builds arm64 device and simulator slices only | `scripts/build-ios-xcframework.sh` |
| E8 | Fixes for the six Low findings of the layout pass, re-checked on an iPhone 17e and an iPad mini simulator; the Return key in the canvas text box adds a line on a phone and a tap outside applies it (iPhone 17e) | `crates/reyin-editor-ui` tests (`cargo test -p reyin-editor-ui`) |
| E9 | Fast typing was fixed: 77 characters typed at full speed were all kept on an iPhone 17 and an iPad Air 11-inch simulator, where about half were lost before. A direct print from the iPhone 17 simulator reported "Completed." | `crates/reyin-editor-ui` (`src/input_echo_guard.js` and its tests) |
| E10 | Android layout: the host pads the web view with the system bars and the keyboard; checked on one emulator in portrait and landscape at 360 by 640, 412 by 915, 800 by 1280 and 1280 by 800 dp with gesture navigation; system dark mode, the 1.3 font size and three-button navigation together at 360 by 640 portrait only; 77 characters typed with the keyboard up were all kept. The page follows the phone's dark mode and the bars take its colour (changed after that check, then checked on the same emulator with the theme on System, Light and Dark; the colour reader has a unit test in `crates/reyin-editor-ui/src/ui/tokens.rs`). A display size change re-lays the page out. Immersive full screen and every combination of size, orientation, theme, font and navigation were not tried | the crate page Android layout; `crates/reyin-editor-ui/tests/safe_area_css.rs`; `packaging/android/ReyinHost/Host.kt` |
| E11 | Android files: Save through the system save window, Open, and image import through the system picker, run on the emulator as listed; the answer and copy logic is tested on the JVM (one answer per request, a late result after a cancel, removal of a document made by a failed save, a give-up after 60 seconds). A real document provider that stalls or fails half-way, and a request dropped while the window is open, were not tried | the crate page Android files; `packaging/android/host-tests` |
| E12 | Android printing through `reyin-server` on the computer: through a forwarded port and through a small proxy, the page that arrived equalled `reyin render` (400 by 280 dots, zero differing), three queued labels with Print all showed Android's own question, a 403 was shown as a refusal that did not print. `reyin-server` answers only a request that names its own computer and binds only a loopback address, and prints only on simulated printers | the crate page Android printing; `bins/reyin-server/src/main.rs` (`host_allowed`); the server page |
| E13 | Network printers from a phone: the address checks (typed, kept, dialled), one connection and one write per send, "sent" and never "printed"; the Android emulator printed a label to a simulated printer with zero differing dots and showed plain sentences for a port nothing listens on and a refused port. The sending is tested over real loopback sockets. Tried on no real printer | the crate page Network printers on a phone; `crates/reyin-editor-ui/src/network_printer.rs` and `mobile_tcp.rs` |
| E14 | Android Back, restarts and what is lost: Back closed each window one at a time and moved the app to the background; a kill in the background with three queued labels, a kill during a print, a second start and writes to the queue file stopped at random moments all left a whole queue and sent nothing; dark mode, font size, display size, bold text and language kept the app and an unsaved label; with "Don't keep activities" on, the save and open windows ended the app and the unsaved label was lost | the crate page Android Back and restarts |
| E15 | A walk on the Android emulator through the journeys: first label from a template to a printed page, network printer, a counter with five copies, a secret Wi-Fi label, rename a variable and save as a template, Open and Save, add an image, Bluetooth refusal, Back from every screen, landscape, dark mode, large text and tablet size. Every printed page that could be compared with `reyin render` was equal; the page with an image could not be compared. The Bluetooth radio logic was tested on the JVM against a fake radio; a Bluetooth printer was not chosen because none exists on the emulator | the crate page Mobile Android status; `packaging/android/host-tests`; not reproducible from the repository beyond that |
| E16 | The iPhone Duo simulator was walked in its closed, half-open and open postures; its keyboard, inset and caption faults were fixed and re-checked, and some small faults of the Templates and Print screens and the toolbar rows remain | not reproducible from the repository; run the app on the Duo simulator to repeat it |
| E17 | Every Android app shares the phone's loopback interface, so a loopback printer or print-server address on a printer port reaches whichever app listens there; the destination check accepts such addresses on printer ports only | the crate page Network printers on a phone ("Loopback is shared on Android") |
| E18 | Saved values: a saved label keeps the values typed into its variables, and Open puts them back, except secret, counter, QR code and image values (Save names what it leaves out, except secrets and counters). Covered by tests of the editor core and the command line; the change is not part of the emulator walk, and no emulator check of it is recorded | `crates/reyin-editor-core/tests/saved_values.rs` and `bins/reyin-cli/tests/saved_values.rs`; [the label format guide](label-format.md) |
| E19 | The time in a print result on a phone: the page tells the code behind it the offset of its own clock when the app starts and each time it is shown again, and the result shows that local time without a UTC label. The formatting of the time has a unit test; the reading on return was seen on the emulator: after a change of time zone and a return to the app the next result showed the new local time | `crates/reyin-editor-ui/src/print/status.rs` (`cargo test -p reyin-editor-ui`) |
| E20 | A check of the phone screens after the fixes that followed the walk: the web build in Chrome at 412 by 915, 915 by 412, 800 by 1280 and 1280 by 800 (the two panels also at 360 by 640 and 800 by 360, at Interface scales from 80% to 150%), and the app on the Android emulator (Back from the menus and from Settings, the Fit menu, the Label properties and paper panels at 100% and 150% Interface scale, start in light and dark) | not reproducible from the repository; build the app and repeat it |

The mobile toolkit for app developers (Flutter on iOS and Android) is a separate thing, described in
[binding-mobile](binding-mobile.md).
