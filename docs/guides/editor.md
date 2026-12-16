# Editor guide: design and print labels

The Reyin editor is the app for making a label and printing it: start from a template,
change the text, add a QR code or a counter, look at the result at real size, and print.
You do not need the command line for any of this. For a spreadsheet with one row per label,
see the [batch guide](batch.md).

This guide describes what the app does. It was written from the app's source and its
design records, not from a recording of the screen: the parts that open a window on this
Mac were **not run here**, and the last section lists exactly what was and was not checked.
Screens move between releases; if a button is named differently on your screen, the
steps still hold.

## Get the editor

The desktop app is the full editor. The web build (a browser page) is a smaller one, see
[What the web build cannot do](#what-the-web-build-cannot-do). Install steps for macOS and
Linux, and the first-start warning on macOS, are in
[getting started, path 1](getting-started.md#path-1-the-editor).

## The screens

| Screen | What you do there |
| --- | --- |
| Welcome (the rail's Home tile) | Pick where to start: a template, a blank label, **Batch job**, **Automations** |
| Presets | Browse templates and blank sizes, and your own saved templates |
| Design | Lay out the label: a tool rail on the left, the label in the middle, the Inspector and Layers on the right |
| Print | See the label at its real size, run the checks, choose the printer and the number of copies |

On a narrow window (phone or small browser) the same three, **Presets**, **Design** and
**Print**, are a bar at the bottom of the screen.

## Start from a template

1. Open **Presets**, or the **Templates** tile on the Design rail.
2. Pick a built-in template (shipping label, return address, product and price, asset tag,
   name badge and others) or a blank size. Recent ones come first.
3. If your current label has changes, the app asks before it replaces it. **Undo** brings the
   old label back.

In the web editor a link can open a template directly: add `?template=` and the template's name,
for example `?template=shipping-4x6`. The template opens with example values filled in. A name
that is not a built-in template opens nothing, and the editor starts as usual.

The same templates exist on the command line: `reyin template list` prints them (see the
[command line guide](cli.md#template)). A template is only a layout: a food template does not
make a label comply with any food rule, and Reyin makes no such claim.

## Change the text and the price

1. Click the text on the canvas. The Inspector shows its settings.
2. Type the new words. The canvas shows the real 1-bit picture that the printer gets, so what
   you see is what is printed.
3. **Text size (points)** has Smaller and Larger buttons and a box you can type in. **Bold** and
   **Italic** are checkboxes. Make the frame bigger if larger text is cut off: the frame does
   not grow with the text.
4. Move and resize with the mouse, or with the arrow keys (0.5 mm; with Shift, 5 mm).

Every change is one step of **Undo** (Cmd or Ctrl + Z; Redo is Shift + Cmd or Ctrl + Z).

## Variables: values that change

A variable is a named value, for example `price`, that you place inside a label. You change
the value without touching the layout, and the batch guide fills it from a spreadsheet.

1. Open **Variables** on the rail.
2. Choose **New variable**: a name (lower-case letters, digits and underscores, starting with
   a letter), a kind (Text, Multiline, Number, Date, True or false, or One of a list) and a default.
3. In the Inspector of a text element, insert the variable. The label shows its value.
4. Type another value in the Variables panel to see the label change.

A variable that a label uses cannot be deleted or renamed until you remove it from the label.
Numbers are typed with a dot decimal (`1.50`).

## Date and Counter

The elements row (the rail's insert tiles) has **Date** and **Counter**.

* **Date** prints a date in a format you choose, with an offset (for example, three days from
  today). It uses this computer's time zone unless you type another zone name in its
  **Time zone** box.
* **Counter** prints a number with a start, a step, zero padding, and an optional prefix and
  suffix (a serial number, a ticket number).

Both are filled in at print time, so the canvas shows a sample.

## QR codes and barcodes

Add a **QR code** or **Barcode** from the rail, then type its content in the Inspector.

* **Error correction** (L, M, Q, H) trades size for tolerance of damage. M is the default.
* If the content does not fit, the frame grows to the largest square the label allows and the
  Inspector says so; if only a weaker error correction fits, it says that too.
* **QR-CONTENT-BUYER-CHOSEN.** Reyin prints the content you give it. It does not check where
  a link leads. If a variable fills the code, whoever supplied the value chose what is
  printed. Treat a scanned code like a message from a stranger.
* Before it prints, the app reads every drawn QR symbol back; a dense symbol (dots under about
  0.5 mm) is flagged because a thermal printer may not reproduce it.

## Save and open

* **File > Save label** (Cmd or Ctrl + S) writes `<Documents>/Reyin/<name>.reyin.json` on the desktop. It never writes over
  an existing file: it adds `-2`, `-3`. The web build offers the file as a download.
* **File > Open label…** (Cmd or Ctrl + O) takes a `.json` label file, normally `.reyin.json` (8 MB
  at most), and asks before it replaces the current label. A file that is not a label says why.
  **File > New label** is Cmd or Ctrl + N.
* **File > Save as template** keeps the label and its variable values in your own library, so
  it appears first on the Presets screen. Values of Secret variables are never stored. A
  template of yours with the same name as a built-in one is a separate copy; the built-in stays.

The editor saves `.reyin.json`. The command line names its label files `.rylabel`; the editor's
Open does not open a `.rylabel`.

## Print

Press **Print** (top right of every screen).

1. The Print screen draws the label at real size with a millimetre ruler. Under it are the
   checks: every QR code is at least the smallest dot size, and everything is inside the
   printable area. A failing check names the problem, offers **Edit in Design** and turns
   Print off until it is fixed. Two warnings do not block: a label wider than the printer's
   print width, and a resolution that differs from the printer's.
2. **Printer**: press the printer button to search, pick one, or choose **Set it up by hand**.
   **Save setup** remembers a printer, the label size and the extra feed under a name.
3. Set the number of copies, then Print.

The result never says a label was printed unless the printer says so. "Sent" is not
"printed": the app shows what the printer reports and never claims a code was scanned.

### Bluetooth printers

On the desktop, choose the printer in the same chooser (it has a Bluetooth switch). A
Bluetooth printer can take several seconds to receive a job and its feed settings. Which
models have been seen working, and how much evidence there is for each, is in
[supported printers](supported-printers.md); do not assume another model with the same
name works. A macOS program needs the system's Bluetooth permission: see
[the daemon guide](daemon.md#service-files) for what happens when it is missing.

### When the paper runs out, or the printer does not answer

The app shows a short list for each kind of failure: what to check, what to try, and what to
send. In words:

* **Paper out, labels out or cover open.** Load a new roll, press the printer's feed button
  once so it finds the gap, close the cover and the head latch. If the printer cancelled the
  job, send it again once it is ready.
* **No answer, or the connection dropped.** Check power, the cable, and range for Bluetooth or
  network. Turn the printer off and on and choose it again. The app cannot tell whether a
  label came out: **look at the printer first**. If a label is there, do not send again, or
  you will print twice.
* **Another program holds the printer**, or the browser refused access: close the other
  program or tab and choose the printer again.

## The print queue

**Add to queue** (bottom left of the Print screen) keeps a copy of the label as it is now,
with its printer and copies. Editing the label later does not change what is queued. The
**Queue** button beside Print shows how many items wait and opens the list, grouped by
printer.

* A printer group shows its state: Ready, Paused, Stopped, Waiting for a
  key, or Held; a printer that needs a new roll shows the button **The roll is loaded, continue**.
* **Print all** and **Continue** always ask for confirmation first; nothing leaves the queue
  without it.
* A failed item shows why and has **Try again**. After a printer ran out of paper, change the
  roll, then Continue; look at what printed before you retry.
* Print is switched off while the queue is sending, and the reverse.
* The desktop refuses to queue a Bluetooth label; the web build refuses a label with a
  Secret variable.

## Print many labels from a file

**Batch job** (on the Welcome screen, in the toolbar, and in the File menu as Batch print from
data) is a five-step guide for a spreadsheet: [batch guide](batch.md). It is in the desktop
app only.

## Keyboard

These work while the canvas or the Layers list has the focus; typing in a box never triggers them.

| Keys | Does |
| --- | --- |
| Cmd or Ctrl + N, O, S | New label, Open label, Save label (desktop menu shortcuts) |
| Delete or Backspace | Delete the selected element |
| Cmd or Ctrl + C, X, V | Copy, cut, paste (each paste lands 2 mm further, on top) |
| Cmd or Ctrl + D | Duplicate |
| Cmd or Ctrl + Z, Shift + Cmd or Ctrl + Z (or Y) | Undo, redo |
| Arrow keys, Shift + arrow keys | Move 0.5 mm, 5 mm (a locked element does not move) |
| Escape | Close a menu, otherwise clear the selection |

The right-click menu has Copy, Cut, Paste, Duplicate, Delete, the four order commands, Lock,
Hide and Rename. The Layers panel has the same actions without a mouse.
On a wide window the left panel (the tool details) and the right panel (Element Properties and
Layers) can be resized. Drag the thin bar between a panel and the canvas, or focus it with Tab and
press the left and right arrow keys (Shift for bigger steps; Home and End for the narrowest and the
widest). A double-click puts the panel back to its default width. Each width is remembered, and the
canvas always keeps room to work. On phones and narrow windows the panels are sheets and cannot be
resized.
The app has a **Settings** window (the gear) where you can change the theme, the interface scale,
the editing options and the layout of the toolbar and the rail. Its Data section has **Clear recent
templates and files** and **Reset all settings**, each with a question first; your printers,
templates and labels stay as they are. On narrow screens the buttons are at least 44 px.

### Accessibility

What the code supports, checked by reading the source and its unit tests, not by a recorded session
with assistive tools:

- **Keyboard.** The canvas and the Layers list can take the focus with Tab and have the shortcuts in
  the table above. The panel resize bars are focusable and respond to the arrow, Home and End keys.
- **Focus rings.** Buttons, menu summaries and form controls show a visible ring when they are
  reached by keyboard (the `:focus-visible` rules in the editor's style sheets).
- **Labels for assistive tools.** The panel resize bars (separator role with a range), the Layers
  list's hide and lock toggles (pressed state), the layer name box and the status notices carry
  ARIA roles or labels. This covers part of the interface, not all of it.
- **Reduced motion.** One animation (the dock target) is switched off by the system "reduce
  motion" setting; the rest of the interface is not checked against it.

What is not claimed:

- **Screen readers.** No screen-reader support is claimed. The drawing canvas is a picture of the
  label: a screen reader does not read its elements, and the Layers list is the nearest text view
  of them. No screen-reader test is recorded in this guide.
- **High contrast and forced colours.** Only the Welcome screen has a forced-colours rule. Other
  screens are not tested in forced-colours mode, and contrast ratios have not been measured.
- **Other assistive tools** (switch control, voice control, magnifiers) and any accessibility
  standard (such as WCAG) are not tested or claimed.

To report an accessibility problem, open an issue in the project's repository, with the system,
the browser or app, the assistive tool and what you did. It is handled like any other defect.

## What the web build cannot do

The browser build is the same editor with these limits:

* **Batch job** and **Automations** are not there; the Welcome screen says "In the desktop app".
  A variable's value is typed by hand; there is no data file.
* It prints through the browser's USB chooser, or through a print server whose address you
  type. Which browsers allow USB differs; the browser asks permission each time it reconnects.
* The saved library and the queue live in the browser's own storage on that computer.
* There is no translation table: the app is in English.

## What this guide does not cover

The steps and button names come from the editor's source and design records, not from a recording
of the screen. Not tested for this guide: launching the app and each click described above,
printing on a real printer (USB or Bluetooth), and the web build in a browser.
