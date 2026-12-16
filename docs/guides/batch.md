# Batch guide: one label for each row of a file

A batch prints one label for every row of a spreadsheet: shelf labels for a price list, asset
tags for a stock list, name badges for an attendee list. You choose the file, the template
and which column feeds which part of the label; Reyin checks everything, shows what would
print, and prints only when you say so.

This guide covers the same job in the editor (the **Batch job** screen) and on the command
line (`reyin batch`). Both use the same engine. The command line is the one that was run for
this guide; see [What was checked](#what-was-checked).

A batch runs for one person on one computer, in the `reyin` program itself. It does not need
the background service (`reyind`) and does not use the [service-user mode](service-user.md).
Anything for several people at once (shared queues, approval by a second person) is not part
of the local edition.

## Your file

* CSV, TSV, JSON or NDJSON. The format comes from the file extension; `--format` overrides it.
* One row is one label. The first row holds the column names (`--header present`, the default;
  `absent` and `auto` exist).
* Numbers and dates need to say how they are written. `1.50` and `1,50` mean different things in
  different countries, so Reyin asks. See [Numbers and dates](#numbers-and-dates).

The examples below use this file, `prices.csv`:

    product,price,sku
    Tea,1.50,A-1
    Coffee,2.25,A-2
    Cocoa,3.00,A-3

and the built-in template `builtin:product-price`, which has the variables `product`, `price`,
`sku` and an optional `promo`. Get a copy with:

    reyin template new --from builtin:product-price --out price.rylabel

(`reyin template list` shows every built-in template and its size.)

## In the editor

Open **Batch job** from the Welcome screen, the toolbar or File > Batch print from data. It has
five steps and shows "Step N of 5" at the top of each; **Nothing is printed until step 5**.

1. **Pick your data file.** Choose the file in the system window. Reyin shows how it read the
   file and anything odd in it ("Things to know about this file").
   No file at hand? Under **No file yet?** choose a template and press **Try with sample data**:
   Reyin uses the example values that come with that template as a one-label file, so you can
   walk through the steps and see how the labels look. Nothing is printed until step 5.
2. **Choose a template.** Reyin ranks the templates and your saved presets by how well your
   columns fit them. A close fit is not chosen for you.
3. **Match columns to the label.** Say which column feeds which variable. Rows with problems are
   counted in the next step.
4. **Check the labels.** A table of what would print, row by row, with the problem rows named
   and a picture of the label. Nothing has been printed yet.
5. **Print the labels.** Choose the printer and the copies, then Print. Above 1,000 labels
   (counting every copy) you must tick "I checked the printers and paper first". Reyin asks
   you to confirm in a separate window before anything is printed, and checks every row once more.

The batch shows counts as it goes (sent, waiting, failed) with **Pause** and **Stop**.

### When something goes wrong in the editor

| What you see | What it means and what to do |
| --- | --- |
| A message that the printer reported a problem, with **Continue printing** | The batch is paused. Fix the cause (load labels, close the cover) and press Continue. The last label sent may print again: look at the printer first. |
| A message that the printer was out of paper, with **Retry failed rows** and **Save failed rows** | Some rows failed. Retry prints only those; Save writes them to a file so you can fix and run them later. |
| A message that some labels may or may not have printed, with three choices and **Continue** (wording approximate) | The app was stopped mid-run. Pick where to carry on from. A choice that starts at an uncertain label says it "may print twice". Look at the printer to decide. None is chosen for you. |
| "Stop the background service, or wait until it is done" | Another process is already printing this batch. Wait or stop it, then check again. |

## On the command line

All commands below take `--data-dir DIR` (where Reyin keeps the batch record) and
`--sim` (the built-in simulated printer, no hardware). Drop `--sim` to use a real printer; add
`--printer ID` if several are known.

### 1. Which template fits

    reyin --sim --data-dir data batch match prices.csv

    builtin:product-price  score 900  strong
        product <- product
        price <- price
        sku <- sku

`match` ranks templates and saved presets and shows which column feeds which variable.
`--accept-proposal` on the next two commands uses this proposal, and only when it is strong.

### 2. Say how numbers are written

The proposal above is the mapping, but the price column holds `1.50`, and without a locale
Reyin refuses it (exit 1):

    reyin --sim --data-dir data batch plan prices.csv --template price.rylabel --accept-proposal

    3 rows selected: 0 ready, 3 invalid; 0 labels in 0 print jobs
    row 1: E-LOCALE-REQUIRED: the row has a data error (variable price)
    ...

Write the mapping in a file, `mapping.json`, with the locale (`en`, `pt-BR`, `de`, `fr` or `es`)
under `source`, which sets it for every column:

    {"format":"reyin-mapping","version":1,"id":"prices","name":"Prices",
     "created":"2026-12-09T00:00:00Z","updated":"2026-12-09T00:00:00Z",
     "source":{"format":"csv","header":"present","locale":"en"},
     "columns":[{"key":"product","column":{"by-header":"product"}},
                {"key":"price","column":{"by-header":"price"}},
                {"key":"sku","column":{"by-header":"sku"}}]}

(In the file, keep it on one line or as shown; it is plain JSON.) To set a locale for one
column only, put `"locale": "en"` in that column's binding. A file with no numbers or dates
needs no locale, and `--accept-proposal` is enough.

### 3. Look at what would print

    reyin --sim --data-dir data batch plan prices.csv --template price.rylabel --mapping mapping.json

    3 rows selected: 3 ready, 0 invalid; 3 labels in 1 print jobs
      row 1: 1.50 | Tea
      row 2: 2.25 | Coffee
      row 3: 3.00 | Cocoa

`plan` changes nothing and prints nothing (it is also called `preview`). A row with a problem is
listed with its code. If the second row had no price, `plan` says
`row 2: E-REC-REQUIRED-EMPTY: the row has a data error (variable price)` and exits 1; the other
rows are still listed as ready. `--range 5-20` limits the rows by row number and `--copies N`
(1 to 1000) prints each row more than once.

### 4. Print

    reyin --sim --data-dir data batch run prices.csv --template price.rylabel --mapping mapping.json --yes

    batch 01M9E01634NYQ5E7FJBM8HRACF: completed; 3 printed, 0 failed, 0 unknown, 0 skipped

Without `--yes`, `run` asks you to confirm at a terminal; with no terminal (a script or a pipe)
it refuses (exit 1) rather than print unattended. Use `--yes` in a script only when you mean
it. A row with a problem does not stop the rest: the good rows print, the problem rows are named,
and the command exits 1. Fix the row in the file and run that row again (`--range`); `retry` is
for rows that failed while printing, not for rows that were never valid.

To see the print job, `reyin --sim --data-dir data jobs --all`.

### Save the mapping

    reyin --sim --data-dir data batch preset save mapping.json
    reyin --sim --data-dir data batch preset list
    reyin --sim --data-dir data batch run prices.csv --template price.rylabel --preset prices --yes

A saved preset is chosen by its id with `--preset`. `batch preset show ID` and `delete ID` exist.

### Paper out in the middle: pause and resume

When the printer runs out of paper the batch pauses. Run with a printer that ran dry after two
labels (a simulated fault, `--sim-fault paper-out-after-labels=2`):

    batch 01M9E018MKFJ18RGY33DN97A85: paused; 2 printed, 0 failed, 0 unknown, 0 skipped
    job 01M9E018NJYGANPG1W6GR9K44A is paused: the printer is out of labels or paper; load labels,
    then run `reyin job resume 01M9E018NJYGANPG1W6GR9K44A` and
    `reyin batch resume 01M9E018MKFJ18RGY33DN97A85` (the last label sent may print again)

The exit status is 4. Load the roll, then run the two commands in that order (the batch alone only
pauses again):

    reyin --sim --data-dir data2 job resume 01M9E018NJYGANPG1W6GR9K44A
    reyin --sim --data-dir data2 batch resume 01M9E018MKFJ18RGY33DN97A85

    batch 01M9E018MKFJ18RGY33DN97A85: completed; 6 printed, 0 failed, 0 unknown, 0 skipped

**The last label sent before the pause may print again.** Look at the printer before you resume.

### Look at a batch, stop one, clean up

| Command | Does |
| --- | --- |
| `reyin batch list` | Batches that are not finished (a finished one does not appear; use `jobs --all`) |
| `reyin batch status ID` | One line: state, how many rows printed |
| `reyin batch rows ID` | Each row's state by row number |
| `reyin batch pause ID`, `cancel ID` | Pause or cancel |
| `reyin batch resume ID` | Resume a paused batch and run it to the end |
| `reyin batch release ID` | Release a pending batch and run it to the end |
| `reyin batch retry ID` | Print the failed rows of a finished batch again |
| `reyin batch resolve ID --from first-unconfirmed\|label=N\|skip` | Decide about labels whose outcome is unknown (an interrupted run); a decision can print a label twice |
| `reyin batch delete ID` | Delete a finished batch and its stored files |

`--json` on any of them gives one JSON document, for scripts. The full list of flags is in
[the command line guide](cli.md#batch) and `reyin batch --help`.

## Numbers and dates

* Say the locale in the mapping, as above, or the numbers are refused.
* `reyin render` and `reyin print --data` have no locale: they read a dot decimal (`1.50`) only.
* An empty cell leaves a variable at its default; a required variable with an empty cell makes
  the row invalid.

## Limits

* The batch runs in the `reyin` process; if the program stops, the batch is left paused or
  with labels of unknown outcome, and you decide (the `resolve` command above).
* Row values are printed as given, including text that looks like a link in a QR code. See the
  QR notice in the [editor guide](editor.md#qr-codes-and-barcodes).
* One person, one computer. A flow that prints when something happens, instead of when you press
  a button, is the [flows guide](flows.md).

## What was checked

The commands above were run on a Mac (Apple silicon) with a release build of `reyin 0.1.0-alpha.2`,
in a scratch folder, with `--sim`:

| Item | Status |
| --- | --- |
| `template new`, `batch match`, `plan` (locale refusal, then with the mapping), `run --yes`, `jobs --all`, `batch preset save` and `list`, `run --preset` | run, output as shown |
| A row with an empty price: `plan` and `run`, exit 1, good rows printed | run |
| `--sim-fault paper-out-after-labels=2`, then `job resume`, `batch resume`, `status`, `rows`, `list` | run, output as shown |
| `run` without `--yes` and without a terminal | run, refused with exit 1 |
| `--range`, `--copies` | run (the batch completed); label counts were not compared |
| `batch retry` on a finished batch that had only invalid rows | run: refused ("not allowed in state completed") |
| `batch pause`, `cancel`, `release`, `resolve`, `delete`, `rows` of other states | **not run here**: the described behaviour is from `--help` and the [command line guide](cli.md#batch) |
| A real printer, a real paper-out, Bluetooth | **not run here**: no printer; only the simulator's fault |
| The Batch job screen of the editor | **not run here**: described from the editor's source and design records, no graphical run |
