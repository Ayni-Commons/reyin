//! The allowlist as one constant table (F1-114, F1-160 to F1-164).
//!
//! Every element the reader accepts is a row of [`SPECS`]. Elements are
//! matched by namespace URI and local name; attributes by (namespace, local
//! name) through their canonical key: an unprefixed attribute is `name`, the
//! document-relationships attribute is `r:id`, and an attribute of an
//! extension namespace is `<canonical prefix>:name` (`mc:Ignorable`,
//! `x14ac:dyDescent`, `xr:uid`), whatever prefix the file uses. Anything not
//! listed is a clear error naming the part, element or attribute; whole
//! subtrees are skipped only for the rows marked `opaque` (F1-161).
//!
//! The test `xlsx_allowlist_matches_spec` compares this table with the table
//! of the input-format specification, when the checkout carries it.

use super::xml::Ns;

/// Which namespace an element row belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Main,
    ContentTypes,
    PkgRels,
}

impl Kind {
    pub(super) fn matches(self, ns: Ns) -> bool {
        matches!(
            (self, ns),
            (Self::Main, Ns::Main)
                | (Self::ContentTypes, Ns::ContentTypes)
                | (Self::PkgRels, Ns::PkgRels)
        )
    }
}

/// One row of the allowlist.
#[derive(Debug)]
pub(super) struct Spec {
    pub name: &'static str,
    pub kind: Kind,
    /// Attributes the reader interprets.
    pub read: &'static [&'static str],
    /// Attributes accepted and never interpreted.
    pub ignored: &'static [&'static str],
    /// Element names (or `prefix:name` for extension elements) allowed as children.
    pub children: &'static [&'static str],
    /// Whether text is allowed directly inside.
    pub text: bool,
    /// An ignored-by-name element: consumed as an opaque subtree (F1-161).
    pub opaque: bool,
}

const fn el(
    name: &'static str,
    kind: Kind,
    read: &'static [&'static str],
    ignored: &'static [&'static str],
    children: &'static [&'static str],
    text: bool,
) -> Spec {
    Spec {
        name,
        kind,
        read,
        ignored,
        children,
        text,
        opaque: false,
    }
}

const fn opaque(name: &'static str) -> Spec {
    Spec {
        name,
        kind: Kind::Main,
        read: &[],
        ignored: &[],
        children: &[],
        text: false,
        opaque: true,
    }
}

use Kind::{ContentTypes, Main, PkgRels};

/// Extension elements accepted as opaque subtrees where a parent lists them (F1-162).
pub(super) const OPAQUE_EXT_ELEMENTS: &[&str] = &["mc:AlternateContent", "xr:revisionPtr"];

/// Extension attributes that are never accepted (F1-162).
pub(super) const FORBIDDEN_MC: &[&str] = &["MustUnderstand", "ProcessContent", "PreserveElements"];

const WORKBOOK_CHILDREN: &[&str] = &[
    "fileVersion",
    "fileSharing",
    "workbookPr",
    "workbookProtection",
    "bookViews",
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
    "calcPr",
    "webPublishing",
    "extLst",
    "mc:AlternateContent",
    "xr:revisionPtr",
];

const WORKSHEET_CHILDREN: &[&str] = &[
    "sheetPr",
    "dimension",
    "sheetViews",
    "sheetFormatPr",
    "cols",
    "sheetData",
    "sheetProtection",
    "autoFilter",
    "sortState",
    "mergeCells",
    "conditionalFormatting",
    "dataValidations",
    "hyperlinks",
    "printOptions",
    "pageMargins",
    "pageSetup",
    "headerFooter",
    "rowBreaks",
    "colBreaks",
    "drawing",
    "legacyDrawing",
    "tableParts",
    "ignoredErrors",
    "phoneticPr",
    "extLst",
    "mc:AlternateContent",
];

const STYLESHEET_CHILDREN: &[&str] = &[
    "numFmts",
    "cellXfs",
    "fonts",
    "fills",
    "borders",
    "cellStyleXfs",
    "cellStyles",
    "dxfs",
    "tableStyles",
    "colors",
    "extLst",
];

/// The whole allowlist. Names are unique, so a flat table is enough: the
/// `children` lists give the structure.
pub(super) static SPECS: &[Spec] = &[
    // [Content_Types].xml
    el(
        "Types",
        ContentTypes,
        &[],
        &[],
        &["Default", "Override"],
        false,
    ),
    el(
        "Default",
        ContentTypes,
        &["Extension", "ContentType"],
        &[],
        &[],
        false,
    ),
    el(
        "Override",
        ContentTypes,
        &["PartName", "ContentType"],
        &[],
        &[],
        false,
    ),
    // relationships parts
    el("Relationships", PkgRels, &[], &[], &["Relationship"], false),
    el(
        "Relationship",
        PkgRels,
        &["Id", "Type", "Target", "TargetMode"],
        &[],
        &[],
        false,
    ),
    // workbook
    el(
        "workbook",
        Main,
        &[],
        &["mc:Ignorable"],
        WORKBOOK_CHILDREN,
        false,
    ),
    el(
        "workbookPr",
        Main,
        &["date1904"],
        &[
            "codeName",
            "defaultThemeVersion",
            "filterPrivacy",
            "showObjects",
            "updateLinks",
            "saveExternalLinkValues",
            "autoCompressPictures",
            "backupFile",
            "dateCompatibility",
            "checkCompatibility",
            "showBorderUnselectedTables",
            "showInkAnnotation",
            "hidePivotFieldList",
            "promptedSolutions",
            "publishItems",
            "refreshAllConnections",
            "showPivotChartFilter",
            "allowRefreshQuery",
        ],
        &[],
        false,
    ),
    el("sheets", Main, &[], &[], &["sheet"], false),
    el(
        "sheet",
        Main,
        &["name", "sheetId", "r:id", "state"],
        &[],
        &[],
        false,
    ),
    opaque("fileVersion"),
    opaque("fileSharing"),
    opaque("workbookProtection"),
    opaque("bookViews"),
    opaque("functionGroups"),
    opaque("externalReferences"),
    opaque("definedNames"),
    opaque("calcPr"),
    opaque("webPublishing"),
    // worksheet
    el(
        "worksheet",
        Main,
        &[],
        &["mc:Ignorable", "xr:uid"],
        WORKSHEET_CHILDREN,
        false,
    ),
    el("dimension", Main, &["ref"], &[], &[], false),
    opaque("sheetPr"),
    el(
        "sheetFormatPr",
        Main,
        &[],
        &[
            "defaultRowHeight",
            "baseColWidth",
            "defaultColWidth",
            "customHeight",
            "zeroHeight",
            "thickTop",
            "thickBottom",
            "outlineLevelRow",
            "outlineLevelCol",
            "x14ac:dyDescent",
        ],
        &[],
        false,
    ),
    el("cols", Main, &[], &[], &["col"], false),
    el(
        "col",
        Main,
        &["min", "max", "hidden"],
        &[
            "width",
            "style",
            "customWidth",
            "bestFit",
            "outlineLevel",
            "collapsed",
            "phonetic",
        ],
        &[],
        false,
    ),
    el("sheetData", Main, &[], &[], &["row"], false),
    el(
        "row",
        Main,
        &["r", "hidden"],
        &[
            "spans",
            "ht",
            "customHeight",
            "s",
            "customFormat",
            "outlineLevel",
            "collapsed",
            "thickTop",
            "thickBot",
            "ph",
            "x14ac:dyDescent",
        ],
        &["c"],
        false,
    ),
    el(
        "c",
        Main,
        &["r", "s", "t"],
        &["cm", "vm", "ph"],
        &["f", "v", "is"],
        false,
    ),
    el(
        "f",
        Main,
        &[],
        &[
            "t", "ref", "si", "ca", "aca", "bx", "dt2D", "dtr", "del1", "del2", "r1", "r2",
        ],
        &[],
        true,
    ),
    el("v", Main, &[], &[], &[], true),
    el(
        "is",
        Main,
        &[],
        &[],
        &["t", "r", "rPh", "phoneticPr"],
        false,
    ),
    el(
        "si",
        Main,
        &[],
        &[],
        &["t", "r", "rPh", "phoneticPr"],
        false,
    ),
    el("t", Main, &[], &[], &[], true),
    el("r", Main, &[], &[], &["rPr", "t"], false),
    opaque("rPr"),
    opaque("rPh"),
    opaque("phoneticPr"),
    el("mergeCells", Main, &[], &["count"], &["mergeCell"], false),
    el("mergeCell", Main, &["ref"], &[], &[], false),
    opaque("sheetViews"),
    opaque("sheetProtection"),
    opaque("autoFilter"),
    opaque("sortState"),
    opaque("conditionalFormatting"),
    opaque("dataValidations"),
    opaque("hyperlinks"),
    opaque("printOptions"),
    opaque("pageMargins"),
    opaque("pageSetup"),
    opaque("headerFooter"),
    opaque("rowBreaks"),
    opaque("colBreaks"),
    opaque("drawing"),
    opaque("legacyDrawing"),
    opaque("tableParts"),
    opaque("ignoredErrors"),
    opaque("extLst"),
    // shared strings
    el("sst", Main, &[], &["count", "uniqueCount"], &["si"], false),
    // styles
    el(
        "styleSheet",
        Main,
        &[],
        &["mc:Ignorable"],
        STYLESHEET_CHILDREN,
        false,
    ),
    el("numFmts", Main, &[], &["count"], &["numFmt"], false),
    el("numFmt", Main, &["numFmtId", "formatCode"], &[], &[], false),
    el("cellXfs", Main, &[], &["count"], &["xf"], false),
    el(
        "xf",
        Main,
        &["numFmtId"],
        &[
            "fontId",
            "fillId",
            "borderId",
            "xfId",
            "applyNumberFormat",
            "applyFont",
            "applyFill",
            "applyBorder",
            "applyAlignment",
            "applyProtection",
            "pivotButton",
            "quotePrefix",
        ],
        &["alignment", "protection", "extLst"],
        false,
    ),
    opaque("alignment"),
    opaque("protection"),
    opaque("fonts"),
    opaque("fills"),
    opaque("borders"),
    opaque("cellStyleXfs"),
    opaque("cellStyles"),
    opaque("dxfs"),
    opaque("tableStyles"),
    opaque("colors"),
];

/// The row for `name` in namespace kind `ns`.
pub(super) fn find(name: &str, ns: Ns) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.name == name && s.kind.matches(ns))
}

/// The root element of each part kind.
pub(super) fn root_name(part: Part) -> &'static str {
    match part {
        Part::ContentTypes => "Types",
        Part::Rels => "Relationships",
        Part::Workbook => "workbook",
        Part::Sheet => "worksheet",
        Part::Sst => "sst",
        Part::Styles => "styleSheet",
    }
}

/// The part kinds the reader parses.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Part {
    ContentTypes,
    Rels,
    Workbook,
    Sheet,
    Sst,
    Styles,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The format specification, when this checkout carries it (source snapshots may not).
    fn spec_text() -> Option<String> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/standards/tabular-input-formats.md");
        let text = std::fs::read_to_string(p).ok();
        if text.is_none() {
            eprintln!("skipped: the format specification is not in this checkout");
        }
        text
    }

    /// The backticked tokens of a markdown cell.
    fn ticks(cell: &str) -> Vec<String> {
        cell.split('`')
            .enumerate()
            .filter(|(i, _)| i % 2 == 1)
            .map(|(_, t)| t.to_owned())
            .collect()
    }

    /// The rows of the F1-160 table: (elements, read tokens, ignored tokens, children tokens, ignored is "all", opaque).
    struct Row {
        elements: Vec<String>,
        read: BTreeSet<String>,
        ignored: BTreeSet<String>,
        children: BTreeSet<String>,
        all_ignored: bool,
    }

    fn rows() -> Option<Vec<Row>> {
        let text = spec_text()?;
        let start = text.find("| Part and element |").expect("F1-160 table");
        let mut out = Vec::new();
        for line in text[start..].lines().skip(2) {
            if !line.starts_with('|') {
                break;
            }
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            assert_eq!(cells.len(), 4, "{line}");
            let elements: Vec<String> = ticks(cells[0])
                .into_iter()
                .filter(|t| !t.ends_with(".xml"))
                .collect();
            let strip = |c: &str, own: &[String]| -> BTreeSet<String> {
                // Parenthetical remarks ("taken as written, whether or not `applyNumberFormat` is set") name no attribute.
                let mut plain = String::new();
                let mut depth = 0u32;
                for ch in c.chars() {
                    match ch {
                        '(' => depth += 1,
                        ')' => depth = depth.saturating_sub(1),
                        _ if depth == 0 => plain.push(ch),
                        _ => {}
                    }
                }
                ticks(&plain)
                    .into_iter()
                    .filter(|t| !own.contains(t) && t != "xml:space" && t != "xmlns")
                    .collect()
            };
            out.push(Row {
                read: strip(cells[1], &elements),
                ignored: strip(cells[2], &elements),
                children: strip(cells[3], &elements),
                all_ignored: cells[2].trim() == "all",
                elements,
            });
        }
        Some(out)
    }

    fn norm(t: &str) -> String {
        // The table writes `mc:Ignorable`, `x14ac:dyDescent`, `xr:uid`, `r:id` with the canonical prefixes already.
        t.to_owned()
    }

    #[test]
    fn xlsx_allowlist_matches_spec() {
        let Some(rows) = rows() else { return };
        assert!(rows.len() >= 25);
        // Every element of the specification table is in the code table, and the opaque ones are opaque.
        for r in &rows {
            let code: Vec<&Spec> = r
                .elements
                .iter()
                .map(|e| {
                    SPECS.iter().find(|s| s.name == e).unwrap_or_else(|| {
                        panic!("{e} is in the spec table but not in the code table")
                    })
                })
                .collect();
            if r.all_ignored {
                assert!(
                    code.iter().all(|s| s.opaque),
                    "{:?} are opaque in the spec",
                    r.elements
                );
                continue;
            }
            // Attributes: the union of the row equals the union of its elements in code.
            let spec_attrs: BTreeSet<String> = r.read.union(&r.ignored).map(|t| norm(t)).collect();
            let code_attrs: BTreeSet<String> = code
                .iter()
                .flat_map(|s| s.read.iter().chain(s.ignored.iter()))
                .map(|t| (*t).to_owned())
                .collect();
            assert_eq!(spec_attrs, code_attrs, "attributes of {:?}", r.elements);
            // Read attributes match too.
            let code_read: BTreeSet<String> = code
                .iter()
                .flat_map(|s| s.read.iter())
                .map(|t| (*t).to_owned())
                .collect();
            let spec_read: BTreeSet<String> = r.read.iter().map(|t| norm(t)).collect();
            assert_eq!(spec_read, code_read, "read attributes of {:?}", r.elements);
            // Children: what the specification names is allowed; the code allows nothing more than the spec
            // and the ignored-by-name lists of F1-112, F1-113 and F1-134.
            let code_children: BTreeSet<String> = code
                .iter()
                .flat_map(|s| s.children.iter())
                .map(|t| (*t).to_owned())
                .collect();
            for c in &r.children {
                if c.contains(' ')
                    || c.chars().next().is_some_and(|ch| ch.is_uppercase()) && c.len() < 2
                {
                    continue;
                }
                assert!(
                    code_children.contains(c),
                    "{c} is a child in the spec row {:?}",
                    r.elements
                );
            }
        }
    }

    /// The names the specification lists as ignored by name in F1-112, F1-113 and F1-134, and the
    /// opaque children of the `xf` row ("`xf` holds `alignment`, `protection`, `extLst` (opaque)").
    fn ignored_by_name() -> Option<BTreeSet<String>> {
        let text = spec_text()?;
        let mut names: BTreeSet<String> = BTreeSet::new();
        for (marker, end) in [
            ("**Ignored by name:** `fileVersion`", "Anything else"),
            ("**Ignored by name:** `sheetViews`", "Anything else"),
            (
                "**Ignored by name (counted, never copied):**",
                "Anything else",
            ),
        ] {
            let i = text.find(marker).unwrap_or_else(|| panic!("{marker}"));
            let j = text[i..].find(end).map(|j| i + j).unwrap();
            names.extend(ticks(&text[i..j]));
        }
        names.extend(["sheetPr", "alignment", "protection"].map(str::to_owned));
        Some(names)
    }

    #[test]
    fn xlsx_ignored_by_name_lists_are_opaque() {
        let Some(names) = ignored_by_name() else {
            return;
        };
        assert!(names.len() > 30);
        for n in &names {
            let s = SPECS
                .iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n} is ignored by name in the spec"));
            // `sheetFormatPr` is "ignored" by attributes but has no subtree to skip.
            assert!(s.opaque || n == "sheetFormatPr", "{n} must be opaque");
        }
        // And the code has no opaque element the specification does not list.
        let table_opaque: BTreeSet<String> = rows()
            .unwrap_or_default()
            .iter()
            .filter(|r| r.all_ignored)
            .flat_map(|r| r.elements.clone())
            .collect();
        for s in SPECS.iter().filter(|s| s.opaque) {
            assert!(
                names.contains(s.name) || table_opaque.contains(s.name),
                "{} is opaque in the code but not listed in the specification",
                s.name
            );
        }
    }

    /// F1-164, the reverse direction: nothing in the code table is missing from the specification, and the
    /// code allows no child the specification does not name for that row.
    #[test]
    fn xlsx_allowlist_code_table_is_in_the_spec() {
        let Some(rows) = rows() else { return };
        let Some(named) = ignored_by_name() else {
            return;
        };
        let spec_elements: BTreeSet<String> =
            rows.iter().flat_map(|r| r.elements.clone()).collect();
        for s in SPECS {
            assert!(
                spec_elements.contains(s.name) || named.contains(s.name),
                "{} is in the code table but not in the specification",
                s.name
            );
        }
        // The one child F1-113 lists for a worksheet that the F1-160 row leaves out.
        let documented_extra = [("worksheet", "phoneticPr")];
        for r in rows.iter().filter(|r| !r.all_ignored) {
            let mut allowed: BTreeSet<&str> = r.children.iter().map(String::as_str).collect();
            allowed.extend(r.elements.iter().map(String::as_str));
            allowed.extend(named.iter().map(String::as_str));
            for e in &r.elements {
                let s = SPECS.iter().find(|s| s.name == e).unwrap();
                for c in s.children {
                    assert!(
                        allowed.contains(c) || documented_extra.contains(&(s.name, *c)),
                        "{c} is allowed under {} in the code but the specification does not name it",
                        s.name
                    );
                }
            }
        }
    }

    #[test]
    fn names_are_unique_and_every_child_has_a_row() {
        let mut seen = BTreeSet::new();
        for s in SPECS {
            assert!(seen.insert(s.name), "{} appears twice", s.name);
        }
        for s in SPECS {
            for c in s.children {
                if OPAQUE_EXT_ELEMENTS.contains(c) {
                    continue;
                }
                assert!(
                    SPECS.iter().any(|x| x.name == *c),
                    "child {c} of {} has no row",
                    s.name
                );
            }
        }
    }

    /// The extension namespaces of F1-114: eleven URIs, no more (F1-114).
    #[test]
    fn xlsx_extension_namespaces_match_spec() {
        let Some(text) = spec_text() else { return };
        let i = text
            .find("The extension namespaces that may appear")
            .expect("F1-114");
        let j = text[i..]
            .find("The list is a constant")
            .map(|j| i + j)
            .unwrap();
        let ticked = ticks(&text[i..j]);
        // `http://schemas.openxmlformats.org/markup-compatibility/2006` plus ten `.../NNNN/..` suffixes under the Microsoft base.
        assert!(
            ticked
                .iter()
                .any(|t| t == "http://schemas.openxmlformats.org/markup-compatibility/2006")
        );
        let base = "http://schemas.microsoft.com/office/spreadsheetml";
        let uris: Vec<String> = ticked
            .iter()
            .filter_map(|t| {
                t.strip_prefix(".../")
                    .map(|r| format!("{base}/{r}"))
                    .or_else(|| (t.starts_with(base) && t != base).then(|| t.clone()))
            })
            .collect();
        assert_eq!(uris.len(), 10);
        for uri in uris {
            assert!(
                !matches!(super::super::xml::classify_ns(&uri), Ns::Other),
                "{uri} is in the spec but not an extension namespace in the code"
            );
        }
    }
}
