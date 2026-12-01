#!/usr/bin/env python3
"""Generates the PDF test fixtures of this crate (deterministic).

Outputs into this directory:
  - carrier_label_4x6_on_letter.pdf: a 4x6 in carrier label (frame + text +
    barcode-like bars) centred on a Letter host page, for AutoLabel crop.
  - encrypted_user_pw.pdf: one page, RC4-40 (revision 2) encryption, user
    password "reyin", owner password "owner", a black square as content.
  - pages_600.pdf: 600 pages of empty content, for the page-limit test.

The generator uses only the Python standard library. The encrypted fixture
implements the standard PDF encryption algorithm from ISO 32000-2 section 7.6
(algorithm 1/2/3/4/5 with RC4 and revision 2, 40-bit keys) so the fixtures are
reproducible without external tools.
"""

import hashlib
import struct
from pathlib import Path

HERE = Path(__file__).parent

# Standard padding string (ISO 32000-2 §7.6.3.3).
PADDING = bytes(
    [
        0x28,
        0xBF,
        0x4E,
        0x5E,
        0x4E,
        0x75,
        0x8A,
        0x41,
        0x64,
        0x00,
        0x4E,
        0x56,
        0xFF,
        0xFA,
        0x01,
        0x08,
        0x2E,
        0x2E,
        0x00,
        0xB6,
        0xD0,
        0x68,
        0x3E,
        0x80,
        0x2F,
        0x0C,
        0xA9,
        0xFE,
        0x64,
        0x53,
        0x69,
        0x7A,
    ]
)


def pad_password(pw: bytes) -> bytes:
    return (pw + PADDING)[:32]


def rc4(key: bytes, data: bytes) -> bytes:
    s = list(range(256))
    j = 0
    for i in range(256):
        j = (j + s[i] + key[i % len(key)]) & 0xFF
        s[i], s[j] = s[j], s[i]
    out = bytearray()
    i = j = 0
    for byte in data:
        i = (i + 1) & 0xFF
        j = (j + s[i]) & 0xFF
        s[i], s[j] = s[j], s[i]
        out.append(byte ^ s[(s[i] + s[j]) & 0xFF])
    return bytes(out)


def escape_pdf_string(data: bytes) -> bytes:
    out = bytearray()
    for b in data:
        if b in (0x28, 0x29, 0x5C):
            out.append(0x5C)
        out.append(b)
    return bytes(out)


class Pdf:
    """Minimal single-purpose PDF writer with optional RC4-40 encryption."""

    def __init__(self, user_pw=None):
        self.objects: list[bytes] = []
        self.pages: list[tuple[float, float, bytes]] = []
        self.encrypt_ref: int | None = None
        self.file_key: bytes | None = None
        self.id0: bytes | None = None
        if user_pw is not None:
            owner_pw = "owner"
            o_value = rc4(
                hashlib.md5(pad_password(owner_pw.encode())).digest()[:5],
                pad_password(user_pw.encode()),
            )
            # Permissions: everything allowed (P = -4 is the common default;
            # -3904 disables print, but printing is what we test, so allow).
            p_value = -4
            self.id0 = hashlib.md5(b"reyin-core wp42 fixture").digest()
            material = (
                pad_password(user_pw.encode())
                + o_value
                + struct.pack("<i", p_value)
                + self.id0
            )
            self.file_key = hashlib.md5(material).digest()[:5]
            u_value = rc4(self.file_key, PADDING)
            encrypt = (
                b"<< /Filter /Standard /V 1 /R 2 /Length 40 "
                + b"/O ("
                + escape_pdf_string(o_value)
                + b") /U ("
                + escape_pdf_string(u_value)
                + b") /P "
                + str(p_value).encode()
                + b" >>"
            )
            # Object 5 is reserved for the Encrypt dict by add_page()'s
            # object numbering (1: catalog, 2: pages, 3: font, 4: first page).
            self.encrypt_ref = 5
            self.objects.append(b"")  # placeholder, filled in build()
            self._encrypt_dict = encrypt

    def _obj_key(self, num: int) -> bytes:
        assert self.file_key is not None
        material = self.file_key + struct.pack("<I", num)[:3] + b"\x00\x00"
        return hashlib.md5(material).digest()[: min(len(self.file_key) + 5, 16)]

    def enc_stream(self, num: int, data: bytes) -> bytes:
        if self.file_key is None:
            return data
        return rc4(self._obj_key(num), data)

    def add_page(self, width_pt: float, height_pt: float, content: bytes) -> None:
        self.pages.append((width_pt, height_pt, content))

    def build(self) -> bytes:
        kids = []
        n = len(self.pages)
        # Object numbering: 1 catalog, 2 pages tree, 3 font, then per page
        # page+contents pairs starting at 4.
        body: dict[int, bytes] = {}
        for i, (w, h, content) in enumerate(self.pages):
            page_num = 4 + 2 * i
            cont_num = page_num + 1
            stream = self.enc_stream(cont_num, content)
            kids.append(page_num)
            body[page_num] = (
                f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] ".encode()
                + b"/Resources << /Font << /F1 3 0 R >> >> /Contents "
                + f"{cont_num} 0 R >>".encode()
            )
            body[cont_num] = (
                f"<< /Length {len(stream)} >>\nstream\n".encode()
                + stream
                + b"\nendstream"
            )
        if self.encrypt_ref is not None:
            body[self.encrypt_ref] = self._encrypt_dict
        body[1] = b"<< /Type /Catalog /Pages 2 0 R >>"
        body[2] = (
            f"<< /Type /Pages /Kids [{ ' '.join(f'{k} 0 R' for k in kids) } ] /Count {n} >>".encode()
        )
        body[3] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"

        out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
        offsets = {}
        max_obj = max(body)
        for num in range(1, max_obj + 1):
            offsets[num] = len(out)
            out += f"{num} 0 obj\n".encode() + body.get(num, b"<<>>") + b"\nendobj\n"
        xref_pos = len(out)
        out += f"xref\n0 {max_obj + 1}\n".encode()
        out += b"0000000000 65535 f \n"
        for num in range(1, max_obj + 1):
            out += f"{offsets[num]:010d} 00000 n \n".encode()
        trailer = (
            f"<< /Size {max_obj + 1} /Root 1 0 R ".encode()
            + b"/ID [<" + (self.id0 or b"0" * 16).hex().encode() + b"><" + (self.id0 or b"0" * 16).hex().encode() + b">]"
        )
        if self.encrypt_ref is not None:
            trailer += f" /Encrypt {self.encrypt_ref} 0 R".encode()
        trailer += b" >>"
        out += b"trailer\n" + trailer + b"\nstartxref\n" + str(xref_pos).encode() + b"\n%%EOF\n"
        return bytes(out)


def carrier_label_content() -> bytes:
    # A 4x6 in label region centred on Letter (612x792 pt): label rect from
    # (162, 180) to (450, 612) — 288x432 pt. Frame, fake barcode bars, and
    # text, all inside the label area.
    ops = []
    ops.append(b"0.9 G 0 w")  # light gray, hairline
    ops.append(b"162 180 288 432 re S")
    ops.append(b"0 G")  # black
    ops.append(b"4 w")
    ops.append(b"170 188 272 416 re S")
    # Barcode-like bars.
    x = 186
    bars = [3, 1, 2, 1, 1, 3, 1, 2, 2, 1, 3, 1, 1, 1, 2, 3, 1, 1, 2, 1]
    for w in bars:
        ops.append(f"{x} 500 {w * 3} 60 re f".encode())
        x += w * 3 + 3
    # Text lines (Helvetica, non-embedded: exercises font substitution).
    ops.append(b"BT /F1 22 Tf 186 470 Td (CARRIER 12345) Tj ET")
    ops.append(b"BT /F1 14 Tf 186 240 Td (SHIP TO:) Tj ET")
    ops.append(b"BT /F1 12 Tf 186 222 Td (Jane Doe) Tj ET")
    ops.append(b"BT /F1 12 Tf 186 206 Td (203 dpi / 300 dpi golden fixture) Tj ET")
    return b"\n".join(ops)


def main() -> None:
    # Carrier label on Letter.
    pdf = Pdf()
    pdf.add_page(612, 792, carrier_label_content())
    (HERE / "carrier_label_4x6_on_letter.pdf").write_bytes(pdf.build())

    # Encrypted single page (user password "reyin").
    encrypted = Pdf(user_pw="reyin")
    content = b"0 G\n2 w\n144 144 288 288 re S\nBT /F1 24 Tf 190 280 Td (secret) Tj ET"
    encrypted.add_page(612, 792, content)
    (HERE / "encrypted_user_pw.pdf").write_bytes(encrypted.build())

    # 600 empty pages.
    big = Pdf()
    for _ in range(600):
        big.add_page(288, 432, b"")
    (HERE / "pages_600.pdf").write_bytes(big.build())

    for name in [
        "carrier_label_4x6_on_letter.pdf",
        "encrypted_user_pw.pdf",
        "pages_600.pdf",
    ]:
        print(f"{name}: {(HERE / name).stat().st_size} bytes")


if __name__ == "__main__":
    main()
