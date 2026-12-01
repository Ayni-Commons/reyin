#!/usr/bin/env python3
"""Generate the test fixture corpus in tests/fixtures.

Run from the repository root:  python3 -I scripts/gen-fixtures.py
Requires Pillow, and cups-filters (imagetoraster, rastertopwg) for PWG/URF samples.
Outputs are committed; re-run only when adding fixtures, and review the diff.
"""
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile

from PIL import Image, ImageDraw, ImageFont

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FIX = os.path.join(ROOT, "tests", "fixtures")
RASTERS = os.path.join(FIX, "rasters")
INPUTS = os.path.join(FIX, "inputs")
FILTERS = "/usr/lib/cups/filter"
PPD = os.path.join(FIX, "tools", "reyin-test.ppd")


def pack(img):
    """Pack a mode-'1' or 'L' image to 1-bit MSB-first rows, 1 = black (dark < 128)."""
    w, h = img.size
    px = img.convert("L").load()
    stride = (w + 7) // 8
    out = bytearray(stride * h)
    for y in range(h):
        for x in range(w):
            if px[x, y] < 128:
                out[y * stride + x // 8] |= 0x80 >> (x % 8)
    return bytes(out), stride


def sha(data):
    return hashlib.sha256(data).hexdigest()


def raster_set():
    r = {}
    # Checkerboard of 8x8-dot squares, 384 wide (58 mm head at 203 dpi).
    im = Image.new("L", (384, 128), 255)
    d = ImageDraw.Draw(im)
    for y in range(0, 128, 8):
        for x in range(0, 384, 8):
            if (x // 8 + y // 8) % 2 == 0:
                d.rectangle([x, y, x + 7, y + 7], fill=0)
    r["checkerboard_384x128"] = im
    # 1-px lines: verticals every 16 dots, horizontals every 16 rows, plus the outer frame.
    im = Image.new("L", (384, 200), 255)
    d = ImageDraw.Draw(im)
    for x in range(0, 384, 16):
        d.line([x, 0, x, 199], fill=0)
    for y in range(0, 200, 16):
        d.line([0, y, 383, y], fill=0)
    d.rectangle([0, 0, 383, 199], outline=0)
    r["lines_1px_384x200"] = im
    # Text with the built-in bitmap font (no external font files).
    im = Image.new("L", (384, 96), 255)
    d = ImageDraw.Draw(im)
    # Pillow's built-in bitmap font (not FreeType), so glyphs do not depend on the FreeType version.
    font = ImageFont.load_default_imagefont()
    d.text((8, 8), "REYIN 0123456789", fill=0, font=font)
    d.text((8, 40), "Thermal label test ABCxyz", fill=0, font=font)
    r["text_384x96"] = im
    r["full_black_384x64"] = Image.new("L", (384, 64), 0)
    r["empty_384x64"] = Image.new("L", (384, 64), 255)
    # 4x6 in at 300 dpi: frame, shapes and a barcode-like bar pattern.
    im = Image.new("L", (1200, 1800), 255)
    d = ImageDraw.Draw(im)
    d.rectangle([20, 20, 1179, 1779], outline=0, width=6)
    d.ellipse([200, 200, 1000, 1000], outline=0, width=10)
    for i, x in enumerate(range(100, 1100, 12)):
        if i % 3 != 2:
            d.rectangle([x, 1200, x + 5 + (i % 2) * 4, 1600], fill=0)
    r["label_4x6_300dpi_1200x1800"] = im
    # Brother QL 62 mm width at 300 dpi.
    im = Image.new("L", (696, 240), 255)
    d = ImageDraw.Draw(im)
    d.rectangle([0, 0, 695, 239], outline=0, width=2)
    d.line([0, 0, 695, 239], fill=0, width=3)
    r["ql_696x240"] = im
    # Widths named in the driver specs: ESC/POS and CPCL 80 mm, DYMO, QL full head, P-touch 24 mm tape.
    for name, (w, h) in {"escpos_576x200": (576, 200), "dymo_672x160": (672, 160),
                         "ql_head_720x160": (720, 160), "pt_tape_128x400": (128, 400)}.items():
        im = Image.new("L", (w, h), 255)
        d = ImageDraw.Draw(im)
        d.rectangle([0, 0, w - 1, h - 1], outline=0)
        d.line([0, 0, w - 1, h - 1], fill=0, width=2)
        d.rectangle([w // 4, h // 4, w // 2, h // 2], fill=0)
        r[name] = im
    # Width that is not a multiple of 8 (padding bits must be ignored).
    im = Image.new("L", (203, 37), 255)
    d = ImageDraw.Draw(im)
    d.rectangle([0, 0, 202, 36], outline=0)
    d.line([202, 0, 202, 36], fill=0)
    r["odd_203x37"] = im
    return r


def write_rasters():
    os.makedirs(RASTERS, exist_ok=True)
    index = []
    for name, im in raster_set().items():
        one = im.convert("L").point(lambda v: 0 if v < 128 else 255).convert("1")
        png_path = os.path.join(RASTERS, name + ".png")
        one.save(png_path, optimize=False)
        data, stride = pack(one)
        with open(os.path.join(RASTERS, name + ".bin"), "wb") as f:
            f.write(data)
        index.append({"name": name, "width": im.size[0], "height": im.size[1], "stride": stride,
                      "black_dots": sum(bin(b).count("1") for b in data), "sha256": sha(data)})
    with open(os.path.join(RASTERS, "index.json"), "w") as f:
        json.dump(index, f, indent=2)
        f.write("\n")


def run_filter(name, args, env_extra, stdin_path, out_path):
    env = dict(os.environ, PPD=PPD, **env_extra)
    with open(out_path, "wb") as out:
        subprocess.run([os.path.join(FILTERS, name), "1", "fixtures", "fixture", "1", args, stdin_path],
                       env=env, stdout=out, stderr=subprocess.DEVNULL, check=True)


def write_inputs():
    os.makedirs(INPUTS, exist_ok=True)
    # 8-bit grey gradient with a dark square: exercises dithering.
    g = Image.new("L", (400, 300))
    g.putdata([(x * 255) // 399 for y in range(300) for x in range(400)])
    ImageDraw.Draw(g).rectangle([20, 20, 120, 120], fill=0)
    g.save(os.path.join(INPUTS, "gradient_400x300.png"))
    g.convert("RGB").save(os.path.join(INPUTS, "gradient_400x300.jpg"), quality=90, subsampling=0)
    # RGBA PNG with transparency (alpha must be composited on white).
    a = Image.new("RGBA", (120, 80), (0, 0, 0, 0))
    ImageDraw.Draw(a).ellipse([10, 10, 110, 70], fill=(0, 0, 0, 255))
    a.save(os.path.join(INPUTS, "alpha_120x80.png"))
    # Vector PDF, hand-written so it has no producer-specific content: a 2x1 in page
    # (144x72 pt) with a rectangle and Helvetica text.
    content = b"q 4 w 6 6 132 60 re S Q BT /F1 14 Tf 14 30 Td (REYIN PDF) Tj ET"
    objs = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >>\nstream\n" % len(content) + content + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    pdf = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for i, o in enumerate(objs, 1):
        offsets.append(len(pdf))
        pdf += b"%d 0 obj\n" % i + o + b"\nendobj\n"
    xref = len(pdf)
    pdf += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1)
    for off in offsets:
        pdf += b"%010d 00000 n \n" % off
    pdf += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
    with open(os.path.join(INPUTS, "vector_2x1in.pdf"), "wb") as f:
        f.write(pdf)
    # Two-page raster PDF (Pillow), 4x6 in.
    p1 = Image.new("L", (400, 600), 255)
    ImageDraw.Draw(p1).rectangle([20, 20, 380, 580], outline=0, width=4)
    p2 = p1.copy()
    ImageDraw.Draw(p2).line([20, 20, 380, 580], fill=0, width=4)
    fixed = __import__("time").gmtime(1767225600)  # 2026-01-01T00:00:00Z
    p1.save(os.path.join(INPUTS, "raster_2pages_4x6in.pdf"), save_all=True, append_images=[p2], resolution=100,
            creationDate=fixed, modDate=fixed, producer="reyin gen-fixtures", title="fixture")
    # More PNG colour types and JPEG variants for the decoders (reyin-formats).
    pal = g.convert("P", palette=Image.Palette.ADAPTIVE, colors=16)
    pal.save(os.path.join(INPUTS, "palette_400x300.png"))
    la = Image.merge("LA", (g, Image.new("L", g.size, 200)))
    la.save(os.path.join(INPUTS, "grey_alpha_400x300.png"))
    g16 = g.convert("I;16")
    g16.save(os.path.join(INPUTS, "grey16_400x300.png"))
    g.save(os.path.join(INPUTS, "interlaced_400x300.png"), interlace=1)
    g.convert("RGB").save(os.path.join(INPUTS, "progressive_400x300.jpg"), quality=90, progressive=True)
    g.convert("CMYK").save(os.path.join(INPUTS, "cmyk_400x300.jpg"), quality=90)
    # PWG (black 1-bit, 203 dpi) and URF (sGray 8-bit, 300 dpi) through cups-filters.
    with tempfile.TemporaryDirectory() as t:
        src = os.path.join(t, "src.png")
        im = Image.new("L", (406, 203), 255)
        d = ImageDraw.Draw(im)
        d.rectangle([10, 10, 100, 100], fill=0)
        d.line([0, 202, 405, 0], fill=0, width=3)
        im.save(src)
        ras1, ras8 = os.path.join(t, "a.ras"), os.path.join(t, "b.ras")
        run_filter("imagetoraster", "PageSize=w144h72 Resolution=203dpi", {"CONTENT_TYPE": "image/png"}, src, ras1)
        run_filter("rastertopwg", "", {"FINAL_CONTENT_TYPE": "image/pwg-raster"}, ras1, os.path.join(INPUTS, "black1_203dpi_2x1in.pwg"))
        run_filter("imagetoraster", "PageSize=w144h72 Resolution=300dpi", {"CONTENT_TYPE": "image/png"}, src, ras8)
        run_filter("rastertopwg", "", {"FINAL_CONTENT_TYPE": "image/pwg-raster"}, ras8, os.path.join(INPUTS, "sgray8_300dpi_2x1in.pwg"))
        run_filter("rastertopwg", "", {"FINAL_CONTENT_TYPE": "image/urf"}, ras8, os.path.join(INPUTS, "sgray8_300dpi_2x1in.urf"))


def write_hostile():
    """Malformed inputs for parser tests: each must be rejected without panics or huge allocations."""
    h = os.path.join(INPUTS, "hostile")
    os.makedirs(h, exist_ok=True)
    good_png = open(os.path.join(INPUTS, "gradient_400x300.png"), "rb").read()
    with open(os.path.join(h, "truncated.png"), "wb") as f:
        f.write(good_png[: len(good_png) // 2])
    # PNG claiming 100000 x 100000 pixels (IHDR rewritten, CRC fixed): a decompression bomb by header.
    import zlib
    ihdr = struct.pack(">IIBBBBB", 100000, 100000, 8, 0, 0, 0, 0)
    chunk = struct.pack(">I", len(ihdr)) + b"IHDR" + ihdr + struct.pack(">I", zlib.crc32(b"IHDR" + ihdr) & 0xFFFFFFFF)
    with open(os.path.join(h, "huge_dimensions.png"), "wb") as f:
        f.write(good_png[:8] + chunk + good_png[33:])
    # PWG header claiming a 1,000,000 x 1,000,000 page, internally consistent (BytesPerLine
    # matches), so a parser must reject it for its size, not for an inconsistent header.
    pwg = bytearray(open(os.path.join(INPUTS, "black1_203dpi_2x1in.pwg"), "rb").read())
    # Width/Height at 4+372 and 4+376, BytesPerLine at 4+392 in the 1796-byte page header (big-endian).
    struct.pack_into(">II", pwg, 4 + 372, 1_000_000, 1_000_000)
    struct.pack_into(">I", pwg, 4 + 392, 125_000)
    with open(os.path.join(h, "huge_dimensions.pwg"), "wb") as f:
        f.write(bytes(pwg))
    # A valid PWG header whose pixel data stops early.
    good = open(os.path.join(INPUTS, "black1_203dpi_2x1in.pwg"), "rb").read()
    with open(os.path.join(h, "truncated.pwg"), "wb") as f:
        f.write(good[: 4 + 1796 + 16])
    with open(os.path.join(h, "not_a_pdf.pdf"), "wb") as f:
        f.write(b"%PDF-1.7\n" + b"\x00" * 64)
    with open(os.path.join(h, "empty.bin"), "wb") as f:
        pass


def write_manifest():
    files = []
    for base, _, names in os.walk(INPUTS):
        for n in sorted(names):
            if base == INPUTS and n == "manifest.json":
                continue
            p = os.path.join(base, n)
            files.append({"path": os.path.relpath(p, FIX), "bytes": os.path.getsize(p), "sha256": sha(open(p, "rb").read())})
    from PIL import features
    tools = {
        "python": sys.version.split()[0],
        "pillow": __import__("PIL").__version__,
        "zlib": features.version("zlib"),
        "libjpeg": features.version("jpg"),
        "cups-filters": subprocess.run(["dpkg-query", "-W", "-f=${Version}", "cups-filters"], capture_output=True, text=True).stdout,
    }
    with open(os.path.join(INPUTS, "manifest.json"), "w") as f:
        json.dump({"generated_by": "scripts/gen-fixtures.py", "tools": tools, "files": sorted(files, key=lambda x: x["path"])}, f, indent=2)
        f.write("\n")


if __name__ == "__main__":
    write_rasters()
    write_inputs()
    write_hostile()
    write_manifest()
    print("fixtures written to", FIX)
