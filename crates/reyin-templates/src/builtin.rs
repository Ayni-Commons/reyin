//! The built-in template catalog: embedded `.rytemplate` documents plus sample data
//! used by the golden tests. Template files are CC0-1.0.

use reyin_model::label::LabelDocument;
use reyin_model::media::{MediaKind, MediaSize};

/// A built-in template's catalog entry.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TemplateInfo {
    /// Full id, e.g. `builtin:shipping-4x6`.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// What the template is for.
    pub description: &'static str,
    /// Default media size.
    pub size: MediaSize,
    /// Default media kind.
    pub kind: MediaKind,
}

struct Builtin {
    info: TemplateInfo,
    /// The template document (bare JSON `.rytemplate` form).
    document: &'static str,
    /// Sample merge data for tests and previews.
    sample: &'static str,
}

macro_rules! builtin {
    ($id:literal, $name:literal, $desc:literal, $w_um:literal, $l_um:literal, $kind:ident, $file:literal) => {
        Builtin {
            info: TemplateInfo {
                id: concat!("builtin:", $id),
                name: $name,
                description: $desc,
                size: MediaSize {
                    width: reyin_model::units::Um($w_um),
                    length: Some(reyin_model::units::Um($l_um)),
                },
                kind: MediaKind::$kind,
            },
            document: include_str!(concat!("../templates/", $file, ".rytemplate")),
            sample: include_str!(concat!("../templates/samples/", $file, ".json")),
        }
    };
}

/// The v1 catalog, in display order.
static BUILTINS: &[Builtin] = &[
    builtin!(
        "shipping-4x6",
        "Shipping label (4×6 in)",
        "Carrier shipping label with addresses, order barcode and tracking QR.",
        101_600,
        152_400,
        DieCut,
        "shipping-4x6"
    ),
    builtin!(
        "shipping-100x150",
        "Shipping label (100×150 mm)",
        "Carrier shipping label for 100×150 mm stock.",
        100_000,
        150_000,
        DieCut,
        "shipping-100x150"
    ),
    builtin!(
        "return-address",
        "Return address",
        "Compact return address block.",
        50_000,
        25_000,
        DieCut,
        "return-address"
    ),
    builtin!(
        "password",
        "Password / credential",
        "Credential label: account, user and concealed secret.",
        70_000,
        35_000,
        DieCut,
        "password"
    ),
    builtin!(
        "wifi",
        "Wi-Fi access",
        "Wi-Fi join credentials as a QR code.",
        50_000,
        30_000,
        DieCut,
        "wifi"
    ),
    builtin!(
        "wifi-card-50x80",
        "Wi-Fi card (50×80 mm)",
        "Wi-Fi name, password and a join QR code on a full card.",
        50_000,
        80_000,
        DieCut,
        "wifi-card-50x80"
    ),
    builtin!(
        "recovery-codes-50x80",
        "Recovery codes (50×80 mm)",
        "Two-step recovery codes card: service, account, four code groups and the print date.",
        50_000,
        80_000,
        DieCut,
        "recovery-codes-50x80"
    ),
    builtin!(
        "recovery-codes-50x30",
        "Recovery codes (50×30 mm)",
        "Compact two-step recovery codes: service and two code groups.",
        50_000,
        30_000,
        DieCut,
        "recovery-codes-50x30"
    ),
    builtin!(
        "router-admin-50x30",
        "Router admin login (50×30 mm)",
        "Device address, admin user and password for a router or other device.",
        50_000,
        30_000,
        DieCut,
        "router-admin-50x30"
    ),
    builtin!(
        "shared-account-40x30",
        "Shared account (40×30 mm)",
        "Service, user and password for an account a household or office shares.",
        40_000,
        30_000,
        DieCut,
        "shared-account-40x30"
    ),
    builtin!(
        "key-reference-40x30",
        "SSH or API key reference (40×30 mm)",
        "Where a key is kept, its type and fingerprint. The key itself is never printed.",
        40_000,
        30_000,
        DieCut,
        "key-reference-40x30"
    ),
    builtin!(
        "qr-only",
        "QR code only",
        "A single QR code with a caption.",
        40_000,
        40_000,
        DieCut,
        "qr-only"
    ),
    builtin!(
        "food-prep",
        "Food prep",
        "Prepared-on / use-by date label for kitchen containers.",
        50_000,
        25_000,
        DieCut,
        "food-prep"
    ),
    builtin!(
        "food-retail-us",
        "Food label, ingredients and allergens (English, month-first date)",
        "Food label with product, net weight, ingredients, allergens, lot and a month-first best-by date.",
        100_000,
        50_000,
        DieCut,
        "food-retail-us"
    ),
    builtin!(
        "food-retail-eu",
        "Food label, ingredients and allergens (English, day-first date)",
        "Food label with product, net quantity, ingredients, allergens, lot and a day-first best-before date.",
        100_000,
        50_000,
        DieCut,
        "food-retail-eu"
    ),
    builtin!(
        "food-retail-br",
        "Food label, ingredients and allergens (Portuguese)",
        "Food label in Portuguese with product, net content, ingredients, allergens, lot and a day-first expiry date.",
        100_000,
        50_000,
        DieCut,
        "food-retail-br"
    ),
    builtin!(
        "asset-tag",
        "Asset tag",
        "Barcode + QR asset tag with id and owner.",
        50_000,
        25_000,
        DieCut,
        "asset-tag"
    ),
    builtin!(
        "product-price",
        "Product / price",
        "Shelf/price tag with SKU barcode.",
        50_000,
        35_000,
        DieCut,
        "product-price"
    ),
    builtin!(
        "file-folder",
        "File folder",
        "Folder spine/face label.",
        30_000,
        90_000,
        DieCut,
        "file-folder"
    ),
    builtin!(
        "name-badge",
        "Name badge",
        "Event name badge with QR check-in code.",
        62_000,
        100_000,
        DieCut,
        "name-badge"
    ),
];

/// All built-in templates.
pub fn list() -> &'static [TemplateInfo] {
    static INFOS: std::sync::OnceLock<Box<[TemplateInfo]>> = std::sync::OnceLock::new();
    INFOS
        .get_or_init(|| BUILTINS.iter().map(|b| b.info).collect())
        .as_ref()
}

/// Parse a built-in template by full id (`builtin:shipping-4x6`). The parsed document
/// is validated by the crate's tests; callers should run `Engine::check` for
/// template-level issues and re-validate after modifying the document.
pub fn get(id: &str) -> Option<LabelDocument> {
    let builtin = BUILTINS.iter().find(|b| b.info.id == id)?;
    let value: serde_json::Value = serde_json::from_str(builtin.document).ok()?;
    LabelDocument::from_json_value(value).ok()
}

/// Sample merge data for a built-in template (`Record`), by full id. UIs can use this
/// to render a preview without asking the user for data first.
pub fn sample(id: &str) -> Option<crate::Record> {
    let builtin = BUILTINS.iter().find(|b| b.info.id == id)?;
    serde_json::from_str(builtin.sample).ok()
}

/// A minimal valid one-element template for unit tests.
#[cfg(test)]
pub(crate) fn test_template() -> LabelDocument {
    let value: serde_json::Value =
        serde_json::from_str(include_str!("../templates/samples/hello.json"))
            .expect("hello.json parses");
    LabelDocument::from_json_value(value).expect("hello.json is a valid document")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_parses_and_validates() {
        for b in BUILTINS {
            let doc = get(b.info.id).unwrap_or_else(|| panic!("{} parses", b.info.id));
            assert_eq!(
                doc.validate(),
                Vec::<String>::new(),
                "{} passes validate()",
                b.info.id
            );
            assert!(doc.meta.template, "{} is marked template", b.info.id);
            assert_eq!(
                doc.media.size, b.info.size,
                "{} size matches the catalog",
                b.info.id
            );
        }
    }

    #[test]
    fn samples_are_records() {
        for b in BUILTINS {
            let record = sample(b.info.id).unwrap_or_else(|| panic!("{} sample parses", b.info.id));
            let _ = record;
        }
    }

    #[test]
    fn list_matches_catalog() {
        let list = list();
        assert_eq!(list.len(), BUILTINS.len());
        for (info, b) in list.iter().zip(BUILTINS) {
            assert_eq!(info.id, b.info.id);
        }
    }

    #[test]
    fn unknown_id_is_none() {
        assert!(get("builtin:nope").is_none());
        assert!(get("shipping-4x6").is_none());
    }
}
