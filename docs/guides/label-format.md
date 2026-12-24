# The label format

A Reyin label is one JSON document. This guide is for people who write labels by hand or
with a script, and for developers who embed the editor or read the format in their own
program. It describes **label format 1**, which is frozen: the
[compatibility promise](../standards/reyin-file-formats.md#compatibility-promise-label-format-1)
says what may change in 1.x (additions only). The field-by-field rules are in
[reyin-file-formats](../standards/reyin-file-formats.md); the exact shape is the JSON Schema
[`schemas/label-document.schema.json`](../../schemas/label-document.schema.json).

## A first label by hand

Save this as `shelf-tag.rylabel`. It is a 50 mm by 30 mm die-cut label with one variable,
`item`, a line of text that shows it, a rule under the text and a QR code that holds the same
value.

```json
{
  "schemaVersion": 1,
  "id": "01J8PK2R0V0A1B2C3D4E5FGH6K",
  "name": "Shelf tag",
  "media": {
    "size": { "width": 50000, "length": 30000 },
    "kind": "die-cut",
    "dpi": "use-printer"
  },
  "margins": { "top": 2000, "right": 2000, "bottom": 2000, "left": 2000 },
  "variables": [
    { "key": "item", "kind": { "type": "text", "maxLen": 24 }, "label": "Item", "default": "Flour" }
  ],
  "elements": [
    {
      "type": "text",
      "id": "name",
      "frame": { "x": 2000, "y": 2000, "w": 28000, "h": 8000 },
      "text": "{{item}}",
      "sizePt": 14,
      "weight": 700
    },
    {
      "type": "line",
      "id": "rule",
      "frame": { "x": 2000, "y": 12000, "w": 28000, "h": 1000 },
      "x2": 28000,
      "y2": 0,
      "thicknessUm": 300
    },
    {
      "type": "qr",
      "id": "code",
      "frame": { "x": 32000, "y": 2000, "w": 16000, "h": 16000 },
      "payload": { "format": "text", "text": "{{item}}" },
      "minModuleUm": 400
    }
  ],
  "meta": { "created": "2026-12-10T00:00:00Z", "modified": "2026-12-10T00:00:00Z" }
}
```

What each part means:

- **Lengths are whole micrometres** (1 mm is 1000). `x`, `y` count from the top left of the
  label as you read it; `w` and `h` are the size of the element's box. There are no
  decimals in lengths.
- **`schemaVersion`** is the revision of the format the file needs (table below). Write the
  lowest one that has what the file uses: this label needs only 1.
- **`id`** is a 26-character ULID (digits and capital letters, without `I`, `L`, `O`, `U`).
  Give a copy of a label a new one.
- **`media`** names the roll or sheet the label is designed for: `kind` is `die-cut`,
  `black-mark`, `continuous`, `receipt` or `tag`; `dpi` is `"use-printer"` or `{ "fixed": 203 }`.
- **`variables`** declare the values a person or a spreadsheet fills in; `{{item}}` in any
  text, barcode or QR value is replaced when the label is drawn. Kinds are `text`,
  `multiline`, `number`, `date`, `counter`, `choice`, `boolean`, `image`, `secret` and `qr`.
- **`elements`** are drawn first to last, so the last one is on top. The types are `text`,
  `barcode`, `qr`, `matrix2d`, `image`, `line`, `rect`, `ellipse`, `date`, `counter`,
  `table`, `group` and `raw`. A group holds other elements in `children`. Every element
  needs a frame with a width and a height above zero, a line included (its `x2` and `y2`
  give the end point relative to the frame's corner); `reyin render` refuses a zero size.
- **Every key is `camelCase`.** The JSON Schema refuses a key it does not list, but the
  Rust reader ignores one: a misspelt key such as `colour` is dropped silently and is gone
  the next time the label is saved. Check a hand-written file against the schema when it
  matters.

## Check it and draw it

Both of these were run on the label above, with the in-process simulator, so no printer is
needed.

    reyin render shelf-tag.rylabel --sim --out shelf-tag.png

`reyin render` refuses a file that is not a valid label and says why: for `"schemaVersion": 6`
it says `unsupported schemaVersion 6 (this build reads up to 5)`. To draw it with another
value, give a spreadsheet whose header is `item` (one picture per row):

    reyin render shelf-tag.rylabel --sim --data items.csv --out shelf-tag.png

`reyin render` is the check to use: no `reyin validate` for labels exists. In Rust,
`LabelDocument::from_json_slice(bytes)` followed by `validate()` lists structural problems
(empty when none), and the test `crates/reyin-model/tests/compat_alpha1.rs` does this for the
label printed above. It is a weaker check than `reyin render`: it accepts a zero-size frame,
which render refuses. Neither checks the file against the JSON Schema.

## Known limits

These are reader behaviour, not format changes:

- The Rust reader ignores an unknown key, so it is lost when the label is saved; the JSON
  Schema forbids it.
- `validate()` accepts a frame of zero width or height; `reyin render` refuses it.
- The JSON Schema does not enforce the version ceiling (it sets only a minimum, and the
  minimum that each feature needs). Readers refuse a `schemaVersion` they do not know.

## Which revision to write

| `schemaVersion` | The file may use | If a reader is older |
| --- | --- | --- |
| 1 | everything in the table of element types, variables and media above, except what follows | opens it |
| 2 | embedded images: `meta.images`, PNG bytes in base64, keyed by `sha256:<hex>`; an `image` element names one in `source` | an editor that does not know 2 refuses the file |
| 3 | `underline` or `strikethrough` on a text element | refused |
| 4 | styled `runs` inside a text element (bold or italic on some of the words) | refused |
| 5 | `editorValues` at the root: the values typed in the editor, by variable key, so the label opens with them; other readers ignore them and print the same | refused |

A reader (not the JSON Schema) refuses a revision it does not know instead of opening the file and dropping what it
cannot read. This build reads revisions 1 to 5. The record is
[`schemas/label-format.json`](../../schemas/label-format.json).

## Files

| Name | What it is |
| --- | --- |
| `.rylabel` | A label as JSON. The command line (`reyin render`, `reyin print`, `reyin template new`) reads it. |
| `.reyin.json` | The same JSON, saved by the editor. |
| `.rytemplate` | The same JSON with `meta.template` set to `true`; the built-in templates use it. |

The editor opens a `.json` label of at most 8 MiB, so a `.rylabel` opens after you rename it
to end in `.json`. Zip containers (`label.json` and `assets/`) are described in
[reyin-file-formats](../standards/reyin-file-formats.md#files).

## Embedding the editor or reading the format

Use the types, not your own parser, where you can.

- **Rust.** `reyin-model` has `LabelDocument`. Read with `LabelDocument::from_json_slice`
  (it limits nesting depth, so hostile input cannot exhaust the stack), then call
  `validate()`. Write with `serde_json`. `reyin-editor-core::store` has `label_from_json`
  and `label_to_json`, which add the 8 MiB limit and drop embedded images no element uses.
  `reyin-editor-core` is the editor's model without a screen; `reyin-render` draws a label.
- **Other languages.** Validate against `schemas/label-document.schema.json` and write the
  keys in `camelCase`. The Dart package `reyin_types` has the same types.
- **What you can rely on.** A label that opens today opens in every 1.x release with the same
  meaning.
- **What you must not assume.** A later 1.x release can add optional keys, element types and
  revisions. Refuse a `schemaVersion` above the one you know, as Reyin does, instead of
  opening the file and writing it back without what you could not read. The editor's own
  settings, its user library of presets and its screens are not part of the label format and
  have their own versions.
