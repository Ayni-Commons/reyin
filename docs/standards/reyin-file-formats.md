# Reyin file formats

| | |
| --- | --- |
| Defined in | `reyin-model` (types and JSON Schemas in `schemas/`) |
| Read/written by | `reyin-templates`, `reyin-render`, `reyin-sync`, `reyin-cli`, apps |

## Files

| File | Extension | MIME type | Container |
| --- | --- | --- | --- |
| Label document | `.rylabel` | `application/vnd.reyin.label+json` (bare JSON) / `application/vnd.reyin.label+zip` | zip: `label.json`, `assets/{sha256}.{ext}` |
| Template | `.rytemplate` | `application/vnd.reyin.template+zip` | as label, `meta.template = true`, plus `form.json` (optional UI hints) |

A template that carries no assets may also be stored as bare JSON
(`application/vnd.reyin.template+json`), exactly like a label document; readers accept
both forms (zip containers with no `assets/` members parse as the bare form). The
built-in templates shipped by `reyin-templates` use the bare form so they diff in git.
| Media profile | `.rymedia` | `application/vnd.reyin.media+json` | JSON |
| Device profile | `.toml` | `application/toml` | TOML (see reyin-profiles) |
| Library bundle | `.rybundle` | `application/vnd.reyin.bundle+zip` | zip: `manifest.json`, `items/{id}.{rylabel\|rytemplate\|rymedia}`, `assets/` |

The `vnd.reyin.*` types are not IANA-registered; register them if third parties adopt the formats.

## Common rules

- UTF-8 JSON, no BOM, `camelCase` keys in files (Rust uses `serde(rename_all = "camelCase")` for these types).
- `schemaVersion` (integer) at the root; readers migrate older versions forward and refuse a newer `schemaVersion` with a clear message.
- Geometry in integer micrometres; origin top-left in reading orientation; rotations in degrees (0, 90, 180, 270).
- IDs are ULIDs (26 chars, Crockford base32).
- Assets are referenced by `sha256:{hex}`; zips must contain every referenced asset; unreferenced assets are ignored.
- `meta.paper` (optional, label and template): the paper the label is meant for, shown behind the design on screen and never printed. `{"look": "kraft"}` names a built-in look (ids in `reyin-editor-core` `paper.rs`); `{"look": "custom", "color": "#rrggbb", "photo": "data:image/jpeg;base64,..."}` is a custom colour and an optional photo of the paper (PNG or JPEG, base64 only, at most 1 MiB decoded, stored in the JSON so bare files stay one file). Readers ignore a malformed or unknown look (shown as white) and never refuse the file for it.
- Zip safety: reject absolute paths, `..` components, symlinks, more than 1000 entries, more than 256 MiB uncompressed.

## Embedded label images

The optional `meta.images` object maps `sha256:<lowercase hex>` references
to base64 PNG bytes. A standalone label can carry its image bytes with it,
and an Image element uses that same content address in `source`. Image-bearing labels use schema version 2 so older editors refuse them before
a save can drop their image data. Image-free version 1 labels still load and
serialize without the map. At most 32 images,
512 KiB per image, and 2 MiB total decoded bytes are allowed. A reader must
check these limits, the content address, and its own decoded pixel limits.
Archive-only image references remain valid for callers that supply assets
from their own store. The SDK and FFI have separate input limits, and
their structured-label print path does not support embedded images.

## Styled text runs

A Text element may carry `runs`: parts of its `text` whose style differs from the
element's own (bold, italic, underline or strikethrough on some of the words).

```json
{ "type": "text", "id": "t1", "text": "Hello brave new world", "weight": 400,
  "runs": [ { "start": 6, "len": 5, "weight": 700 },
            { "start": 12, "len": 3, "italic": true, "underline": true } ] }
```

**What works today.** Runs are stored,
validated, round-tripped, drawn, kept in step by the editor core and made on the
canvas:

- They are **drawn**: each run prints with its own weight, italic,
  underline and strikethrough, in the element's font, size and line height. The
  bundled Inter font has no italic face, so italic text is the upright letters
  slanted by the renderer, not a separate italic design.
- They are **kept by a text edit**: the editor core can format a range
  of a text, and changing the text moves the runs with their characters.
- They are **made on the canvas**: while typing in a text on the label,
  Bold, Italic, Underline and Strikethrough act on the selected part of the text,
  or on the whole text when nothing is selected.
- They are **not kept by a template with placeholders yet**: see the last rule
  below (remapping is done by the template resolver).

- A run is `start`, `len` and one or more of `weight`, `italic`, `underline`,
  `strikethrough`. An attribute that is left out keeps the element's value; an
  unset attribute is left out, never written as `null` (the schema refuses `null`
  there, and a run whose attributes are all absent or `null` is refused by every
  reader). A run has no font and no size: line metrics stay those of the element.
- `start` and `len` count **Unicode scalar values** of `text` (code points without
  surrogates): not bytes and not UTF-16 units. A writer in JavaScript or Dart
  converts from its UTF-16 string indices. A boundary can never fall inside a
  UTF-8 sequence; keeping it out of the middle of a grapheme cluster (an emoji
  with a skin tone, a letter with combining marks) and of a `{{…}}` placeholder is
  the writer's job (the editor core does so).
- A reader refuses a label whose runs break a rule: more than 256 runs in one
  element, `len` of 0, `start + len` past the end of the text (or past the 32-bit
  range), runs not sorted by `start`, runs that overlap, a run without any
  attribute, or a weight the element itself could not have. The schema states
  100 to 900 for the weight of elements and runs as guidance for writers; the
  library accepts 1 to 1000, as the renderer does for an element.
- `runs` is left out when empty, so a label without partial formatting is written
  exactly as before. A label with one or more runs, including inside groups, uses
  schema version 4, so an older reader refuses it instead of dropping the
  formatting on its next save. Labels at versions 1 to 3 still load.
- Canonical form, which `normalize` produces and the editor is to write: sorted, not overlapping, no attribute
  that repeats the element's value, neighbouring runs with the same attributes
  merged, and an attribute that is the same over the whole text stored on the
  element instead of in runs.
- In a template, the offsets count characters of the template text, `{{…}}` tags
  included. When the template is resolved, the runs are rebuilt for the merged
  text: literal text keeps its style, the whole value of a placeholder takes the
  style of its `{{…}}` tag, and a block that is not printed takes its part of a
  run with it. A writer puts run boundaries on the edges of a tag, never inside
  one; a reader that finds a boundary inside a tag formats the whole tag in the
  style of the first run that touches it, and the template check reports that
  element as a warning.

## Values saved by the editor

A label the editor saves keeps the values typed in its Variables panel, so the file opens as
it was left. They sit in the optional root key `editorValues`, written last: an object from a
declared variable's key to a string, number or `true`/`false`.

```json
{ "schemaVersion": 5, "id": "...", "name": "Shelf label", "...": "...",
  "editorValues": { "price": 4.5, "product": "Green tea" } }
```

- **Only the editor reads it.** The command line, the daemon, batches, the SDK and the
  bindings ignore the key and still take their values from their own data, so a file prints
  the same with or without it.
- **Some values are never written:** Secret values (whatever was typed), Counter values (the
  counter keeps its own state), QR code and Image values, a value that does not fit its
  variable (a text longer than its limit, an option not offered, a date that does not read),
  a text over 16 KiB, and values beyond 1 MiB in all. Save names each value it leaves out,
  except secrets and counters.
- **Privacy.** A shared file holds what was typed, printed or not. The Variables panel says
  so: "Values you type here are saved with the label. Secret values never are."
- **Revision.** A file with values says `schemaVersion` 5; a file without values is written
  as before, at the document's own number. Opening a revision 5 file sets the document to
  the lowest number it needs, so a label saved with values, opened, cleared and saved
  again comes back at that number: a label that said it (every revision 1 label does)
  gives back its original bytes, while one that said a higher number than its content
  needs comes back at the lower one, which more readers open. On opening, the editor reads the
  values back through the same rule, so a file cannot plant a secret or a value its variable
  refuses; a value for an undeclared or retyped variable is dropped.
- **Older readers.** Reyin alpha 1 to 3, and tools that validate against their JSON Schema,
  refuse revision 5. A label saved without values opens there as before.

## Compatibility promise: label format 1

The label document (`.rylabel`, `.rytemplate`, `label.json`, `.reyin.json`) is **label format 1**. It
is frozen from the first beta. Format 1 is every revision a reader of `v0.1.0-alpha.1` or later
opens: `schemaVersion` 1 to 5, listed in [`schemas/label-format.json`](../../schemas/label-format.json)
and described by [`schemas/label-document.schema.json`](../../schemas/label-document.schema.json).
The guide is [the label format](../guides/label-format.md).

Throughout 1.x:

- **Every label that opens today keeps opening, with the same meaning.** The test
  `crates/reyin-model/tests/compat_alpha1.rs` opens every document of the alpha.1 source tree,
  unchanged, and one document for each of revisions 2 to 5. A change that fails it is a
  format 2 change.
- **Only additions may change.** A release may add an optional key with a default, a new
  element type, a new value of an existing choice, a new variable kind or a new media kind. A
  file that does not use the addition reads and writes exactly as before.
- **Every new key raises `schemaVersion`, unless an older reader can ignore it with no loss**,
  that is, it is only a hint. The same holds for any other addition an older reader would
  drop. The new number, what needs it and a fixture go into `schemas/label-format.json` and the test in the same
  change. A reader refuses a number it does not know; a writer uses the lowest number its
  file needs, so a label that does not use the addition stays readable by older editors.
- **Never changed in 1.x:** the name, type, unit (integer micrometres) or meaning of a key; a
  default; a limit made stricter (the existing limits may be raised); a key made required;
  a key or value removed; the way an existing file is drawn or printed (bug fixes to drawing
  are not changes of meaning, but are recorded in the changelog). Such a change is format 2,
  with a migration that opens format 1 files, and needs a maintainer decision.
- **Known limits, not format changes.** The Rust reader ignores an unknown key, so it is
  dropped when the label is saved (the JSON Schema forbids unknown keys). `validate()`
  accepts a frame of zero width or height, which `reyin render` refuses. Both are reader
  behaviour; neither changes the format.
- **A reader keeps its migrations.** The one migration that exists, raising a QR module below the
  400 micrometre floor to the floor, stays; a later migration only adds.

The promise covers the label document. It does not cover the editor's own files (the user
library has its own version), the flow file (flow-file-format), the
profile files, or any Rust API outside the types of `reyin-model::label`.

## Template expression grammar (EBNF)

```ebnf
template    = { text | tag } ;
tag         = "{{" ws ( expr | block_open | block_close ) ws "}}" ;
block_open  = ( "#if" | "#unless" ) ws expr ;
block_close = ( "/if" | "/unless" ) ;
expr        = ident | call ;
call        = ident { ws arg } ;
arg         = ident | string | number ;
ident       = letter { letter | digit | "_" } ;
string      = '"' { char - '"' | '\"' } '"' ;
number      = [ "-" ] digit { digit } [ "." digit { digit } ] ;
```

Functions: `upper`, `lower`, `trim`, `pad value width fill`, `date value pattern`, `concat a b …`, `default value fallback`, `number value pattern`, `truncate value n`. Unknown functions are template errors found by `Engine::check`.

## ZPL import (preview interpreter)

`.zpl` files can be imported as a label with one `RawPassthrough` element. The importer strips the outer `^XA`/`^XZ` pair (one label format per file; multi-format files are imported as one label per format) so the body can be checked by the driver's raw allow-list. That list refuses page geometry (`^PW`, `^LL`, `^LH` and the like), copies (`^PQ`), media and printer settings inside a page, so a typical `.zpl` file needs those commands removed first; no importer exists yet, and it would drop them with a warning. To show a preview, Reyin interprets a **subset** of ZPL (`^FO`, `^FD`, `^A0`, `^BC`, `^BQ`, `^GB`, `^GFA`, `^FR`, `^PW`, `^LL`) and renders it with `reyin-render`. The preview is marked "approximate"; printing always sends the original ZPL to ZPL printers.
