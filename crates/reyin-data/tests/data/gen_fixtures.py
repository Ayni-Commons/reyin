#!/usr/bin/env python3
"""Generate the synthetic CSV, TSV, JSON and NDJSON fixtures of reyin-data.

Run by hand from anywhere:  python3 -I crates/reyin-data/tests/data/gen_fixtures.py
Output is committed under tests/fixtures/ together with MANIFEST.toml (file,
format, sha256, expected result, generator). Everything is synthetic: no real
names, addresses, order numbers or barcodes (spec F1 section 10.1, decision 11).
The expected-parse sidecars (tests/fixtures/expected/<id>.json) are written by
the Rust golden test with REYIN_BLESS=1, never by this script.
"""
import hashlib
import os

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fixtures")
GEN = "tests/data/gen_fixtures.py"

HEAD = "sku,name,price,date"
ROWS = [
    "A-100,Ana Example,12.50,2026-01-05",
    "B-200,ACME Test,3.00,2026-01-06",
    "C-300,Cafe Example,0.99,2026-01-07",
]
BASIC = HEAD + "\n" + "\n".join(ROWS) + "\n"

files = {}   # relative path -> bytes
cases = []   # manifest cases


def put(path, data, generator=GEN):
    if isinstance(data, str):
        data = data.encode("utf-8")
    files[path] = (data, generator)


def case(cid, path, fmt, expect="ok", **options):
    cases.append(dict(id=cid, file=path, format=fmt, expect=expect, options=options))


# ---- CSV and TSV -----------------------------------------------------------
put("csv/basic-comma.csv", BASIC)
case("basic-comma", "csv/basic-comma.csv", "csv")
put("csv/basic-crlf.csv", BASIC.replace("\n", "\r\n"))
case("basic-crlf", "csv/basic-crlf.csv", "csv")
put("csv/mixed-terminators.csv", HEAD + "\r" + ROWS[0] + "\n" + ROWS[1] + "\r\n" + ROWS[2] + "\n")
case("mixed-terminators", "csv/mixed-terminators.csv", "csv")

cp = "sku;name;price;date\nA-100;Caf\xe9 A;12,50;2026-01-05\n".encode("latin-1")
put("csv/semicolon-decimal-comma-cp1252.csv", cp)
case("semicolon-decimal-comma-cp1252", "csv/semicolon-decimal-comma-cp1252.csv", "csv")

put("csv/utf8-bom.csv", b"\xef\xbb\xbf" + BASIC.encode("utf-8"))
case("utf8-bom", "csv/utf8-bom.csv", "csv")
put("csv/utf16le-bom.csv", b"\xff\xfe" + BASIC.encode("utf-16-le"))
case("utf16le-bom", "csv/utf16le-bom.csv", "csv")
put("csv/utf16be-bom.csv", b"\xfe\xff" + BASIC.encode("utf-16-be"))
case("utf16be-bom", "csv/utf16be-bom.csv", "csv")
put("csv/utf16le-nobom.csv", BASIC.encode("utf-16-le"))
case("utf16le-nobom", "csv/utf16le-nobom.csv", "csv")
case("utf16le-bom-utf8-override", "csv/utf16le-bom.csv", "csv", expect="E-ENC-BOM-MISMATCH", encoding="utf-8")

put("csv/bom-double.csv", b"\xef\xbb\xbf\xef\xbb\xbf" + BASIC.encode("utf-8"))
case("bom-double", "csv/bom-double.csv", "csv")
put("csv/bom-inside-field.csv", b"\xef\xbb\xbf" + (HEAD + "\nA-﻿100,Ana Example,12.50,2026-01-05\n").encode("utf-8"))
case("bom-inside-field", "csv/bom-inside-field.csv", "csv")

put("csv/sep-line.csv", "sep=;\n" + BASIC.replace(",", ";"))
case("sep-line", "csv/sep-line.csv", "csv")

put("csv/tsv-basic.tsv", BASIC.replace(",", "\t"))
case("tsv-basic", "csv/tsv-basic.tsv", "tsv")
put("csv/tsv-quoted-tab.tsv", "sku\tname\tprice\tdate\nA-100\t\"Ana\tExample\"\t12.50\t2026-01-05\n")
case("tsv-quoted-tab", "csv/tsv-quoted-tab.tsv", "tsv")
put("csv/pipe.csv", BASIC.replace(",", "|"))
case("pipe", "csv/pipe.csv", "csv")

put("csv/quoted-newlines.csv", HEAD + "\nA-100,\"Ana\r\n\"\"Example\"\"\",12.50,2026-01-05\nB-200,ACME Test,3.00,2026-01-06\n")
case("quoted-newlines", "csv/quoted-newlines.csv", "csv")

put("csv/unterminated.csv", HEAD + "\nA-100,\"Ana Example,12.50,2026-01-05\nB-200,ACME Test,3.00,2026-01-06\n")
case("unterminated", "csv/unterminated.csv", "csv", expect="E-CSV-UNTERMINATED")
put("csv/stray-quote.csv", HEAD + "\nA-100,Ana \"Example\",12.50,2026-01-05\n")
case("stray-quote", "csv/stray-quote.csv", "csv", expect="E-CSV-STRAY-QUOTE")

put("csv/ragged.csv", HEAD + "\nA-100,Ana Example,12.50,2026-01-05\nB-200,ACME Test,3.00\nC-300,Cafe Example,0.99,2026-01-07\nD-400,Dee Example,1.00,2026-01-08,extra\nE-500,Eve Example,2.00,2026-01-09\n")
case("ragged", "csv/ragged.csv", "csv")
case("ragged-pad", "csv/ragged.csv", "csv", ragged="pad")

put("csv/blank-rows.csv", HEAD + "\nA-100,Ana Example,12.50,2026-01-05\n\nB-200,ACME Test,3.00,2026-01-06\n,,,\nC-300,Cafe Example,0.99,2026-01-07\n\n")
case("blank-rows", "csv/blank-rows.csv", "csv")

put("csv/dup-headers.csv", "name,sku,name,name\nAna Example,A-100,x,y\n")
case("dup-headers", "csv/dup-headers.csv", "csv")
put("csv/empty-header.csv", "sku,name,,date\nA-100,Ana Example,12.50,2026-01-05\n")
case("empty-header", "csv/empty-header.csv", "csv")

put("csv/header-auto-yes.csv", BASIC)
case("header-auto-yes", "csv/header-auto-yes.csv", "csv", header="auto")
put("csv/header-auto-no.csv", "\n".join(ROWS) + "\n")
case("header-auto-no", "csv/header-auto-no.csv", "csv", header="auto")
case("header-auto-hint", "csv/header-auto-yes.csv", "csv", header="auto", header_hints=["SKU"])

put("csv/leading-zeros.csv", "sku,name,price,date\n00123,Ana Example,0123456789012,2026-01-05\n")
case("leading-zeros", "csv/leading-zeros.csv", "csv")
put("csv/formula-like.csv", "sku,name,price,date\n=1+1,+49 30 1234,-5,@x\n")
case("formula-like", "csv/formula-like.csv", "csv")
put("csv/controls.csv", "sku,name\nA-1,a\x01b\x1bc\n")
case("controls", "csv/controls.csv", "csv")
put("csv/bidi.csv", "sku,name\nA-1,a‮b⁦c\n")
case("bidi", "csv/bidi.csv", "csv")
put("csv/printer-chars.csv", "sku,name\nA-1,^FDhello^FS\nA-2,~JA\nA-3,\x1b\x1d!\n\nA-4,\"say \"\"hi\"\" \\\"\n")
case("printer-chars", "csv/printer-chars.csv", "csv")

put("csv/invalid-utf8.csv", b"sku,name\nA-1,Caf\xe9\n")
case("invalid-utf8", "csv/invalid-utf8.csv", "csv")
case("invalid-utf8-utf8-override", "csv/invalid-utf8.csv", "csv", expect="E-ENC-INVALID", encoding="utf-8")
put("csv/nul-byte.csv", b"sku,name\nA\x00B,x\n")
case("nul-byte", "csv/nul-byte.csv", "csv", expect="E-NUL")
put("csv/actually-zip.csv", b"PK\x03\x04\x14\x00\x00\x00\x08\x00synthetic-not-a-real-archive")
case("actually-zip", "csv/actually-zip.csv", "csv", expect="E-FORMAT-MISMATCH")

put("csv/single-column.csv", "sku\nA-100\nB-200\n")
case("single-column", "csv/single-column.csv", "csv")
put("csv/leading-blank-columns.csv", ",,sku,name\n,,A-100,Ana Example\n,x,B-200,ACME Test\n")
case("leading-blank-columns", "csv/leading-blank-columns.csv", "csv")

# ---- JSON and NDJSON -------------------------------------------------------
put("json/array-flat.json", '[{"sku":"A-100","name":"Ana Example","price":12.50,"date":"2026-01-05"},{"sku":"B-200","name":"ACME Test","price":3.00,"date":"2026-01-06"}]\n')
case("array-flat", "json/array-flat.json", "json")
put("json/records-wrapper.json", '{"records":[{"sku":"A-100","name":"Ana Example","price":12.50,"date":"2026-01-05"},{"sku":"B-200","name":"ACME Test","price":3.00,"date":"2026-01-06"}]}\n')
case("records-wrapper", "json/records-wrapper.json", "json")
put("json/union-keys.json", '[{"sku":"A-100","name":"Ana Example"},{"sku":"B-200","price":3.00},{"date":"2026-01-07","sku":"C-300"}]\n')
case("union-keys", "json/union-keys.json", "json")
put("json/nested.json", '[{"sku":"A-100","tags":["x"]},{"sku":"B-200","meta":{"a":1}},{"sku":"C-300"}]\n')
case("nested", "json/nested.json", "json")
put("json/top-level-scalar.json", '42\n')
case("top-level-scalar", "json/top-level-scalar.json", "json", expect="E-JSON-SHAPE")
put("json/array-of-arrays.json", '[["sku","name"],["A-100","Ana Example"]]\n')
case("array-of-arrays", "json/array-of-arrays.json", "json", expect="E-JSON-SHAPE")
put("json/duplicate-key.json", '[{"sku":"A-100","sku":"B-200"},{"sku":"C-300"}]\n')
case("duplicate-key", "json/duplicate-key.json", "json")
put("json/big-int.json", '[{"sku":"A-100","qty":9007199254740993,"price":1.10,"exp":1E+2,"neg":-0}]\n')
case("big-int", "json/big-int.json", "json")
put("json/null-bool.json", '[{"sku":"A-100","note":null,"gift":true,"rush":false,"qty":0}]\n')
case("null-bool", "json/null-bool.json", "json")
put("json/invalid-utf8.json", b'[{"sku":"A\xe9"}]\n')
case("invalid-utf8-json", "json/invalid-utf8.json", "json", expect="E-ENC-INVALID")
put("json/utf16.json", b"\xff\xfe" + '[{"a":1}]'.encode("utf-16-le"))
case("utf16-json", "json/utf16.json", "json", expect="E-ENC-UNSUPPORTED")
put("json/bom.json", b"\xef\xbb\xbf" + b'[{"sku":"A-100"}]\n')
case("bom-json", "json/bom.json", "json")

put("json/ndjson-basic.ndjson", '{"sku":"A-100","name":"Ana Example"}\n{"sku":"B-200","name":"ACME Test"}\n')
case("ndjson-basic", "json/ndjson-basic.ndjson", "ndjson")
put("json/ndjson-crlf.ndjson", '{"sku":"A-100","name":"Ana Example"}\r\n{"sku":"B-200","name":"ACME Test"}\r\n')
case("ndjson-crlf", "json/ndjson-crlf.ndjson", "ndjson")
put("json/ndjson-blank-lines.ndjson", '{"sku":"A-100"}\n\n   \n{"sku":"B-200"}\n')
case("ndjson-blank-lines", "json/ndjson-blank-lines.ndjson", "ndjson")
put("json/ndjson-bad-line.ndjson", '{"sku":"A-100"}\n{"sku":"B-200"}\n{"sku":\n{"sku":"D-400"}\n')
case("ndjson-bad-line", "json/ndjson-bad-line.ndjson", "ndjson")


def toml_str(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def main():
    out = ["# Generated by tests/data/gen_fixtures.py; do not edit by hand.",
           "# `expect` is `ok` or the stable code of the file-level error.", ""]
    for path in sorted(files):
        data, _ = files[path]
        full = os.path.join(ROOT, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "wb") as f:
            f.write(data)
    for c in cases:
        data, gen = files[c["file"]]
        out.append("[[case]]")
        out.append("id = " + toml_str(c["id"]))
        out.append("file = " + toml_str(c["file"]))
        out.append("format = " + toml_str(c["format"]))
        out.append("sha256 = " + toml_str(hashlib.sha256(data).hexdigest()))
        out.append("expect = " + toml_str(c["expect"]))
        out.append("generator = " + toml_str(gen))
        if c["options"]:
            out.append("[case.options]")
            for k, v in sorted(c["options"].items()):
                if isinstance(v, list):
                    out.append(k + " = [" + ", ".join(toml_str(x) for x in v) + "]")
                else:
                    out.append(k + " = " + toml_str(v))
        out.append("")
    with open(os.path.join(ROOT, "MANIFEST.toml"), "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(len(files), "files,", len(cases), "cases")


main()
