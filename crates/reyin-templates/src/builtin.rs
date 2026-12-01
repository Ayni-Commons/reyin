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
        "Food retail (US FDA)",
        "US food label with the FDA-required fields.",
        100_000,
        50_000,
        DieCut,
        "food-retail-us"
    ),
    builtin!(
        "food-retail-eu",
        "Food retail (EU 1169/2011)",
        "EU food information label (Regulation 1169/2011 fields).",
        100_000,
        50_000,
        DieCut,
        "food-retail-eu"
    ),
    builtin!(
        "food-retail-br",
        "Food retail (Brazil ANVISA)",
        "Brazilian food label (ANVISA RDC 429/2020 fields).",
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
