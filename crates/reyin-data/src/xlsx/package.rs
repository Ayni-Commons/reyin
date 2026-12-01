//! The package layer: content types, relationships, part names and the part
//! allowlist (F1-111, F1-115 to F1-117, F1-173, F1-039).
//!
//! Package metadata is matched by exact whole-string URIs and content types,
//! never by suffix. A relationship `Target` is resolved by one function
//! ([`resolve`]) and must equal one zip entry name exactly; control
//! characters, `%`, `?`, `#` and backslashes are refused, so no two parsers
//! can disagree on what a target names. Every zip entry is classified: read,
//! ignored by name, or an error.

use std::io::Read;

use super::allow::Part;
use super::walk::{Step, Walker};
use super::xml::XmlReader;
use crate::error::{DataError, codes};
use crate::table::{Format, LimitKind};

const OD_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";
const OD_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships/";

pub(super) const CT_WORKBOOK: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml";
pub(super) const CT_WORKSHEET: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";
pub(super) const CT_SST: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml";
pub(super) const CT_STYLES: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml";
pub(super) const CT_RELS: &str = "application/vnd.openxmlformats-package.relationships+xml";

/// The relationship types the reader follows.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum RelType {
    OfficeDocument,
    Worksheet,
    SharedStrings,
    Styles,
    /// Any other type: only a part that F1-111 ignores by name may be behind it.
    Other,
}

/// Classify a relationship type by exact whole-string URI (F1-173).
pub(super) fn rel_type(ty: &str) -> RelType {
    let tail = ty
        .strip_prefix(OD_TRANSITIONAL)
        .or_else(|| ty.strip_prefix(OD_STRICT));
    match tail {
        Some("officeDocument") => RelType::OfficeDocument,
        Some("worksheet") => RelType::Worksheet,
        Some("sharedStrings") => RelType::SharedStrings,
        Some("styles") => RelType::Styles,
        _ => RelType::Other,
    }
}

fn target_error(what: &'static str) -> DataError {
    DataError::format(codes::XLSX_TARGET, what, None, None)
}

fn content_type_error(what: &'static str) -> DataError {
    DataError::format(codes::XLSX_CONTENT_TYPE, what, None, None)
}

fn unsupported_format() -> DataError {
    DataError::format(
        codes::FORMAT_UNSUPPORTED,
        "encrypted, legacy, binary and macro-enabled workbooks are not supported; save as XLSX or CSV",
        None,
        None,
    )
}

fn limit(what: LimitKind, value: u64) -> DataError {
    DataError::TooLarge {
        what,
        limit: value,
        format: Some(Format::Xlsx),
        row_no: None,
    }
}

/// A content type that makes the file a macro-enabled or binary workbook (F1-039).
pub(super) fn is_macro_or_binary(ct: &str) -> bool {
    let l = ct.to_ascii_lowercase();
    l.contains("macroenabled") || l.contains("vbaproject") || l.contains("sheet.binary")
}

/// The content types of the package.
#[derive(Debug, Default)]
pub(super) struct ContentTypes {
    defaults: Vec<(String, String)>,
    overrides: Vec<(String, String)>,
}

impl ContentTypes {
    /// The content type of the part `name` (no leading slash): an override by
    /// part name, else a default by extension; names compare case-insensitively.
    pub(super) fn type_of(&self, name: &str) -> Option<&str> {
        let part = format!("/{name}");
        if let Some((_, ct)) = self
            .overrides
            .iter()
            .find(|(p, _)| p.eq_ignore_ascii_case(&part))
        {
            return Some(ct);
        }
        let ext = name.rsplit_once('.').map(|(_, e)| e)?;
        self.defaults
            .iter()
            .find(|(e, _)| e.eq_ignore_ascii_case(ext))
            .map(|(_, ct)| ct.as_str())
    }
}

/// Read `[Content_Types].xml`.
pub(super) fn read_content_types<R: Read>(
    rd: &mut XmlReader<'_, R>,
    max_entries: usize,
) -> Result<ContentTypes, DataError> {
    let mut walk = Walker::new(Part::ContentTypes);
    let mut ct = ContentTypes::default();
    loop {
        match walk.next(rd)? {
            Step::Done => return Ok(ct),
            Step::Open(spec) => {
                let e = rd.element();
                match spec.name {
                    "Default" => {
                        let (Some(ext), Some(ty)) = (e.get("Extension"), e.get("ContentType"))
                        else {
                            return Err(content_type_error(
                                "a Default needs Extension and ContentType",
                            ));
                        };
                        if ext.is_empty() || ext.contains(['/', '.']) {
                            return Err(content_type_error("an invalid Default extension"));
                        }
                        if ct.defaults.iter().any(|(x, _)| x.eq_ignore_ascii_case(ext)) {
                            return Err(content_type_error("a Default extension is repeated"));
                        }
                        if is_macro_or_binary(ty) {
                            return Err(unsupported_format());
                        }
                        ct.defaults.push((ext.to_owned(), ty.to_owned()));
                    }
                    "Override" => {
                        let (Some(name), Some(ty)) = (e.get("PartName"), e.get("ContentType"))
                        else {
                            return Err(content_type_error(
                                "an Override needs PartName and ContentType",
                            ));
                        };
                        if !name.starts_with('/') {
                            return Err(content_type_error(
                                "an Override part name must start with /",
                            ));
                        }
                        if ct
                            .overrides
                            .iter()
                            .any(|(x, _)| x.eq_ignore_ascii_case(name))
                        {
                            return Err(content_type_error("an Override part name is repeated"));
                        }
                        if is_macro_or_binary(ty) {
                            return Err(unsupported_format());
                        }
                        ct.overrides.push((name.to_owned(), ty.to_owned()));
                    }
                    _ => {}
                }
                if ct.defaults.len() + ct.overrides.len() > max_entries {
                    return Err(limit(LimitKind::ZipEntries, max_entries as u64));
                }
            }
            Step::Close(_) | Step::Text => {}
        }
    }
}

/// One relationship.
#[derive(Debug, Clone)]
pub(super) struct Rel {
    pub id: String,
    pub ty: RelType,
    pub target: String,
    pub external: bool,
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}

/// Read a relationships part (F1-116).
pub(super) fn read_rels<R: Read>(
    rd: &mut XmlReader<'_, R>,
    max_entries: usize,
) -> Result<Vec<Rel>, DataError> {
    let mut walk = Walker::new(Part::Rels);
    let mut rels: Vec<Rel> = Vec::new();
    loop {
        match walk.next(rd)? {
            Step::Done => return Ok(rels),
            Step::Open(spec) if spec.name == "Relationship" => {
                let e = rd.element();
                let (Some(id), Some(ty), Some(target)) =
                    (e.get("Id"), e.get("Type"), e.get("Target"))
                else {
                    return Err(target_error("a Relationship needs Id, Type and Target"));
                };
                if id.is_empty() || has_control(id) || has_control(target) || has_control(ty) {
                    return Err(target_error("a relationship holds a control character"));
                }
                let external = match e.get("TargetMode") {
                    None | Some("Internal") => false,
                    Some("External") => true,
                    Some(_) => return Err(target_error("an unknown TargetMode")),
                };
                if rels.iter().any(|r| r.id == id) {
                    return Err(target_error("a relationship id is repeated"));
                }
                if rels.len() >= max_entries {
                    return Err(limit(LimitKind::ZipEntries, max_entries as u64));
                }
                rels.push(Rel {
                    id: id.to_owned(),
                    ty: rel_type(ty),
                    target: target.to_owned(),
                    external,
                });
            }
            _ => {}
        }
    }
}

/// Resolve `target` from the folder `dir` (no leading or trailing slash, may
/// be empty) to a package path (F1-116). `%`, `?`, `#`, backslashes and
/// control characters are refused; `.` and `..` are resolved lexically and a
/// result outside the package is an error.
pub(super) fn resolve(dir: &str, target: &str) -> Result<String, DataError> {
    if target.is_empty()
        || has_control(target)
        || target.contains(['%', '?', '#', '\\'])
        || !target.is_ascii()
    {
        return Err(target_error("a relationship target is not accepted"));
    }
    let (absolute, path) = match target.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, target),
    };
    let mut segments: Vec<&str> = if absolute {
        Vec::new()
    } else {
        dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in path.split('/') {
        match seg {
            "" => return Err(target_error("a relationship target has an empty segment")),
            "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(target_error("a relationship target leaves the package"));
                }
            }
            s => segments.push(s),
        }
    }
    if segments.is_empty() {
        return Err(target_error("a relationship target is empty"));
    }
    Ok(segments.join("/"))
}

/// The folder of a part name (`xl/workbook.xml` gives `xl`).
pub(super) fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// The relationships part of `path`: `xl/workbook.xml` has `xl/_rels/workbook.xml.rels`.
pub(super) fn rels_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((d, f)) => format!("{d}/_rels/{f}.rels"),
        None => format!("_rels/{path}.rels"),
    }
}

/// Parts that F1-111 ignores by name: never opened, never interpreted.
pub(super) fn is_ignored_part(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "docProps/",
        "xl/theme/",
        "xl/printerSettings/",
        "xl/media/",
        "xl/drawings/",
        "xl/tables/",
        "xl/externalLinks/",
        "xl/worksheets/_rels/",
        "customXml/",
        "xl/persons/",
        "xl/threadedComments/",
        "xl/richData/",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
        || name == "xl/calcChain.xml"
        || name == "xl/metadata.xml"
        || (name.starts_with("xl/comments") && name.ends_with(".xml"))
}

/// A part that makes the file macro-enabled or binary whatever points at it (F1-039).
pub(super) fn is_macro_part(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with("vbaproject.bin") || l == "xl/workbook.bin"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_variants() {
        assert_eq!(
            resolve("xl", "worksheets/sheet1.xml").unwrap(),
            "xl/worksheets/sheet1.xml"
        );
        assert_eq!(resolve("xl", "/xl/styles.xml").unwrap(), "xl/styles.xml");
        assert_eq!(
            resolve("xl/worksheets", "../styles.xml").unwrap(),
            "xl/styles.xml"
        );
        assert_eq!(resolve("", "xl/workbook.xml").unwrap(), "xl/workbook.xml");
        assert_eq!(resolve("xl", "./a.xml").unwrap(), "xl/a.xml");
        for bad in [
            "",
            "a%20b.xml",
            "a?x.xml",
            "a#b",
            "a\\b.xml",
            "a\nb",
            "a\tb",
            "../../x.xml",
            "..",
            "/../x.xml",
            "a//b",
            "é.xml",
            "a\u{c}b",
            "/",
        ] {
            assert!(resolve("xl", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rel_types_are_matched_by_whole_string() {
        let t = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
        assert_eq!(rel_type(t), RelType::Worksheet);
        assert_eq!(rel_type(&format!("{t}x")), RelType::Other);
        assert_eq!(rel_type(&format!("x{t}")), RelType::Other);
        assert_eq!(
            rel_type("http://purl.oclc.org/ooxml/officeDocument/relationships/styles"),
            RelType::Styles
        );
        assert_eq!(rel_type("worksheet"), RelType::Other);
    }

    #[test]
    fn part_names() {
        assert_eq!(rels_of("xl/workbook.xml"), "xl/_rels/workbook.xml.rels");
        assert_eq!(rels_of("workbook.xml"), "_rels/workbook.xml.rels");
        assert_eq!(dir_of("xl/worksheets/sheet1.xml"), "xl/worksheets");
        assert!(is_ignored_part("docProps/core.xml"));
        assert!(is_ignored_part("xl/comments1.xml"));
        assert!(!is_ignored_part("xl/pivotCache/pivotCacheDefinition1.xml"));
        assert!(!is_ignored_part("xl/Theme/theme1.xml"));
        assert!(is_macro_part("xl/vbaProject.bin"));
        assert!(is_macro_or_binary(
            "application/vnd.ms-excel.sheet.macroEnabled.main+xml"
        ));
        assert!(!is_macro_or_binary(CT_WORKBOOK));
    }
}
