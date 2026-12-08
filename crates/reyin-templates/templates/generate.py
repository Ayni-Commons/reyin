#!/usr/bin/env python3
"""Generates the built-in .rytemplate files and their sample records (CC0-1.0).

The outputs are plain JSON committed to git; this script is a maintainer convenience
for keeping the fourteen templates consistent. Run from the crate root:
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
         fit="none", print_if=None):
    return {
        "type": "text",
        **common(eid, x, y, w, h, print_if),
        "text": body,
        "sizePt": size,
        "weight": weight,
        "align": align,
        "valign": valign,
        "fit": fit,
    }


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
        text("note-line", 28, 96, 71, 8, "Note: {{default note \"-\"}}", size=9,
             print_if="note"),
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
        text("note-line", 28, 96, 69.4, 8, "Note: {{default note \"-\"}}", size=9,
             print_if="note"),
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
        text("ssid-line", 2.54, 2.54, 19, 11, "{{network}}", size=8, weight=700),
        text("hint-line", 2.54, 15, 19, 5, "Scan to join", size=8),
        text("hint2-line", 2.54, 21, 19, 4,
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
        text("caption-line", 2.54, 34, 35, 3.5, "{{default caption \"\"}}", size=6,
             align="center", print_if="caption"),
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
        text("item-line", 2.54, 2.54, 45, 8, "{{item}}", size=11, weight=700),
        text("dates-line", 2.54, 11, 45, 6,
             "Prepped {{date prepped \"dd MMM HH:mm\"}} — use by {{date use_by \"dd MMM yyyy\"}}",
             size=8),
        text("batch-line", 2.54, 17.5, 45, 5, "Batch {{batch}}", size=8),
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
        text("ingredients-block", 2.54, 18, 95, 20, "Ingredients: {{ingredients}}", size=7),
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
        text_var("allergens", "Allergens (Reg. 1169/2011 Annex II)", max_len=120),
        text_var("lot", "Lot", max_len=20, required=True),
        {"key": "best_before", "kind": {"type": "date"}, "label": "Best before",
         "required": True},
    ],
    [
        text("product-line", 2.54, 2.54, 95, 8, "{{product}}", size=12, weight=700),
        text("weight-line", 2.54, 11, 95, 6, "{{net_weight}}", size=9),
        text("ingredients-block", 2.54, 18, 95, 20, "Ingredients: {{ingredients}}", size=7),
        text("allergen-line", 2.54, 38.5, 95, 5,
             "For allergens see ingredients in {{upper allergens}}", size=8, weight=700,
             print_if="allergens"),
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
        text("ingredients-block", 2.54, 18, 95, 20, "Ingredientes: {{ingredients}}", size=7),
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
        text("title-line", 2.54, 2.54, 25, 30, "{{title}}", size=12, weight=700, fit="wrap"),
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
