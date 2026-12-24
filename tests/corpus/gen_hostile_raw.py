"""Generates tests/corpus/hostile-raw.json (run: python3 tests/corpus/gen_hostile_raw.py).

The file is the shared corpus of the raw allow-list gate (spec DRV-10).
Review every change to it. Each entry is a raw payload with the verdict a driver's
`Driver::raw_filter` must give. Payloads are `text` (UTF-8) or `hex`; a payload may be
built as prefix + unit * count + suffix so the size-limit entries stay small in the file.
"""
import json
import os
import re

E = []


def add(i, lang, scope, expect, kind=None, text=None, hex=None, unit=None, unit_hex=None,
        count=0, suffix=None, suffix_hex=None, note=""):
    entry = {"id": i, "language": lang, "scope": scope, "expect": expect}
    if kind:
        entry["kind"] = kind
    if text is not None:
        entry["text"] = text
    if hex is not None:
        entry["hex"] = hex
    if unit is not None:
        entry["unit"] = unit
    if unit_hex is not None:
        entry["unit_hex"] = unit_hex
    if count:
        entry["count"] = count
    if suffix is not None:
        entry["suffix"] = suffix
    if suffix_hex is not None:
        entry["suffix_hex"] = suffix_hex
    entry["note"] = note
    E.append(entry)


def z(i, scope, expect, text, kind=None, note="", **kw):
    add(i, "zpl", scope, expect, kind, text=text, note=note, **kw)


def d(i, scope, expect, hex, kind=None, note="", **kw):
    add(i, "dymo", scope, expect, kind, hex=hex, note=note, **kw)


ACC, REF = "accept", "refuse"
NOT = "NotOnAllowList"

# ---------------------------------------------------------------- ZPL, accepted
z("zpl-ok-job-empty-format", "job", ACC, "^XA^XZ", note="the smallest format")
z("zpl-ok-job-label", "job", ACC, "^XA^FO10,10^A0N,30,30^FDHELLO^FS^XZ", note="text field")
z("zpl-ok-job-geometry-and-graphic", "job", ACC,
  "^XA^PW8^LL1^LH0,0^FO0,0^GFA,1,1,1,F0^FS^XZ", note="geometry commands a whole job may carry")
z("zpl-ok-job-two-formats-crlf", "job", ACC,
  "^XA^FO1,1^FDa^FS^XZ\r\n^XA^FO1,1^FDb^FS^XZ\r\n", note="CR LF between formats")
z("zpl-ok-element-text", "element", ACC, "^FO10,10^A0N,30,30^FDHELLO^FS", note="fragment")
z("zpl-ok-element-barcode", "element", ACC, "^BY2,3,60^FO10,10^BCN,60,Y,N,N^FD12345^FS")
z("zpl-ok-element-qr", "element", ACC, "^FO10,10^BQN,2,6^FDQA,https://example.com/a?b=c^FS")
z("zpl-ok-element-lowercase", "element", ACC, "^fo10,10^fdhello^fs", note="case folded")
z("zpl-ok-element-box-circle", "element", ACC, "^FO0,0^GB100,5,5^FS^FO0,10^GC50,3^FS")
z("zpl-ok-element-hex-escape", "element", ACC, "^FH\\^FO1,1^FDa\\5Eb^FS",
  note="a hex escape is field data, not a command")
z("zpl-ok-element-utf8", "element", ACC, "^CI28^FO1,1^FDcafé^FS", note="UTF-8 field text")
z("zpl-ok-element-comment", "element", ACC, "^FXnote^FO1,1^FDa^FS")
z("zpl-ok-element-empty", "element", ACC, "", note="an empty fragment prints nothing")
z("zpl-ok-element-graphic-hex", "element", ACC, "^FO0,0^GFA,2,2,1,F00F^FS")
z("zpl-ok-element-whitespace-around", "element", ACC, "  \r\n^FO1,1^FDa^FS\r\n")
z("zpl-ok-element-boundary-64k", "element", ACC, "", count=21845, unit="^FS",
  suffix="\n", note="exactly 65536 bytes")
z("zpl-ok-element-command-boundary", "element", ACC, "^FD" + "a" * 16381,
  note="one command of exactly 16384 bytes")
z("zpl-ok-job-256-prints", "job", ACC, "", unit="^XA^XZ", count=256, note="the print cap")

z("zpl-ok-element-text-block", "element", ACC, "^FO10,10^TB N,200,100^FDblock text^FS".replace("TB N", "TBN"),
  note="a text block is print content (settled in the security review of the raw payload allow-list)")
z("zpl-ok-element-charset-10-to-12", "element", ACC, "^CI10^FO1,1^FDa^FS^CI11^CI12",
  note="single-byte international variants")
z("zpl-ok-job-geometry-shift", "job", ACC, "^XA^LRN^PMN^LT0^LS0^LH0,0^FO1,1^FDa^FS^XZ",
  note="the shifts a whole raw job may carry; the driver resets them on every page")
z("zpl-geometry-shift-in-element", "element", REF, "^LT120", NOT, note="page geometry is the driver's inside a page")
z("zpl-geometry-ls-in-element", "element", REF, "^LS-9999", NOT)
z("zpl-denied-xd-in-format", "job", REF, "^XA^XDE:X.ZPL^XZ", NOT)
z("zpl-denied-clock-field", "element", REF, "^FC%,{,#^FO1,1^FDa^FS", NOT)
z("zpl-denied-serial-field", "element", REF, "^FO1,1^SN001,1,Y^FDa^FS", NOT)
z("zpl-denied-media-mode", "job", REF, "^XA^MMT^XZ", NOT)
z("zpl-denied-print-rate", "job", REF, "^XA^PR2^XZ", NOT)

# ---------------------------------------------------------------- ZPL, refused: tilde
z("zpl-tilde-status", "both", REF, "~HS", NOT)
z("zpl-tilde-cancel", "both", REF, "~JA", NOT)
z("zpl-tilde-download-graphic", "both", REF, "~DGR:X.GRF,8,1,FFFFFFFFFFFFFFFF", NOT)
z("zpl-tilde-in-field-data", "element", REF, "^FO1,1^FDa~HSb^FS", NOT,
  note="a printer may read a tilde in data as a command prefix")
z("zpl-tilde-in-field-data-job", "job", REF, "^XA^FO1,1^FDa~HSb^FS^XZ", NOT)
z("zpl-tilde-after-whitespace", "both", REF, "^FS \r\n ~JR", NOT)

# ---------------------------------------------------------------- ZPL, refused: families
DENIED = {
    "copies": "PQ PR PH PP",
    "download": "DF DG DY DS DT DU DB DN",
    "stored": "XF XG XB XS XD IL IM IS ID FN",
    "media": "MD MN MT MM MF MP MU",
    "config": "JU JZ JB JC JD JE JF JG JH JI JJ JL JM JS JT JW JA",
    "prefix": "CC CT CD CM CV CW CN",
    "settings": "SC SE SF SL SN SO SP SQ SR SS SX SZ",
    "host": "HT HV HW HY HZ HG HH HF HU",
    "network": "NC NI NP NS NT ND NN",
    "wireless": "WA WE WI WL WP WR WS",
    "other": "FC",
}
for family, names in DENIED.items():
    for name in names.split():
        z(f"zpl-denied-{family}-{name.lower()}", "both", REF, f"^{name}1", NOT)
z("zpl-denied-pq-in-format", "job", REF, "^XA^FO1,1^FDa^FS^PQ5,0,1,Y^XZ", NOT)
z("zpl-denied-df-in-format", "job", REF, "^XA^DFE:X.ZPL^FS^XZ", NOT)
z("zpl-case-lower-pq", "both", REF, "^pq5", NOT)
z("zpl-case-mixed-df", "both", REF, "^dFe:x.zpl", NOT)
z("zpl-whitespace-before-denied", "element", REF, "^FO1,1^FDa^FS\r\n\t^MD30", NOT)
z("zpl-whitespace-before-denied-job", "job", REF, "^XA^FO1,1^FDa^FS\r\n\t^MD30^XZ", NOT)
z("zpl-prefix-swap", "both", REF, "^CC!^FO1,1^FDa^FS!PQ5", NOT,
  note="^CC would change the command prefix under the tokenizer")
z("zpl-tilde-prefix-swap", "both", REF, "^CT!!HS", NOT)
z("zpl-stored-font", "element", REF, "^A@N,30,30,E:ARIAL.TTF", "BadParameter",
  note="names a stored font")
z("zpl-multibyte-charset", "element", REF, "^CI14", "BadParameter",
  note="a trail byte may equal the command prefix")
z("zpl-charset-remap", "element", REF, "^CI28,94,36", "BadParameter")

# ---------------------------------------------------------------- ZPL, refused: framing
z("zpl-frame-open", "job", REF, "^XA^FO1,1^FDa^FS", "UnbalancedFormat")
z("zpl-frame-close-only", "job", REF, "^XZ", "UnbalancedFormat")
z("zpl-frame-nested", "job", REF, "^XA^XA^XZ", "UnbalancedFormat")
z("zpl-frame-command-outside", "job", REF, "^XA^FDa^FS^XZ^FO1,1^FDb^FS", "UnbalancedFormat")
z("zpl-frame-text-outside", "job", REF, "^XA^XZ junk", "BadParameter")
z("zpl-frame-leading-text", "job", REF, "junk^XA^XZ", NOT)
z("zpl-frame-empty-job", "job", REF, "", "Truncated")
z("zpl-frame-xa-in-element", "element", REF, "^XA", "FormatDelimiterInFragment")
z("zpl-frame-xz-in-element", "element", REF, "^FO1,1^XZ", "FormatDelimiterInFragment")
z("zpl-frame-xa-xz-lowercase-in-element", "element", REF, "^xa^xz", "FormatDelimiterInFragment")
z("zpl-geometry-pw-in-element", "element", REF, "^PW100", NOT)
z("zpl-geometry-ll-in-element", "element", REF, "^LL100", NOT)
z("zpl-geometry-lh-in-element", "element", REF, "^LH0,0", NOT)

# ---------------------------------------------------------------- ZPL, refused: truncated
z("zpl-truncated-caret", "both", REF, "^", "Truncated")
z("zpl-truncated-one-letter", "both", REF, "^F", "Truncated")
z("zpl-truncated-trailing-caret", "element", REF, "^FO1,1^FDa^FS^", "Truncated")
z("zpl-truncated-after-format", "job", REF, "^XA^XZ^", "Truncated")

# ---------------------------------------------------------------- ZPL, refused: graphics
z("zpl-gfa-short-data", "element", REF, "^GFA,2,2,1,F0^FS", "BadLength")
z("zpl-gfa-long-data", "element", REF, "^GFA,1,1,1,F0F0^FS", "BadLength")
z("zpl-gfa-counts-disagree", "element", REF, "^GFA,1,2,1,F0F0^FS", "BadLength")
z("zpl-gfa-short-data-hides-command", "element", REF, "^GFA,4,4,2,F0^PQ99^FS", "BadLength",
  note="the printer would read the next bytes as data; refuse before the tokenizer resumes")
z("zpl-gfa-not-a-whole-row", "element", REF, "^GFA,3,3,2,F0F0F0^FS", "BadLength")
z("zpl-gfa-non-hex", "element", REF, "^GFA,1,1,1,GG^FS", "BadParameter")
z("zpl-gfa-z64", "element", REF, "^GFA,1,1,1,:Z64:eJw=:AAAA^FS", "BadLength")
z("zpl-gfa-binary-kind", "element", REF, "^GFB,1,1,1,F0^FS", NOT)
z("zpl-gfa-compressed-kind", "element", REF, "^GFC,1,1,1,F0^FS", NOT)
z("zpl-gfa-too-large", "element", REF, "^GFA,1048577,1048577,1,00^FS", "TooLarge")
z("zpl-gfa-zero-per-row", "element", REF, "^GFA,1,1,0,F0^FS", "BadLength")
z("zpl-gfa-no-data", "element", REF, "^GFA,1,1,1", "BadParameter")

# ---------------------------------------------------------------- ZPL, refused: bytes
z("zpl-ctrl-nul-in-data", "element", REF, "^FO1,1^FDa\u0000b^FS", "ControlByte")
z("zpl-ctrl-nul-in-data-job", "job", REF, "^XA^FO1,1^FDa\u0000b^FS^XZ", "ControlByte")
z("zpl-ctrl-esc-in-data", "both", REF, "^FDa\u001bb", "ControlByte")
z("zpl-ctrl-del", "both", REF, "^FDa\u007fb", "ControlByte")
z("zpl-ctrl-leading-nul", "both", REF, "\u0000^FO1,1", "ControlByte")

# ---------------------------------------------------------------- ZPL, refused: parameters and size
z("zpl-param-too-many", "element", REF, "^FO1,1,1,1", "BadParameter")
z("zpl-param-space", "element", REF, "^FO 1,1", "BadParameter")
z("zpl-param-too-long", "element", REF, "^FO123456789,1", "BadParameter")
z("zpl-param-on-no-param-command", "element", REF, "^FS5", "BadParameter")
z("zpl-param-on-frame", "job", REF, "^XA1^XZ", "BadParameter")
z("zpl-param-non-ascii", "element", REF, "^FO1,é", "BadParameter")
z("zpl-size-element-over-64k", "element", REF, "", "TooLarge", count=21846, unit="^FS")
z("zpl-size-command-over-16k", "element", REF, "^FD" + "a" * 16382, "TooLarge")
z("zpl-size-job-over-4m", "job", REF, "^XA", "TooLarge", count=1398102, unit="^FS")
z("zpl-size-257-prints", "job", REF, "", "TooManyPrints", unit="^XA^XZ", count=257)

# ---------------------------------------------------------------- Dymo, accepted
d("dymo-ok-reset", "job", ACC, "1b40")
d("dymo-ok-setup", "job", ACC, "1b40 1b4205 1b4402 1b4c0008 1b68 1b65 1b7131", note="driver's header")
d("dymo-ok-mode-and-density", "job", ACC, "1b69 1b63 1b64 1b67")
d("dymo-ok-syn-row-and-feed", "job", ACC, "1b4402 16aa55 1b45", note="one raster row, form feed")
d("dymo-ok-etb-row", "job", ACC, "1b4402 17 81", note="one run of two black bytes")
d("dymo-ok-etb-two-runs", "job", ACC, "1b4404 17 01 01")
d("dymo-ok-opaque-row-data", "job", ACC, "1b4403 16 1b41 1b", note="row data that looks like a command stays data")
d("dymo-ok-roll-select", "job", ACC, "1b7130 1b7132")
d("dymo-ok-element-empty", "element", ACC, "")
d("dymo-ok-256-feeds", "job", ACC, "", unit_hex="1b45", count=256)

# ---------------------------------------------------------------- Dymo, refused
d("dymo-status-request", "job", REF, "1b41", NOT, note="the reply would linger in the transport")
d("dymo-unknown-esc-s", "job", REF, "1b53", NOT)
d("dymo-unknown-esc-a-lower", "job", REF, "1b61", NOT)
d("dymo-unknown-esc-k", "job", REF, "1b4b", NOT)
d("dymo-unknown-esc-dash", "job", REF, "1b2d", NOT)
d("dymo-esc-truncated", "job", REF, "1b", "Truncated")
d("dymo-esc-d-truncated", "job", REF, "1b44", "Truncated")
d("dymo-esc-l-truncated", "job", REF, "1b4c00", "Truncated")
d("dymo-roll-out-of-range", "job", REF, "1b7133", "BadParameter")
d("dymo-width-zero", "job", REF, "1b4400", "BadParameter")
d("dymo-width-over-bound", "job", REF, "1b449d", "BadParameter")
d("dymo-length-zero", "job", REF, "1b4c0000", "BadParameter")
d("dymo-syn-without-width", "job", REF, "16aa", "BadParameter")
d("dymo-etb-without-width", "job", REF, "1781", "BadParameter")
d("dymo-short-syn-row", "job", REF, "1b4403 16aa55", "BadLength")
d("dymo-long-etb-run", "job", REF, "1b4402 17 05", "BadLength")
d("dymo-etb-runs-overshoot", "job", REF, "1b4403 17 01 01", "BadLength")
d("dymo-etb-truncated", "job", REF, "1b4404 17 01", "BadLength")
d("dymo-command-after-row", "job", REF, "1b4403 16414243 1b41", NOT)
d("dymo-bare-text", "job", REF, "41", NOT)
d("dymo-high-byte", "job", REF, "ff", NOT)
d("dymo-nul", "job", REF, "00", "ControlByte")
d("dymo-empty-job", "job", REF, "", "Truncated")
d("dymo-element-reset", "element", REF, "1b40", NOT, note="inside a page the stream is raster rows")
d("dymo-element-text", "element", REF, "4142", NOT)
d("dymo-element-row", "element", REF, "16aa", NOT)
d("dymo-257-feeds", "job", REF, "", "TooManyPrints", unit_hex="1b45", count=257)
d("dymo-size-over-4m", "job", REF, "1b40", "TooLarge", unit_hex="1b40", count=2097153)

# ================================================================ EPL, CPCL, TSPL, ESC/POS
def tx(lang):
    def f(i, scope, expect, text, kind=None, note="", **kw):
        add(f"{lang}-{i}", lang, scope, expect, kind, text=text, note=note, **kw)
    return f


def ep(i, scope, expect, hex, kind=None, note="", **kw):
    add(f"escpos-{i}", "escpos", scope, expect, kind, hex=hex, note=note, **kw)


def prefixes(f, stem, text, scope="both", kind="Truncated", note="cut inside the command"):
    """Every strict non-empty prefix of one line command that lacks its LF is Truncated."""
    for cut in range(1, len(text) - 1):
        f(f"{stem}-cut-{cut:02d}", scope, REF, text[:cut], kind, note=note)


BAD = "BadParameter"
LEN = "BadLength"
CTL = "ControlByte"
TRUNC = "Truncated"
UNB = "UnbalancedFormat"
BIG = "TooLarge"

# ---------------------------------------------------------------- EPL
e = tx("epl")
e("ok-text", "both", ACC, 'A10,10,0,3,1,1,N,"hello"\n')
e("ok-text-reverse-crlf", "both", ACC, 'A10,10,0,3,1,1,R,"hello"\r\n', note="CR LF is a terminator")
e("ok-barcode", "both", ACC, 'B10,10,0,1,2,4,40,B,"12345"\n')
e("ok-2d-code", "both", ACC, 'b10,10,Q,m2,s6,eM,iA,"data"\n')
e("ok-box-and-lines", "both", ACC, "X0,0,2,100,50\nLO0,60,100,2\nLE0,70,100,2\nLW0,80,100,2\nLS0,0,2,50,50\n")
e("ok-escaped-quote", "both", ACC, 'A1,1,0,3,1,1,N,"say \\"hi\\" \\\\ ok"\n')
e("ok-high-bytes-in-string", "both", ACC, 'A1,1,0,3,1,1,N,"café"\n', note="UTF-8 text in a string")
e("ok-graphic-with-line-feeds", "both", ACC, "GW0,0,1,2,", suffix_hex="ff0a0a", note="the data holds a line feed")
e("ok-graphic-data-looks-like-command", "both", ACC, 'GW0,0,3,1,FK"\n', note="data stays data")
e("ok-element-empty", "element", ACC, "")
e("ok-job-setup-and-print", "job", ACC,
  'N\nq203\nQ812,16\nZT\nOD\nR0,0\nA20,20,0,3,1,1,N,"hi"\nP1\n', note="the header the driver writes (S and D are not raw), plus P1")
e("ok-job-queue-forms", "job", ACC, 'Q16,0+8\nQ16,B8+0\nZB\nOCb\nP1,1\r\n')
e("ok-job-options-lines", "job", ACC, "O\nOD\nOC1\nOC255\nOCb\nOP\nODC12\nODCb\nODP\n", note="exactly the options line the driver writes")
e("ok-diagonal-line", "both", ACC, "LS0,0,2,50,50\n", note="the diagonal line (settled in the security review of the raw payload allow-list)")
for n, line in enumerate(["OEPL1", "OEPL2", "OZ", "OC0", "OC256", "OC1000", "OCx", "ODD", "OPC1", "OCbP", "OPD", "O1", "Od", "OC-1", "ODCbb"]):
    e(f"options-bad-{n:02d}", "job", REF, line + "\n", BAD, note="the O line takes only what the driver writes: OEPL1 switches the printer language")
for n, line in enumerate(["S2", "S0", "D8", "D15", "D", "S"]):
    e(f"denied-speed-darkness-{n}", "both", REF, line + "\n", NOT, note="the driver writes S and D from the print options")
e("denied-code-page-i", "both", REF, "I8,1,001\n", NOT)
e("denied-status-us", "both", REF, "uS\n", NOT)
add("epl-lead-byte-ends-line", "epl", "both", REF, CTL, hex="4c4f302c302c312c31ff0a",
    note="a byte of 0x80 or more ends the line: a lead byte could swallow the terminator")
add("epl-ok-graphic-widest", "epl", "both", ACC, text="GW0,0,1024,1,", unit="a", count=1024, suffix="\n",
    note="the widest graphic the driver emits")
add("epl-graphic-too-wide", "epl", "both", REF, BAD, text="GW0,0,1025,1,", unit="a", count=1025, suffix="\n")
add("epl-graphic-too-tall", "epl", "both", REF, BAD, text="GW0,0,1,8193,", unit="a", count=8193, suffix="\n")
e("ok-job-256-prints", "job", ACC, "", unit="P1\n", count=256, note="the print cap")
e("ok-element-boundary-64k", "element", ACC, "", unit="LO0,0,1,1\n", count=6550,
  suffix='A1,1,0,1,1,1,N,"' + "a" * (65536 - 65500 - 18) + '"\n', note="exactly 65536 bytes")
e("ok-job-boundary-4m", "job", ACC, "", unit="LO0,0,1,1\n", count=419430, suffix="N\nN\n", note="exactly 4 MiB")
e("ok-command-boundary", "element", ACC, 'A1,1,0,1,1,1,N,"' + "a" * 16367 + '"\n', note="one line of exactly 16384 bytes")
e("size-element-over-64k", "element", REF, "", BIG, unit="LO0,0,1,1\n", count=6554)
e("size-job-over-4m", "job", REF, "", BIG, unit="N\n", count=2097153)
e("size-command-over-16k", "element", REF, 'A1,1,0,1,1,1,N,"' + "a" * 16368 + '"\n', BIG)
e("size-257-prints", "job", REF, "", "TooManyPrints", unit="P1\n", count=257)
EPL_DENIED = {
    "form-store": ['FK"F"', 'FS"F"', 'FR"F"', "FE", 'FI"F"'],
    "graphic-store": ['GG0,0,"G"', 'GM"G",10', 'GK"G"', "GI"],
    "reset": ["^@", "^default", "^ee", "^F", "^Z"],
    "config": ["JF", "JB", "UN", "UQ", "uS", "oR", "Y", "V00,10,N,\"x\"", "W1", "C0,1", "ZS", "I8,1,001", "n", "a1,1,0,1,1,1,N,\"x\"", "k"],
}
for family, lines in EPL_DENIED.items():
    for n, line in enumerate(lines):
        e(f"denied-{family}-{n}", "both", REF, line + "\n", NOT)
for n, line in enumerate(["N", "q203", "Q100,16", "S2", "D8", "ZT", "ZB", "OD", "R0,0", "P1"]):
    e(f"element-refuses-setup-{n}", "element", REF, line + "\n", NOT, note="page setup is the driver's")
for n, line in enumerate(["P2", "P1,2", "P0", "P", "P1,1,1", "P01", "P65535", "P1,"]):
    e(f"print-count-{n}", "job", REF, line + "\n", BAD, note="a raw payload prints one label per P")
e("bare-cr-after-string", "both", REF, 'A1,1,0,3,1,1,N,"x"\rX0,0,1,1,1\n', BAD)
e("bare-cr-after-cr", "both", REF, "X0,0,1,1,1\r\r\n", CTL)
e("bare-cr-no-lf", "both", REF, "LO0,0,1,1\r", TRUNC)
e("cr-only-line", "job", REF, "N\r", TRUNC)
e("c0-in-string", "both", REF, 'A1,1,0,3,1,1,N,"a\u0000b"\n', CTL)
e("c0-in-token", "both", REF, "X0,0,1,1,1\u0000\n", CTL)
e("escape-first", "job", REF, "\u001bEPL2\n", CTL)
e("del-in-string", "both", REF, 'A1,1,0,3,1,1,N,"a\u007fb"\n', CTL)
e("empty-line", "both", REF, "\n", NOT)
e("empty-line-after-command", "both", REF, "X0,0,1,1,1\n\n", NOT)
e("missing-final-terminator", "both", REF, "X0,0,1,1,1", TRUNC)
e("empty-job", "job", REF, "", TRUNC)
e("graphic-short-data", "both", REF, "GW0,0,2,1,a\n", TRUNC, note="declared 2 bytes, 2 consumed, no terminator")
e("graphic-long-data", "both", REF, "GW0,0,1,1,ab\n", LEN)
e("graphic-overruns-payload", "both", REF, "GW0,0,9,9,abc\n", LEN)
e("graphic-then-command", "both", REF, 'GW0,0,1,1,a\nFK"x"\n', NOT, note="the byte after the data is a command position")
e("graphic-zero-width", "both", REF, "GW0,0,0,1,\n", BAD)
e("graphic-zero-rows", "both", REF, "GW0,0,1,0,\n", BAD)
e("graphic-huge", "both", REF, "GW0,0,65535,65535,x\n", BIG)
e("graphic-letter-in-count", "both", REF, "GW0,0,x,1,a\n", BAD)
e("graphic-no-data-no-comma", "both", REF, "GW0,0\n", BAD)
e("graphic-unterminated", "both", REF, "GW0,0,1,1,a", TRUNC)
e("bad-soft-font", "both", REF, 'A1,1,0,a,1,1,N,"x"\n', BAD, note="a letter names a stored font")
e("bad-polarity", "both", REF, 'A1,1,0,3,1,1,X,"x"\n', BAD)
e("bad-unquoted-data", "both", REF, "A1,1,0,3,1,1,N,x\n", BAD)
e("bad-text-after-quote", "both", REF, 'A1,1,0,3,1,1,N,"x"y\n', BAD)
e("bad-escape", "both", REF, 'A1,1,0,3,1,1,N,"a\\q"\n', BAD)
e("bad-trailing-comma", "both", REF, 'A1,1,0,3,1,1,N,"x",\n', BAD)
e("bad-too-many-params", "both", REF, "X0,0,1,1,1,1\n", BAD)
e("bad-too-few-params", "both", REF, "X0,0,1,1\n", BAD)
e("bad-unterminated-string", "both", REF, 'A1,1,0,3,1,1,N,"x\n', TRUNC)
e("bad-bare-command-with-params", "job", REF, "N1\n", BAD)
prefixes(e, "text", 'A10,10,0,3,1,1,N,"hi"\n')
prefixes(e, "box", "X0,0,2,100,50\n")

# ---------------------------------------------------------------- CPCL
c = tx("cpcl")
c("ok-text", "element", ACC, "TEXT 4 0 30 40 Hello World\r\n")
c("ok-text-rotated", "element", ACC, "T90 4 0 30 40 up\nVTEXT 4 0 30 40 down\nT180 4 0 1 1 x\nT270 4 0 1 1 y\n")
c("ok-barcode", "element", ACC, "BARCODE 128 1 1 50 150 10 123456\r\nBARCODE-TEXT 7 0 5\r\nBARCODE-TEXT OFF\r\n")
c("ok-qr", "element", ACC, "BARCODE QR 10 10 M 2 U 6\r\nMA,https://example.com/a?b=c\r\nENDQR\r\n")
c("ok-concat", "element", ACC, "CONCAT 10 10\nTEXT 4 0 0 0 a\nTEXT 4 0 0 30 b\nENDCONCAT\n")
c("ok-multiline", "element", ACC, "MULTILINE 24\nTEXT 4 0 0 0 a\nENDMULTILINE\n")
c("ok-boxes-lines", "element", ACC, "BOX 0 0 100 50 2\nLINE 0 60 100 60 1\nL 0 0 1 1 1\nIL 0 0 10 10 3\nINVERSE-LINE 0 0 10 10 3\n")
c("ok-align-and-style", "element", ACC, "CENTER\nCENTER 300\nLEFT\nRIGHT 400\nSETMAG 2 2\nSETBOLD 1\nSETSP 2\nCOUNTRY USA\nENCODING UTF-8\n")
c("ok-lowercase-names", "element", ACC, "text 4 0 30 40 hello\nbox 0 0 1 1 1\n", note="case folded")
c("ok-graphic-binary", "element", ACC, "CG 1 2 0 0 ", suffix_hex="ff0a0a", note="data holds a line feed")
c("ok-graphic-hex", "element", ACC, "EG 1 2 0 0 F00F\r\n")
c("ok-graphic-data-looks-like-command", "element", ACC, "CG 5 1 0 0 PRINT\r\n", note="data stays data")
c("ok-element-empty", "element", ACC, "")
for n, kind_word in enumerate("UPCA UPCA2 UPCA5 UPCE UPCE2 UPCE5 EAN13 EAN132 EAN135 EAN8 EAN82 EAN85 39 39C F39 F39C 93 CODABAR CODABAR16 I2OF5 I2OF5C I2OF58 128 UCCEAN128 MSI MSI10 MSI1010 MSI1110 POSTNET FIM".split()):
    c(f"ok-barcode-type-{n:02d}", "element", ACC, f"BARCODE {kind_word} 1 1 50 150 10 123456\n", note="the 1D symbologies are the allow-list")
for n, kind_word in enumerate(["MAXICODE", "PDF-417", "PDF417", "AZTEC", "DATAMATRIX", "RSS14", "CODE16K", "FOO", "128X", "qr2"]):
    c(f"denied-barcode-type-{n:02d}", "element", REF, f"BARCODE {kind_word} 1 1 50 150 10 123456\n", NOT,
      note="MAXICODE, PDF-417 and AZTEC open multi-line blocks that end at a keyword; only 1D names and QR are allowed")
c("denied-barcode-maxicode-hides-command", "element", REF,
  "B MAXICODE 1 1 1 1 1 X\r\nCG 53 1 0 0 \r\nENDMAXICODE\r\n! U1 setvar \"device.languages\" \"zpl\"\r\n\r\n", NOT,
  note="a hostile payload from the security review: the graphic data would be read as commands once the block closes")
c("denied-barcode-pdf417-job", "job", REF, "! 0 200 200 100 1\r\nB PDF-417 1 1 1 1 1 X\r\nPRINT\r\n", NOT)
c("denied-barcode-aztec-job", "job", REF, "! 0 200 200 100 1\r\nVB AZTEC 1 1 1 1 1 X\r\nPRINT\r\n", NOT)
c("denied-lowercase-cg", "element", REF, "cg 5 1 0 0 PRINT\r\n", NOT, note="length-framed commands only in the exact upper case the driver writes")
c("denied-mixedcase-cg", "element", REF, "Cg 5 1 0 0 PRINT\r\n", NOT)
c("denied-lowercase-eg", "element", REF, "eg 1 1 0 0 F0\r\n", NOT)
c("denied-lowercase-cg-hides-command", "element", REF,
  "cg 53 1 0 0 \r\n! U1 setvar \"device.languages\" \"zpl\"\r\n\r\n", NOT)
for n, line in enumerate(["COUNTRY CHINA", "COUNTRY JAPAN", "COUNTRY KOREA", "COUNTRY 936", "COUNTRY", "ENCODING GBK", "ENCODING BIG5", "ENCODING SJIS", "ENCODING"]):
    c(f"denied-multibyte-codepage-{n}", "element", REF, line + "\n", BAD if line in ("COUNTRY", "ENCODING") else NOT,
      note="a double-byte set could swallow the next command introducer")
for n, line in enumerate(["COUNTRY USA", "COUNTRY GERMANY", "COUNTRY latin9", "ENCODING ASCII", "ENCODING utf-8"]):
    c(f"ok-codepage-{n}", "element", ACC, line + "\n")
add("cpcl-lead-byte-ends-line", "cpcl", "element", REF, CTL, hex="544558542034203020302030206cff0d0a", note="a byte of 0x80 or more ends the line (lead-byte class)")
c("ok-job-session", "job", ACC, "! 0 203 203 210 1\r\nPAGE-WIDTH 400\r\nTEXT 4 0 30 40 Hi\r\nFORM\r\nPRINT\r\n")
c("ok-job-two-sessions", "job", ACC, "! 0 200 200 100 1\nPRINT\n! 10 300 300 200 1\nIN-MILLIMETERS\nTEXT 4 0 1 1 x\nPRINT\n")
c("ok-job-256-prints", "job", ACC, "", unit="! 0 200 200 1 1\nPRINT\n", count=256, note="the print cap")
c("ok-element-boundary-64k", "element", ACC, "", unit="L 0 0 1 1 1\n", count=5459,
  suffix="TEXT 4 0 0 0 " + "a" * (65536 - 5459 * 12 - 14) + "\n", note="exactly 65536 bytes")
c("ok-command-boundary", "element", ACC, "TEXT 4 0 0 0 " + "a" * (16384 - 13), note="a line of exactly 16384 bytes", suffix="\n")
c("size-element-over-64k", "element", REF, "", BIG, unit="L 0 0 1 1 1\n", count=5462)
c("size-job-over-4m", "job", REF, "", BIG, unit="FORM\n", count=1048577)
c("size-command-over-16k", "element", REF, "TEXT 4 0 0 0 " + "a" * 16372, BIG, suffix="\n")
c("size-257-prints", "job", REF, "", "TooManyPrints", unit="! 0 200 200 1 1\nPRINT\n", count=257)
c("denied-utilities", "both", REF, "! UTILITIES\r\n", NOT)
c("denied-setvar", "both", REF, '! U1 setvar "device.languages" "line_print"\r\n', NOT)
c("denied-getvar", "both", REF, '! U1 getvar "allcv"\r\n', NOT)
c("denied-do", "both", REF, '! U1 do "file.dir" "e"\r\n', NOT)
c("denied-file-download", "both", REF, "! DF X.TXT 4\r\nabcd\r\n", NOT)
for n, line in enumerate(["PCX 0 0", "GG 0 0 1 1", "VG 1 1 0 0 00", "TONE 50", "SPEED 3", "CONTRAST 1", "PREFEED 10",
                           "POSTFEED 10", "ON-FEED IGNORE", "GAP-SENSE", "BAR-SENSE", "JOURNAL", "UNITS IN-MM", "FOO 1",
                           "ENDBARCODE", "SETLP 5 0 24", "COUNTER 0 1", "LABEL", "REWIND", "WAIT 5", "BEEP 3"]):
    c(f"denied-command-{n:02d}", "both", REF, line + "\n", NOT)
for n, line in enumerate(["! 0 200 200 100 2", "! 0 200 200 100 0", "! 0 200 200 100", "! 0 200 200 100 1 1", "! 0 x 200 100 1"]):
    c(f"header-bad-{n}", "job", REF, line + "\nPRINT\n", BAD, note="header quantity must be 1")
c("header-in-element", "element", REF, "! 0 200 200 100 1\n", NOT)
for n, line in enumerate(["PRINT", "FORM", "PAGE-WIDTH 100", "IN-INCHES", "IN-DOTS"]):
    c(f"element-refuses-{n}", "element", REF, line + "\n", NOT, note="session commands are the driver's")
c("job-content-before-header", "job", REF, "TEXT 4 0 0 0 x\n", UNB)
c("job-header-without-print", "job", REF, "! 0 200 200 100 1\nTEXT 4 0 0 0 x\n", UNB)
c("job-two-headers", "job", REF, "! 0 200 200 100 1\n! 0 200 200 100 1\nPRINT\n", UNB)
c("job-print-without-header", "job", REF, "PRINT\n", UNB)
c("job-content-after-print", "job", REF, "! 0 200 200 100 1\nPRINT\nTEXT 4 0 0 0 x\n", UNB)
c("block-unclosed-concat", "element", REF, "CONCAT 1 1\nTEXT 4 0 0 0 a\n", UNB)
c("block-unclosed-qr", "element", REF, "BARCODE QR 1 1 M 2 U 6\nMA,a\n", UNB)
c("block-nested-concat", "element", REF, "CONCAT 1 1\nCONCAT 1 1\nENDCONCAT\n", NOT)
c("block-end-without-open", "element", REF, "ENDCONCAT\n", UNB)
c("block-wrong-end", "element", REF, "CONCAT 1 1\nENDMULTILINE\n", UNB)
c("block-box-in-concat", "element", REF, "CONCAT 1 1\nBOX 0 0 1 1 1\nENDCONCAT\n", NOT)
c("block-print-in-qr", "element", REF, "BARCODE QR 1 1 M 2 U 6\nPRINT\nENDQR\n", BAD, note="a QR data line is <letters>,<data>")
c("block-command-in-qr-job", "job", REF, "! 0 200 200 1 1\nBARCODE QR 1 1 M 2 U 6\nPRINT\nENDQR\nPRINT\n", BAD)
c("block-print-inside-concat", "job", REF, "! 0 200 200 1 1\nCONCAT 1 1\nPRINT\n", NOT)
c("block-graphic-in-qr", "element", REF, "BARCODE QR 1 1 M 2 U 6\nCG 1 1 0 0 a\nENDQR\n", NOT)
c("bare-cr", "both", REF, "TEXT 4 0 0 0 a\rTEXT 4 0 0 0 b\n", CTL)
c("bare-cr-no-lf", "both", REF, "FORM\r", TRUNC)
c("c0-in-text", "both", REF, "TEXT 4 0 0 0 a\u0000b\n", CTL)
c("tab-in-text", "both", REF, "TEXT 4 0 0 0 a\tb\n", CTL)
c("empty-line", "both", REF, "\n", NOT)
c("missing-final-terminator", "both", REF, "TEXT 4 0 0 0 a", TRUNC)
c("empty-job", "job", REF, "", TRUNC)
c("graphic-short-data", "both", REF, "CG 2 1 0 0 a\n", TRUNC)
c("graphic-long-data", "both", REF, "CG 2 1 0 0 abc\n", LEN)
c("graphic-overruns-payload", "both", REF, "CG 9 9 0 0 abc\n", LEN)
c("graphic-zero-width", "both", REF, "CG 0 1 0 0 \n", BAD)
c("graphic-huge", "both", REF, "CG 65535 65535 0 0 x\n", BIG)
c("graphic-hex-bad-digit", "both", REF, "EG 1 1 0 0 G0\n", BAD)
c("graphic-hex-short", "both", REF, "EG 1 2 0 0 F0\n", LEN)
c("graphic-then-command", "element", REF, "CG 1 1 0 0 a\nFOO\n", NOT)
c("graphic-job-before-header", "job", REF, "CG 1 1 0 0 a\n", UNB)
c("bad-number", "element", REF, "TEXT 4 0 0 a b\n", BAD)
c("bad-missing-text", "element", REF, "TEXT 4 0 0 0\n", BAD)
c("bad-box-params", "element", REF, "BOX 0 0 1 1\n", BAD)
c("bad-barcode-no-data", "element", REF, "BARCODE 128 1 1 50 150 10\n", BAD)
c("bad-extra-word", "element", REF, "SETMAG 1 2 3\n", BAD)
c("bad-print-word", "job", REF, "! 0 200 200 1 1\nPRINT 1\n", BAD)
prefixes(c, "text", "TEXT 4 0 30 40 Hello\r\n")
prefixes(c, "box", "BOX 0 0 100 50 2\n")

# ---------------------------------------------------------------- TSPL
_tspl = tx("tspl")


def _crlf(text):
    return None if text is None else re.sub(r"(?<!\r)\n", "\r\n", text)


def t(i, scope, expect, text, kind=None, note="", **kw):
    """TSPL lines end CR LF only (a bare LF is refused), so a line feed in a text that is
    not bitmap data is written as CR LF. Entries with bitmap data spell out their bytes."""
    if "BITMAP" not in text.upper():
        text = _crlf(text)
        kw = {k: (_crlf(v) if k in ("unit", "suffix") else v) for k, v in kw.items()}
    _tspl(i, scope, expect, text, kind, note=note, **kw)


t("ok-text", "both", ACC, 'TEXT 10,10,"3",0,1,1,"hello"\r\n')
t("ok-text-alignment", "both", ACC, 'TEXT 10,10,"3",0,1,1,2,"hello"\n')
t("ok-barcode", "both", ACC, 'BARCODE 10,60,"128",40,1,0,2,2,"123456"\r\n')
t("ok-qrcode", "both", ACC, 'QRCODE 10,10,H,4,A,0,M2,S7,"data"\r\n')
t("ok-2d-codes", "both", ACC, 'DMATRIX 10,10,100,100,"x"\nPDF417 10,10,200,100,0,"x"\nAZTEC 10,10,0,"x"\n')
t("ok-shapes", "both", ACC, "BAR 0,0,100,2\nBOX 0,0,100,50,2\nBOX 0,0,100,50,2,5\nELLIPSE 0,0,50,50,2\nCIRCLE 0,0,50,2\nREVERSE 0,0,10,10\nERASE 0,0,10,10\n")
t("ok-block", "both", ACC, 'BLOCK 10,10,200,100,"3",0,1,1,"hello"\r\n')
t("ok-codepage", "both", ACC, "CODEPAGE UTF-8\r\n")
t("ok-lowercase", "both", ACC, 'text 10,10,"3",0,1,1,"hello"\r\nbar 0,0,1,1\r\n', note="names are case folded")
t("bad-backslash-quote", "both", REF, 'TEXT 1,1,"1",0,1,1,"say \\"hi\\""\n', BAD, note="the manual's quote escape is not backslash-quote: a firmware could end the string there")
t("bad-backslash-quote-attack", "both", REF, 'TEXT 10,10,"3",0,1,1,"a\\",\\"b"\n', BAD)
t("ok-bitmap", "both", ACC, "BITMAP 0,0,1,2,0,", suffix_hex="7f0a0d0a", note="the data holds a line feed, then CR LF")
t("ok-bitmap-data-looks-like-command", "both", ACC, "BITMAP 0,0,4,1,1,KILL\r\n", note="data stays data")
t("ok-element-empty", "element", ACC, "")
t("ok-job-setup-and-print", "job", ACC, 'SIZE 100 mm,150 mm\r\nGAP 2 mm,0 mm\r\nDIRECTION 1,0\r\nREFERENCE 0,0\r\nSHIFT 0\r\nOFFSET 0 mm\r\nBLINE 2 mm,0 mm\r\nCLS\r\nTEXT 1,1,"1",0,1,1,"x"\r\nPRINT 1,1\r\n')
t("ok-job-feeds", "job", ACC, "CLS\nFEED 10\nFORMFEED\nHOME\nPRINT 1\n")
t("ok-job-256-prints", "job", ACC, "", unit="PRINT 1\n", count=256, note="the print cap")
# 64 KiB: 4900 lines of 13 bytes, then one TEXT line that fills the rest.
_rem = 65536 - 4900 * 13
t("ok-element-boundary-64k", "element", ACC, "", unit="BAR 0,0,1,1\n", count=4900,
  suffix='TEXT 1,1,"1",0,1,1,"' + "a" * (_rem - 20 - 1 - 2) + '"\n', note="exactly 65536 bytes")
# 4 MiB: 322638 lines of 13 bytes, then two CLS lines of 5 bytes.
t("ok-job-boundary-4m", "job", ACC, "", unit="BAR 0,0,1,1\n", count=322638, suffix="CLS\nCLS\n", note="exactly 4 MiB")
t("ok-command-boundary", "element", ACC, 'TEXT 1,1,"1",0,1,1,"' + "a" * (16384 - 21) + '"\n', note="a line of exactly 16384 bytes before its CR LF")
t("size-element-over-64k", "element", REF, "", BIG, unit="BAR 0,0,1,1\n", count=5043)
t("size-job-over-4m", "job", REF, "", BIG, unit="CLS\n", count=838861)
t("size-command-over-16k", "element", REF, 'TEXT 1,1,"1",0,1,1,"' + "a" * (16384 - 20) + '"\n', BIG)
t("size-257-prints", "job", REF, "", "TooManyPrints", unit="PRINT 1\n", count=257)
for n, line in enumerate(['DOWNLOAD F,"A.BAS",10,0123456789', 'DOWNLOAD "A.BAS",10', "FILES", 'KILL "A.BAS"', 'MOVE', 'RUN "A.BAS"',
                           "EOP", 'PUTBMP 0,0,"A.BMP"', 'PUTPCX 0,0,"A.PCX"', "SET TEAR ON", "SET CUTTER ON", "SPEED 4", "DENSITY 8",
                           "SELFTEST", "INITIALPRINTER", "OUT \"X\"", "NET", "WLAN", "CUT", "BACKFEED 10", "LIMITFEED 10", "BACKUP 10",
                           "SOUND 5,100", "BEEP", "DOWNLOAD", "CALIBRATE", "FOO"]):
    t(f"denied-{n:02d}", "both", REF, line + "\r\n", NOT)
for n, line in enumerate(["SIZE 4,2", "GAP 2 mm,0 mm", "BLINE 2 mm,0 mm", "OFFSET 0 mm", "DIRECTION 1", "REFERENCE 0,0", "SHIFT 0", "CLS",
                           "FEED 5", "FORMFEED", "HOME", "PRINT 1"]):
    t(f"element-refuses-setup-{n:02d}", "element", REF, line + "\r\n", NOT, note="page setup is the driver's")
for n, line in enumerate(["PRINT 2", "PRINT 1,2", "PRINT 0", "PRINT", "PRINT 1,1,1", "PRINT 01", "PRINT 65535,1", "PRINT 1,"]):
    t(f"print-count-{n}", "job", REF, line + "\r\n", BAD, note="a raw payload prints one label per PRINT")
t("bare-cr", "both", REF, "BAR 1,1,1,1\rBAR 1,1,1,1\n", CTL)
t("bare-cr-no-lf", "both", REF, "CLS\r", TRUNC)
t("c0-in-string", "both", REF, 'TEXT 1,1,"1",0,1,1,"a\u0000b"\n', CTL)
t("c0-in-name", "job", REF, "CLS\u0000\n", CTL)
t("del-in-string", "both", REF, 'TEXT 1,1,"1",0,1,1,"a\u007fb"\n', CTL)
t("empty-line", "both", REF, "\n", NOT)
t("leading-space", "both", REF, " BAR 1,1,1,1\n", NOT)
t("missing-final-terminator", "both", REF, "BAR 1,1,1,1", TRUNC)
t("empty-job", "job", REF, "", TRUNC)
t("unterminated-string", "both", REF, 'TEXT 1,1,"1",0,1,1,"a\n', TRUNC)
t("bad-escape", "both", REF, 'TEXT 1,1,"1",0,1,1,"a\\b"\n', BAD)
t("bad-double-backslash", "both", REF, 'TEXT 1,1,"1",0,1,1,"a\\\\"\n', BAD, note="only a backslash-quote is an escape")
t("bad-text-after-quote", "both", REF, 'TEXT 1,1,"1",0,1,1,"a"b\n', BAD)
t("bad-trailing-comma", "both", REF, "BAR 1,1,1,1,\n", BAD)
t("bad-too-many-params", "both", REF, "BAR 1,1,1,1,1\n", BAD)
t("bad-too-few-params", "both", REF, "BAR 1,1\n", BAD)
t("bad-quoted-number", "both", REF, 'BAR "1",1,1,1\n', BAD)
t("bad-no-comma-space", "both", REF, "BAR 1;1,1,1\n", BAD)
t("bitmap-short-data", "both", REF, "BITMAP 0,0,2,1,0,a\n", TRUNC)
t("bitmap-long-data", "both", REF, "BITMAP 0,0,2,1,0,abc\n", LEN)
t("bitmap-overruns-payload", "both", REF, "BITMAP 0,0,9,9,0,abc\n", LEN)
t("bitmap-bad-mode", "both", REF, "BITMAP 0,0,1,1,3,a\n", BAD)
t("bitmap-zero-width", "both", REF, "BITMAP 0,0,0,1,0,\n", BAD)
t("bitmap-huge", "both", REF, "BITMAP 0,0,65535,65535,0,x\n", BIG)
t("bitmap-then-command", "both", REF, "BITMAP 0,0,1,1,0,a\r\nKILL\r\n", NOT)
t("bitmap-lowercase", "both", REF, "bitmap 0,0,1,1,0,a\r\n", NOT, note="length-framed commands only in the exact upper case the driver writes")
t("bitmap-mixedcase", "both", REF, "Bitmap 0,0,1,1,0,a\r\n", NOT)
t("bitmap-lowercase-hides-command", "element", REF, 'bitmap 0,0,30,1,0,<\r\nKILL "*"\r\nSET COUNTER @1 1\r\n>\r\n', NOT,
  note="a hostile payload from the security review")
t("bitmap-bare-lf-terminator", "both", REF, "BITMAP 0,0,1,1,0,a\nKILL\r\n", LEN, note="the data must end with CR LF")
_tspl("bare-lf-line", "both", REF, "BAR 1,1,1,1\n", CTL, note="a firmware that ends lines at CR LF only would join the next lines")
_tspl("bare-lf-before-bitmap", "both", REF, "CLS\nBITMAP 0,0,1,1,0,a\r\n", CTL)
_tspl("bare-lf-after-bitmap", "both", REF, "BITMAP 0,0,1,1,0,a\r\nCLS\n", CTL)
t("ok-feed-bound", "job", ACC, "FEED 1000\n")
t("feed-over-bound", "job", REF, "FEED 1001\n", BAD)
t("feed-huge", "job", REF, "FEED 99999\n", BAD)
t("stored-font-file", "both", REF, 'TEXT 10,10,"ARIAL.TTF",0,1,1,"a"\n', BAD, note="a stored font file is not print content")
t("stored-font-block", "both", REF, 'BLOCK 10,10,200,100,"ROMAN.TTF",0,1,1,"a"\n', BAD)
t("font-out-of-range", "both", REF, 'TEXT 10,10,"9",0,1,1,"a"\n', BAD)
t("font-unquoted", "both", REF, 'TEXT 10,10,3,0,1,1,"a"\n', BAD)
t("ok-font-8", "both", ACC, 'TEXT 10,10,"8",0,1,1,"a"\n')
for n, page in enumerate(["936", "950", "949", "932", "BIG5", "GBK"]):
    t(f"codepage-multibyte-{n}", "both", REF, f"CODEPAGE {page}\n", BAD, note="a double-byte page could swallow the next command introducer")
for n, page in enumerate(["437", "850", "1252", "UTF-8"]):
    t(f"ok-codepage-single-byte-{n}", "both", ACC, f"CODEPAGE {page}\n")
add("tspl-lead-byte-ends-line", "tspl", "both", REF, CTL, hex="42415220312c312c312cff0d0a", note="a byte of 0x80 or more ends the line (lead-byte class)")
for n, line in enumerate(["DENSITY 8", "SPEED 4", "LIMITFEED 10", "CUT", "BACKFEED 10"]):
    t(f"settings-refused-{n}", "job", REF, line + "\n", NOT)
t("bitmap-unterminated", "both", REF, "BITMAP 0,0,1,1,0,a", TRUNC)
t("bitmap-letter-in-count", "both", REF, "BITMAP 0,0,x,1,0,a\n", BAD)
prefixes(t, "text", 'TEXT 10,10,"3",0,1,1,"hi"\r\n')
prefixes(t, "bar", "BAR 0,0,100,2\n")

add("tspl-ok-bitmap-widest", "tspl", "both", ACC, text="BITMAP 0,0,1024,1,0,", unit="a", count=1024, suffix="\r\n",
    note="the widest bitmap the driver emits")
add("tspl-bitmap-too-wide", "tspl", "both", REF, BAD, text="BITMAP 0,0,1025,1,0,", unit="a", count=1025, suffix="\r\n")
add("tspl-bitmap-too-tall", "tspl", "both", REF, BAD, text="BITMAP 0,0,1,8193,0,", unit="a", count=8193, suffix="\r\n")
add("cpcl-ok-graphic-widest", "cpcl", "element", ACC, text="CG 1024 1 0 0 ", unit="a", count=1024, suffix="\r\n")
add("cpcl-graphic-too-wide", "cpcl", "element", REF, BAD, text="CG 1025 1 0 0 ", unit="a", count=1025, suffix="\r\n")
add("cpcl-graphic-too-tall", "cpcl", "element", REF, BAD, text="CG 1 8193 0 0 ", unit="a", count=8193, suffix="\r\n")
add("cpcl-hexgraphic-too-wide", "cpcl", "element", REF, BAD, text="EG 1025 1 0 0 ", unit="0", count=2050, suffix="\r\n")
add("cpcl-hexgraphic-too-tall", "cpcl", "element", REF, BAD, text="EG 1 8193 0 0 ", unit="0", count=16386, suffix="\r\n")

# ---------------------------------------------------------------- ESC/POS
ep("ok-reset-and-text", "job", ACC, "1b40 48656c6c6f 0d0a", note="ESC @, text, CR LF")
ep("ok-styles", "both", ACC, "1b2108 1b4501 1b4700 1b2d01 1b6101 1b6402 1b4a00 1b32 1b3310 1b4d00 1b5200 1b7400 1b7b00 1b5600 1b2002")
ep("ok-positions", "both", ACC, "1b24 0100 1b5c 0100 1b4405 0a 00 09", note="positions, tab stops, HT")
ep("ok-gs-settings", "both", ACC, "1d2111 1d4201 1d4802 1d6600 1d6840 1d7702 1d4c0000 1d570001")
ep("ok-gs-ff", "job", ACC, "1d0c", note="feed to the next label: whole jobs only")
ep("ok-cuts", "job", ACC, "1d5600 1d5601 1d5630 1d5631 1d564100 1d56420a")
ep("ok-barcode-nul-form", "both", ACC, "1d6b04 31323334 00")
ep("ok-barcode-length-form", "both", ACC, "1d6b49 04 7b423132")
ep("ok-qr", "both", ACC, "1d286b0400314131 00 1d286b0300314306 1d286b0300314530 1d286b0700315030 41424344 1d286b0300315130".replace(" ", ""), note="model, size, ECC, store, print")
ep("ok-pdf417", "both", ACC, "1d286b0300304103 1d286b0400304530 31 1d286b0400305030 41 1d286b0300305130".replace(" ", ""))
ep("ok-raster", "both", ACC, "1d763000 0100 0200 80 80")
ep("ok-raster-data-looks-like-commands", "both", ACC, "1d763000 0100 0200 1b 1d", note="data stays data")
ep("ok-raster-then-text", "both", ACC, "1d763000 0100 0100 80 41")
ep("ok-raster-modes", "both", ACC, "1d763003 0100 0100 ff 1d763030 0100 0100 ff 1d763033 0100 0100 ff")
ep("ok-high-bytes", "both", ACC, "c3a9 ff 7f", note="text bytes 0x20..0xFF, none before a control byte or at the end")
ep("ok-driver-sequence", "job", ACC, "1b40 1d763000 0100 0100 80 1b4a00 1d5600", note="the driver's own bytes")
ep("ok-element-empty", "element", ACC, "")
ep("ok-256-cuts", "job", ACC, "", unit_hex="1d5600", count=256)
ep("ok-element-boundary-64k", "element", ACC, "", unit_hex="0a", count=65536)
ep("ok-job-boundary-4m", "job", ACC, "", unit_hex="0a", count=4194304)
ep("size-element-over-64k", "element", REF, "", BIG, unit_hex="0a", count=65537)
ep("size-job-over-4m", "job", REF, "", BIG, unit_hex="0a", count=4194305)
ep("lead-byte-before-introducer-attack", "both", REF, "fe1d76300005000100 1014010005", CTL,
   note="a hostile payload from the security review: FE 1D read as one double-byte character hides GS v 0")
ep("lead-byte-at-end", "both", REF, "41ad", CTL)
ep("lead-byte-before-lf", "both", REF, "e4b8ad0a", CTL, note="a UTF-8 character leaves AD as a lead byte")
ep("lead-byte-before-esc", "both", REF, "41ad1b40", CTL)
ep("lead-byte-before-cr", "both", REF, "ad0d", CTL)
ep("lead-byte-qr-data-end", "both", REF, "1d286b0400315030ad 1d286b0300315130".replace(" ", ""), CTL)
ep("ok-lead-byte-before-text", "both", ACC, "c3a941")
ep("element-refuses-reset", "element", REF, "1b40", NOT, note="a reset mid-page undoes the driver's page setup")
ep("element-refuses-cut", "element", REF, "1d5600", NOT)
ep("element-refuses-cut-feed", "element", REF, "1d564100", NOT)
ep("element-refuses-label-feed", "element", REF, "1d0c", NOT)
ep("feeds-20000-lines-255", "element", REF, "", "TooManyPrints", unit_hex="1b64ff", count=20000, note="20,000 feeds of 255 lines in one element")
ep("ok-feeds-256", "element", ACC, "", unit_hex="1b640a", count=256)
ep("feeds-257", "element", REF, "", "TooManyPrints", unit_hex="1b640a", count=257)
ep("ok-feeds-total-4080", "element", ACC, "", unit_hex="1b64ff", count=16)
ep("feeds-total-over-4096", "element", REF, "", "TooManyPrints", unit_hex="1b64ff", count=17)
ep("ok-resets-256", "job", ACC, "", unit_hex="1b40", count=256)
ep("resets-257", "job", REF, "", "TooManyPrints", unit_hex="1b40", count=257)
ep("ok-raster-widest", "both", ACC, "1d763000 0004 0100", unit_hex="00", count=1024)
ep("raster-too-wide", "both", REF, "1d763000 0104 0100", BAD, unit_hex="00", count=1025)
ep("raster-too-tall", "both", REF, "1d763000 0100 0120", BAD, unit_hex="00", count=8193)
ep("size-257-cuts", "job", REF, "", "TooManyPrints", unit_hex="1d5600", count=257)
ESC_DENIED = {
    "cash-drawer-esc-p": "1b70 00 19 fa",
    "cash-drawer-dle-dc4": "1014 01 00 01",
    "realtime-status-dle-eot": "1004 01",
    "dle-enq": "1005 01",
    "esc-eq": "1b3d 01",
    "ram-define-esc-amp": "1b26 03 20 20",
    "ram-select-esc-percent": "1b25 01",
    "bit-image-gs-star": "1d2a 01 01 ff",
    "bit-image-esc-star": "1b2a 00 01 00 ff",
    "page-mode-esc-l": "1b4c",
    "esc-paren": "1b28 41 02 00 00 00",
    "gs-paren-e-settings": "1d2845 0300 01 02 03",
    "gs-paren-c": "1d2843 0200 00 01",
    "gs-paren-a": "1d2841 0200 00 01",
    "gs-paren-l-graphics": "1d284c 0b00 30 70 20 01 01 31 08 00 08 00 ff",
    "gs-paren-m": "1d284d 0200 00 01",
    "gs-paren-k-transmit": "1d286b 0300 31 52 30",
    "gs-paren-k-other-cn": "1d286b 0300 32 41 30",
    "gs-paren-k-other-fn": "1d286b 0300 31 5a 30",
    "gs-paren-other": "1d2858 0100 00",
    "nv-fs-g-write": "1c67 31 00 00 00 00 01 00 41",
    "nv-fs-g-read": "1c67 32 00 00 00 00 01 00",
    "nv-fs-q": "1c71 01 01 00 01 00 ff",
    "kanji-fs-amp": "1c26",
    "fs-c": "1c43 01",
    "macro-gs-caret": "1d5e 01 01 00",
    "macro-gs-colon": "1d3a",
    "macro-gs-plus": "1d2b",
    "status-gs-r": "1d72 01",
    "status-gs-a": "1d61 ff",
    "status-esc-u": "1b75 00",
    "status-esc-v": "1b76",
    "status-gs-i": "1d49 01",
    "status-gs-lower-g": "1d67 30",
    "phomemo-media": "1f11 0a",
    "phomemo-feed": "1ff0 05 00",
    "phomemo-density": "1b4e 04 08",
    "esc-c": "1b63 35 01",
    "esc-question": "1b3f 41",
    "esc-unknown-ff": "1bff",
    "gs-unknown": "1d00",
    "gs-v-one": "1d7631 00 01 00 01 00 00",
    "gs-lower-q": "1d7130 00 00 00 00",
}
for k, v in ESC_DENIED.items():
    ep(f"denied-{k}", "both", REF, v, NOT)
ep("control-nul", "both", REF, "00", CTL)
ep("control-bel", "both", REF, "07", CTL)
ep("control-ff", "both", REF, "0c", CTL)
ep("control-vt", "both", REF, "0b", CTL)
ep("control-can", "both", REF, "18", CTL)
ep("control-esc-text-nul", "both", REF, "1b6100 41 00", CTL)
ep("empty-job", "job", REF, "", TRUNC)
ep("esc-alone", "both", REF, "1b", TRUNC)
ep("gs-alone", "both", REF, "1d", TRUNC)
ep("gs-v-bad-mode", "job", REF, "1d5602", BAD)
ep("gs-v-65-needs-n", "job", REF, "1d5641", TRUNC)
ep("raster-short-data", "both", REF, "1d763000 0100 0200 80", LEN)
ep("raster-overruns-payload", "both", REF, "1d763000 ffff 0100 00", LEN)
ep("raster-zero-width", "both", REF, "1d763000 0000 0100", BAD)
ep("raster-zero-height", "both", REF, "1d763000 0100 0000", BAD)
ep("raster-huge", "both", REF, "1d763000 ffff ffff", BIG)
ep("raster-bad-mode", "both", REF, "1d763009 0100 0100 ff", BAD)
ep("barcode-bad-m", "both", REF, "1d6b07 4100", BAD)
ep("barcode-control-data", "both", REF, "1d6b04 41 0a 00", BAD)
ep("barcode-esc-data", "both", REF, "1d6b04 1b 40 00", BAD, note="data may not hold an introducer")
ep("barcode-no-nul", "both", REF, "1d6b04 4141", TRUNC)
ep("barcode-empty", "both", REF, "1d6b04 00", LEN)
ep("barcode-zero-length", "both", REF, "1d6b41 00", LEN)
ep("barcode-length-over-payload", "both", REF, "1d6b41 05 4142", TRUNC)
ep("barcode-length-control-data", "both", REF, "1d6b41 02 41 0a", BAD)
ep("qr-length-mismatch", "both", REF, "1d286b 0500 31 50 30 41", LEN)
ep("qr-data-control", "both", REF, "1d286b 0400 31 50 30 1b", CTL)
ep("qr-data-gs", "both", REF, "1d286b 0500 31 50 30 41 1d", CTL)
ep("qr-length-too-small", "both", REF, "1d286b 0100 31", BAD)
ep("qr-length-huge", "both", REF, "1d286b ffff 31 50 30", BIG)
ep("qr-fixed-length-lie", "both", REF, "1d286b 0400 31 43 30 31", LEN)
ep("tab-stops-descending", "both", REF, "1b44 05 03 00", BAD)
ep("tab-stops-no-nul", "both", REF, "1b44 05", TRUNC)
ep("tab-stops-too-many", "both", REF, "1b44" + "".join(f" {n:02x}" for n in range(1, 34)) + " 00", BAD)
for stem, hexs, header in [("esc-bang", "1b21 08", 2), ("esc-dollar", "1b24 0100", 2), ("gs-cut", "1d5641 00", 3), ("gs-size", "1d21 11", 2),
                           ("barcode", "1d6b04 31323334 00", 3)]:
    raw = hexs.replace(" ", "")
    for cut in range(1, len(raw) // 2):
        ep(f"cut-{stem}-{cut}", "job" if stem == "gs-cut" else "both", REF, raw[: cut * 2], TRUNC, note="cut inside the command")
raw = "1d286b0400315030 41".replace(" ", "")
for cut in range(1, len(raw) // 2):
    ep(f"cut-qr-{cut}", "both", REF, raw[: cut * 2], TRUNC if cut < 5 else LEN, note="cut inside the declared length")
raw = "1d763000 0100 0100 80".replace(" ", "")
for cut in range(1, len(raw) // 2):
    ep(f"cut-raster-{cut}", "both", REF, raw[: cut * 2], TRUNC if cut < 8 else LEN, note="cut inside the declared length")

# Every id is unique, so a failing entry names itself.
ids = [e["id"] for e in E]
assert len(ids) == len(set(ids)), "duplicate corpus id"
out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "hostile-raw.json")
with open(out, "w", encoding="utf-8") as f:
    json.dump({"version": 1, "entries": E}, f, indent=1, ensure_ascii=True)
    f.write("\n")
print(len(E), "entries")
