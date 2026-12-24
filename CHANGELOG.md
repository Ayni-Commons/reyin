# Changelog

All notable changes to Reyin are listed here, newest first. Each release has its own section. Reyin is in alpha: interfaces, command-line options and file formats can change between alpha releases without a migration path. What is known to be missing or limited is in [KNOWN-ISSUES.md](KNOWN-ISSUES.md).

## Unreleased

## v0.1.0-alpha.4

The fourth public pre-release. If you print labels, this is what changed for you: a print that was waiting when Reyin closed no longer starts by itself; in the desktop editor and the print service, a label or list print that stopped and then waited more than 24 hours is not printed again after a restart (a phone or browser has no such limit, so check the last label before Print all); long text in the built-in templates stays on the label, and the editor's Print stops for most text that would be cut off; Save now keeps the values you typed, except secret, counter, QR code and image values; and the editor now runs on Android and can print to a network printer from a phone. The phone editors are built from the source: this release has no phone app file and no Windows download.

### What is not in it

- **No phone app file and no Windows download.** Nothing for iPhone, iPad, Android or Windows is attached to this release. You build the phone editors from the source. They were tried on simulators and on one Android emulator, never on a physical phone and never with a real printer, over Bluetooth or the network. Android needs Android 12 or later on a 64-bit Arm chip. The [mobile editor guide](docs/guides/mobile-editor.md) says what was tried and what happens to unsaved work when Android ends the app.
- **Windows.** Windows is work in progress and not supported. Reyin's tests pass there, and the editor and the command line printed a label to a simulated printer, but the print service does not run, and USB and Bluetooth printing were never tried on a device.
- **Registries.** The Rust crates are published on crates.io from alpha.2 on: this release has 38 of them, and `reyin-paths` is a new name. Nothing is published on npm, PyPI or pub.dev; build those packages from source.

### New features

- **Saved labels keep the values you typed.** Save now writes the values typed in the Variables panel into the label file, on the desktop, in the browser and on phones, and Open gives them back. Before, Save said Saved but kept only the design, and a label with variables opened as a blank page. Secret, counter, QR code and image values are never saved. Save names the values it left out, except secrets, whose row says they are never saved, and counters, which keep their own number in the label. A label saved before this change opens with its design and tells you which values to type. A saved file holds what was typed, printed or not; the Variables panel says so. The command line, the print service, batches and the bindings ignore saved values and still take their data from their own source.
  - **A label saved with typed values cannot be opened by alpha.1 to alpha.3.** It is label revision 5, and those versions refuse it with a message that includes "unsupported schemaVersion 5 (this build reads up to 4)"; so do tools that check labels against the JSON Schema of an earlier release. A label saved without values is written as before and opens everywhere. To open a label in an older Reyin, clear its values in Variables and save it again.
- **The editor on Android.** The editor runs as an Android app that you build from the source. Save opens the system save window and writes the label where you choose; if you close the window nothing is saved and the label stays as it was, and a failed save says so in plain words. Add image uses the system picker on iPhone, iPad and Android. Print and Print all send through a print server on a computer, as on iPhone; a print server that answers "403" is reported as a refusal that did not print. In a test on an emulator, the page the print server received matched what `reyin render` makes, dot for dot. The page stays clear of the status bar, the navigation bar and the on-screen keyboard, and follows a turn of the phone or a change of display size. The Back button and gesture close the topmost window, menu or question, one at a time, and from the Design screen move Reyin to the background instead of ending it; Back never confirms, prints, saves or discards anything. If Android ends Reyin while it is in the background, an unsaved label is lost; the print queue comes back idle, nothing is printed until you press Print all or Continue yourself, and a label that was on its way is not shown as printed, so check the last label.
- **Print to a network printer from a phone.** On iPhone, iPad and Android, the printer picker has "A network printer by its address". Type the printer's number address and port (9100 to start with), choose its model, and Print sends the label over raw port 9100. The result says the label was sent, never that it printed, because a printer on this port does not answer. If the printer closes the connection part way, Reyin says so and does not send the label again by itself.
- **Bluetooth printers in the Android app.** The Print screen on Android can look for Bluetooth label printers and print to one, as on iPhone. If you refuse the permission, the Print screen says how to allow it in the Settings app, and a later search asks again; if Bluetooth is off, it says to turn it on. The radio code was tested against a scripted fake radio: no Bluetooth printer was found, chosen or printed to on a phone or an emulator.
- **The command line reads `REYIN_DATA_DIR`.** The `reyin` command now takes its data folder from `--data-dir`, else from the variable `REYIN_DATA_DIR` (an empty value counts as not set), else from its usual folder, as the background service already did. With neither given, `reyin` still uses `~/.local/share/reyin` on Linux and `~/Library/Application Support/Reyin` on macOS, and nothing is moved or deleted. If you already export `REYIN_DATA_DIR` for the editor or the service, `reyin` now looks in that folder too, so its jobs, profiles and journal show what is there and not what is in the usual folder; unset the variable, or give `--data-dir`, to see the other one.

### Security and robustness

- **Network printer addresses on a phone.** Only a number address in a private range (the kind a home or office network uses) is accepted, never a name and never a public address; on the phone itself only the printer ports are. The address is checked when you type it and again at every send. Reyin judges the address, not the path to it: a VPN that routes a private range can carry the label to another network, so turn it off to print. On Android, an address on the phone itself (such as `127.0.0.1`) reaches whatever app listens there, since all apps share it; use the printer's own address.
- **Android permissions.** Reyin asks for the "Nearby devices" permission only when you first tap "Look for Bluetooth printers" or print to a Bluetooth printer, never at start, and asks for no location permission.
- **One rule for the data folder.** The command line, the print service and the editor now take their folder from one shared rule, in the new crate `reyin-paths`. On Windows that rule puts the data in the `Reyin` folder inside your local application-data folder (never a shared one) and never reads the `LOCALAPPDATA` variable; a program that cannot find that folder says so and stops instead of using another place.

### Fixes

- **A print that was waiting when Reyin closed no longer starts by itself.** A print job that was still waiting when Reyin closed is now held when it starts again, instead of starting as soon as its printer is free. Prints that were waiting do not start after a restart until you press Print all or Continue (`reyin job release` on the command line); new print requests and scheduled automations of the print service still print. The queue count shows the items an earlier session left as soon as the app starts. A pack that stopped while its labels were going out now offers Continue, after a window that says some labels may come out twice, and Stop. A pack's next part is not sent ahead of a part that stopped mid-print and still waits for you; a part of a pack that cannot be loaded again can be removed but not printed; the waiting parts of a secret pack, whose values are never kept, are cancelled. When such a part holds a printer, the queue says which item to remove to free it.
- **A print that stopped and waited more than 24 hours is not sent again after a restart.** This is in the desktop editor and the print service; the queue on a phone or in a browser has no such limit. A label or a part of a list print that stopped and then waited more than 24 hours is now listed after a restart as an item that can only be removed: printing it again would have started from its first label, so labels that had already come out came out twice. The later parts of that print that wait on the same printer are listed the same way after a restart. If Reyin stayed open the whole time, the next part is held with the stopped one and prints only if you release it yourself (`reyin job release`); Stop or Remove cancels it. A print that stopped for a printer problem and waited that long no longer shows "Printing": it stays paused and says why. Other labels and other prints at that printer still start.
- **Long text stays on the label.** In the built-in templates, long values now shrink or wrap inside their boxes instead of running off the label or over a code. The food prep label puts its two dates on their own lines, and a network name of 32 characters stays clear of the QR code; the Wi-Fi card, the router login and the European food label were rearranged to make room. The editor's Print now also stops for most text that would be cut off at the label edge (the [known issues](KNOWN-ISSUES.md) name what it does not see), including inverted text that does not fit its box, right-to-left text that overflows at its start, text clipped inside a table cell, and a number that outgrows its space on a later copy of a Counter run, and the Print screen names the element. When text has to shrink below 6 pt to fit, the Print screen says so; that label still prints. A label you saved earlier keeps its layout, but Print can now stop for one whose text is cut off.
- **The command line says why a print stopped.** `reyin print --wait` and `reyin status` now write, on standard error, why a paused job waits (for example that the printer could not be reached), and say that Reyin does not connect to a printer on this computer (`127.0.0.1`) at a port other than 9100 to 9109, 515 and 631. Before, the first only said `paused` and the second only said the job had failed. Standard output, exit codes, `--json` and which ports are allowed stay as they were.
- **Leaving Print while a label is going out no longer loses the result.** If you press Back or go to Design while a print is being sent, the send finishes and the result is shown when you return to Print, as it was for a failure. A result you had already seen when you left is still cleared, and nothing is sent again.
- **A print server's refusal gets its own advice.** When a print server turns a request away with a 403 that does not name the address, the advice no longer tells you to check the server address; it says what to look at on the server's side. The refusal that does name the address keeps its advice.
- **Editor: queue, Print screen, templates and small fixes.** Queue rows are compact on narrow screens, the pop-up note no longer covers Print or Add to queue, "Added to the queue" no longer makes the Print bar taller and is cleared once you open the queue, and a count of one reads "1 print". The hint for a variable follows the name you type, and Quick templates lists key labels under "Keys". Times after a print or a search are shown in your local time (a phone's time zone is read again each time you come back to the app). A number box keeps what you typed while the label is open (`12.50` stays `12.50`, also after you close and open the Variables panel); the file stores the number itself, so after Save and Open it shows `12.5`. Opening a file that is not a label now says so in plain words, and a label saved by a newer Reyin says so. The macOS app names `Cmd` in shortcut hints. Opening a left panel closes the other panels that are not pinned. A printer that a search did not find says so. The "Saved" note of the file strip goes away after ten seconds, unless the pointer or the keyboard focus is on it or it names a value the file does not keep. The status line names a Counter once, and the template search starts empty on every visit.
- **Editor on a phone.**
  - The template list fills most of the screen, and a print result is scrolled into view above the Print bar. When a job provably never left the device, the message says it was not sent instead of asking you to check the printer.
  - With the phone upright, "Choose a printer" opens the list in view, clear of the pinned Print bar. The Label properties and paper panels fit the width and height of the phone, also at a larger Interface scale, instead of running past an edge.
  - Back closes the Panels, More tools and Fit menus before it leaves the app, the Fit menu also closes when you tap outside it, and inside Settings Back goes up from a section to the list of sections.
  - A failed print no longer stays on the Print screen after you choose another printer or a later print finishes. If you choose the printer that failed again before you print anything else or change to another label, the failure comes back with its record of the copies already sent, so a retry does not send those again; after another print from this screen, or once you change to another label, Print sends every copy. A failure you had not seen is still kept, with the warning that the label may have been sent, until you have had the chance to read it.
  - A network printer that cannot be asked says "Not checked" instead of a state it cannot know.
  - The phone app's menu shows no keyboard shortcuts, and a greyed command says "Go to Design to use this."
  - With the theme "System" the Android app follows the phone's dark mode, and the status and navigation bars take the colour of the page in use, with icons that read on them. This was checked on an Android emulator, in both directions; a start in dark mode can show the light colours for a moment.
- **Flutter plugin answers Bluetooth requests correctly.** In the Flutter plugin, a Bluetooth disconnect on Android is now answered at once instead of after a timeout, and a scan or service discovery on Android now reaches the print engine as the list it is, so the found printers and services are no longer dropped. An Android USB printer is now registered under the address form the engine reads, and so is an Android Bluetooth Classic printer. On iPhone, iPad and Mac, printers that advertise a short (16-bit or 32-bit) Bluetooth id are now found and read correctly. None of this has been tried with real Bluetooth.

### Documentation

- The [mobile editor guide](docs/guides/mobile-editor.md) now covers iPhone, iPad and Android, with what was tried, what was not, and what happens to unsaved work when Android ends the app.
- The [known issues](KNOWN-ISSUES.md) page lists the open faults by what you do, with sections for phones, Bluetooth printers, Windows and the command line.
- The label file format page describes the values a saved label keeps and the ones it never does.

### Attached to the release

The same kinds of files as v0.1.0-alpha.3: the macOS app for Apple silicon (ad-hoc signed, not notarized), the Linux desktop editor and the Linux C library for the architectures listed on the release page, the source archive and `SHA256SUMS`. No file for iPhone, iPad, Android or Windows is attached.

## v0.1.0-alpha.3

The third public pre-release. It brings the editor to iPhone and iPad with Bluetooth printing, adds printer calibration, label margins and new templates, tightens several security checks, and fixes many small problems found in the second round of walkthroughs.

### What is not in it

- **Android.** There is no Android release. A build script exists for the Flutter plugin's Android native library, but it has not yet been run on an emulator or a device by the maintainers. The editor and Bluetooth printing on Android come later.
- **Real iPhone and iPad runs.** The iOS editor and its Bluetooth printing were checked on simulators and with simulated radios. They have not been tried on a physical phone with a physical printer. See [KNOWN-ISSUES.md](KNOWN-ISSUES.md).
- **Registries.** The Rust crates are published on crates.io from alpha.2 on. Nothing is published on npm, PyPI or pub.dev; build those packages from source.

### New features

- **Bluetooth printing on iOS.** The iOS editor can look for Bluetooth printers and print to them through a new bridge. Bluetooth is asked for only when you choose "Look for Bluetooth printers", never at start. Printers that are slow to appear are found, a failed connection is retried once, and the reason for a failure is shown in plain words. One bounded codec carries data between the app and the phone's Bluetooth layer.
- **iOS polish.** Focus rings appear only for keyboard use, the printer chooser is scrolled clear of the pinned print bar, Return adds a line in multi-line boxes on a phone, rulers and handles were adjusted, and the words a person reads no longer carry internal identifiers.
- **Flutter plugin on iOS.** The plugin vendors its native library as an XCFramework for devices and for the Apple-silicon simulator. Intel-Mac simulators are not supported. A script that builds the Android native library with the NDK exists; it has not yet been run on an emulator or a device (see the Dart README).
- **Printer calibration.** The editor can calibrate the printer for the loaded roll (gap or black-mark stock), and suggests it after a print stops early. Gap tracking for separate labels is explained in the editor.
- **Margins.** Content can be kept inside label margins, and the built-in templates keep their content inside them.
- **New templates.** Password and recovery-code templates, and a true-size preview with a caption and rulers. A template can be opened by address (`template=<id>`), and the Batch job offers "Try with sample data".
- **Wi-Fi and contact QR codes.** Forms for Wi-Fi network and contact QR codes. Passwords typed into a Wi-Fi form stay out of the saved label file.
- **Settings.** Settings can clear your saved data in parts, or reset everything.
- **Resizable panels.** Side panels can be resized, and a live printer chip shows the selected printer. A network printer can be set up by hand on the desktop.
- **Suggestions and setups.** Accepted suggestions are kept, and "Use setup" keeps the undo history.
- **Bindings.** Each language binding has one worked example that ends on the simulator, a parity table lists what each binding offers, and the binding guides were run and recorded.
- **Command line.** `--data` accepts decimal numbers written with a dot. The commands say why when Bluetooth is not available, instead of stopping.

### Security and robustness

- **Strict signatures.** Signature checks use strict Ed25519 verification, and weak device keys are refused.
- **Local network printers.** Connections over the raw TCP transport go only to this computer's own addresses and to private or link-local network addresses, checked again when the connection is made. A loopback address is accepted only on the usual printer ports. A saved, synced or imported printer record cannot point at a public address.
- **PDF input is off by default** in every host (daemon, command line, C interface, bindings and app). A refused PDF says how to turn the feature on. Turn it on only for PDFs you trust.
- **Control token in the keychain.** On macOS `reyind` keeps its control token in your login keychain instead of a file in its data folder.
- **Sync limits.** The sync hub now limits what a connection can ask before it is authenticated. `reyin-server` caps its connections and sets read deadlines. A recovery reset lowers a sequence floor that a revoked key had raised.
- **Panic isolation.** A label that makes the renderer panic, or a QR check or preview that panics, fails only that label, and a panic in a decoder fails only the job. The shared renderer is never left unusable.
- **Faster key sorting.** The connect codec sorts map keys in linear time.
- **Web editor.** The web pages carry a content security policy; capture mode makes no WebUSB call; print requests share one builder with no cookies or referrer, a 30 second limit and a reply size cap.
- **Quiet exit.** Commands end quietly when the output pipe closes.
- **Supply chain.** The dependency audit records were extended to cover more of the crates that parse untrusted input or do cryptography.

### Fixes and polish

- **Counters and variables.** A Counter takes the next number on every copy and on every queued label; renaming a variable rewrites every use; templated text is named by its variables, not by raw tags; a double click on a price changes its value, not its template.
- **Toolbar and panels.** The toolbar counts every open side panel so Print and Queue stay visible; popovers open in the free area and stay above the rulers; Undo notices close by themselves and never sit under the pointer.
- **Labels.** A close prompt asks about unsaved labels and service steps; no device commands are sent between the pages of one job; number-format bracket tokens and text numbers in flows are accepted.
- **Touch screens.** Many touch and safe-area fixes for the welcome screen, the tools rail, templates and the print bar. The phone's print-server box starts empty and shows a network example.
- **Flows and examples.** The shipped example flows validate, and a flow that cannot print says why.
- **Packages.** The npm pack no longer fails on a clean install before the platform packages exist and checks that the packed addon loads; the PyPI package check includes licence files; an explicit switch prepares an npm release pack.

### Documentation

- Getting-started guides for each kind of reader, and guides for the editor, batch printing, flows, the daemon, the service-user mode, the mobile editor and each language binding.
- An accessibility statement for the editor, and a frozen label format 1 with a compatibility test and guide.
- Known issues were refreshed for this release.
- The app name is shown as `reyin` in the editor's window title, the macOS app menu, the iOS home screen name and the web page title. Data folders, bundle identifiers and package names are unchanged, so existing settings and labels stay where they are. [TRADEMARKS.md](TRADEMARKS.md) says how the name is written.

### Attached to the release

The same kinds of files as v0.1.0-alpha.2: the macOS app for Apple silicon (ad-hoc signed, not notarized), the Linux desktop editor and the Linux C library for the architectures listed on the release page, the source archive and `SHA256SUMS`.

## v0.1.0-alpha.2

The second public pre-release. It fixes the problems found by the security and accessibility reviews of the first alpha, moves the multi-tenant parts of the sync hub out of this repository, and prepares the crates for publication on crates.io.

### Breaking changes

- **Sync hub.** The multi-tenant hub, the PostgreSQL hub store and ticket verification by JWKS are no longer part of this repository. A hub run by `reyind` serves one workspace, stores its data in SQLite and admits devices by its signed device roster. A `postgres://` or `postgresql://` hub database, and the removed `[hub]` options such as `auth_jwks`, now stop `reyind` at start with a clear message that does not repeat the database address. In `reyin-channel`, `ChannelKind::Jwks` is gone. Tools that run a hub elsewhere can reuse the hub's connection checks, which are now public in a narrow form.

### Security

- **IPP listener.** The local IPP print queue now refuses requests that come from a web page (any `Origin` header) or that ask for a name it does not accept for this computer (by default `localhost`, `127.0.0.1` and `[::1]`), before it reads them. This closes a path where a page that won a DNS rebinding race could print, cancel and list jobs.
- **Dependencies.** The signature and key-exchange crates moved to `ed25519-dalek` 3 and `x25519-dalek` 3, with `curve25519-dalek` 5.1.0, past advisory RUSTSEC-2026-0620. See [KNOWN-ISSUES.md](KNOWN-ISSUES.md).
- **Local print server.** `reyin-server` checks the `Host` header on every route, so only loopback names reach it.

### Editor

- **Screen readers.** Every element on the label has a name a screen reader can speak (kind, text, layer, locked), the elements are reachable with Tab and the arrow keys without changing the selection (Space or Enter selects the focused element, Shift with an arrow key extends the selection), and the Properties panel says "Editing 1 of N" when several elements are selected.
- **Saved printers.** Printers saved in Settings can be chosen in the batch printer list and on the Print screen.
- **Batch errors.** A file whose rows are all refused now lists each row with its reason, and a paused batch says how to continue it. After paper out, "Continue printing" resumes the held job.
- **Toolbar.** The toolbar stays on one row: items can be shown or hidden, a compact mode shortens them, and what does not fit goes into a "More" menu.
- **Web and phones.** The web editor's first screen says which features need the desktop app. On iPhone and iPad the page no longer zooms when a text box takes focus, and a print server address is no longer capitalised by the keyboard.
- **Fixes.** Multiline variables keep their line breaks; checkboxes keep their size; the queue summary writes each count once; the print preview no longer drops pixel rows of small text.

### Printing and templates

- **Conditional elements.** An element whose print condition holds is now drawn; before, every conditional element was dropped from filled-in labels.
- **IPP default media.** A job sent over IPP without a media size uses the queue's default media, and a refused or failed job reports why.
- **Demo printers.** `reyin-server` lists its simulated printers at `GET /printers`, and the web Print screen offers them by name.

### Packages

- **Licence fields.** The npm, PyPI, CocoaPods and Dart package manifests say `MIT OR Apache-2.0`, the same licence as the code.
- **crates.io readiness.** Each publishable crate now builds on its own, as crates.io builds it; `reyin-core` no longer needs its `render` feature to compile. The crates are prepared for publication on crates.io, and the release notes say whether this version is published there; npm, PyPI and pub.dev packages are not published yet.
- **Versions.** `scripts/check-versions.py` keeps the binding versions equal to the workspace version.

### Documentation

- [CONTRIBUTING.md](CONTRIBUTING.md) now describes how changes are reviewed, how releases are made and how contributions are brought into the project.
- The README, in all three languages, has a Linux cheat sheet: the run-time libraries the prebuilt Linux editor needs on Debian, Ubuntu and Fedora (`libxdo3` among them), the systems it does not support, the build packages, and what to do when the editor does not start. Thanks to [@suirindo](https://github.com/suirindo) for reporting the missing `libxdo3` in the [first alpha's feedback issue](https://github.com/Ayni-Commons/reyin/issues/1).
- The guides were brought up to date with the changes above.

### Attached to the release

The same kinds of files as v0.1.0-alpha.1: the macOS app for Apple silicon (ad-hoc signed, not notarized), the Linux desktop editor and the Linux C library for the architectures listed on the release page, the source archive and `SHA256SUMS`.

## v0.1.0-alpha.1 (2026-12-01)

The first public release, published as a pre-release. It is distributed as source code, with some prebuilt binaries attached to the release page.

### What is in it

- **Label editor.** A desktop editor for laying out labels with text, barcodes, QR codes, images and shapes, starting from built-in templates or from scratch, and filling labels from tabular data such as CSV files.
- **Printing.** Drivers for label printers that speak ZPL, TSPL, ESC/POS, EPL and CPCL, and the Brother QL, Brother P-touch, DYMO LabelWriter and Niimbot protocols, over USB, Bluetooth and the network, plus a built-in printer simulator that needs no hardware.
- **Command-line tool.** `reyin` prints single labels and batches.
- **Local service.** `reyind` is a small service that listens for print requests on the local machine.
- **Libraries.** A Rust library (`reyin`), a C interface (`reyin-ffi`) and bindings for Node.js, Python and Dart/Flutter, giving developers the renderer, the printer drivers, templates, QR codes and data merge.
- **Printer profiles and templates.** Built-in printer profiles and label templates, released as public domain (CC0-1.0).
- **Documentation.** Guides, the printer index, protocol and file format notes, and the architecture overview in `docs/`. The licensing overview and the README are also available in Português (Brasil) and Italiano, as unofficial translations.

### Attached to the release

- An unsigned macOS app for Apple silicon (arm64), ad-hoc signed and not notarized. Gatekeeper blocks its first launch; the README explains how to open it after checking the checksum.
- The Linux desktop editor for x86_64 and aarch64.
- The Linux C library, with its header, for x86_64 and aarch64.
- The source archive.
- `SHA256SUMS`, with the checksums of the files above.

### Known limits

- Most printer behaviour has been tested on the built-in simulator rather than on real devices. The [supported printers](docs/guides/supported-printers.md) guide says what has been tried on hardware.
- No installers, no signed binaries and no Windows binaries.
- Nothing is published to crates.io, npm, PyPI or pub.dev yet; build from source.
- Hosted continuous integration is not run for this repository at present; the checks are local, see [CONTRIBUTING.md](CONTRIBUTING.md).
- One security limit is open and described in full in [KNOWN-ISSUES.md](KNOWN-ISSUES.md): in the default mode, any program running as the same operating-system user as `reyind` can read its data and control token and drive it.
