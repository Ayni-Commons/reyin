# reyin_types

Data classes for the Reyin file formats, so external Dart apps can code
against the types before the full `reyin` binding exists.

- Pure Dart: no Flutter, no native code, no I/O.
- Generated from the JSON Schemas in [`schemas/`](../../../schemas) by
  [`tool/generate.dart`](tool/generate.dart); serialization uses
  [`json_serializable`](https://pub.dev/packages/json_serializable).

## SDK compatibility

Dart 3.12 or newer is required. The supported minimum follows the maintained
serialization generator and annotation packages used to regenerate this
contract. No Flutter or native runtime is required. Earlier Dart SDKs must
upgrade before using this package version.

## Formats

| Schema | Class | Wire format |
| --- | --- | --- |
| `schemas/label-document.schema.json` | `LabelDocument` | `label.json`, camelCase keys |
| `schemas/media-profile.schema.json` | `MediaProfile` | `.rymedia` JSON, camelCase keys |
| `schemas/device-profile.schema.json` | `DeviceProfile` | device profile TOML, snake_case keys |

Lengths are integer micrometres (device profiles use millimetre floats, as in
the TOML files). Timestamps are RFC 3339 strings, kept as `String`.

## Null handling

Dart is more lenient than serde: an explicit JSON `null` is accepted where a
field is typed `T?`, and `null` for a field with a schema default falls back
to that default. In the Rust implementation serde rejects explicit `null` for
non-`Option` fields. A document that this package encodes or accepts may
therefore fail to decode on the Rust side — keep non-nullable fields non-null
when the data is meant to round-trip through Rust.

When a schema permits an optional property to be absent but excludes an explicit
null, generated serializers omit that property's null value. Explicitly nullable
and unconstrained JSON properties retain null values. The schema-validation gate
checks actual Dart-encoded profiles as well as the checked-in samples.

## Integer widths

Dart `int` is 64-bit; the serde types use narrower widths (`u8`, `u16`,
`u32`, `i64`). The generated classes do not range-check, and the schemas
state per field whether a bound is contract or validation-only, so a value
that parses here can still be rejected (or truncate) on the Rust side. Keep
values within the schema bounds when the data must round-trip through Rust.

## Regenerating

```
dart pub get --enforce-lockfile
dart run tool/generate.dart          # writes lib/src/generated/types.dart
dart run build_runner build          # writes lib/src/generated/types.g.dart
```

The checked-in `pubspec.lock` pins the development generation graph.
`dart run tool/generate.dart --check` fails if the generated file is stale
(CI uses this so the classes never drift from `schemas/`).

## Status

Not published to pub.dev yet; the pre-release publish is owner-owned. This
package is versioned together with the `schemas/` directory it is generated
from.
