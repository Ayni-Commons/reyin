# CLI guide: the reyin command

The binary is named reyin (crate reyin-cli). It is a scriptable tool for discovery,
printing, jobs, settings, label rendering, QR codes, profiles and a foreground IPP
server. The commands below are the ones in `reyin --help` for `0.1.0-alpha.3`. To
install it, see [getting-started](getting-started.md#install-the-command-line-tool).

## Global options

    --json          machine output (one JSON document per command)
    --data-dir DIR  manager data directory
    --sim           use the built-in simulator provider
    -h, --help      help
    -V, --version   version

The simulator provider is the only zero-hardware provider; without --sim, discovery
uses the enabled transports (USB, Bluetooth, TCP) and may find nothing on a host
with no printers.

## Commands

### discover

    reyin discover [--transport KIND] [--timeout SECS]

Lists discovered printers. --transport limits the search to usb, bt, ble, tcp, sim
or all. On macOS, a search that includes Bluetooth needs the Bluetooth permission of the
app that started reyin (see [getting-started](getting-started.md#using-a-real-printer)).
macOS ends a program that uses Bluetooth without that permission, so reyin first checks it in
a short child process. If Bluetooth is off, not allowed or does not answer (up to 30 seconds),
a search over all transports prints one line on stderr (`reyin: Bluetooth skipped: ...`) and
goes on with USB and TCP; `--transport ble` or `--transport bt` alone exits 5 with the reason.
The check runs once per command, only for commands that discover or open devices (`discover`,
`status`, `print`, `jobs`, `job`, `settings`, `calibrate`, `identify`, `batch`, `serve`, `setup inspect`), and
only when Bluetooth is among the transports asked for; it costs a short extra process start
(a fraction of a second when Bluetooth answers, up to 30 seconds when the permission question is
waiting for an answer). `add`, `forget` and `--transport usb|tcp|sim` skip it.

### add and forget

    reyin add --transport KIND --address ADDR --profile PROFILE
    reyin forget PRINTER

add registers a printer you already know, for example `--transport tcp --address
10.0.0.5:9100 --profile zebra-zd421-203`. forget removes a printer and its queued jobs.

### setup

    reyin setup inspect [--transport KIND] [--timeout TIME]
    reyin setup list
    reyin setup apply --transport KIND --address ADDRESS --profile PROFILE_ID

inspect finds printers and ranks the profiles that may fit each one, without printing.
list shows the registered printers. apply registers one by the exact address that
inspect printed.

### status

    reyin status [PRINTER]

Shows status for one printer, or all printers when no printer id is given.

### print

    reyin print FILES... [--printer ID] [--copies N] [--media 4x6]
                          [--darkness PCT] [--speed IPS] [--wait] [--timeout DURATION]

Print one or more documents. --media WIDTHxLENGTH inches is required when the input
has no intrinsic media. --raw sends printer commands: the driver checks them against an
allow-list of print-content commands and refuses the whole file, with the error "raw payload
refused: <kind> at byte <offset>", when anything is not on it (copies, stored formats and
files, settings, network and status requests are not). --wait blocks until the job completes or pauses. When more
than one printer matches and no --printer is given, the command exits 2 instead of
choosing the first device. Other options: --label-mode, --dither, --scaling, --hold
(queue the job held; release it with `job release`) and --data CSV, which prints one label
per row for a .rylabel document.

### jobs and job

    reyin jobs [--printer ID] [--all]
    reyin job show JOB_ID
    reyin job cancel JOB_ID
    reyin job resume JOB_ID
    reyin job hold JOB_ID
    reyin job release JOB_ID

jobs lists non-terminal jobs by default; --all includes completed/cancelled jobs.

### settings

    reyin settings PRINTER [--darkness PCT] [--speed IPS] [--tear-offset MM]
                           [--tracking gap|mark|continuous] [--media MEDIA]

With no setter flags it prints the current settings; with flags it applies them.

### calibrate and identify

    reyin calibrate PRINTER
    reyin identify PRINTER

calibrate measures and sets the tear offset; identify makes the device flash/beep
where the driver supports it.

### serve

    reyin serve [--bind ADDR]

Runs a foreground IPP server using the current manager (default address
127.0.0.1:8631). --hub also serves the sync hub; see [services](services.md).

### render

    reyin render FILE.rylabel --out OUT.png [--data CSV] [--printer ID]
                 [--dpi N] [--width W] [--length L] [--now RFC3339]

Draws a label document to a PNG. With --data, each row makes one picture; the later
ones are named OUT-0002.png, OUT-0003.png and so on. --width and --length take values
such as 4in or 100mm.

A column that fills a number variable takes a dot decimal such as 1.50, a whole number
such as -2, or an exponent such as 1e3, with no thousands separators and no leading zeros
(007 is refused); a whole number must fit 64 bits (at most 9223372036854775807). An empty
cell leaves the variable to its default; spaces around a value are ignored, and a cell of only
spaces is refused. A comma decimal
(1,50) is refused with the variable, the row, the value and this accepted form, because
--data has no locale to say whether a comma is a decimal or a thousands mark. `reyin batch`
takes a locale in its mapping file for such files. `reyin print --data` reads numbers the same way.

### qr

    reyin qr FORMAT [KEY=VALUE...] [--size 25mm] [--dpi N] [--ecc L|M|Q|H]
                    [--out FILE.svg|FILE.png] [--check]

Builds a QR code. FORMAT is one of url, text, wifi, vcard, mecard, email, phone, sms,
whatsapp, geo, event, pix, epc, crypto, app-store, gs1-digital-link or raw. --check
verifies that the symbol reads back, including a one-dot growth in printing. A format
with a missing field refuses and names it (wifi needs `security`).

### template

    reyin template list
    reyin template show builtin:ID
    reyin template new --from builtin:ID|FILE.rylabel [--out FILE]

list shows the built-in templates, show prints one as JSON and new writes a new label
document (to stdout without --out).

### profile

    reyin profile list [--media]
    reyin profile show PROFILE_ID [--media]
    reyin profile validate PATH...
    reyin profile import FILE
    reyin profile export PROFILE_ID [--media] [--out FILE]

Device profiles (and, with --media, media profiles): list, show as JSON, check a file or
folder without loading it, copy a checked file into the data directory, and write one
out in an importable form.

### sim

    reyin sim --emulator KIND --listen ADDR

Runs a standalone simulated printer on a TCP address, for example `--emulator zpl
--listen 127.0.0.1:9100`. KIND is zpl, tspl, escpos, brother-ql, brother-pt, dymo-lw4,
niimbot, cpcl, catprinter or epl.

### daemon (a running reyind)

    reyin daemon status | printers
    reyin daemon add --transport KIND --address ADDR --profile PROFILE
    reyin daemon forget PRINTER
    reyin daemon share PRINTER on|off

Talks to `reyind` over its control socket (`--data-dir` picks the daemon). With no daemon
running it exits 5 and says so. `daemon pair` is not supported yet.

### batch

The [batch guide](batch.md) walks through a whole batch, in the editor and here.

`reyin batch plan` lists every refused row with its code (for example `E-LOCALE-REQUIRED`) and, unless the template holds secret variables, the variable; `--json` has `data_code`, `variable` and `message` per row. Numbers such as `1.50` need a locale: add `"locale": "en"` (or `pt-BR`, `de`, `fr`, `es`) to the column's binding in the `--mapping` file, or under `source` to set it for every column. When a batch pauses, the text names each paused chunk job and why; `--json` lists them as `paused_jobs`. Fix the cause, run `reyin job resume JOB`, then `reyin batch resume ID`; the last label sent may print again, so look at the printer first.

### automation and hooks (a running reyind)

    reyin automation pause | resume | status
    reyin hooks status
    reyin hooks check-secret NAME
    reyin hooks deliveries NAME [--topic T] [--state S] [--limit N] [--cursor C]
    reyin hooks purge [NAME] [--before UNIX] [--yes]
    reyin hooks poll NAME TOPIC
    reyin hooks quarantine NAME
    reyin hooks release NAME
    reyin hooks connections [NAME]

These talk to `reyind` over its control socket (`--data-dir` picks the daemon) and need
`[automation] enabled = true` there. They create nothing in the data directory.

`pause` and `quarantine` stop things and ask nothing. `resume` and `release` start things again,
so they are meant for a person: run them at a terminal and type the word they ask for (`RESUME`,
`RELEASE NAME`). They have no `--yes`; in a pipe, a cron job or a script that has no terminal they
refuse (exit 1). The check is a guard against unattended use, not authentication: a program that
opens a pseudo-terminal (for example `script`) can answer the prompt, as with `reyin batch run`. `purge`
tells you how many pending deliveries will be dropped and will not print, and asks you to type
`PURGE NAME` (or `PURGE ALL`); a script passes `--yes`. Add `--idempotency-key KEY` to retry a
change safely: the same key acts once (a change that ends with an unknown outcome prints its key). `hooks deliveries` shows when, what and how big, never the
body or the headers. Exit 5 with the daemon down, 2 for an unknown connection, 1 when automation
is not enabled or the typed answer was wrong.

### flow (a running reyind)

    reyin flow list | get ID | validate FILE | put FILE | export ID [-o FILE] | history ID
    reyin flow import FILE --bind connection:ALIAS=NAME --bind printer:ALIAS=ID --bind template:ALIAS=ID
    reyin flow approve ID --bind ...
    reyin flow enable ID | disable ID | delete ID
    reyin flow run ID [--dry | --live] [--payload FILE]
    reyin flow status RUN [--since-seq N] | cancel RUN
    reyin flow confirm-run RUN | resolve RUN retry|skip

These talk to `reyind` like `automation` and `hooks` and create nothing in the data directory. Flow
and payload files are read here (at most 32 KiB and 16 KiB; a larger file is refused before anything
is sent) and sent inline.

`import` only **holds** the flow and says so: nothing is stored and nothing runs until `approve`; `enable` is a separate step and refuses a flow that was never approved. A `put` of anything that
is not the same document as the approved stored revision (apart from its revision number and notes) is **held**, and the approved revision keeps running until you approve the new one: the output says it is not active and names
`approve`. `approve` shows what the held flow can do with your bindings applied (what starts it, the
printers, templates and connections, the order fields that leave the machine, the copies and notify texts, any renamed connection, the steps in order, and then the whole document)
and asks you to type the flow id; only then is it approved, and only that document. If the flow changed
while you read, nothing is approved. `confirm-run` (a run over a print cap) and `resolve` (an interrupted
run; `retry` can print a label twice) ask you to type the run id. None of these has a `--yes`, and in a
pipe or script without a terminal on input, output and error they refuse (exit 1). `delete` asks for the flow id, or takes `--yes`. A flow you imported before approval was recorded is disabled by the upgrade: export it, raise its `revision` by one, import it and approve it. The daemon's token is still the boundary: a program that holds it can approve through a pseudo-terminal or a direct call.
`run` is a dry run unless you add `--live`. `history` shows states and times, not what an order
contained. See [flows](flows.md) for the first-run guide.

## JSON output

--json prints one JSON object per command result. Errors are a JSON object with
error.code and error.message. Streaming commands emit JSON Lines where relevant.

## Exit codes

    0 success
    1 usage error
    2 printer/job not found or ambiguous selection
    3 job failed or cancelled while waiting
    4 job paused (for example media empty) while waiting
    5 transport or permission error
    6 QR does not fit or verification failed
    10 internal error

## Examples

    reyin --sim discover --json
    reyin --sim status --json
    reyin --sim print --wait --media 4x6 tests/fixtures/inputs/gradient_400x300.png
    reyin --sim jobs --all
    reyin --sim serve --bind 127.0.0.1:8631

Run `reyin --help` or `reyin <command> --help` for every option.
