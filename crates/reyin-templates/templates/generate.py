#!/usr/bin/env python3
"""Generates the built-in .rytemplate files and their sample records (CC0-1.0).

The outputs are plain JSON committed to git; this script is a maintainer convenience
for keeping the built-in templates consistent. Run from the crate root:
    python3 templates/generate.py
"""
import json
import os

OUT = os.path.dirname(os.path.abspath(__file__))
SAMPLES = os.path.join(OUT, "samples")
os.makedirs(SAMPLES, exist_ok=True)

ID = "01J8PK2R0V0A1B2C3D4E5FGH6J"  # fixed id for reproducible goldens


def um(mm):
    return int(round(mm * 1000))


def doc(name, width_mm, length_mm, variables, elements):
    return {
        "schemaVersion": 1,
        "id": ID,
        "name": name,
        "media": {
            "size": {"width": um(width_mm), "length": um(length_mm)},
            "kind": "die-cut",
            "dpi": "use-printer",
        },
        "margins": {"top": 2000, "right": 2000, "bottom": 2000, "left": 2000},
        "variables": variables,
        "elements": elements,
        "meta": {
            "created": "2024-01-01T00:00:00Z",
            "modified": "2024-01-01T00:00:00Z",
            "tags": ["builtin"],
            "template": True,
        },
    }


def text_var(key, label, max_len=None, required=False, default=None, multiline=False):
    kind = {"type": "multiline", "maxLen": max_len} if multiline else (
        {"type": "text", "maxLen": max_len} if max_len else {"type": "text"})
    v = {"key": key, "kind": kind, "label": label, "required": required}
    if default is not None:
        v["default"] = default
    return v


def common(eid, x, y, w, h, print_if=None):
    c = {"id": eid, "frame": {"x": um(x), "y": um(y), "w": um(w), "h": um(h)}}
    if print_if:
        c["printIf"] = print_if
    return c


def text(eid, x, y, w, h, body, size=10, weight=400, align="left", valign="top",
         fit="shrink", print_if=None, font=None, italic=False):
    el = {
        "type": "text",
        **common(eid, x, y, w, h, print_if),
        "text": body,
        "sizePt": size,
        "weight": weight,
        "align": align,
        "valign": valign,
        "fit": fit,
    }
    if font:
        el["font"] = font
    if italic:
        el["italic"] = True
    return el


def rule(eid, x, y, w, thickness=0.2):
    """A horizontal rule; its frame is one thickness tall so it stays inside the margins."""
    return {
        "type": "line",
        **common(eid, x, y, w, thickness),
        "x2": um(w),
        "y2": 0,
        "thicknessUm": um(thickness),
    }


def secret_var(key, label, required=False):
    return {"key": key, "kind": {"type": "secret"}, "label": label, "required": required}


def printed_var():
    return {"key": "printed", "kind": {"type": "date", "rule": "today"},
            "label": "Date printed", "required": False}


MONO = "Noto Sans Mono"


def barcode(eid, x, y, w, h, data, symbology="code128", module=0.4, hr="below"):
    return {
        "type": "barcode",
        **common(eid, x, y, w, h),
        "symbology": symbology,
        "data": data,
        "moduleUm": um(module),
        "heightUm": um(h),
        "humanReadable": hr,
    }


def qr(eid, x, y, size, payload, min_module=0.5):
    return {
        "type": "qr",
        **common(eid, x, y, size, size),
        "payload": payload,
        "minModuleUm": um(min_module),
    }


def date_el(eid, x, y, w, h, fmt, size=8, offset=None):
    return {
        "type": "date",
        **common(eid, x, y, w, h),
        "format": fmt,
        **({"offset": offset} if offset else {}),
        "style": {"sizePt": size, "weight": 400, "align": "left"},
    }


def counter_el(eid, x, y, w, h, name, start, step, pad, prefix="", size=9):
    return {
        "type": "counter",
        **common(eid, x, y, w, h),
        "name": name,
        "start": start,
        "step": step,
        "pad": pad,
        "prefix": prefix,
        "style": {"sizePt": size, "weight": 600, "align": "left"},
    }


TEMPLATES = {}


def add(name, width, length, variables, elements, sample):
    TEMPLATES[name] = (doc(name, width, length, variables, elements), sample)


# ---------------------------------------------------------------- shipping 4x6 in
add(
    "shipping-4x6", 101.6, 152.4,
    [
        text_var("sender", "From (multiline)", multiline=True, required=True,
                 default="ACME Corp\n1 Example Way\nSpringfield 01101"),
        text_var("recipient", "Recipient", multiline=True, required=True),
        text_var("order_no", "Order number (at most 25 characters fit the barcode)",
                 max_len=25, required=True),
        {"key": "service", "kind": {"type": "choice", "options": ["standard", "express"]},
         "label": "Service", "required": False, "default": "standard"},
        {"key": "fragile", "kind": {"type": "boolean"}, "label": "Fragile", "required": False},
        text_var("note", "Note", max_len=100),
        text_var("tracking_url", "Tracking URL", max_len=200),
    ],
    [
        text("sender-addr", 2.54, 2.54, 50, 14, "{{sender}}", size=8),
        text("service-badge", 55, 2.54, 43.5, 6, "{{upper service}}", size=13, weight=700,
             align="right"),
        text("recipient-block", 2.54, 20, 96.5, 36, "{{recipient}}", size=12, fit="shrink"),
        text("fragile-banner", 2.54, 60, 96.5, 12, "{{#if fragile}}FRAGILE{{/if}}", size=26,
             weight=700, align="center", print_if="fragile"),
        barcode("order-barcode", 2.54, 76, 96.5, 12, "{{order_no}}", module=0.254),
        qr("tracking-qr", 2.54, 92, 22, {"format": "url", "url": "{{tracking_url}}"}),
        text("note-line", 28, 96, 71, 16, "Note: {{default note \"-\"}}", size=9,
             print_if="note", fit="wrap"),
        date_el("printed-on", 2.54, 140, 45, 5, "dd MMM yyyy", size=8),
    ],
    {
        "recipient": "Ada Lovelace\n12 Analytical Lane\nLondon EC2R 8AH",
        "order_no": "ORD-2026-004178",
        "service": "express",
        "fragile": True,
        "note": "Leave with neighbour",
        "tracking_url": "https://track.example.com/ORD-2026-004178",
    },
)

# ------------------------------------------------------- shipping 100 x 150 mm
add(
    "shipping-100x150", 100, 150,
    [
        text_var("sender", "From (multiline)", multiline=True, required=True,
                 default="ACME Corp\n1 Example Way\nSpringfield 01101"),
        text_var("recipient", "Recipient", multiline=True, required=True),
        text_var("order_no", "Order number (at most 25 characters fit the barcode)",
                 max_len=25, required=True),
        {"key": "service", "kind": {"type": "choice", "options": ["standard", "express"]},
         "label": "Service", "required": False, "default": "standard"},
        {"key": "fragile", "kind": {"type": "boolean"}, "label": "Fragile", "required": False},
        text_var("note", "Note", max_len=100),
        text_var("tracking_url", "Tracking URL", max_len=200),
    ],
    [
        text("sender-addr", 2.54, 2.54, 49, 14, "{{sender}}", size=8),
        text("service-badge", 54, 2.54, 43, 6, "{{upper service}}", size=13, weight=700,
             align="right"),
        text("recipient-block", 2.54, 20, 95, 36, "{{recipient}}", size=12, fit="shrink"),
        text("fragile-banner", 2.54, 60, 95, 12, "{{#if fragile}}FRAGILE{{/if}}", size=26,
             weight=700, align="center", print_if="fragile"),
        barcode("order-barcode", 2.54, 76, 94.9, 12, "{{order_no}}", module=0.254),
        qr("tracking-qr", 2.54, 92, 22, {"format": "url", "url": "{{tracking_url}}"}),
        text("note-line", 28, 96, 69.4, 16, "Note: {{default note \"-\"}}", size=9,
             print_if="note", fit="wrap"),
        date_el("printed-on", 2.54, 138, 45, 5, "dd MMM yyyy", size=8),
    ],
    {
        "recipient": "Grace Hopper\n34 Cobol Court\nArlington VA 22201",
        "order_no": "ORD-2026-010733",
        "service": "standard",
        "fragile": False,
        "tracking_url": "https://track.example.com/ORD-2026-010733",
    },
)

# ------------------------------------------------------------------ return address
add(
    "return-address", 50, 25,
    [
        text_var("name", "Name", max_len=60, required=True),
        text_var("address", "Address", multiline=True, required=True),
    ],
    [
        text("return-name", 2.54, 2.54, 45, 8, "{{name}}", size=10, weight=700),
        text("return-addr", 2.54, 11, 45, 12, "{{address}}", size=9),
    ],
    {
        "name": "Reyin Returns",
        "address": "42 Label Street\nPorto 4000-001\nPortugal",
    },
)

# --------------------------------------------------------------------- credential
add(
    "password", 70, 35,
    [
        text_var("account", "Account / system", max_len=40, required=True),
        text_var("username", "Username", max_len=40, required=True),
        {"key": "password", "kind": {"type": "secret"}, "label": "Password", "required": True},
        text_var("notes", "Notes", max_len=80),
    ],
    [
        text("account-line", 2.54, 2.54, 65, 6, "Account: {{account}}", size=9, weight=700),
        text("user-line", 2.54, 10, 65, 6, "User: {{username}}", size=9),
        text("secret-line", 2.54, 17.5, 65, 6, "Password: {{password}}", size=10, weight=700),
        text("notes-line", 2.54, 25, 65, 6, "{{default notes \"\"}}", size=8, print_if="notes"),
    ],
    {
        "account": "build-server-01",
        "username": "deploy",
        "password": "demo-only-password-123",
        "notes": "Rotate quarterly",
    },
)

# ------------------------------------------------------------------------- wifi
add(
    "wifi", 50, 30,
    [
        text_var("network", "Network name (SSID)", max_len=32, required=True),
        {"key": "security", "kind": {"type": "choice", "options": ["wep", "wpa", "nopass"]},
         "label": "Security", "required": False, "default": "wpa"},
        {"key": "wifi_key", "kind": {"type": "secret"}, "label": "Password", "required": False},
    ],
    [
        # 32 characters, the longest network name, wrap inside this box beside the code.
        text("ssid-line", 2.54, 2.54, 19, 17.5, "{{network}}", size=7, weight=700, fit="wrap"),
        text("hint-line", 2.54, 20.5, 19, 4, "Scan to join", size=8),
        text("hint2-line", 2.54, 24.5, 19, 3.5,
             "{{#unless wifi_key}}no password{{/unless}}", size=6.5),
        qr("wifi-qr", 22, 2, 26, {
            "format": "wifi",
            "ssid": "{{network}}",
            "security": "{{security}}",
            "password": "{{wifi_key}}",
            "hidden": False,
        }, min_module=0.4),
    ],
    {
        "network": "GuestNet-2.4",
        "security": "wpa",
        "wifi_key": "demo-guest-key-2026",
    },
)

# ------------------------------------------------------------------------ qr only
add(
    "qr-only", 40, 40,
    [
        text_var("link", "Link", max_len=200, required=True),
        text_var("caption", "Caption", max_len=60),
    ],
    [
        # The QR leaves a 3.5 mm band above the bottom margin for the caption line.
        qr("main-qr", 4.5, 2.54, 31, {"format": "url", "url": "{{link}}"}),
        text("caption-line", 2.54, 33.6, 35, 4.4, "{{default caption \"\"}}", size=5,
             align="center", print_if="caption", fit="wrap"),
    ],
    {
        "link": "https://reyin.example.com/b/9f2c",
        "caption": "reyin.example.com/b/9f2c",
    },
)

# ---------------------------------------------------------------------- food prep
add(
    "food-prep", 50, 25,
    [
        text_var("item", "Item", max_len=40, required=True),
        {"key": "batch", "kind": {"type": "counter", "start": 1, "step": 1, "pad": 4},
         "label": "Batch", "required": False},
        {"key": "prepped", "kind": {"type": "date", "rule": "now"}, "label": "Prepped",
         "required": False},
        {"key": "use_by", "kind": {"type": "date"}, "label": "Use by", "required": True},
    ],
    [
        # The two dates take a line each: together they are wider than the label.
        text("item-line", 2.54, 2.54, 45, 6.5, "{{item}}", size=11, weight=700),
        text("prepped-line", 2.54, 10, 45, 4, "Prepped {{date prepped \"dd MMM HH:mm\"}}", size=8),
        text("use-by-line", 2.54, 14, 45, 4.5, "Use by {{date use_by \"dd MMM yyyy\"}}", size=9,
             weight=700),
        text("batch-line", 2.54, 19, 45, 4, "Batch {{batch}}", size=8),
    ],
    {
        "item": "Chicken stock",
        "use_by": "2026-11-04",
    },
)

# --------------------------------------------------------------- food retail (US)
add(
    "food-retail-us", 100, 50,
    [
        text_var("product", "Product", max_len=60, required=True),
        text_var("net_weight", "Net weight", max_len=20, required=True),
        text_var("ingredients", "Ingredients", multiline=True, max_len=300, required=True),
        text_var("allergens", "Allergens", max_len=120),
        text_var("lot", "Lot", max_len=20, required=True),
        {"key": "best_by", "kind": {"type": "date"}, "label": "Best by", "required": True},
    ],
    [
        text("product-line", 2.54, 2.54, 95, 8, "{{product}}", size=12, weight=700),
        text("weight-line", 2.54, 11, 95, 6, "Net Wt {{net_weight}}", size=9),
        text("ingredients-block", 2.54, 18, 95, 20, "Ingredients: {{ingredients}}", size=7,
             fit="wrap"),
        text("allergen-line", 2.54, 38.5, 95, 5, "Contains: {{allergens}}", size=8,
             weight=700, print_if="allergens"),
        text("lot-line", 2.54, 44, 60, 4, "Lot {{lot}} — best by {{date best_by \"MM/dd/yyyy\"}}",
             size=7),
    ],
    {
        "product": "Artisan Granola",
        "net_weight": "12 oz (340 g)",
        "ingredients": "Rolled oats, almonds, honey, dried cranberries, sea salt.",
        "allergens": "Tree nuts",
        "lot": "L-88123",
        "best_by": "2026-12-01",
    },
)

# --------------------------------------------------------------- food retail (EU)
add(
    "food-retail-eu", 100, 50,
    [
        text_var("product", "Product", max_len=60, required=True),
        text_var("net_weight", "Net quantity", max_len=20, required=True),
        text_var("ingredients", "Ingredients", multiline=True, max_len=300, required=True),
        text_var("allergens", "Allergens", max_len=120),
        text_var("lot", "Lot", max_len=20, required=True),
        {"key": "best_before", "kind": {"type": "date"}, "label": "Best before",
         "required": True},
    ],
    [
        text("product-line", 2.54, 2.54, 95, 8, "{{product}}", size=12, weight=700),
        text("weight-line", 2.54, 11, 95, 6, "{{net_weight}}", size=9),
        text("ingredients-block", 2.54, 18, 95, 16.5, "Ingredients: {{ingredients}}", size=7,
             fit="wrap"),
        text("allergen-line", 2.54, 35, 95, 9,
             "For allergens see ingredients in {{upper allergens}}", size=7, weight=700,
             print_if="allergens", fit="wrap"),
        text("lot-line", 2.54, 44, 70, 4,
             "Lot {{lot}} — best before {{date best_before \"dd/MM/yyyy\"}}", size=7),
    ],
    {
        "product": "Seeded Sourdough",
        "net_weight": "400 g e",
        "ingredients": "Wheat flour, water, sunflower seeds, rye flour, salt, yeast.",
        "allergens": "gluten, sesame",
        "lot": "B-4471",
        "best_before": "2026-11-03",
    },
)

# ----------------------------------------------------------- food retail (Brazil)
add(
    "food-retail-br", 100, 50,
    [
        text_var("product", "Produto", max_len=60, required=True),
        text_var("net_weight", "Conteúdo líquido", max_len=20, required=True),
        text_var("ingredients", "Ingredientes", multiline=True, max_len=300, required=True),
        text_var("allergens", "Alérgenos", max_len=120),
        text_var("lot", "Lote", max_len=20, required=True),
        {"key": "validade", "kind": {"type": "date"}, "label": "Validade", "required": True},
    ],
    [
        text("product-line", 2.54, 2.54, 95, 8, "{{product}}", size=12, weight=700),
        text("weight-line", 2.54, 11, 95, 6, "Cont. líq. {{net_weight}}", size=9),
        text("ingredients-block", 2.54, 18, 95, 20, "Ingredientes: {{ingredients}}", size=7,
             fit="wrap"),
        text("allergen-line", 2.54, 38.5, 95, 5, "Alérgenos: {{allergens}}", size=8,
             print_if="allergens"),
        text("lot-line", 2.54, 44, 70, 4,
             "Lote {{lot}} — validade {{date validade \"dd/MM/yyyy\"}}", size=7),
    ],
    {
        "product": "Doce de Leite Artesanal",
        "net_weight": "350 g",
        "ingredients": "Leite integral, açúcar, bicarbonato de sódio.",
        "allergens": "leite",
        "lot": "L-2210",
        "validade": "2026-11-30",
    },
)

# -------------------------------------------------------------------- asset tag
add(
    "asset-tag", 50, 25,
    [
        text_var("asset_id", "Asset id (at most 11 characters fit the barcode)",
                 max_len=11, required=True),
        text_var("owner", "Owner", max_len=40),
    ],
    [
        barcode("asset-barcode", 2, 2, 45.5, 6, "{{asset_id}}", module=0.254, hr="none"),
        qr("asset-qr", 33.2, 8.2, 14.8, {"format": "text", "text": "{{asset_id}}"},
           min_module=0.4),
        text("owner-line", 2, 9, 29, 6, "{{default owner \"Unassigned\"}}", size=8),
        counter_el("seq-no", 2, 16, 29, 5, "serials", 1, 1, 6, prefix="SEQ-"),
    ],
    {
        "asset_id": "NB-2026-014",
        "owner": "Infra team",
    },
)

# ------------------------------------------------------------------ product price
add(
    "product-price", 50, 35,
    [
        text_var("product", "Product", max_len=50, required=True),
        {"key": "price", "kind": {"type": "number", "pattern": "#,##0.00"},
         "label": "Price", "required": True},
        text_var("sku", "SKU (at most 10 characters fit the barcode)", max_len=10, required=True),
        {"key": "promo", "kind": {"type": "boolean"}, "label": "Promo", "required": False},
    ],
    [
        text("price-line", 2.54, 2.54, 45, 10, "{{number price \"#,##0.00\"}}", size=20,
             weight=700, align="right"),
        text("promo-flag", 2.54, 2.54, 20, 6, "PROMO", size=9, weight=700, print_if="promo"),
        text("product-line", 2.54, 13, 45, 8, "{{product}}", size=10, fit="shrink"),
        barcode("sku-barcode", 2.54, 22, 44, 8, "{{sku}}", module=0.254, hr="none"),
    ],
    {
        "product": "Organic Arabica 250 g",
        "price": 8.99,
        "sku": "SKU-100234",
        "promo": True,
    },
)

# ------------------------------------------------------------------- file folder
add(
    "file-folder", 30, 90,
    [
        text_var("title", "Title", max_len=60, required=True),
        text_var("category", "Category", max_len=30),
        {"key": "year", "kind": {"type": "number"}, "label": "Year", "required": False},
    ],
    [
        text("title-line", 2.54, 2.54, 25, 30, "{{title}}", size=10, weight=700, fit="wrap"),
        text("category-line", 2.54, 34, 25, 8, "{{default category \"—\"}}", size=9,
             print_if="category"),
        text("year-line", 2.54, 43, 25, 8, "{{#if year}}{{number year \"0\"}}{{/if}}",
             size=9, print_if="year"),
    ],
    {
        "title": "Invoices 2026",
        "category": "Finance",
        "year": 2026,
    },
)

# -------------------------------------------------------------------- name badge
add(
    "name-badge", 62, 100,
    [
        text_var("attendee", "Name", max_len=60, required=True),
        text_var("company", "Company", max_len=60),
        text_var("role", "Role", max_len=60),
    ],
    [
        text("attendee-line", 5, 8, 52, 14, "{{attendee}}", size=16, weight=700,
             align="center", fit="shrink"),
        text("company-line", 5, 26, 52, 8, "{{company}}", size=11, align="center",
             print_if="company"),
        text("role-line", 5, 36, 52, 8, "{{role}}", size=10, align="center", print_if="role"),
        qr("checkin-qr", 17, 50, 28, {"format": "text", "text": "{{attendee}}"}),
    ],
    {
        "attendee": "Jane Doe",
        "company": "Reyin",
        "role": "Speaker",
    },
)


# ------------------------------------------- password templates (50x80, 50x30, 40x30)
# Every secret is a Secret variable, so none is saved in the file. The sample records hold
# only field names as placeholders, never sample passwords, codes or emails. All content sits
# inside the 2 mm margins; a test in reyin-editor-ui checks every built-in template.

add(
    "recovery-codes-50x80", 50, 80,
    [
        text_var("service", "Service", max_len=40, required=True),
        text_var("account", "Account (name or email)", max_len=60),
        secret_var("code_1", "Code group 1", required=True),
        secret_var("code_2", "Code group 2"),
        secret_var("code_3", "Code group 3"),
        secret_var("code_4", "Code group 4"),
        printed_var(),
    ],
    [
        text("service-line", 2.5, 2.5, 45, 6.5, "{{service}}", size=14, weight=700, fit="shrink"),
        text("subtitle-line", 2.5, 9.3, 45, 4, "Two-step recovery codes", size=8, italic=True),
        rule("title-rule", 2.5, 14.3, 45),
        text("account-line", 2.5, 16.3, 45, 4.5, "{{account}}", size=8, fit="shrink"),
        text("code-1", 2.5, 24, 45, 8, "{{code_1}}", size=16, weight=700, font=MONO,
             align="center", fit="shrink"),
        text("code-2", 2.5, 34, 45, 8, "{{code_2}}", size=16, weight=700, font=MONO,
             align="center", fit="shrink"),
        text("code-3", 2.5, 44, 45, 8, "{{code_3}}", size=16, weight=700, font=MONO,
             align="center", fit="shrink"),
        text("code-4", 2.5, 54, 45, 8, "{{code_4}}", size=16, weight=700, font=MONO,
             align="center", fit="shrink"),
        text("keep-line", 2.5, 65, 45, 4, "Keep this card somewhere safe.", size=7, italic=True,
             align="center"),
        text("printed-line", 2.5, 72.5, 45, 4, "Printed {{date printed \"yyyy-MM-dd\"}}", size=7.5),
    ],
    {
        "service": "Service name",
        "account": "Account name or email",
        "code_1": "XXXX DDDD",
        "code_2": "XXXX DDDD",
        "code_3": "XXXX DDDD",
        "code_4": "XXXX DDDD",
    },
)

add(
    "recovery-codes-50x30", 50, 30,
    [
        text_var("service", "Service", max_len=40, required=True),
        secret_var("code_1", "Code group 1", required=True),
        secret_var("code_2", "Code group 2"),
    ],
    [
        text("service-line", 2.5, 2.4, 45, 5.2, "{{service}}", size=10, weight=700, fit="shrink"),
        text("subtitle-line", 2.5, 7.8, 45, 3.4, "Two-step recovery codes", size=6.5, italic=True),
        rule("title-rule", 2.5, 11.8, 45),
        text("code-1", 2.5, 13.4, 45, 6.2, "{{code_1}}", size=13, weight=700, font=MONO,
             align="center", fit="shrink"),
        text("code-2", 2.5, 20, 45, 6.2, "{{code_2}}", size=13, weight=700, font=MONO,
             align="center", fit="shrink"),
    ],
    {
        "service": "Service name",
        "code_1": "XXXX DDDD",
        "code_2": "XXXX DDDD",
    },
)

add(
    "wifi-card-50x80", 50, 80,
    [
        text_var("network", "Network name (SSID)", max_len=32, required=True),
        {"key": "security", "kind": {"type": "choice", "options": ["wep", "wpa", "nopass"]},
         "label": "Security", "required": False, "default": "wpa"},
        secret_var("wifi_key", "Wi-Fi password"),
    ],
    [
        text("kind-line", 2.5, 2.5, 45, 3.6, "Wi-Fi network", size=7, italic=True),
        text("ssid-line", 2.5, 6.1, 45, 12.8, "{{network}}", size=10, weight=700, fit="wrap"),
        rule("title-rule", 2.5, 19.3, 45),
        text("password-label", 2.5, 19.5, 45, 3.5, "Password", size=7, italic=True),
        text("password-line", 2.5, 23, 45, 10.3,
             "{{wifi_key}}{{#unless wifi_key}}Open network{{/unless}}",
             size=8, weight=700, font=MONO, fit="wrap"),
        qr("wifi-qr", 8.25, 33.5, 33.5, {
            "format": "wifi",
            "ssid": "{{network}}",
            "security": "{{security}}",
            "password": "{{wifi_key}}",
            "hidden": False,
        }, min_module=0.4),
        text("scan-line", 2.5, 69, 45, 4.5, "Scan to join", size=9, align="center"),
    ],
    {
        "network": "Network name",
        "security": "wpa",
        "wifi_key": "Wi-Fi password",
    },
)

add(
    "router-admin-50x30", 50, 30,
    [
        text_var("device", "Device", max_len=40, required=True),
        text_var("address", "Admin address", max_len=60),
        text_var("username", "Admin user name", max_len=40),
        secret_var("admin_key", "Admin password", required=True),
        text_var("notes", "Notes", max_len=60),
    ],
    [
        text("device-line", 2.5, 2.4, 45, 4.8, "{{device}}", size=9, weight=700, fit="shrink"),
        rule("title-rule", 2.5, 7.9, 45),
        text("address-line", 2.5, 9, 45, 5.6, "Address: {{address}}", size=6.5, fit="wrap"),
        text("user-line", 2.5, 14.8, 45, 3.6, "User: {{username}}", size=7.5, fit="shrink"),
        text("password-line", 2.5, 18.8, 45, 4.6, "Password: {{admin_key}}", size=8.5, weight=700,
             font=MONO, fit="shrink"),
        text("notes-line", 2.5, 24, 45, 3.6, "{{default notes \"\"}}", size=6.5, italic=True,
             print_if="notes", fit="shrink"),
    ],
    {
        "device": "Router or device name",
        "address": "Admin address",
        "username": "Admin user name",
        "admin_key": "Admin password",
    },
)

add(
    "shared-account-40x30", 40, 30,
    [
        text_var("service", "Account or service", max_len=40, required=True),
        text_var("username", "User name", max_len=40),
        secret_var("shared_key", "Password", required=True),
        text_var("owner", "Who looks after it", max_len=30),
    ],
    [
        text("service-line", 2.5, 2.4, 35, 4.8, "{{service}}", size=9, weight=700, fit="shrink"),
        rule("title-rule", 2.5, 7.9, 35),
        text("user-line", 2.5, 9.2, 35, 3.6, "User: {{username}}", size=7, fit="shrink"),
        text("password-label", 2.5, 13, 35, 3.2, "Password", size=6.5, italic=True),
        text("password-line", 2.5, 16.2, 35, 4.8, "{{shared_key}}", size=9, weight=700,
             font=MONO, fit="shrink"),
        text("owner-line", 2.5, 22, 35, 3.4, "Kept by {{owner}}", size=6.5, italic=True,
             print_if="owner", fit="shrink"),
    ],
    {
        "service": "Account or service",
        "username": "User name",
        "shared_key": "Shared password",
        "owner": "Name",
    },
)

add(
    "key-reference-40x30", 40, 30,
    [
        text_var("key_name", "Key name", max_len=40, required=True),
        text_var("key_type", "Type (SSH, API token, ...)", max_len=30),
        text_var("stored_in", "Where the key is kept", max_len=40),
        text_var("fingerprint", "Fingerprint or key ID", max_len=60),
    ],
    [
        text("heading-line", 2.5, 2.2, 35, 3.4, "KEY REFERENCE", size=6.5, weight=700),
        text("name-line", 2.5, 5.8, 35, 4.6, "{{key_name}}", size=9, weight=700, fit="shrink"),
        rule("title-rule", 2.5, 10.9, 35),
        text("type-line", 2.5, 11.9, 35, 3.4, "Type: {{key_type}}", size=7, fit="shrink"),
        text("stored-line", 2.5, 15.5, 35, 3.4, "Kept in: {{stored_in}}", size=7, fit="shrink"),
        # Two or three lines of 6.5 pt mono hold a 50-character fingerprint (a test renders one).
        text("fingerprint-line", 2.5, 19.3, 35, 8.5, "{{fingerprint}}", size=6.5, font=MONO,
             fit="wrap"),
    ],
    {
        "key_name": "Key name",
        "key_type": "Type of key",
        "stored_in": "Where it is kept",
        "fingerprint": "Fingerprint or key ID",
    },
)


def main():
    for name, (document, sample) in TEMPLATES.items():
        with open(os.path.join(OUT, f"{name}.rytemplate"), "w") as f:
            json.dump(document, f, indent=2, ensure_ascii=False)
            f.write("\n")
        with open(os.path.join(SAMPLES, f"{name}.json"), "w") as f:
            json.dump(sample, f, indent=2, ensure_ascii=False)
            f.write("\n")
    print(f"wrote {len(TEMPLATES)} templates + samples")


if __name__ == "__main__":
    main()
