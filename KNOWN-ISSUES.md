# Known issues in the alpha

This page lists limitations that are known, open and worth knowing before you use Reyin. It is curated by hand and is not a complete list of every defect.

Every item below has a **status** and a **source**. Statuses: *open* (known, not fixed), *reduced* (partly fixed, the rest is open), *off by default* (the risky feature is switched off until you turn it on), *not tested* (no result exists yet), *resolved* (kept for the record). A risk rated High is never marked as accepted: it stays open until it is fixed or its position is decided by the maintainers in public.

## What version 0.1.0-alpha.4 is, and how to find your problem

Version 0.1.0-alpha.4 is a pre-release for developers and testers. **No phone app file is attached to it, and there is no Windows download.** The iPhone, iPad and Android editors are built from the source and were tried on simulators and an emulator only. Windows is work in progress: Reyin's tests pass there and the editor prints to a simulated printer, but nobody has used it as a program for real work.

Find what you do in the first column. The list starts with what costs you the most work and goes down.

| If you | The worst that can happen | Where |
| --- | --- | --- |
| save, open or close a label on a phone | a label you have not saved is lost when Android ends the app, and a save can leave a cut-short or empty file | [Mobile: losing work](#mobile-losing-work) |
| print from a phone | a label is sent twice, or never reaches a printer, with no real printer ever tried | [Mobile: printing](#mobile-printing-from-a-phone) |
| print with a Bluetooth printer | the first search can end early; nothing was tried with a real printer | [Bluetooth printers](#bluetooth-printers) |
| use Windows | the print service does not run, and USB and Bluetooth printing were never tried | [Windows](#windows) |
| use the command line, or read label files with another tool | a picture inside the file is not drawn, and margins of 0 are not read as 0 | [The command line and label files](#the-command-line-and-label-files) |
| print queues, batches or list prints, or restart Reyin with a queue | a label can print later than you expect, or twice | [Printing](#printing) |
| use the editor on a computer or in a browser | small faults of layout and wording | [Editor](#editor) |
| look at a screen on a phone | small faults of layout and wording | [Mobile: screens](#mobile-screens) |
| run the print server or turn on automation | same-user access, plain links, and no sandbox for PDF | [Security](#security) |
| build the bindings or install from a registry | nothing is published except the Rust crates | [Language bindings](#language-bindings), [Release and install](#release-and-install) |

## Security

### Same-user access to the daemon in the default mode (threat T142, High, open, reduced)

**Any program that runs as the same operating-system user as `reyind` can read the daemon's data directory and its control token, and can then drive the daemon.**

In the default single-user desktop mode the data directory, the control socket and the control token all belong to the person who runs `reyind`. Their permissions keep other users of the machine out. They do not keep out malware, or any other program, running as that same person. Such a program can read the token, call the control interface (start prints and batch runs, subject to the confirmation rules), and read what the daemon stores, for example orders received by webhook and secret files that the user can read. Apart from the macOS control token described below, the daemon's secrets are not kept in the operating system's keychain: they come from the environment or from a file only the user can read.

Status: open and reduced; not accepted. A maintainer decision on its position for the beta release is pending. Source: the [daemon guide](docs/guides/daemon.md#same-user-access-in-the-default-mode-t142).

This cannot be fixed inside the default mode, because the operating system does not separate programs of one user from each other. It is rated High and is **not accepted**: it stays open.

What exists today:

- On macOS, `reyind` keeps the control token in your login keychain instead of a file in the data directory, so a program that only reads your files does not find it, and another program that asks the keychain for it gets the system's prompt. A program you allow, a program that takes the daemon's socket before it starts, and the rest of the data directory are not covered; the [daemon guide](docs/guides/daemon.md#same-user-access-in-the-default-mode-t142) lists what stays open.
- On Linux, the packaged service runs `reyind` in the **service-user mode**, under its own system account, so a program running as you cannot read the daemon's data. See the [service-user guide](docs/guides/service-user.md). It has been checked in a container lab, not yet on a full real host. Programs of a person who is allowed to use the service can still read the group-readable control token and call the control interface; that residual is also open.
- Further hardening of the Linux service unit (a system-call filter and a device allow list) is planned.
- macOS and Windows have no service-user mode; Windows has no control channel yet.

What to do: do not run the daemon under an account that also runs software you do not trust; do not expose its ports beyond the machine unless you have read the [daemon guide](docs/guides/daemon.md); on Linux servers prefer the service-user mode.

### Dependency advisory RUSTSEC-2026-0620 (resolved by upgrade)

Status: resolved. Source: the advisory text and `cargo deny check`.

Advisory RUSTSEC-2026-0620 names the AVX-512 code path of `curve25519-dalek` (all versions up to 5.0.0), which can compute wrong results for some operations on an attacker-chosen point. Earlier alpha builds contained version 4.1.3 through the signature and key-exchange crates `ed25519-dalek` 2 and `x25519-dalek` 2, and for 4.1.3 the advisory text says that code path needs a nightly compiler together with AVX-512 support in the CPU; the shipped builds use the pinned stable toolchain. Nightly-built fuzz and sanitizer runs could have used it; they are not shipped. From 5.x the AVX-512 code can also be compiled on a stable compiler when the AVX-512 target features are enabled (for example `-C target-cpu=native`); in 5.1.0 that is the patched code.

The dependency tree now uses `ed25519-dalek` 3.0.0, `x25519-dalek` 3.0.0 and `curve25519-dalek` 5.1.0, the patched release, and `cargo deny check` reports no advisory. The tests pass with the new versions; the AVX-512 path itself has not been exercised on AVX-512 hardware.

### PDF input is not sandboxed (threat AR-1, High, off by default)

Status: off by default; the High risk stays open for anyone who turns PDF input on, and a maintainer decision on its position for the beta release is pending. It is not accepted. Source: the [daemon guide](docs/guides/daemon.md) and the [PDF standard](docs/standards/pdf.md).

PDF input is not sandboxed, so it is off by default. Source comments and build checks call this limit AR-1. The daemon, the CLI, the C ABI and the bindings refuse PDF files until you turn PDF input on (`[pdf] input = true` or `REYIN_PDF_INPUT=1` for `reyind`, `--pdf-input` for `reyin`, `pdf_input` / `pdfInput` for the bindings); IPP clients then print through PWG or URF raster. When it is on, the hayro renderer (written in Rust, but some of its dependencies use `unsafe` code) runs in a worker process under the same user in the daemon and the CLI, and in your own process in the bindings and the app; the optional PDFium fallback of developer builds runs in the same kind of worker. That isolates crashes and nothing more. Turn PDF input on only for PDFs you trust. A sandboxed worker is planned and not built.

### Other open security work

Status: open. Source: the threat model, which lists the protections that are designed and not built yet.

The threat model lists protections that are designed but not built yet. Do not assume a protection exists unless a guide in `docs/guides/` describes it as built. Notable limits:

- The daemon's network features (webhooks, remote control, the IPP queue beyond the local machine) are meant for the local machine or a trusted network. Read the [daemon guide](docs/guides/daemon.md) before you change the defaults.
- With the default settings, the IPP print server accepts only printer addresses that use `localhost`, `127.0.0.1` or `[::1]`; another name for this computer, such as its network name, is refused. Use one of the three, as the [daemon guide](docs/guides/daemon.md) shows.
- Status reduced (Low): Printer connections over the raw TCP transport are limited to this computer's own addresses and private or link-local network addresses, checked again when the connection is made, so a saved printer record that was edited by hand, synced or imported cannot point it at a public address. A loopback address is accepted only on the usual printer ports. A printer on a public address is refused. The link itself is still plaintext, as described in the threat model. Source: the threat model.
- Status mitigated, investigating: malformed sync data could stop the sync worker; now contained. A stored sync item that cannot be read is skipped when the workspace opens and the client is told, instead of the open failing. Not every build is covered by the guard yet.

### Other open security findings (Medium and Low)

Status: open or investigating; none is a critical flaw. Source: the threat model.

- **Printer links are not encrypted.** Labels sent to a printer over raw TCP (port 9100), LPD or plain `ipp` can be read or altered by anyone on the network path, and any machine that can reach the printer's port can print. The editor on a phone does the same to local-network addresses. What to do: use a trusted network, prefer `ipps` where the printer offers it, and do not send sensitive labels over a plaintext link. Encrypted links and a refusal of sensitive jobs over plaintext are designed and not built.
- **Other computers on the local network.** A computer on the same network can send print requests to an IPP queue that is open beyond this machine, and can pretend to be a printer by copying its mDNS announcement. What to do: keep the IPP queue on the local machine (the default) and check a printer's address before you print sensitive labels.
- **Bluetooth.** A nearby device can pretend to be a printer, and the traffic between a computer and a Bluetooth or serial printer can be sniffed. What to do: pair printers in a place you trust.
- **Sync workspace key.** The sync client keeps the workspace key unwrapped in the metadata of its local SQLite database; anyone who can read that file can read the key. What to do: keep the data folder private, as for the other secrets.
- **Daemon privileges.** `reyind` runs with the rights of the account that starts it, and a flaw in a parser of untrusted input would run with those rights. On Linux the service-user mode narrows this; see above.
- **Mobile editor.** The editor's framework delivers edits over a WebSocket on `127.0.0.1` at a random port, protected by a long key, so another app on the same phone could try to connect to it. On iOS the app sandbox limits this; on Android every app shares the loopback address, so the long key is the only protection, and the same sharing means a printer or print-server address on the phone itself reaches whichever app listens there (see [printing from a phone](#mobile-printing-from-a-phone)). The framework could also open the system browser for a link past the page's content security policy; a patch removes that on iOS and Android, and it is not yet confirmed on a real phone. The Android build is a debug build, so anyone who has the phone connected with USB debugging switched on can inspect the page, and the build's dependency checks cover the debug build only.
  - Another app can end the editor: on Android 13 and earlier, an app that holds the permission to end background apps can end the editor while it is in the background. An unsaved label is lost and nothing is printed. What to do: save before you leave the app.
  - Files from outside: a picked file, a label file put into the app's folders by another program and, on Android, a document provider you do not control are all input that Reyin's readers must handle, and a flaw in a reader is a risk. Reads are bounded, paths are checked to stay inside the app's folder, and the label readers are the shared ones. The risk is open: it is not closed by a test on a phone. A provider that never finishes a copy, and a save that stops half-way, are listed under [losing work](#mobile-losing-work). What to do: open labels only from folders and providers you trust.
  - Development reach of the debug build: it reads an environment file and page files from a development folder on the phone (`/data/local/tmp/dx/`), and which other programs on the phone can use the inspector's socket has not been measured. What to do: do not use the debug build on a phone that holds anything you care about, and keep USB debugging off.
  - Native answers: the safeguard that keeps the app's calls into the phone's native layer from piling up references is kept by code review and has no test of its own (a loop of 10,000 calls passes with and without it).
- **Patched dependencies.** Seven dependencies are patched inside this repository: five are patched for three security advisories. The other two patches fix no advisory: one changes the window library used on iPhone and iPad, stops the app's page opening the system browser on iPhone, iPad and Android, and leaves developer tools out unless a build asks for them; the other fixes a delayed screen update on Android. A program that uses the Reyin crates from crates.io does not receive these patches and builds the upstream crates as published.
- **Testing.** Fuzz targets exist but have not been run for the planned one hour each on the maintainers' machine, and not every protection in the threat model has a test of its own.

## Editor

Status: open, Low unless noted.

- The check for cut-off text does not report text that is drawn over another element, including table text that runs into the next cell. What to do: look at the preview before you print.
- Text that is not inverted, and inverted text in a table cell, can lose a few dots at the top of its first line or the bottom of its last line without a warning: tall accents such as a ring, some scripts, or a line spacing under 1. What to do: give the text more line spacing.
- A slanted or unusually shaped letter can reach past the start or end of its line, and an inverted or clipped box loses those few dots without a warning, most visibly the tip of an italic last letter in right-aligned inverted text. What to do: align the text left or centre it, and check the preview.
- The Date element cannot be bound to a data variable: it always prints today's date. What to do: put the date in a Text element as `{{date key "pattern"}}` and give the label a Date variable; a bound value wins over the variable's rule.
- A popup that opens near the edge of the Properties panel can be clipped by the panel. What to do: scroll the panel or widen it, then open the popup again.
- In the web editor, a connection that drops before the print server answers can leave it unclear whether the print server received the label. What to do: look at the print server's queue before you send it again.
- Bluetooth printers saved in Settings are not offered in the batch printer list, because batch runs do not print over Bluetooth yet. Network printers saved in Settings are offered.
- The prebuilt Linux editor needs libxdo 3. Arch Linux and openSUSE Tumbleweed ship libxdo 4, so the prebuilt editor does not start there; build it from source. See the Linux cheat sheet in the [README](README.md#linux-cheat-sheet).
- On a desktop in a window about 1320 by 705 pixels, the bottom row of the start screen is cut off. What to do: make the window taller or scroll.
- In the editor in a browser at about 1024 pixels wide, a panel can cover the Queue and Print buttons (seen once; not checked at exactly 1024). What to do: widen the window or close the panel.
- Text added while the canvas is zoomed to 800 percent can land outside the visible part of the label (seen once). What to do: zoom out and look.
- The print queue drawer and batch runs of the desktop editor were never walked by a person. The fixes for the queue count after a restart and for other small desktop faults are covered by tests and were not seen in the running app.

### Label format

Status: the format is frozen as format 1 and these limits are open. Source: the [label format guide](docs/guides/label-format.md).

- The reader ignores a key it does not know, although the JSON Schema forbids unknown keys. A misspelt key is dropped without a warning the next time the label is saved.
- A frame of zero height passes validation in the library, but `reyin render` refuses it.
- There is no migration framework yet. The one migration that exists (the QR module floor) is described in the guide.
- Reyin alpha 1 to 3, and tools that validate against their JSON Schema, refuse a label saved with values (revision 5). Labels saved without values open there as before. What to do: clear the values in Variables and save again before you open the label in an older Reyin.
- Image and QR code values are not saved with the label. Save and the label's settings name them; after that Save, starting a new label, opening another one, using a template or closing the window does not ask again before they are lost. What to do: give them again after you open the label, or fill them from the template or a batch.

## Printing

Status: open, unless an item says otherwise.

- Status resolved after v0.1.0-alpha.3: **in v0.1.0-alpha.3 and earlier, a job still waiting in the queue can print by itself after a restart.** Later versions hold it until a person releases or cancels it. What to do on an affected version: in the app, remove the jobs you do not want before you close Reyin; after a crash, turn the printer off before you start Reyin again, then remove them from the queue. With the print server `reyind`, cancel waiting jobs over IPP before you stop it. After a crash, IPP no longer lists them, so they cannot be removed that way and may print: do not leave labels loaded that you cannot spare. Source: the [changelog](CHANGELOG.md).
- A job that was sent to the print server over IPP and is held after a restart cannot be released through IPP. What to do: if you still need the label, send it again.
- A pack that was cut off in the middle of a label and then waited more than 24 hours offers only Stop, even when parts for another printer could still go on. What to do: press Stop, look at the labels you have, and print the missing ones again.
- When a print stops and waits more than 24 hours while Reyin stays open, other labels and other prints already waiting at that printer start by themselves once the 24 hours are over, with nobody there to watch, also with the print server `reyind`. This is on purpose, so that one forgotten print does not block a printer for ever. The rest of the stopped print does not start: it waits until you remove it or print it. What to do: stop a print you will not finish within a day, and before you leave, remove what still waits at a printer that has stopped.
- After a restart, a list print whose part was cut off can have its next part waiting in the queue. If the cut-off part then waits more than 24 hours while Reyin stays open, the queue still shows that next part as waiting, and Print all prints it, after the labels that never came out. It never prints unless you press Print all; after the next start it is listed as an item that can only be removed. What to do: when a list print has waited more than a day, remove its waiting parts instead of pressing Print all, and print the missing labels again.
- A pack on several printers whose part on one printer waited more than 24 hours, while a part on another printer waits for your choice after a restart or has a label that may or may not have printed, offers Continue without saying that the labels left in the expired part will not print. What to do: after Continue, check which labels came out, and print the missing ones again.
- After a restart, a label or a part of a list print that waited more than 24 hours says only that it cannot be resumed and can be removed. It does not say why, or that some of its labels may already have printed. What to do: look at the labels you have before you print the missing ones again.
- "Retry the failed labels" does not send a label again when it is unknown whether it printed. When Continue is offered for a pack after a restart, it does not mention labels whose job had already ended. What to do: check which labels came out, and print a missing one by itself.
- A pack that uses several printers waits for all of them: while one is held by a part that cannot go on, the items behind the pack wait on the free printers too. What to do: remove the part that the queue names.
- Most printer drivers are verified against the simulator only. Real-device results exist for a small number of printers: see [supported printers](docs/guides/supported-printers.md). Reports with real devices are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Tests for protocols the maintainers have no hardware for are known to be missing.
- Brother P-touch: unattended printing of values from batch files, webhooks or polling has been checked only on the emulator, never on a printer. The line format is taken from the vendor manual and could differ on real firmware, so print quality, and in the worst case the framing, may be wrong. What to do: try it on a test roll first, and report what you see.
- Raw-command jobs sent without a person at the keyboard are checked before they print, and a line that ends in an accented letter (for example `Café` before a line break in ESC/POS or CPCL) is refused. This is a known cost of the check. What to do: print such labels from the editor, or tell us how it affects you.
- After a hard stop in the middle of a job (power cut or cable pulled) with the printer still powered, the next label may have printed even though it was not counted. What to do: look at the roll, then choose to resume from the first unconfirmed label (which can print one label twice) or cancel the job.
- In a paused batch, releasing a connection can need a second try if the run reaches its print limit again before the confirmation arrives.
- `reyin batch run` can cut its refusal message short when the data directory path is very long, so the text may end before it says that the daemon holds the directory. The refusal itself is correct. What to do: use a shorter data directory path.
- Flows: a run that was already started when an older automation database was upgraded is not stopped by the upgrade; its flow is disabled, but the run can resume. What to do: cancel it with `flow cancel`. Two clients that edit or confirm the same flow at the same moment can overwrite each other's draft or confirmation; the editor re-reads the flow first, which makes this rare.

## Mobile

Status: open. Source: the [mobile editor guide](docs/guides/mobile-editor.md). Bluetooth has its own section below, and so does Windows.

### Mobile: what was tried and what was not

- Status not tested: **no phone app file is attached to this release.** The iPhone, iPad and Android editors are built from the source (`packaging/ios/build.sh` and `packaging/android/build.sh`) and were tried on simulators and one Android emulator only. No physical iPhone, iPad, Android phone or Android tablet has run them, and no label was printed from a phone to a real printer, over Bluetooth or over the network. The pages that were compared with the renderer (zero differing dots) went to a demo print server or a simulated printer on a computer. What to do: treat every phone result as unproven. Reports from real devices are welcome.
- Status open: Android needs Android 12 or later on a 64-bit Arm chip, and was tried on Android 15 only. The Android build is a debug build with a development application id, signed with Android's debug key. There is no release build, no signing for distribution and no store listing, and the build's dependency checks cover the debug build only. The build script's default paths are those of an Apple-silicon Mac, and it has been run there only.
- Status open: a phone does not offer USB printers, and batch runs do not print over Bluetooth from a phone yet.
- The Flutter plugin's iOS library supports Apple-silicon simulators and devices only; Intel-Mac simulators are not supported.
- Status open, Low: the iPhone Duo simulator was walked in its three hinge postures and most of what it showed was fixed. What is left: in the Templates dialog the calibration chips are cut off and "Use this template" needs a scroll; on the closed screen the Print bar takes about a third of the height; and the canvas toolbar wraps to three rows, because which tools move into "More" on that screen is not decided.
- Status not tested, so unknown: on Android the walk did not try Back with the keyboard of a text field in the Properties panel, a screen reader, font sizes other than the normal and the largest, display size changes, "Open with" from another app, the Android print service, drag and drop, a stylus, a phone narrower than 360 dp (the 360 by 640 dp size was surveyed by a script in portrait and landscape, and in portrait in dark mode with a larger font, and was not walked by hand; the one phone width walked by hand was 412 dp), a folding screen, a tablet at exactly 1024 px, Print all with a paused or failing printer in the middle of the queue, and a Wi-Fi label with a secret on a network printer (it was checked through the print server). A picture in a label was printed and looked at, but the page could not be compared with the renderer (see the command line section). The editor in a browser was walked on the Print screen only.
- The Android app follows the phone's dark mode, and its status and navigation bars take the page's colour. This was checked on an Android emulator, not on a physical phone. Until the page first reports its colour, a start in dark mode can show a light flash for a moment.

### Mobile: losing work

Status: open. Source: the "What happens to unsaved work" part of the [mobile editor guide](docs/guides/mobile-editor.md#what-happens-to-unsaved-work).

- **A label you have not saved is lost when Android ends the app.** The app keeps no draft. Android ends an app in the background when it needs the memory, and on Android 13 and earlier another app that holds the permission to end background apps can end it too. The app also ends at once when the save or open window opens while the developer setting "Don't keep activities" is on: the window's answer then reaches a fresh app on the Welcome screen, so an unsaved label is gone, a file you chose to open is not opened, and a save leaves an empty file where you chose. A turn of the phone, dark mode, font size, display size, bold text and the language keep the app and the label. What to do: save the label before you leave the app, and delete an empty file left in the folder you chose.
- **A save over an existing file that fails half-way can leave that file cut short.** Android's save window hands Reyin the file to write into, and the write starts by emptying it. If the write then breaks (for example your cloud folder stops answering), Reyin says "Not saved" and the old content is not put back. A new empty file the window has just made is removed; a file that already had content is never deleted. What to do: when the folder is not reliable, save under a new name and check the file, instead of saving over an old one.
- **A cloud folder that never answers.** The save says "Not saved" after a minute and an empty file may be left in that folder. A folder that never answers also leaves an empty file, and the stalled copy holds one thread of the app until it ends. What to do: delete the empty file yourself. This was tested on the JVM and not with a real provider.
- A stopped write of the print queue can leave a temporary file in the app's own folder, which nothing reads or removes. It does no harm.

### Mobile: printing from a phone

Status: open. Source: the [mobile editor guide](docs/guides/mobile-editor.md#which-way-to-print-from-a-real-phone).

- **A phone cannot use the print server Reyin ships.** `reyin-server` is a demo: it listens only on its own computer, answers only a request that names that computer, and prints only on simulated printers. On the emulator the computer's name (`10.0.2.2`) gets an answer 403, which the app shows as a refusal that did not print. What to do: print from a real phone with "A network printer by its address" (a printer that takes raw port 9100, by its number address, with the model you choose) or over Bluetooth. Neither has been tried with a real printer. On an emulator, forward a port to the computer instead.
- **"Sent" is not "printed".** Raw port 9100 gives no answer, so Reyin says the label was sent and how many bytes, never that it printed. What to do: look at the roll.
- **A label that was on its way when Android ended the app can print again.** After a restart the queue lists what was waiting, idle, and shows that copy as waiting, never as printed. Print all sends it again; the queue tells you to check the last label. What to do: look at what came out before you press Print all.
- **An address on the phone itself reaches another app (Android).** Every app on an Android phone shares the loopback address (`127.0.0.1`), so a printer or print-server address there, on a printer port, reaches whichever app listens, not a printer. The app keeps such addresses because the emulator tests use them; refusing them in release builds is planned before the beta release, and this build does not. What to do: type the printer's own address on your network.
- **A VPN, or a mobile network that uses a private range, counts as local.** Reyin judges the address, not the path to it, so a label can reach a network that is not yours. What to do: turn the VPN off to print.
- A print from the queue that fails shows one fixed sentence, "The printer could not send this copy", whatever the reason. A single Print says why.
- A print server that does not answer ends after about 30 seconds with desktop and USB wording ("the cable is firmly plugged in", "turn the printer off and on"). While it waits, "Sending to the print server..." sits half under the pinned Print bar.
- The model list for a network printer also offers a model that exists only as a USB printer.
- On the form for a network printer, the labels "Printer address" and "Port" touch their boxes, and the two boxes differ in width.
- A new Counter lands at the bottom edge, over the barcode frame, and its printed number touches the bottom of the page. The Print screen says "Everything is inside the printable area" while `reyin render` warns that the element is outside the safe area. What to do: move the Counter up and look at the preview.
- The Queue button and the queue header keep the number of items after every item is Done.
- A short pop-up (a toast) can cover part of the printer chooser or the Copies box for a few seconds.

### Mobile: screens

Status: open, Low. Source: the [mobile editor guide](docs/guides/mobile-editor.md#known-small-problems).

- With the keyboard open, the template search leaves room for one result row, so the template you want can be cut. What to do: close the keyboard with Back.
- "Replace the current label?" is asked after you chose a blank label and drew nothing.
- A template you saved is called "Your templates" on one screen and "My presets" (tag "Saved") on another, and is missing from the Tools > Templates panel.
- A price typed as 12.50 stays 12.50 in its value box while the label is open; after Save and Open the box shows 12.5, because the file stores the number. The label prints 12.50 where its design asks for two decimals.
- Any other program's JSON file with a high `schemaVersion` number is reported as a label from a newer Reyin instead of a file that is no label. Nothing is opened.
- In Quick templates every row repeats its size.
- A second tap on Variables after Templates can leave the Templates panel showing (seen once on an iPhone simulator; not seen on Android).
- The rotate handle sits under the quick tools of an element near the top of the label, on iPhone and Android.
- With the phone on its side, the Welcome cards take about a third of the height and are cut in the middle of their text, and the Design screen keeps about 40 percent of the height for the label and uses two rows for the toolbar.
- On a phone the time in a print result is the phone's local time. The app reads the time zone again each time you come back to it, so a change made while the app stays in view (in split screen, for example) shows only after you leave the app and return. Checked on an Android emulator, not on a physical phone.
- With the phone on its side, the list under "Choose a printer" opens mostly behind the pinned Print bar (seen in a browser at a phone's size). What to do: scroll the list, or turn the phone upright to choose.
- With the phone on its side and Interface scale at 150%, the Label properties and paper panels are very short; everything in them can be reached by scrolling (tried in a browser at two phone sizes).
- With the Android font size at its largest, text grows and nothing is cut, but the small icons keep their size, the toolbar needs three rows and the queue header wraps.
- On Android one landscape start showed an empty page, once. Thirty later landscape starts did not. It is not proven fixed.
- Seen on iPad or iPhone and not looked at again: the "Using ..." pop-up covers the Templates and Variables buttons of the rail on an iPad, some hints on a touch screen say "click", and with the printer chooser open on an iPad on its side the Copies box and the printer settings sit under the pinned bar until you scroll.

## Bluetooth printers

Status: not tested with a real printer, on any system. Source: the [mobile editor guide](docs/guides/mobile-editor.md#what-the-editor-does-on-a-phone).

- Nobody has found, chosen or printed to a Bluetooth printer from a phone: the radio code was tested against a fake radio, and on the Android emulator only the permission question, a refusal, "Bluetooth is off" and a search that finds nothing were seen. The emulator has no Bluetooth printer, and a scripted one was not set up. What to do: try it on a test roll and report what you see.
- **On Android, the first search can end early.** If you answer the "Nearby devices" question after several seconds, the first search ends with "Bluetooth did not answer in time. Try again.", whichever answer you give: the search's own time limit starts when you tap, and it has passed by the time a slow answer comes (seen after Allow at 8 seconds and after Don't allow at 25 seconds). The second search runs normally. This is how the app is built, not a fault of the emulator. What to do: look again.
- **Android allows five Bluetooth scans in 30 seconds.** Reyin refuses a sixth start with "Bluetooth is busy. Try again in a moment." Reyin's count starts empty at each launch while Android's does not, so Android can refuse a search earlier than Reyin expects. The refusal was tested on the JVM and cannot be reached by hand on the emulator. What to do: wait half a minute.
- The list offers only printers that the catalogue knows by a sure Bluetooth name and that use the TSPL driver.
- Batch runs do not print over Bluetooth from a phone.

## Windows

Status: open. Windows is work in progress and **not supported in this release**: there is no Windows download and no installer. Source: test runs on Windows, the editor's test driver in `scripts/windows/` and the [daemon guide](docs/guides/daemon.md).

What exists: Reyin's own tests pass on a hosted Windows machine (6,184 tests in the last whole run; two tests that raced were fixed and run again on their own; the print service and the end-to-end tests were left out of that run), and an editor built there started and printed one label to a simulated printer, as did the command line, each page equal to the renderer's with zero differing dots. No real printer and no installer were used. Most painful first:

- **The print service does not run on Windows.** `reyind` does not build there: its control interface uses a Unix socket, the Windows replacement (a named pipe) is not written, and the build stops with a message saying so. The editor's Automations screen says "Automation is not available on this operating system yet." What to do: run `reyind` on Linux or macOS.
- **USB and Bluetooth printing were not tried on a device.** The tests of both pass on the hosted Windows machine with the Windows code compiled in, but that machine has no printer, so WinUSB, the USB printer class and Bluetooth were never exercised. What to do: print to a simulator, or to a network printer.
- **A Windows account without a known local application-data folder is refused by every command.** The command line says that Windows gave it no folder and stops, with the code `local_data_folder_missing`: `render` and `qr` too, which read no data. Reyin never falls back to another folder. What to do: name one with `--data-dir` or the variable `REYIN_DATA_DIR`.
- **Menu shortcuts do nothing while the page has the focus.** Ctrl+N was shown to do nothing: the page gets the key and the menu does not. Ctrl+S, Ctrl+O and Ctrl+Q are expected to do the same and were not tried. What to do: use the menu with the mouse.
- **A console window opens beside the editor.**
- **The menu shows the Mac's Hide, Hide Others and Show All entries,** which belong to the Mac.
- **Private key files are refused.** Windows cannot yet check that a key file is private, so Reyin refuses every one. A print server (IPP) or a webhook receiver that other computers can reach over TLS cannot start. A listener on this computer only is not affected.
- **A sender of an oversized webhook body may see its connection reset** instead of the answer 413. The body is refused and never read either way.
- **Folders and links behave differently from the Mac and Linux.** Reyin does not ask Windows to write the data folder's new entries to disk, so after a power cut right after a print or a save the newest entry may be missing; this was not verified. The sync hub's audit log, after a power cut just after an entry was added, can be refused at its next start (it refuses rather than guess). Reyin does not refuse a link (a shortcut that points to another file) when it opens a pack file or a file you chose: it follows it, so a link another program on the PC puts in place of a file is read. It also does not check who else is allowed to use the folders it works in. What to do: keep Reyin's data folder inside your own profile and do not share it.
- Windows can take a whole label into its own buffers before the printer has read it, so "sent" can come before the printer has the end of the job. A later write, or the close, still ends if the printer stops reading.
- The reference pages for PDF input were not made on Windows, so PDF printing is not checked there.

## The command line and label files

Status: open. Source: the [command line guide](docs/guides/cli.md) and the [label format guide](docs/guides/label-format.md).

- **The command line cannot render pictures stored inside a label file.** The editor keeps a picture in the file itself, and `reyin render` then refuses the file with "missing image asset". The command line gives no stored pictures to the renderer. What to do: look at such a label in the editor.
- **Margins of 0 in a file are read as "not set".** A label whose four margins are all 0 gets the default safe area, 3 millimetres (or a tenth of the short side on a very small label). The action that pulls everything inside the margins then shrinks a picture that covers the whole page, and a picture over the margins is made smaller, not always centred, when a saved label is opened. What to do: for a picture that must reach the edge, do not use the action that pulls elements inside the margins, and check the preview.
- **A printer saved by name (for example `localhost`) at a port Reyin refuses gets no explanation.** `reyin status` and `reyin print --wait` say why only for a printer saved by its number address (`127.0.0.1`); a name is judged only when the connection is made, and then the job simply fails with no explanation. What to do: save the printer by its number address, or use a printer port (9100 to 9109, 515 or 631).
- **For that printer, the job record says only the internal code in `--json`.** A job for a printer on this computer at a refused port fails with `E_INTERNAL` and no message. Other failures carry their own codes. What to do: use the text output, and check the port.

## Language bindings

Status: open, Low. Source: the [binding parity guide](docs/guides/binding-parity.md).

- C: a call on a closed manager reports an invalid-document status, where Node.js, Python and Dart report `E_CLOSED`: a freed handle looks like a bad one, and `E_CLOSED` has no C status number. A C program cannot tell this misuse from a bad handle by the status alone.
- Node.js: an engine error code outside the declared `ErrorCode` type would reach the caller unchanged. No Node.js call returns one today; C and Dart report such codes as `E_INTERNAL`.
- Node.js does not offer every operation that the C interface does: the parity guide lists what is missing (about ten calls).
- Flutter on Windows and Linux does not bundle the native library: ship it beside the executable or set `REYIN_DART_LIB_PATH`.

## Release and install

- Status open (not published): build the bindings from source. The Rust crates are on crates.io from alpha.2 on. Source: the Node.js, Python and Dart binding READMEs under `bindings/`.
  - npm: the package is prepared and checked on macOS arm64 only. The Linux and Windows platform packages are not built yet, and nothing is on the registry. For a release pack, `node scripts/pack.js --npm-release` (in `bindings/node`) drops `"private": true` from the packed manifests; a normal pack keeps it.
  - PyPI: the wheel and source package pass `twine check` on macOS; the wheels for other platforms are not built yet, and the policy for Intel Macs is not settled.
  - pub.dev: the Dart package is not ready to publish. The Flutter plugin's native library is built from source (an XCFramework script for iOS and an NDK script for Android, both run on a simulator or an emulator and not on a physical phone) and is not yet bundled in the package, and `reyin_types` must be published before `reyin`.
- Status open: **the print server `reyind` does not build on Windows.** See [Windows](#windows).
- Status open: no signed binaries or installers are provided, no Windows binaries, and no phone app files (see the top of this page). The macOS app is ad-hoc signed and not notarized; Gatekeeper blocks its first launch (the README explains how to open it after checking the checksum).
- Status open: evidence from real machines is still thin, on Windows and Linux in particular, and there is none from a physical phone.
- Status open: interfaces, command-line options and file formats can change between alpha releases without a migration path.
- Status open: the dependency audit records (`cargo vet`, in `supply-chain/`) are incomplete: unreviewed crates are listed as exemptions, and the exemptions for crates that parse untrusted input or do cryptography have been read in part; the ones not read in full stay exempt.
- Status open: hosted continuous integration is not run at present. Releases are checked with the local commands in `scripts/ci-local.sh`.
