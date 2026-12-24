#!/usr/bin/env python3
"""Validates the checked-in test samples against the JSON Schemas.

Run from anywhere; resolves the repository from this file's location:

    python3 tool/validate_samples.py

Positive cases: every sample in `test/samples/` must validate against its
schema — the schemas must accept the same wire shape serde implements (an
allOf + additionalProperties:false composition once rejected the package's
own samples under standard JSON Schema semantics). Because serde and
json_serializable serialize an unset Option as an explicit null, optional
properties accept `null` in addition to their value type, and an
emitted-style document full of such nulls must validate too. Negative cases:
known-bad documents that drifted from the serde contract must be rejected
(a flattened variable `kind`, partial `Margins`, missing element placement,
unknown keys, `null` on a non-optional field, a wrong type on a nullable
field), so the schemas cannot silently become more lenient than serde.
"""

import copy
import json
import subprocess
import sys
from pathlib import Path

import jsonschema

REPO = Path(__file__).resolve().parents[4]
SCHEMAS = REPO / "schemas"
SAMPLES = Path(__file__).resolve().parents[1] / "test" / "samples"

SAMPLE_CASES = [
    ("label-document.schema.json", "label_document.json"),
    ("media-profile.schema.json", "media_profile.json"),
    ("device-profile.schema.json", "device_profile.toml.json"),
]

failures = []


def load(schema_name, sample_name):
    schema = json.loads((SCHEMAS / schema_name).read_text())
    sample = json.loads((SAMPLES / sample_name).read_text())
    return schema, sample


def expect_valid(schema_name, sample_name, sample):
    schema, _ = load(schema_name, sample_name)
    validator = jsonschema.Draft202012Validator(schema)
    errors = sorted(validator.iter_errors(sample), key=str)
    for error in errors:
        failures.append(f"{sample_name}: expected VALID, got: {error.message}")


def expect_valid_case(schema_name, sample_name, case_name, mutate):
    """A mutated sample must still validate — e.g. the wire shape serde and
    json_serializable actually emit for unset Options: the key present with
    an explicit null."""
    schema, sample = load(schema_name, sample_name)
    mutated = copy.deepcopy(sample)
    mutate(mutated)
    validator = jsonschema.Draft202012Validator(schema)
    errors = sorted(validator.iter_errors(mutated), key=str)
    for error in errors:
        failures.append(
            f"{sample_name} [{case_name}]: expected VALID, got: {error.message}"
        )


def expect_invalid(schema_name, sample_name, case_name, mutate):
    schema, sample = load(schema_name, sample_name)
    mutated = copy.deepcopy(sample)
    mutate(mutated)
    validator = jsonschema.Draft202012Validator(schema)
    if validator.is_valid(mutated):
        failures.append(f"{sample_name} [{case_name}]: expected INVALID, got valid")


# Positive: the package's own samples must pass a standard validator.
for schema_name, sample_name in SAMPLE_CASES:
    _, sample = load(schema_name, sample_name)
    expect_valid(schema_name, sample_name, sample)

# Negative: drift from the serde contract must be rejected.
expect_invalid(
    "label-document.schema.json",
    "label_document.json",
    "variable kind flattened into the variable",
    lambda doc: (
        doc["variables"][0].update(doc["variables"][0].pop("kind")),
        doc["variables"][0].pop("type", None),
        doc["variables"][0].pop("maxLen", None),
    ),
)
expect_invalid(
    "label-document.schema.json",
    "label_document.json",
    "partial Margins",
    lambda doc: doc["margins"].pop("left"),
)
expect_invalid(
    "label-document.schema.json",
    "label_document.json",
    "element missing its common placement",
    lambda doc: doc["elements"][0].pop("frame"),
)
expect_invalid(
    "label-document.schema.json",
    "label_document.json",
    "unknown element key",
    lambda doc: doc["elements"][0].update(hologram=True),
)
expect_invalid(
    "media-profile.schema.json",
    "media_profile.json",
    "partial Margins",
    lambda doc: doc["margins"].pop("bottom"),
)

# Positive: every Option field is serialized as an explicit null by both serde
# and json_serializable when unset, so an emitted-style document full of nulls
# must validate.
def emitted_style_nulls(doc):
    doc["repeat"] = None
    doc["media"]["size"]["length"] = None
    # VariableKind optionals.
    doc["variables"][0]["kind"]["maxLen"] = None  # text
    doc["variables"][2]["kind"]["pattern"] = None  # number
    doc["variables"][3]["kind"]["rule"] = None  # date
    # ElementCommon.printIf on several element kinds.
    for index in (0, 1, 5, 10):
        doc["elements"][index]["printIf"] = None
    # Element optionals.
    doc["elements"][0]["font"] = None  # text
    doc["elements"][2]["version"] = None  # qr
    doc["elements"][2]["logo"] = None
    doc["elements"][4]["dither"] = None  # image
    doc["elements"][4]["threshold"] = None
    doc["elements"][8]["offset"] = None  # date
    doc["elements"][8]["timezone"] = None
    doc["elements"][8]["style"]["font"] = None  # TextStyle.font
    # PrintOptions: every field is an Option on the Rust side.
    print_defaults = doc["printDefaults"]
    print_defaults["labelMode"] = None
    print_defaults["tearOffset"] = None
    print_defaults["mediaTracking"] = None
    print_defaults["mediaTopOffset"] = None
    print_defaults["mediaLeftOffset"] = None
    print_defaults["darknessPct"] = None
    print_defaults["resolution"] = None
    print_defaults["roll"] = None
    print_defaults["speedIpsX10"] = None
    print_defaults["mediaSize"] = None
    print_defaults["printMethod"] = None
    print_defaults["copies"] = None
    print_defaults["cutEvery"] = None
    print_defaults["dither"] = None
    print_defaults["scaling"] = None
    print_defaults["orientation"] = None


expect_valid_case(
    "label-document.schema.json",
    "label_document.json",
    "emitted-style explicit nulls for unset Options",
    emitted_style_nulls,
)

# Negative: null must not widen to non-optional fields, and nullable fields
# must still reject genuinely wrong types.
expect_invalid(
    "label-document.schema.json",
    "label_document.json",
    "null on a non-optional field",
    lambda doc: doc.update(name=None),
)
expect_invalid(
    "label-document.schema.json",
    "label_document.json",
    "wrong type on a nullable field",
    lambda doc: doc["elements"][0].update(font=42),
)



# Styled text runs: the TextRun definition and the version clause (a label with
# runs, also inside a group, needs schemaVersion 4; decorations still need 3).
def first_text(doc):
    return next(e for e in doc["elements"] if e["type"] == "text")


def with_runs(version, runs, extra=None, grouped=False):
    def mutate(doc):
        doc["schemaVersion"] = version
        text = first_text(doc)
        text["runs"] = runs
        text.update(extra or {})
        if grouped:
            doc["elements"] = [
                {
                    "type": "group",
                    "id": "runs-group",
                    "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
                    "children": [copy.deepcopy(text)],
                }
            ]

    return mutate


BOLD = {"start": 0, "len": 1, "weight": 700}
ALL_ATTRS = {
    "start": 1, "len": 2, "weight": 400, "italic": True,
    "underline": False, "strikethrough": True,
}
for name, mutate in [
    ("runs at schemaVersion 4", with_runs(4, [BOLD, ALL_ATTRS])),
    ("runs inside a group at schemaVersion 4", with_runs(4, [BOLD], grouped=True)),
    ("an empty runs list needs no newer version", with_runs(1, [])),
    ("256 runs", with_runs(4, [dict(BOLD, start=i) for i in range(256)])),
    ("a decoration at schemaVersion 3", with_runs(3, [], {"underline": True})),
]:
    expect_valid_case("label-document.schema.json", "label_document.json", name, mutate)
for name, mutate in [
    ("runs below schemaVersion 4", with_runs(3, [BOLD])),
    ("runs inside a group below schemaVersion 4", with_runs(3, [BOLD], grouped=True)),
    ("a decoration below schemaVersion 3", with_runs(2, [], {"underline": True})),
    ("a decoration in a group below schemaVersion 3",
     with_runs(2, [], {"strikethrough": True}, grouped=True)),
    ("257 runs", with_runs(4, [dict(BOLD, start=i) for i in range(257)])),
    ("a run without any attribute", with_runs(4, [{"start": 0, "len": 1}])),
    ("a run of length 0", with_runs(4, [dict(BOLD, len=0)])),
    ("a run without len", with_runs(4, [{"start": 0, "weight": 700}])),
    ("a negative start", with_runs(4, [dict(BOLD, start=-1)])),
    ("an unknown run key", with_runs(4, [dict(BOLD, sizePt=12)])),
    # Run attributes are left out when unset; null is not part of the format.
    ("null on a run attribute", with_runs(4, [dict(BOLD, italic=None)])),
    ("a run whose only attribute is null", with_runs(4, [{"start": 0, "len": 1, "italic": None}])),
    ("null runs", with_runs(4, None)),
]:
    expect_invalid("label-document.schema.json", "label_document.json", name, mutate)


# Values typed in the editor: scalar values by variable key, only at schemaVersion 5.
def with_editor_values(version, values):
    def mutate(doc):
        doc["schemaVersion"] = version
        doc["editorValues"] = values

    return mutate


expect_valid_case(
    "label-document.schema.json",
    "label_document.json",
    "editor values at schemaVersion 5",
    with_editor_values(5, {"product": "Tea", "price": 8.99, "fragile": True}),
)
for name, mutate in [
    ("editor values at schemaVersion 4", with_editor_values(4, {"product": "Tea"})),
    ("an object as an editor value", with_editor_values(5, {"product": {"text": "Tea"}})),
    ("a key that is not a variable key", with_editor_values(5, {"Product": "Tea"})),
]:
    expect_invalid("label-document.schema.json", "label_document.json", name, mutate)

# The editor's own revision 5 fixture validates, and the same file at revision 4 does not.
EDITOR_FIXTURE = REPO / "crates/reyin-editor-core/tests/fixtures/schema-5-editor-values.json"
editor_fixture = json.loads(EDITOR_FIXTURE.read_text())
label_validator = jsonschema.Draft202012Validator(
    json.loads((SCHEMAS / "label-document.schema.json").read_text())
)
for error in label_validator.iter_errors(editor_fixture):
    failures.append(f"{EDITOR_FIXTURE.name}: expected VALID, got: {error.message}")
if label_validator.is_valid(dict(editor_fixture, schemaVersion=4)):
    failures.append(f"{EDITOR_FIXTURE.name} at revision 4: expected INVALID, got valid")

# Validate actual Dart serializer output, including absent USB patterns. This
# gate runs after Dart dependencies/code generation, as in the dart-types job.
encoded = subprocess.run(
    ["dart", "run", "tool/emit_schema_samples.dart"],
    cwd=Path(__file__).resolve().parents[1],
    check=True, capture_output=True, text=True,
)
profiles = json.loads(encoded.stdout)
expected_patterns = [
    {},
    {"product": "(?i)label"},
    {"manufacturer": "^Example$"},
    {"product": "(?i)label", "manufacturer": "^Example$"},
]
if len(profiles) != len(expected_patterns):
    failures.append("Dart emitter did not return all four USB pattern cases")
for index, profile in enumerate(profiles):
    expect_valid("device-profile.schema.json", "device_profile.toml.json", profile)
    usb = profile["match"]["usb"][0]
    if not usb["weak"]:
        failures.append(f"serialized profile {index}: weak evidence lost")
    for key in ("product", "manufacturer"):
        expected = expected_patterns[index].get(key) if index < len(expected_patterns) else None
        if expected is None and key in usb:
            failures.append(f"serialized profile {index}: absent {key} was emitted")
        elif expected is not None and usb.get(key) != expected:
            failures.append(f"serialized profile {index}: {key} pattern was lost")

# Explicit-choice Bluetooth hints are optional string arrays. Their presence
# must not require an identity name rule, and malformed arrays stay invalid.
expect_valid_case(
    "device-profile.schema.json",
    "device_profile.toml.json",
    "explicit-choice Bluetooth name hint",
    lambda doc: doc.setdefault("match", {}).update(bt_name_hint=["(?i)^BlueTooth Printer$"]),
)
for value in [None, "name", [1]]:
    expect_invalid(
        "device-profile.schema.json",
        "device_profile.toml.json",
        f"malformed Bluetooth name hint: {value!r}",
        lambda doc, value=value: doc.setdefault("match", {}).update(bt_name_hint=value),
    )

if failures:
    print(f"{len(failures)} validation failure(s):", file=sys.stderr)
    for failure in failures:
        print(f"  {failure}", file=sys.stderr)
    sys.exit(1)
print(f"all {len(SAMPLE_CASES)} samples and {len(profiles)} Dart-encoded profiles valid, negative cases rejected")
