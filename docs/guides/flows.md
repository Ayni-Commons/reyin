# Flows: what they are and how to turn one on

## What a flow is

A flow is a rule you write down once: **when this happens, print that label.** It is a small
JSON file (`.reyinflow.json`, at most 32 KiB) that names

* what starts it: a shop telling Reyin an order was paid, a timer, or you (a *manual* flow),
* the labels to print, from a template and a printer you already set up,
* limits: how many labels one run, and one day, may print.

You do not need a flow to print a label. Use the [editor](editor.md) for one label and the
[batch guide](batch.md) for a spreadsheet. A flow is for printing *without you pressing the
button*, and that is why Reyin makes you read and approve each one before it can run.
Flows run inside the background service `reyind` ([daemon guide](daemon.md)), not in the
`reyin` command, and the commands that manage them (`reyin flow ...`) talk to that service.

## One example, start to finish

This flow prints one shipping label for a name and an order number you hand it. It starts from
a command (a *manual* trigger), so you can try it without a shop. Save it as
`label-on-request.reyinflow.json`:

    {
      "format": "reyin-flow", "format_version": 1,
      "id": "label-on-request", "name": "Print a shipping label on request", "revision": 1,
      "requires": {
        "printers":  [{"alias": "label-printer"}],
        "templates": [{"alias": "shipping-label"}]
      },
      "trigger": {"kind": "manual"},
      "limits": {"max_prints_per_run": 1, "max_prints_per_day": 20, "run_timeout_secs": 120},
      "steps": [{
        "id": "label", "name": "Print the label", "kind": "print_label",
        "params": {
          "template": "shipping-label", "printer": "label-printer", "copies": 1,
          "data": {
            "sender": "Example Shop",
            "recipient": "{{ trigger.payload.name }}",
            "order_no": "{{ trigger.payload.order }}"
          }
        },
        "timeout_ms": 30000, "on_error": "stop"
      }]
    }

The flow names a printer and a template only by **alias**. You say what each alias means in
the daemon's configuration file, so a flow file you downloaded cannot choose your printer
or read your files. In `reyind.toml` (for the simulator the printer id was
`usb-printer-reyind-sim`; use `reyin daemon printers` to list yours):

    [automation]
    enabled = true
    # auto_start_flows = ["label-on-request"]   # see "Held labels" below

    [automation.printers]
    label-printer = "usb-printer-reyind-sim"

    [automation.templates]
    shipping-label = "builtin:shipping-100x150"

    [batch]
    enabled = true

Both `[automation] enabled` and `[batch] enabled` are needed for a flow that prints: without
the batch service every print step fails at once, and `flow status RUN` says so on a `failure`
line: "batch printing is off: set [batch] enabled = true in the daemon configuration". Start the daemon (see the [daemon guide](daemon.md#running-it-yourself)), then,
in another terminal, with the same `--data-dir`:

    reyin --data-dir DIR flow validate label-on-request.reyinflow.json
    reyin --data-dir DIR flow import label-on-request.reyinflow.json \
          --bind printer:label-printer=label-printer --bind template:shipping-label=shipping-label
    reyin --data-dir DIR flow approve label-on-request \
          --bind printer:label-printer=label-printer --bind template:shipping-label=shipping-label
    reyin --data-dir DIR flow enable label-on-request
    reyin --data-dir DIR flow run label-on-request --dry --payload request.json
    reyin --data-dir DIR flow run label-on-request --live --payload request.json
    reyin --data-dir DIR flow status RUN

with `request.json` holding `{"name": "Ada Example", "order": "#1001"}`.

What each step does:

* `validate` checks the file against the daemon and says whether every alias is bound. It
  changes nothing.
* `import` **holds** the flow. Nothing is stored and nothing can run.
* `approve` shows the whole document with your bindings, and asks you to type the flow id
  (`label-on-request`) at a terminal. It refuses without a terminal. Only then is the flow
  stored, still disabled.
* `enable` is a separate step. `flow run` is a **dry run** unless you add `--live`.
* `status RUN` shows each step and the batch it made, for example
  `batch  bat_01m9e091a7rpxs8qkrs68jmkx4  completed`.

### Held labels (pending batches)

A flow that prints does not send the label straight away: it makes a **batch**. Unless the flow
is listed in `auto_start_flows`, that batch waits as *pending* until a person releases it. With
`auto_start_flows = ["label-on-request"]` the batch starts at once, as in the run above (state
`completed`). Without it, the run succeeds and its batch stays `pending`. Releasing a held
batch with `reyin batch release ID` needs the daemon to be stopped (the batch commands run in
the `reyin` process and refuse a data directory in use). That path was not run on a real printer
here.

Add a flow to `auto_start_flows` only after you have read its approval summary: the list is
exactly the flows that print with nobody pressing anything.

### What the shop version looks like

`crates/reyin-flow/flows/examples/` has two flows (Shopify and WooCommerce) that start from a
paid order. They use **invented** data and claim no conformance with any shop platform. They
are written for built-in templates: bind the Shopify flow's `shipping-label` to
`builtin:shipping-100x150` (variables `sender`, `recipient`, `order_no`) and the WooCommerce
flow's `item-label` to `builtin:product-price` (`product`, `price`, `sku`). The shipping
`recipient` is a multiline variable, but a flow cannot write a line break: the file format
refuses control characters and a placeholder default knows only the escapes `\"` and `\\`.
So the example joins name, street and postcode with commas on one line; a value that comes
from an order may carry its own line breaks. The WooCommerce `price` arrives as text, as the shop API
sends it (`"9.90"`): a `number` variable reads a text value that is a plain dot decimal (`"9.90"`,
`"10"`, `"-1.5"`; the rule `reyin print --data` uses, no grouping, no spaces) and refuses any
other text with the variable named, because `"9,90"` and `"1,234.50"` need a locale a flow cannot
give. A plain number is an optional `+` or `-`, digits with no leading zero, an optional `.` and digits, and an optional exponent (`1e3`); spaces, `.5`, `9.`, `09.90` and `NaN` are refused. A JSON number works too. An empty string counts as no value, as everywhere in templates: an optional number variable then takes its default, a required one is refused with its name. The template's `sku` holds at most 10 characters. With a template of
your own, the data names have to match its variables, or `flow validate` lists each mismatch
(`unknown_template_variable`); a test checks both examples against the built-in templates. A shop flow also needs a
connection in the configuration, with its signing secret kept in a file or an environment
variable, never in the flow.

## Read this first

**QR-CONTENT-BUYER-CHOSEN.** The content of QR codes and barcodes is chosen by whoever
supplied the data. A flow that prints a value from an order prints what the buyer typed;
Reyin prints it as given, does not check where a link leads and never follows one. Anyone who
scans a printed code should treat it like any message from a stranger. This is a documented
limit of version 1, not something a setting removes. The import summary of a flow that prints
shows the same notice.

## Before you turn a flow on

* An imported flow is **held**: nothing is stored or runs until you approve it, and it is stored disabled. Read its summary: what starts it, which printers and
  templates it uses, which connections it sends to and which fields of an order leave the
  machine. Approval is tied to the whole document, not only the summary; if the file changes in any way, you are asked again.
* The two examples in `crates/reyin-flow/flows/examples/` run on **synthetic** data only. Their
  fixtures are invented, and no conformance with any shop platform is claimed. Treat them as
  a starting point, not as a tested integration.
* Automation runs inside `reyind` as your user. Any process that runs as the same user can read the control token and drive the daemon; that High risk remains in the default mode (see the [daemon guide](daemon.md#same-user-access-in-the-default-mode-t142)).
* The caps on labels per run, per flow and per day belong to your settings. A flow file can
  lower them, never raise them. A run that would pass a cap waits for you to confirm it.

## From the command line

`reyin flow` imports, approves, enables and runs flows through a running `reyind`; the commands are
in [the command line guide](cli.md#flow-a-running-reyind).
`reyin flow approve` shows the summary described above with your bindings applied, asks you to type the
flow id and approves only that summary. A run over a cap waits for `reyin flow confirm-run`, and an
interrupted run for `reyin flow resolve` (retrying a step can print its label twice); both ask you to type
the run id and refuse without a terminal.

## What is kept, and for how long

| What | Kept | Notes |
| --- | --- | --- |
| Run records | 30 days, newest 500 per flow | Ids, times, states and a redacted excerpt |
| Dry runs | 24 hours | Marked `dry` |
| Audit rows | 180 days, never fewer than the flow's newest 100 | Ids and codes only, no order data |
| Dedupe claims | 7 days | A repeated delivery of the same order does not print twice |
| Run context | Until the run ends | What a run needs to resume after a restart; never shown in history |

A run record shows the *shape* of an order, not its content: every value reads `<redacted>`
unless the flow lists it under `history.keep`. Names that look like credentials are always
replaced. Order data in a run's resume context is deleted when the run ends. Object **key names** are part of the shape and are shown, so do not use buyer data as a key name in a payload you map. An interrupted run that nobody decides on within 24 hours is ended as failed and its saved context is deleted.

## After a restart

Runs that were in progress are looked at one by one. A run goes on only from its first
unfinished step, only when that step never started or can safely be done again (it carries a
batch key or an idempotency key), and only when its saved context is complete. Otherwise it is
marked **Interrupted** with the reason, and a person decides. Nothing is ever printed twice
to make up for a restart. After a restart the daily label count may be slightly higher than what printed (a step that was resumed counts again); it falls back after 48 hours.

## Schedules

`every_secs` (60 to 604,800) fires on the clock grid, in UTC. After downtime a schedule runs
**once** for the latest missed tick, not once per missed tick. Cron expressions are not part
of version 1.

## Revisions

Reyin keeps the current and the previous revision of each flow. A run keeps the revision it
started with; a new revision starts disabled until you enable it.
