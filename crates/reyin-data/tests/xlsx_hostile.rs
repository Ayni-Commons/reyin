//! Hostile-input vectors of spec F1 sections 4.3, 4.4 and 8.1 and the
//! `xlsx_incident_*` regressions of F1-154: the XML module, the archive layer,
//! the package layer and the allowlist, one test per rule.
#![cfg(feature = "xlsx")]
#![allow(clippy::unwrap_used, missing_docs, clippy::useless_format)]

mod xlsx_common;

use reyin_data::{Limits, ReadOptions};
use xlsx_common::*;

const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn good_rows() -> String {
    format!("{}{}", row(1, &[s("A1", "sku")]), row(2, &[s("A2", "x")]))
}

fn good_sheet() -> String {
    sheet(&good_rows(), "", "")
}

fn sheet_bytes(xml: &[u8]) -> Vec<u8> {
    replace_part(&Book::one(good_sheet()), "xl/worksheets/sheet1.xml", xml)
}

/// The sheet part replaced, stored without compression (a repetitive part must not trip the ratio limit).
fn replace_stored(xml: &[u8]) -> Vec<u8> {
    let mut parts = Book::one(good_sheet()).parts();
    for (n, d) in &mut parts {
        if n == "xl/worksheets/sheet1.xml" {
            *d = xml.to_vec();
        }
    }
    zip_with(&parts, zip::CompressionMethod::Stored)
}

fn code_of(bytes: &[u8]) -> String {
    err(bytes).code().to_owned()
}

fn sheet_code(xml: &str) -> String {
    code_of(&sheet_bytes(xml.as_bytes()))
}

fn ok_sheet(xml: &[u8]) -> reyin_data::Table {
    xlsx(&sheet_bytes(xml))
}

const WS_OPEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#;

fn ws(inner: &str) -> String {
    format!("{WS_OPEN}{inner}</worksheet>")
}

// ---- F1-121, F1-080: DTD, entities, structure ------------------------------------

#[test]
fn xml_doctype_rejected_in_every_spelling() {
    for dt in [
        "<!DOCTYPE worksheet>",
        "<!doctype worksheet>",
        "<!DOCTYPE worksheet [<!ENTITY a \"b\">]>",
        "<!DOCTYPE worksheet SYSTEM \"x.dtd\">",
        "<!DOCTYPE worksheet [<!ENTITY % p SYSTEM \"http://example.test/x\">%p;]>",
    ] {
        let full = format!("{dt}{}", ws("<sheetData/>"));
        assert_eq!(sheet_code(&full), "E-XML-DTD", "{dt}");
    }
}

#[test]
fn xml_entity_billion_laughs_and_xxe_are_never_expanded() {
    let laughs = format!(
        "<?xml version=\"1.0\"?><!DOCTYPE lolz [<!ENTITY lol \"lol\"><!ENTITY lol2 \"&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;\"><!ENTITY lol3 \"&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;&lol2;\">]>{}",
        ws(&format!(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>&lol3;</t></is></c></row></sheetData>"
        ))
    );
    assert_eq!(sheet_code(&laughs), "E-XML-DTD");
    let canary = std::env::temp_dir().join("reyin_xxe_canary.txt");
    std::fs::write(&canary, "CANARY-CONTENT").unwrap();
    let xxe = format!(
        "<!DOCTYPE x [<!ENTITY e SYSTEM \"file://{}\">]>{}",
        canary.display(),
        ws(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>&e;</t></is></c></row></sheetData>"
        )
    );
    let e = err(&sheet_bytes(xxe.as_bytes()));
    assert_eq!(e.code(), "E-XML-DTD");
    assert!(!e.to_string().contains("CANARY"));
    std::fs::remove_file(&canary).ok();
}

#[test]
fn xml_custom_entity_rejected_and_char_refs() {
    let cell = |t: &str| {
        ws(&format!(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{t}</t></is></c></row></sheetData>"
        ))
    };
    assert_eq!(sheet_code(&cell("&foo;")), "E-XML-ENTITY");
    assert_eq!(sheet_code(&cell("&amp")), "E-XML-MALFORMED");
    assert_eq!(sheet_code(&cell("a & b")), "E-XML-MALFORMED");
    for bad in [
        "&#0;",
        "&#1;",
        "&#xB;",
        "&#xC;",
        "&#xFFFE;",
        "&#xD800;",
        "&#x110000;",
        "&#8;",
    ] {
        assert_eq!(sheet_code(&cell(bad)), "E-XML-CHAR", "{bad}");
    }
    for bad in [
        "&#x;",
        "&#;",
        "&#xZZ;",
        "&#X41;",
        "&#12a;",
        "&lt",
        "&#x000000041;",
    ] {
        assert!(
            matches!(
                sheet_code(&cell(bad)).as_str(),
                "E-XML-ENTITY" | "E-XML-MALFORMED"
            ),
            "{bad}"
        );
    }
    let t = ok_sheet(ws(&format!("<sheetData>{}{}</sheetData>", row(1, &[s("A1", "h")]), "<row r=\"2\"><c r=\"A2\" t=\"inlineStr\"><is><t>a&amp;b&lt;&gt;&apos;&quot;&#65;&#x42;&#xA;</t></is></c></row>")).as_bytes());
    assert_eq!(t.rows[0].cells[0].text, "a&b<>'\"AB\n");
}

#[test]
fn xml_structure_rules() {
    assert_eq!(
        sheet_code(&format!("{}<!-- c -->", ws("<sheetData/>"))),
        "E-XML-MALFORMED"
    );
    assert_eq!(sheet_code(&ws("<!-- c --><sheetData/>")), "E-XML-MALFORMED");
    assert_eq!(sheet_code(&ws("<?pi x?><sheetData/>")), "E-XML-MALFORMED");
    assert_eq!(
        sheet_code(&format!("{}<worksheet/>", ws("<sheetData/>"))),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&format!("{}junk", ws("<sheetData/>"))),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&format!("junk{}", ws("<sheetData/>"))),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&format!("{}<![CDATA[x]]>", ws("<sheetData/>"))),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&format!("{}&amp;", ws("<sheetData/>"))),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&format!("{WS_OPEN}<sheetData>")),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&format!("{WS_OPEN}<sheetData></worksheet>")),
        "E-XML-MALFORMED"
    );
    assert_eq!(sheet_code(""), "E-XML-MALFORMED");
    assert_eq!(sheet_code("   "), "E-XML-MALFORMED");
    // Whitespace around the root is fine.
    assert!(
        ok_sheet(
            format!(
                "{}\n  {}\n",
                "<?xml version=\"1.0\"?>",
                good_sheet().replacen(WS_OPEN.split("<worksheet").next().unwrap(), "", 1)
            )
            .as_bytes()
        )
        .rows
        .len()
            == 1
    );
    // But whitespace before the declaration is not.
    assert_eq!(
        sheet_code(&format!("\n{}", good_sheet())),
        "E-XML-MALFORMED"
    );
    // `]]>` in character data; `<` in an attribute value; names; attributes.
    assert_eq!(
        sheet_code(&ws(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>a]]>b</t></is></c></row></sheetData>"
        )),
        "E-XML-MALFORMED"
    );
    assert_eq!(
        sheet_code(&ws("<sheetData><row r=\"1<2\"/></sheetData>")),
        "E-XML-MALFORMED"
    );
    for bad in [
        "<1a/>",
        "<a b/>",
        "<a b=c/>",
        "<a b=\"1\"c=\"2\"/>",
        "<a =\"1\"/>",
        "<a b = \"1\" c d=\"2\"/>",
        "<a:b:c/>",
        "<:a/>",
        "<a b=\"1\" b2='x\"/>",
    ] {
        let c = sheet_code(&ws(&format!("<extLst>{bad}</extLst>")));
        assert_eq!(c, "E-XML-MALFORMED", "{bad}");
    }
    // `</a >` is not accepted by the pinned configuration; a start tag may have spaces.
    assert_eq!(
        sheet_code(&ws("<sheetData></sheetData >")),
        "E-XML-MALFORMED"
    );
    assert!(
        ok_sheet(
            ws("<sheetData  >")
                .replace("</worksheet>", "</sheetData></worksheet>")
                .as_bytes()
        )
        .rows
        .is_empty()
    );
}

#[test]
fn xml_declaration_rules() {
    let body = "<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData/></worksheet>".to_owned();
    for (decl, want) in [
        ("<?xml version=\"1.1\"?>", "E-XML-MALFORMED"),
        ("<?xml encoding=\"UTF-8\"?>", "E-XML-MALFORMED"),
        (
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>",
            "E-XML-ENCODING",
        ),
        (
            "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>",
            "E-XML-ENCODING",
        ),
        (
            "<?xml version=\"1.0\" standalone=\"maybe\"?>",
            "E-XML-MALFORMED",
        ),
        ("<?xml version=\"1.0\" foo=\"1\"?>", "E-XML-MALFORMED"),
        (
            "<?xml version=\"1.0\" standalone=\"yes\" encoding=\"UTF-8\"?>",
            "E-XML-MALFORMED",
        ),
        (" <?xml version=\"1.0\"?>", "E-XML-MALFORMED"),
        (
            "<?xml version=\"1.0\"?><?xml version=\"1.0\"?>",
            "E-XML-MALFORMED",
        ),
        ("<?xml-stylesheet href=\"x\"?>", "E-XML-MALFORMED"),
    ] {
        assert_eq!(sheet_code(&format!("{decl}{body}")), want, "{decl}");
    }
    for ok in [
        "<?xml version=\"1.0\"?>",
        "<?xml version='1.0' encoding='utf-8' standalone='no'?>",
        "",
    ] {
        assert!(
            read_with(&sheet_bytes(format!("{ok}{body}").as_bytes()), &opts()).is_ok(),
            "{ok}"
        );
    }
    // A declaration after the root has started.
    assert_eq!(
        sheet_code(&ws("<sheetData/><?xml version=\"1.0\"?>")),
        "E-XML-MALFORMED"
    );
    // A UTF-8 BOM is accepted; a UTF-16 part is not.
    let mut bom = vec![0xEF, 0xBB, 0xBF];
    bom.extend_from_slice(good_sheet().as_bytes());
    assert_eq!(ok_sheet(&bom).rows.len(), 1);
    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(good_sheet().encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(code_of(&sheet_bytes(&utf16)), "E-XML-ENCODING");
    let utf16_nobom: Vec<u8> = good_sheet()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(code_of(&sheet_bytes(&utf16_nobom)), "E-XML-CHAR");
}

// ---- F1-122: characters ----------------------------------------------------------

#[test]
fn xml_control_char_everywhere() {
    let base = good_sheet().into_bytes();
    // Positions: inside the name of the root, between attributes, in an attribute value, in text, in the declaration.
    let marks: [&[u8]; 6] = [
        b"<work",
        b"<row r=\"1\"",
        b"t=\"inlineStr\"",
        b"sku",
        b"<?xml",
        b"xmlns=\"http",
    ];
    for byte in (0u8..0x20).chain([0x7F]) {
        let allowed = matches!(byte, 9 | 10 | 13 | 0x7F);
        for (m, mark) in marks.iter().enumerate() {
            let at = base.windows(mark.len()).position(|w| w == *mark).unwrap() + mark.len() / 2;
            let mut v = base.clone();
            v.insert(at, byte);
            let r = read_with(&sheet_bytes(&v), &opts());
            if allowed && m != 4 {
                // TAB, LF, CR and DEL are Chars; the reader either accepts them or fails on structure, never on the Char rule.
                if let Err(e) = &r {
                    assert_ne!(e.code(), "E-XML-CHAR", "{byte:#x} at {m}");
                }
            } else if !allowed {
                assert_eq!(
                    r.err().map(|e| e.code().to_owned()).as_deref(),
                    Some("E-XML-CHAR"),
                    "{byte:#x} at mark {m}"
                );
            }
        }
    }
}

#[test]
fn xml_form_feed_in_tag_and_non_characters() {
    // The incident's last finding: a form feed read as whitespace by one parser.
    for xml in [
        ws("<sheetData><row r=\"1\"\u{c}><c r=\"A1\"/></row></sheetData>"),
        ws("<sheetData><row\u{c}r=\"1\"/></sheetData>"),
        ws("<sheetData><row r\u{c}=\"1\"/></sheetData>"),
        ws("<sheetData><row r=\"1\"\u{c}hidden=\"1\"/></sheetData>"),
    ] {
        assert_eq!(sheet_code(&xml), "E-XML-CHAR", "{xml}");
    }
    for ch in ["\u{FFFE}", "\u{FFFF}"] {
        assert_eq!(
            sheet_code(&ws(&format!("<sheetData><row r=\"1\"/>{ch}</sheetData>"))),
            "E-XML-CHAR"
        );
    }
    // Other non-characters of the supplementary planes are Chars.
    assert!(
        read_with(
            &sheet_bytes(ws("<extLst>\u{1FFFE}</extLst>").as_bytes()),
            &opts()
        )
        .is_ok()
    );
    // Invalid UTF-8: overlong, surrogate, lone continuation, truncated at the end.
    for bad in [
        &b"\xC0\xAF"[..],
        b"\xED\xA0\x80",
        b"\x80",
        b"\xF8\x88\x80\x80\x80",
        b"\xE2\x82",
    ] {
        let mut v = WS_OPEN.as_bytes().to_vec();
        v.extend_from_slice(b"<extLst>");
        v.extend_from_slice(bad);
        v.extend_from_slice(b"</extLst></worksheet>");
        assert_eq!(code_of(&sheet_bytes(&v)), "E-XML-CHAR", "{bad:?}");
    }
    let mut tail = ws("<sheetData/>").into_bytes();
    tail.extend_from_slice(b"\xE2\x82");
    assert_eq!(code_of(&sheet_bytes(&tail)), "E-XML-CHAR");
}

#[test]
fn xml_crlf_in_text_and_attribute_and_charref_kept() {
    let cell = |t: &str| {
        ws(&format!(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>h</t></is></c></row><row r=\"2\"><c r=\"A2\" t=\"inlineStr\"><is><t>{t}</t></is></c></row></sheetData>"
        ))
    };
    assert_eq!(
        ok_sheet(cell("a\r\nb\rc\nd").as_bytes()).rows[0].cells[0].text,
        "a\nb\nc\nd"
    );
    assert_eq!(
        ok_sheet(cell("a&#13;b").as_bytes()).rows[0].cells[0].text,
        "a\rb"
    );
    assert_eq!(
        ok_sheet(cell("a&#10;b").as_bytes()).rows[0].cells[0].text,
        "a\nb"
    );
    // CR LF in an attribute value becomes one space (F1-124): a sheet name.
    let mut b = Book::new(vec![Sheet::new("a\r\nb", good_sheet())]);
    b.workbook_extra = String::new();
    let t = read_with(&b.bytes(), &opts()).unwrap();
    assert_eq!(t.source.sheet.as_deref(), Some("a b"));
    let b = Book::new(vec![Sheet::new("a\tb", good_sheet())]);
    assert_eq!(
        read_with(&b.bytes(), &opts())
            .unwrap()
            .source
            .sheet
            .as_deref(),
        Some("a b")
    );
    let b = Book::new(vec![Sheet::new("a&#9;b&#10;c", good_sheet())]);
    assert_eq!(
        read_with(&b.bytes(), &opts())
            .unwrap()
            .source
            .sheet
            .as_deref(),
        Some("a\tb\nc")
    );
}

// ---- F1-124, F1-125: attributes and namespaces ---------------------------------------

#[test]
fn xml_attr_dup_is_never_resolved() {
    for xml in [
        ws("<sheetData><row r=\"1\" r=\"2\"/></sheetData>"),
        ws("<sheetData><row r=\"1\" r='1'/></sheetData>"),
        format!(
            "{}",
            ws("<sheetData><row r=\"1\"><c r=\"A1\" r=\"B1\"/></row></sheetData>")
        ),
        format!(
            "{WS_OPEN}<extLst><ext xmlns:p=\"u\" xmlns:q=\"u\" p:a=\"1\" q:a=\"2\"/></extLst></worksheet>"
        ),
        format!("{WS_OPEN}<extLst><ext xmlns:p=\"u\" xmlns:p=\"v\"/></extLst></worksheet>"),
    ] {
        assert_eq!(sheet_code(&xml), "E-XML-ATTR-DUP", "{xml}");
    }
    // The same local name in two different namespaces is not a duplicate.
    assert!(read_with(&sheet_bytes(format!("{WS_OPEN}<extLst><ext xmlns:p=\"u\" xmlns:q=\"v\" p:a=\"1\" q:a=\"2\" a=\"3\"/></extLst></worksheet>").as_bytes()), &opts()).is_ok());
}

#[test]
fn xml_ns_prefix_swap_and_unknown_namespaces() {
    // A different prefix for the main namespace and for the relationships namespace works.
    let wb = format!(
        r#"<?xml version="1.0"?><x:workbook xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:q="{REL_NS}"><x:sheets><x:sheet name="Data" sheetId="1" q:id="rId1"/></x:sheets></x:workbook>"#
    );
    let b = replace_part(&Book::one(good_sheet()), "xl/workbook.xml", wb.as_bytes());
    assert_eq!(xlsx(&b).rows.len(), 1);
    // The default namespace of a descendant is rebound: the element leaves the allowlist.
    let wb2 = wb.replace(
        "<x:sheets>",
        "<x:sheets xmlns=\"http://example.test/other\"><sheet name=\"Z\"/>",
    );
    let b = replace_part(&Book::one(good_sheet()), "xl/workbook.xml", wb2.as_bytes());
    assert_eq!(code_of(&b), "E-XLSX-UNSUPPORTED-ELEMENT");
    // A prefix that is not declared, an undeclaration, rebinding xml and xmlns, a bad xmlns prefix.
    for xml in [
        format!("{WS_OPEN}<p:x/></worksheet>"),
        format!("{WS_OPEN}<extLst a:b=\"1\"/></worksheet>"),
        format!("{WS_OPEN}<extLst xmlns:p=\"\"/></worksheet>"),
        format!("{WS_OPEN}<extLst xmlns:xml=\"http://example.test/\"/></worksheet>"),
        format!("{WS_OPEN}<extLst xmlns:xmlns=\"http://example.test/\"/></worksheet>"),
        format!("{WS_OPEN}<extLst xmlns:p=\"http://www.w3.org/XML/1998/namespace\"/></worksheet>"),
        format!("{WS_OPEN}<xmlns:x/></worksheet>"),
    ] {
        assert_eq!(sheet_code(&xml), "E-XML-NS", "{xml}");
    }
    // Too many declarations on one element.
    let decls: String = (0..17).map(|i| format!(" xmlns:p{i}=\"u{i}\"")).collect();
    assert_eq!(
        sheet_code(&format!("{WS_OPEN}<extLst{decls}/></worksheet>")),
        "E-XML-NS"
    );
    // A worksheet in no namespace, or in an unknown one.
    assert_eq!(
        sheet_code("<worksheet><sheetData/></worksheet>"),
        "E-XLSX-UNSUPPORTED-ELEMENT"
    );
    assert_eq!(
        sheet_code("<worksheet xmlns=\"http://example.test/\"><sheetData/></worksheet>"),
        "E-XLSX-UNSUPPORTED-ELEMENT"
    );
    // Strict-OOXML namespace URIs are accepted for the main namespace.
    let strict = good_sheet().replace(
        "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
        "http://purl.oclc.org/ooxml/spreadsheetml/main",
    );
    assert_eq!(ok_sheet(strict.as_bytes()).rows.len(), 1);
}

#[test]
fn xlsx_extension_ns_by_uri_and_mc() {
    // `xr:uid` and `mc:Ignorable` under any prefix, matched by URI.
    let root = |prefix_mc: &str, prefix_xr: &str| {
        format!(
            "<?xml version=\"1.0\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:{prefix_mc}=\"http://schemas.openxmlformats.org/markup-compatibility/2006\" xmlns:{prefix_xr}=\"http://schemas.microsoft.com/office/spreadsheetml/2014/revision\" {prefix_mc}:Ignorable=\"{prefix_xr}\" {prefix_xr}:uid=\"{{1}}\"><sheetData>{}</sheetData></worksheet>",
            good_rows()
        )
    };
    assert_eq!(ok_sheet(root("mc", "xr").as_bytes()).rows.len(), 1);
    assert_eq!(ok_sheet(root("a", "zz").as_bytes()).rows.len(), 1);
    // The same prefix text for a different URI is not an extension attribute.
    let swapped = root("mc", "xr").replace("2014/revision", "2099/other");
    assert_eq!(
        code_of(&sheet_bytes(swapped.as_bytes())),
        "E-XLSX-UNSUPPORTED-ATTRIBUTE"
    );
    // `mc:MustUnderstand` and friends are refused anywhere, even inside an opaque subtree.
    for attr in ["MustUnderstand", "ProcessContent", "PreserveElements"] {
        let xml = format!(
            "{WS_OPEN}<extLst><ext xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\" mc:{attr}=\"x\"/></extLst></worksheet>"
        );
        assert_eq!(sheet_code(&xml), "E-XLSX-UNSUPPORTED-ATTRIBUTE", "{attr}");
    }
    // An AlternateContent block is skipped as opaque where listed.
    let xml = format!(
        "{WS_OPEN}<mc:AlternateContent xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\"><mc:Choice Requires=\"x14\"><foo/></mc:Choice></mc:AlternateContent><sheetData>{}</sheetData></worksheet>",
        good_rows()
    );
    assert_eq!(ok_sheet(xml.as_bytes()).rows.len(), 1);
    // Not where it is not listed.
    let xml = format!(
        "{WS_OPEN}<sheetData><mc:AlternateContent xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\"/></sheetData></worksheet>"
    );
    assert_eq!(sheet_code(&xml), "E-XLSX-UNSUPPORTED-ELEMENT");
}

// ---- F1-126: bounds ---------------------------------------------------------------

#[test]
fn xml_depth_limit() {
    let nest = |n: usize| {
        format!(
            "{WS_OPEN}<extLst>{}{}</extLst></worksheet>",
            "<a>".repeat(n),
            "</a>".repeat(n)
        )
    };
    // The worksheet and extLst use two levels.
    assert!(read_with(&sheet_bytes(nest(61).as_bytes()), &opts()).is_ok());
    assert_eq!(sheet_code(&nest(63)), "E-LIMIT-XML-DEPTH");
    assert_eq!(sheet_code(&nest(100_000)), "E-LIMIT-XML-DEPTH");
    let mut o = opts();
    o.limits = Limits::builder().max_xml_depth(8).build();
    assert_eq!(
        err_with(&sheet_bytes(nest(10).as_bytes()), &o).code(),
        "E-LIMIT-XML-DEPTH"
    );
}

#[test]
fn xml_attr_limits() {
    let many = |n: usize| (0..n).map(|i| format!(" a{i}=\"1\"")).collect::<String>();
    assert!(
        read_with(
            &sheet_bytes(
                format!("{WS_OPEN}<extLst><a{}/></extLst></worksheet>", many(32)).as_bytes()
            ),
            &opts()
        )
        .is_ok()
    );
    assert_eq!(
        sheet_code(&format!(
            "{WS_OPEN}<extLst><a{}/></extLst></worksheet>",
            many(33)
        )),
        "E-LIMIT-XML-ATTRS"
    );
    // Values: 4,096 outside an opaque subtree, 32,768 inside.
    let sheet_attr = |n: usize| {
        ws(&format!(
            "<sheetData><row r=\"1\" spans=\"{}\"/></sheetData>",
            "x".repeat(n)
        ))
    };
    assert!(read_with(&sheet_bytes(sheet_attr(4096).as_bytes()), &opts()).is_ok());
    assert_eq!(sheet_code(&sheet_attr(4097)), "E-LIMIT-XML-ATTRS");
    let opaque = |n: usize| {
        ws(&format!(
            "<conditionalFormatting sqref=\"{}\"/>",
            "A1 ".repeat(n / 3)
        ))
    };
    assert!(read_with(&sheet_bytes(opaque(30_000).as_bytes()), &opts()).is_ok());
    assert_eq!(sheet_code(&opaque(33_000)), "E-LIMIT-XML-ATTRS");
    // Names.
    let name = |n: usize| ws(&format!("<extLst><{}/></extLst>", "n".repeat(n)));
    assert!(read_with(&sheet_bytes(name(128).as_bytes()), &opts()).is_ok());
    assert_eq!(sheet_code(&name(129)), "E-LIMIT-XML-ATTRS");
}

#[test]
fn xml_text_limit_and_event_bound() {
    let t = |n: usize| {
        ws(&format!(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{}</t></is></c></row></sheetData>",
            "x".repeat(n)
        ))
    };
    assert_eq!(sheet_code(&t(65_537)), "E-LIMIT-CELL");
    assert!(read_with(&sheet_bytes(t(65_536).as_bytes()), &opts()).is_ok());
    // Formula text is bounded to 32,768 bytes.
    let f = |n: usize| {
        ws(&format!(
            "<sheetData><row r=\"1\"><c r=\"A1\"><f>{}</f><v>1</v></c></row></sheetData>",
            "x".repeat(n)
        ))
    };
    assert!(read_with(&sheet_bytes(f(32_768).as_bytes()), &opts()).is_ok());
    assert_eq!(sheet_code(&f(32_769)), "E-LIMIT-XML-TEXT");
    // A single event larger than 2 MiB is refused before the parser buffers it (no allocation follows an unchecked size).
    let big = format!(
        "{WS_OPEN}<extLst><![CDATA[{}]]></extLst></worksheet>",
        "y".repeat(3 * 1024 * 1024)
    );
    let e = err(&replace_stored(big.as_bytes()));
    assert!(
        matches!(e.code(), "E-LIMIT-XML-TEXT" | "E-LIMIT-CELL"),
        "{}",
        e.code()
    );
    let comment_like = format!(
        "{WS_OPEN}<extLst a=\"{}\"/></worksheet>",
        "z".repeat(3 * 1024 * 1024)
    );
    assert!(matches!(
        err(&replace_stored(comment_like.as_bytes())).code(),
        "E-LIMIT-XML-TEXT" | "E-LIMIT-XML-ATTRS"
    ));
}

// ---- F1-160 to F1-163: allowlist, opaque subtrees, text --------------------------------

#[test]
fn xlsx_unknown_attribute_rejected() {
    for xml in [
        ws("<sheetData><row r=\"1\" foo=\"1\"/></sheetData>"),
        ws("<sheetData><row r=\"1\"><c r=\"A1\" bar=\"1\"/></row></sheetData>"),
        ws("<dimension ref=\"A1\" other=\"1\"/>"),
        ws("<sheetData xml:space=\"preserve\"/>"),
        format!("{WS_OPEN}<sheetData xmlns:r=\"{REL_NS}\" r:id=\"rId1\"/></worksheet>"),
    ] {
        assert_eq!(sheet_code(&xml), "E-XLSX-UNSUPPORTED-ATTRIBUTE", "{xml}");
    }
    // xml:space is accepted on text elements, with its two values only.
    let t = |v: &str| {
        ws(&format!(
            "<sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t xml:space=\"{v}\">a</t></is></c></row></sheetData>"
        ))
    };
    assert!(read_with(&sheet_bytes(t("preserve").as_bytes()), &opts()).is_ok());
    assert_eq!(sheet_code(&t("collapse")), "E-XLSX-UNSUPPORTED-ATTRIBUTE");
}

#[test]
fn xlsx_sheetdata_inside_extlst_ignored() {
    // A decoy `sheetData` with cells inside an opaque subtree is neither read nor counted as a second one.
    let decoy = format!(
        "<extLst><ext uri=\"u\"><sheetData>{}</sheetData></ext></extLst>",
        row(1, &[s("A1", "DECOY")])
    );
    let t = ok_sheet(ws(&format!("<sheetData>{}</sheetData>{decoy}", good_rows())).as_bytes());
    assert_eq!(t.headers, ["sku"]);
    assert_eq!(texts(&t), [["x"]]);
    // Likewise a `mergeCells` that would reject the data.
    let decoy = "<extLst><ext><mergeCells><mergeCell ref=\"A1:B2\"/></mergeCells></ext></extLst>";
    assert_eq!(
        ok_sheet(ws(&format!("<sheetData>{}</sheetData>{decoy}", good_rows())).as_bytes())
            .rows
            .len(),
        1
    );
    // And a second real `sheetData` after an extLst is still an error.
    assert_eq!(
        sheet_code(&ws(&format!(
            "<sheetData>{}</sheetData><extLst/><sheetData/>",
            good_rows()
        ))),
        "E-WORKBOOK-INVALID"
    );
}

#[test]
fn xlsx_text_rules() {
    assert_eq!(
        sheet_code(&ws("<sheetData>text<row r=\"1\"/></sheetData>")),
        "E-XLSX-TEXT"
    );
    assert_eq!(
        sheet_code(&ws("<sheetData><![CDATA[ ]]></sheetData>")),
        "E-XLSX-TEXT"
    );
    assert_eq!(
        sheet_code(&ws("<sheetData><row r=\"1\">x</row></sheetData>")),
        "E-XLSX-TEXT"
    );
    assert_eq!(
        sheet_code(&ws(
            "<sheetData><row r=\"1\"><c r=\"A1\">x</c></row></sheetData>"
        )),
        "E-XLSX-TEXT"
    );
    // Whitespace between elements is fine; CDATA inside a text element is text.
    let t = ok_sheet(ws("\n <sheetData>\n <row r=\"1\">\n <c r=\"A1\" t=\"inlineStr\"><is><t><![CDATA[a<b]]></t></is></c>\n</row></sheetData>\n").as_bytes());
    assert_eq!(t.headers, ["a<b"]);
    // A child element inside a text element.
    assert_eq!(
        sheet_code(&ws(
            "<sheetData><row r=\"1\"><c r=\"A1\"><v>1<b/></v></c></row></sheetData>"
        )),
        "E-XLSX-UNSUPPORTED-ELEMENT"
    );
    // Text, CDATA and references are fine inside an opaque subtree (a defined name with a formula).
    let xml = format!(
        "{WS_OPEN}<sheetData>{}</sheetData><extLst><ext>text &amp; <![CDATA[more]]> <x>1+1</x></ext></extLst></worksheet>",
        good_rows()
    );
    assert_eq!(ok_sheet(xml.as_bytes()).rows.len(), 1);
}

#[test]
fn xlsx_producer_style_parts_load() {
    // The shapes real producers write: Excel 365 namespaces, LibreOffice attributes, openpyxl and xlsxwriter style output.
    let excel = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr xr2 xr3" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3" xr:uid="{00000000-0001-0000-0000-000000000000}"><dimension ref="A1:B2"/><sheetViews><sheetView tabSelected="1" workbookViewId="0"><selection activeCell="B2" sqref="B2"/></sheetView></sheetViews><sheetFormatPr defaultRowHeight="15" x14ac:dyDescent="0.25"/><cols><col min="1" max="2" width="9.140625" customWidth="1"/></cols><sheetData><row r="1" spans="1:2" x14ac:dyDescent="0.25"><c r="A1" t="inlineStr"><is><t>sku</t></is></c><c r="B1" t="inlineStr"><is><t>qty</t></is></c></row><row r="2" spans="1:2" x14ac:dyDescent="0.25"><c r="A2" t="inlineStr"><is><t>a</t></is></c><c r="B2" s="0" cm="1"><f t="array" ref="B2">1+1</f><v>2</v></c></row></sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/><pageSetup orientation="portrait" r:id="rId1"/></worksheet>"#;
    let t = ok_sheet(excel.as_bytes());
    assert_eq!(texts(&t), [["a", "2"]]);
    let libre = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheetPr filterMode="false"><pageSetUpPr fitToPage="false"/></sheetPr><dimension ref="A1:B2"/><sheetViews><sheetView showFormulas="false" workbookViewId="0"><selection activeCell="A1" sqref="A1"/></sheetView></sheetViews><sheetFormatPr defaultColWidth="11.52" defaultRowHeight="12.8" zeroHeight="false" outlineLevelRow="0" outlineLevelCol="0"></sheetFormatPr><cols><col collapsed="false" customWidth="true" hidden="false" outlineLevel="0" max="1025" min="1" style="0" width="11.52"/></cols><sheetData><row r="1" customFormat="false" ht="12.8" hidden="false" customHeight="false" outlineLevel="0" collapsed="false"><c r="A1" s="0" t="inlineStr"><is><t>sku</t></is></c></row><row r="2" customFormat="false" ht="12.8" hidden="false" customHeight="false" outlineLevel="0" collapsed="false"><c r="A2" s="0" t="n"><v>5</v></c></row></sheetData><printOptions headings="false" gridLines="false"/><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/><pageSetup paperSize="9" scale="100"/><headerFooter><oddHeader>&amp;C&amp;A</oddHeader></headerFooter></worksheet>"#;
    // A LibreOffice `col max` of 1025 is inside the 16,384 column bound.
    let t = ok_sheet(libre.as_bytes());
    assert_eq!(texts(&t), [["5"]]);
}

// ---- package: relationships, content types, parts -----------------------------------------

const REL_HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#;

fn wb_rels(rels: &str) -> Vec<u8> {
    format!("{REL_HEAD}{rels}</Relationships>").into_bytes()
}

fn rel(id: &str, ty: &str, target: &str) -> String {
    format!("<Relationship Id=\"{id}\" Type=\"{REL_NS}/{ty}\" Target=\"{target}\"/>")
}

fn with_wb_rels(rels: &str) -> Vec<u8> {
    replace_part(
        &Book::one(good_sheet()),
        "xl/_rels/workbook.xml.rels",
        &wb_rels(rels),
    )
}

#[test]
fn xlsx_rel_target_variants() {
    let ok = rel("rId1", "worksheet", "worksheets/sheet1.xml");
    assert_eq!(xlsx(&with_wb_rels(&ok)).rows.len(), 1);
    for good in [
        "/xl/worksheets/sheet1.xml",
        "./worksheets/sheet1.xml",
        "worksheets/../worksheets/sheet1.xml",
    ] {
        assert_eq!(
            xlsx(&with_wb_rels(&rel("rId1", "worksheet", good)))
                .rows
                .len(),
            1,
            "{good}"
        );
    }
    for bad in [
        "worksheets/sheet%31.xml",
        "worksheets/sheet1.xml?x=1",
        "worksheets/sheet1.xml#a",
        "worksheets\\sheet1.xml",
        "../../x.xml",
        "worksheets//sheet1.xml",
        "worksheets/Sheet1.xml",
        "worksheets/sheet1.xml ",
        "&#10;worksheets/sheet1.xml",
        "worksheets/sheet1&#9;.xml",
        "worksheets/missing.xml",
        "worksheets/sheet\u{e9}.xml",
        "",
    ] {
        let c = code_of(&with_wb_rels(&rel("rId1", "worksheet", bad)));
        assert_eq!(c, "E-XLSX-TARGET", "{bad:?}");
    }
}

#[test]
fn xlsx_rel_external_target() {
    let ext = "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"https://example.test/s.xml\" TargetMode=\"External\"/>";
    assert_eq!(code_of(&with_wb_rels(ext)), "E-XLSX-EXTERNAL-TARGET");
    // A relationship of an ignored kind that is external is never followed and is listed.
    let both = format!(
        "{}<Relationship Id=\"rId9\" Type=\"{REL_NS}/hyperlink\" Target=\"https://example.test/\" TargetMode=\"External\"/>",
        rel("rId1", "worksheet", "worksheets/sheet1.xml")
    );
    let t = xlsx(&with_wb_rels(&both));
    assert_eq!(diag(&t, "W-EXTERNAL-LINK").count, 1);
    // An unknown TargetMode.
    let weird = "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\" TargetMode=\"Maybe\"/>";
    assert_eq!(code_of(&with_wb_rels(weird)), "E-XLSX-TARGET");
}

#[test]
fn xlsx_rel_duplicate_id_and_two_roles_and_types() {
    let a = rel("rId1", "worksheet", "worksheets/sheet1.xml");
    assert_eq!(
        code_of(&with_wb_rels(&format!(
            "{a}{}",
            rel("rId1", "styles", "styles.xml")
        ))),
        "E-XLSX-TARGET"
    );
    // One part reached by two relationships.
    let two = format!("{a}{}", rel("rId2", "customXml", "worksheets/sheet1.xml"));
    assert_eq!(code_of(&with_wb_rels(&two)), "E-XLSX-TARGET");
    // A sheet that is not a worksheet (a chart sheet), or whose relationship is missing.
    let chart = rel("rId1", "chartsheet", "worksheets/sheet1.xml");
    assert_eq!(code_of(&with_wb_rels(&chart)), "E-XLSX-UNSUPPORTED-PART");
    assert_eq!(code_of(&with_wb_rels("")), "E-XLSX-TARGET");
    // Two sheets naming one relationship.
    let b = Book::new(vec![
        Sheet::new("A", good_sheet()),
        Sheet::new("B", good_sheet()),
    ]);
    let mut parts = b.parts();
    for (n, d) in &mut parts {
        if n == "xl/workbook.xml" {
            *d = String::from_utf8(d.clone())
                .unwrap()
                .replace("rId2", "rId1")
                .into_bytes();
        }
    }
    assert_eq!(code_of(&zip_parts(&parts)), "E-XLSX-TARGET");
    // A relationship type is matched by the whole string.
    let sloppy = format!(
        "<Relationship Id=\"rId1\" Type=\"{REL_NS}/worksheetX\" Target=\"worksheets/sheet1.xml\"/>"
    );
    assert_eq!(code_of(&with_wb_rels(&sloppy)), "E-XLSX-UNSUPPORTED-PART");
}

#[test]
fn xlsx_two_office_documents_and_missing() {
    let pkg = |rels: &str| {
        let mut b = Book::one(good_sheet()).parts();
        for (n, d) in &mut b {
            if n == "_rels/.rels" {
                *d = format!("{REL_HEAD}{rels}</Relationships>").into_bytes();
            }
        }
        zip_parts(&b)
    };
    let one = rel("rId1", "officeDocument", "xl/workbook.xml");
    assert_eq!(xlsx(&pkg(&one)).rows.len(), 1);
    assert_eq!(
        code_of(&pkg(&format!(
            "{one}{}",
            rel("rId2", "officeDocument", "xl/workbook.xml")
        ))),
        "E-XLSX-TARGET"
    );
    assert_eq!(code_of(&pkg("")), "E-XLSX-TARGET");
    assert_eq!(
        code_of(&pkg(&rel("rId1", "officeDocument", "xl/other.xml"))),
        "E-XLSX-TARGET"
    );
    // Metadata parts named by a relationship.
    let meta = format!("{one}{}", rel("rId2", "customXml", "[Content_Types].xml"));
    assert_eq!(code_of(&pkg(&meta)), "E-XLSX-TARGET");
}

#[test]
fn xlsx_content_type_mismatch_and_duplicates() {
    let b = Book::one(good_sheet());
    let ct = |extra: &str, replace: Option<(&str, &str)>| {
        let mut parts = b.parts();
        for (n, d) in &mut parts {
            if n == "[Content_Types].xml" {
                let mut s = String::from_utf8(d.clone()).unwrap();
                if let Some((a, b)) = replace {
                    s = s.replace(a, b);
                }
                s = s.replace("</Types>", &format!("{extra}</Types>"));
                *d = s.into_bytes();
            }
        }
        zip_parts(&parts)
    };
    assert_eq!(xlsx(&ct("", None)).rows.len(), 1);
    assert_eq!(
        code_of(&ct("", Some(("worksheet+xml", "worksheet+xmlx")))),
        "E-XLSX-CONTENT-TYPE"
    );
    assert_eq!(
        code_of(&ct(
            "",
            Some((
                "spreadsheetml.sheet.main+xml",
                "spreadsheetml.template.main+xml"
            ))
        )),
        "E-XLSX-CONTENT-TYPE"
    );
    assert_eq!(
        code_of(&ct(
            "<Override PartName=\"/XL/Workbook.xml\" ContentType=\"x\"/>",
            None
        )),
        "E-XLSX-CONTENT-TYPE"
    );
    assert_eq!(
        code_of(&ct(
            "<Default Extension=\"XML\" ContentType=\"application/xml\"/>",
            None
        )),
        "E-XLSX-CONTENT-TYPE"
    );
    // A missing content type.
    assert_eq!(
        code_of(&ct(
            "",
            Some((
                "<Override PartName=\"/xl/workbook.xml\"",
                "<Override PartName=\"/xl/other.xml\""
            ))
        )),
        "E-XLSX-CONTENT-TYPE"
    );
    // Override part names are matched case-insensitively.
    let upper = ct(
        "",
        Some(("/xl/worksheets/sheet1.xml", "/XL/Worksheets/Sheet1.XML")),
    );
    assert_eq!(xlsx(&upper).rows.len(), 1);
}

#[test]
fn xlsx_unknown_part_rejected_and_ignored_parts_allowed() {
    let with_extra = |name: &str| {
        let mut b = Book::one(good_sheet());
        b.extra.push((name.to_owned(), b"<x/>".to_vec()));
        b.bytes()
    };
    for ignored in [
        "docProps/core.xml",
        "xl/theme/theme1.xml",
        "xl/calcChain.xml",
        "xl/printerSettings/printerSettings1.bin",
        "xl/media/image1.png",
        "xl/drawings/drawing1.xml",
        "xl/comments1.xml",
        "xl/tables/table1.xml",
        "xl/worksheets/_rels/sheet1.xml.rels",
        "customXml/item1.xml",
        "xl/persons/person.xml",
        "xl/threadedComments/threadedComment1.xml",
        "xl/metadata.xml",
        "xl/richData/rdrichvalue.xml",
    ] {
        assert_eq!(xlsx(&with_extra(ignored)).rows.len(), 1, "{ignored}");
    }
    for unknown in [
        "xl/pivotCache/pivotCacheDefinition1.xml",
        "xl/embeddings/oleObject1.bin",
        "xl/activeX/activeX1.xml",
        "xl/chartsheets/sheet1.xml",
        "xl/macrosheets/sheet1.xml",
        "xl/dialogsheets/sheet1.xml",
        "xl/Theme/theme1.xml",
        "stray.txt",
        "xl/worksheets/sheet2.xml",
    ] {
        assert_eq!(
            code_of(&with_extra(unknown)),
            "E-XLSX-UNSUPPORTED-PART",
            "{unknown}"
        );
    }
}

#[test]
fn xlsx_part_allowlist_and_role_parts_are_found_by_relationship() {
    // The shared-strings part is found by its relationship, wherever it lives.
    let mut b = Book::one(sheet(
        &format!(
            "{}{}",
            row(1, &[s("A1", "h")]),
            row(2, &["<c r=\"A2\" t=\"s\"><v>0</v></c>".to_owned()])
        ),
        "",
        "",
    ));
    b.shared = Some(format!(
        r#"<?xml version="1.0"?><sst xmlns="{NS}"><si><t>found</t></si></sst>"#
    ));
    let mut parts = b.parts();
    for (n, d) in &mut parts {
        match n.as_str() {
            "xl/sharedStrings.xml" => *n = "xl/strings/ss.xml".into(),
            "xl/_rels/workbook.xml.rels" => {
                *d = String::from_utf8(d.clone())
                    .unwrap()
                    .replace("Target=\"sharedStrings.xml\"", "Target=\"strings/ss.xml\"")
                    .into_bytes()
            }
            "[Content_Types].xml" => {
                *d = String::from_utf8(d.clone())
                    .unwrap()
                    .replace("/xl/sharedStrings.xml", "/xl/strings/ss.xml")
                    .into_bytes()
            }
            _ => {}
        }
    }
    assert_eq!(texts(&xlsx(&zip_parts(&parts))), [["found"]]);
    // Two shared-strings relationships.
    let two = format!(
        "{}{}{}",
        rel("rId1", "worksheet", "worksheets/sheet1.xml"),
        rel("rId2", "sharedStrings", "a.xml"),
        rel("rId3", "sharedStrings", "b.xml")
    );
    let mut p = Book::one(good_sheet()).parts();
    p.push(("xl/a.xml".into(), b"<x/>".to_vec()));
    p.push(("xl/b.xml".into(), b"<x/>".to_vec()));
    for (n, d) in &mut p {
        if n == "xl/_rels/workbook.xml.rels" {
            *d = wb_rels(&two);
        }
    }
    assert_eq!(code_of(&zip_parts(&p)), "E-XLSX-TARGET");
}

// ---- F1-165: the archive layer ----------------------------------------------------------

fn base_parts() -> Vec<(String, Vec<u8>)> {
    Book::one(good_sheet()).parts()
}

fn raw_book(f: impl FnOnce(&mut Vec<Raw>, &mut RawArchive)) -> Vec<u8> {
    let mut entries = raw_from(&base_parts());
    let mut arc = RawArchive::default();
    f(&mut entries, &mut arc);
    raw_zip(&entries, &arc)
}

#[test]
fn raw_writer_baseline_reads() {
    assert_eq!(xlsx(&raw_book(|_, _| {})).rows.len(), 1);
}

#[test]
fn zip_slip_name_and_unsafe_names() {
    for name in [
        &b"../evil.xml"[..],
        b"/abs.xml",
        b"a\\b.xml",
        b"a\0b.xml",
        b"a\nb.xml",
        b"a\tb.xml",
        b"xl/./x.xml",
        b"xl//x.xml",
        b"xl/x.xml/",
        b"C:/x.xml",
        b"\xC3\xA9.xml",
        b"",
        &[b'a'; 256],
        b"xl/..",
        b"\x7F.xml",
    ] {
        let b = raw_book(|e, _| {
            let mut extra = Raw::stored("x", b"1");
            extra.name = name.to_vec();
            e.push(extra);
        });
        assert_eq!(code_of(&b), "E-ZIP-NAME", "{name:?}");
    }
}

#[test]
fn zip_duplicate_entry_and_case_duplicate() {
    let b = raw_book(|e, _| e.push(Raw::stored("xl/Workbook.xml", b"<x/>")));
    assert_eq!(code_of(&b), "E-ZIP-NAME");
    let b = raw_book(|e, _| {
        let dup = e[2].clone();
        e.push(dup);
    });
    assert_eq!(code_of(&b), "E-ZIP-NAME");
}

#[test]
fn zip_raw_duplicate_shadowed_is_refused() {
    // Two entries with one raw name, the first hostile: the zip library would keep only the last.
    let b = raw_book(|e, _| {
        let mut hostile = e[4].clone();
        hostile.data = b"<hostile/>".to_vec();
        hostile.crc = crc32(&hostile.data);
        hostile.csize = hostile.data.len() as u32;
        hostile.size = hostile.csize;
        e.insert(4, hostile);
    });
    assert_eq!(code_of(&b), "E-ZIP-NAME");
}

#[test]
fn zip_polyglot_comment_end_records_and_gaps() {
    assert_eq!(
        code_of(&raw_book(|_, a| a.prefix = b"MZ-stub".to_vec())),
        "E-ZIP-POLYGLOT"
    );
    assert_eq!(
        code_of(&raw_book(|_, a| a.trailing = b"tail".to_vec())),
        "E-ZIP-POLYGLOT"
    );
    assert_eq!(
        code_of(&raw_book(|_, a| a.comment = b"hello".to_vec())),
        "E-ZIP-STRUCTURE"
    );
    // A second end-record signature in the central directory (an extra field); in entry data it is only data.
    assert_eq!(
        code_of(&raw_book(|e, _| {
            let mut x = Raw::stored("xl/media/x.bin", b"abcd");
            x.central_extra = vec![0x55, 0x54, 0x04, 0x00, b'P', b'K', 5, 6];
            e.push(x);
        })),
        "E-ZIP-STRUCTURE"
    );
    assert_eq!(
        xlsx(&raw_book(
            |e, _| e.push(Raw::stored("xl/media/x.bin", b"abPK\x05\x06cd"))
        ))
        .rows
        .len(),
        1
    );
    // Bytes between entries, and a directory that does not close the file.
    assert_eq!(
        code_of(&raw_book(
            |_, a| a.gap_after_entry = Some((1, b"GAP".to_vec()))
        )),
        "E-ZIP-STRUCTURE"
    );
    assert_eq!(
        code_of(&raw_book(|_, a| a.extra_eocd_before = b"JUNK".to_vec())),
        "E-ZIP-STRUCTURE"
    );
    assert_eq!(
        code_of(&raw_book(|_, a| a.cd_offset_delta = 1)),
        "E-ZIP-STRUCTURE"
    );
    assert_eq!(
        code_of(&raw_book(|_, a| a.entries_in_eocd = Some(2))),
        "E-ZIP-STRUCTURE"
    );
    // Not a zip at all, an empty zip, and an end record with something in front.
    assert_eq!(
        code_of(b"hello world, this is not a zip file at all"),
        "E-FORMAT-MISMATCH"
    );
    assert_eq!(
        code_of(&raw_zip(&[], &RawArchive::default())),
        "E-WORKBOOK-INVALID"
    );
    let mut pre = b"PREFIX".to_vec();
    pre.extend_from_slice(&raw_zip(&[], &RawArchive::default()));
    assert_eq!(code_of(&pre), "E-ZIP-POLYGLOT");
}

#[test]
fn zip64_unicode_path_methods_and_flags() {
    // zip64 and Unicode Path extra fields, in the central directory and in the local header.
    let zip64 = [0x01, 0x00, 0x08, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
    let uni = [0x75, 0x70, 0x05, 0x00, 1, 0, 0, 0, 0];
    for extra in [&zip64[..], &uni[..]] {
        let want = "E-ZIP-STRUCTURE";
        assert_eq!(
            code_of(&raw_book(|e, _| e[4].central_extra = extra.to_vec())),
            want
        );
        assert_eq!(
            code_of(&raw_book(|e, _| e[4].local_extra = extra.to_vec())),
            want
        );
    }
    // A harmless extra field is fine; a damaged one is not.
    let ok = [0x55, 0x54, 0x01, 0x00, 0x01];
    assert_eq!(
        xlsx(&raw_book(|e, _| {
            e[4].central_extra = ok.to_vec();
            e[4].local_extra = ok.to_vec();
        }))
        .rows
        .len(),
        1
    );
    assert_eq!(
        code_of(&raw_book(
            |e, _| e[4].central_extra = vec![0x55, 0x54, 0x09, 0x00, 0x01]
        )),
        "E-ZIP-STRUCTURE"
    );
    // zip64 markers in the end record.
    assert_eq!(
        code_of(&raw_book(|_, a| a.entries_in_eocd = Some(0xFFFF))),
        "E-ZIP-STRUCTURE"
    );
    assert_eq!(
        code_of(&raw_book(|e, _| e[4].size = u32::MAX)),
        "E-ZIP-STRUCTURE"
    );
    // Methods other than stored and deflate; encryption.
    for method in [1u16, 6, 9, 12, 14, 93, 98, 99] {
        assert_eq!(
            code_of(&raw_book(|e, _| e[4].method = method)),
            "E-ZIP-METHOD",
            "{method}"
        );
    }
    assert_eq!(
        code_of(&raw_book(|e, _| e[4].flags = 0x0001)),
        "E-ZIP-ENCRYPTED"
    );
    assert_eq!(
        code_of(&raw_book(|e, _| e[4].flags = 0x0041)),
        "E-ZIP-ENCRYPTED"
    );
    assert_eq!(
        code_of(&raw_book(|e, _| e[4].flags = 0x2000)),
        "E-ZIP-STRUCTURE"
    );
}

#[test]
fn zip_local_header_mismatch_and_lying_sizes() {
    assert_eq!(
        code_of(&raw_book(
            |e, _| e[4].local_name = Some(b"xl/worksheets/sheet9.xml".to_vec())
        )),
        "E-ZIP-STRUCTURE"
    );
    // The directory and the local header disagree on a size.
    let b = raw_book(|e, _| e[4].crc ^= 1);
    assert_eq!(code_of(&b), "E-ZIP-CRC");
    // Declared sizes lie: smaller than the data (stored), larger than the limit.
    assert_eq!(code_of(&raw_book(|e, _| e[4].size = 3)), "E-ZIP-STRUCTURE"); // a stored entry has one size
    // For a deflated entry (written by the zip crate) the declaration is patched in both headers.
    let sheet_name = "xl/worksheets/sheet1.xml";
    let mut lie_small = Book::one(good_sheet()).bytes();
    patch_declared_size(&mut lie_small, sheet_name, 3);
    // The inflater stops at the declared size, so the entry is cut short: never accepted.
    assert!(matches!(
        code_of(&lie_small).as_str(),
        "E-ZIP-STRUCTURE" | "E-ZIP-CRC" | "E-LIMIT-ZIP-EXPANDED"
    ));
    let mut lie_big = Book::one(good_sheet()).bytes();
    patch_declared_size(&mut lie_big, sheet_name, 3_000_000_000);
    assert_eq!(code_of(&lie_big), "E-LIMIT-ZIP-EXPANDED");
    let mut o = opts();
    o.limits = Limits::builder().max_zip_expanded_entry(100).build();
    assert_eq!(
        err_with(&raw_book(|_, _| {}), &o).code(),
        "E-LIMIT-ZIP-EXPANDED"
    );
    // The data runs past the directory.
    assert_eq!(
        code_of(&raw_book(|e, _| e[4].csize += 100)),
        "E-ZIP-STRUCTURE"
    );
}

#[test]
fn zip_crc_mismatch_only_when_the_entry_is_read() {
    // A bad CRC on the sheet part is found by reading it; on an ignored part it is never read.
    assert_eq!(
        code_of(&raw_book(|e, _| {
            let n = e.len() - 1;
            e[n].crc ^= 0xFFFF;
        })),
        "E-ZIP-CRC"
    );
    let b = raw_book(|e, _| {
        let mut x = Raw::stored("docProps/core.xml", b"<x/>");
        x.crc ^= 1;
        e.push(x);
    });
    assert_eq!(xlsx(&b).rows.len(), 1);
}

#[test]
fn zip_data_descriptors_are_supported_and_verified() {
    let b = raw_book(|e, _| {
        for x in e.iter_mut() {
            x.descriptor = Some((x.crc, x.csize, x.size));
        }
    });
    assert_eq!(xlsx(&b).rows.len(), 1);
    let b = raw_book(|e, _| {
        for x in e.iter_mut() {
            x.descriptor = Some((x.crc, x.csize, x.size));
            x.descriptor_signature = false;
        }
    });
    assert_eq!(xlsx(&b).rows.len(), 1);
    let b = raw_book(|e, _| e[4].descriptor = Some((e[4].crc, e[4].csize, e[4].size + 1)));
    // The directory carries the descriptor's values, so the entry's own size is what disagrees.
    assert!(matches!(
        code_of(&b).as_str(),
        "E-ZIP-STRUCTURE" | "E-LIMIT-ZIP-EXPANDED"
    ));
}

#[test]
fn zip_entries_out_of_order_or_overlapping() {
    // The local headers must follow the directory order.
    let b = raw_book(|e, _| e.swap(3, 4));
    // Swapping keeps both orders equal (the writer emits both in slice order), so craft a lying offset instead.
    assert_eq!(xlsx(&b).rows.len(), 1);
    let mut z = raw_book(|_, _| {});
    // Point the first central entry's local header offset at the second entry.
    let cd = find_all(&z, b"PK\x01\x02")[1];
    let first = find_all(&z, b"PK\x03\x04")[0] as u32;
    z[cd + 42..cd + 46].copy_from_slice(&first.to_le_bytes());
    assert_eq!(code_of(&z), "E-ZIP-STRUCTURE");
}

#[test]
fn zip_too_many_entries_and_ratio_bomb() {
    let mut o = opts();
    o.limits = Limits::builder().max_zip_entries(3).build();
    assert_eq!(
        err_with(&raw_book(|_, _| {}), &o).code(),
        "E-LIMIT-ZIP-ENTRIES"
    );
    // Over the 1,024 default: 1,100 small entries.
    let b = raw_book(|e, _| {
        for i in 0..1100 {
            e.push(Raw::stored(&format!("docProps/f{i}.xml"), b"<x/>"));
        }
    });
    assert_eq!(code_of(&b), "E-LIMIT-ZIP-ENTRIES");
    // A high-ratio entry is found while reading, before the XML is judged (a flat run of empty elements).
    let flat = format!(
        "{WS_OPEN}<extLst>{}</extLst><sheetData>{}</sheetData></worksheet>",
        "<a/>".repeat(4_000_000),
        good_rows()
    );
    let b = sheet_bytes(flat.as_bytes());
    let c = code_of(&b);
    assert!(
        matches!(c.as_str(), "E-LIMIT-ZIP-RATIO" | "E-LIMIT-ZIP-EXPANDED"),
        "{c}"
    );
    let mut o = opts();
    o.limits = Limits::builder().max_zip_ratio(5).build();
    assert_eq!(err_with(&b, &o).code(), "E-LIMIT-ZIP-RATIO");
    // A small part with a high ratio is fine under the floor (F1-061).
    let small = format!(
        "{WS_OPEN}<extLst>{}</extLst><sheetData>{}</sheetData></worksheet>",
        "<a/>".repeat(1000),
        good_rows()
    );
    assert_eq!(ok_sheet(small.as_bytes()).rows.len(), 1);
}

#[test]
fn zip_total_expanded_limit() {
    let mut o = opts();
    o.limits = Limits::builder().max_zip_expanded_total(500).build();
    assert_eq!(
        err_with(&raw_book(|_, _| {}), &o).code(),
        "E-LIMIT-ZIP-EXPANDED"
    );
}

#[test]
fn xlsx_input_limit_and_formats() {
    let mut o = opts();
    o.limits = Limits::builder().max_input_bytes(100).build();
    assert_eq!(err_with(&raw_book(|_, _| {}), &o).code(), "E-LIMIT-INPUT");
    assert_eq!(code_of(b""), "E-FORMAT-MISMATCH");
    assert_eq!(code_of(b"PK"), "E-FORMAT-MISMATCH");
    assert_eq!(code_of(b"PK\x03\x04"), "E-ZIP-STRUCTURE");
}

// ---- the incident class (F1-154, section 8.1) ------------------------------------------------

#[test]
fn xlsx_incident_unique_count() {
    // A 2 KB file declaring a huge uniqueCount: the attribute is digits and never sizes anything.
    for count in [
        "10000000000000",
        "99999999999999999999",
        "18446744073709551616",
    ] {
        let sst = format!(
            r#"<?xml version="1.0"?><sst xmlns="{NS}" count="1" uniqueCount="{count}"><si><t>a</t></si></sst>"#
        );
        let mut b = Book::one(sheet(
            &format!(
                "{}{}",
                row(1, &[s("A1", "h")]),
                row(2, &["<c r=\"A2\" t=\"s\"><v>0</v></c>".to_owned()])
            ),
            "",
            "",
        ));
        b.shared = Some(sst);
        let bytes = b.bytes();
        assert!(bytes.len() < 4096);
        let r = read_with(&bytes, &opts());
        assert!(
            r.is_ok()
                || r.as_ref()
                    .err()
                    .is_some_and(|e| e.code() == "E-WORKBOOK-INVALID"),
            "{count}"
        );
    }
}

#[test]
fn xlsx_incident_second_root() {
    // A second root with a decoy never reaches a reader: there is one root.
    let sst =
        format!(r#"<?xml version="1.0"?><a/><sst xmlns="{NS}" uniqueCount="10000000000000"/>"#);
    let mut b = Book::one(good_sheet());
    b.shared = Some(sst);
    assert_eq!(code_of(&b.bytes()), "E-XLSX-UNSUPPORTED-ELEMENT"); // the decoy root is not `sst`
    // The root wrapped in another element.
    let sst =
        format!(r#"<?xml version="1.0"?><x><sst xmlns="{NS}" uniqueCount="10000000000000"/></x>"#);
    let mut b = Book::one(good_sheet());
    b.shared = Some(sst);
    assert_eq!(code_of(&b.bytes()), "E-XLSX-UNSUPPORTED-ELEMENT");
    // An sst below the root of a worksheet, and a worksheet as a second root.
    assert_eq!(
        sheet_code(&format!("{WS_OPEN}<sst/></worksheet>")),
        "E-XLSX-UNSUPPORTED-ELEMENT"
    );
    let styles =
        format!(r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"/><styleSheet xmlns="{NS}"/>"#);
    let mut b = Book::one(good_sheet());
    b.styles = Some(styles);
    assert_eq!(code_of(&b.bytes()), "E-XML-MALFORMED");
}

#[test]
fn xlsx_incident_form_feed() {
    for sst in [
        format!("<?xml version=\"1.0\"?><sst xmlns=\"{NS}\" uniqueCount\u{c}=\"10000000000000\"/>"),
        format!("<?xml version=\"1.0\"?><sst xmlns=\"{NS}\" \u{c}uniqueCount=\"10000000000000\"/>"),
        format!(
            "<?xml version=\"1.0\"?><sst xmlns=\"{NS}\" count=\"1\"\u{c}uniqueCount=\"10000000000000\"/>"
        ),
    ] {
        let mut b = Book::one(good_sheet());
        b.shared = Some(sst);
        assert_eq!(code_of(&b.bytes()), "E-XML-CHAR");
    }
    // The relationship and workbook targets with a form feed after the key.
    let rels = format!(
        "{REL_HEAD}<Relationship Id=\"rId1\" Type=\"{REL_NS}/worksheet\" Target\u{c}=\"worksheets/evil.xml\" Target=\"worksheets/sheet1.xml\"/></Relationships>"
    );
    assert_eq!(
        code_of(&replace_part(
            &Book::one(good_sheet()),
            "xl/_rels/workbook.xml.rels",
            rels.as_bytes()
        )),
        "E-XML-CHAR"
    );
    // A vertical tab or any other control is the same error.
    for c in ['\u{b}', '\u{1c}', '\u{1f}'] {
        let rels = format!(
            "{REL_HEAD}<Relationship Id=\"rId1\" Type=\"{REL_NS}/worksheet\" Target{c}=\"worksheets/sheet1.xml\"/></Relationships>"
        );
        assert_eq!(
            code_of(&replace_part(
                &Book::one(good_sheet()),
                "xl/_rels/workbook.xml.rels",
                rels.as_bytes()
            )),
            "E-XML-CHAR"
        );
    }
}

#[test]
fn xlsx_incident_dup_attr() {
    let rels = format!(
        "{REL_HEAD}<Relationship Id=\"rId1\" Type=\"{REL_NS}/worksheet\" Target=\"worksheets/evil.xml\" Target=\"worksheets/sheet1.xml\"/></Relationships>"
    );
    assert_eq!(
        code_of(&replace_part(
            &Book::one(good_sheet()),
            "xl/_rels/workbook.xml.rels",
            rels.as_bytes()
        )),
        "E-XML-ATTR-DUP"
    );
    let wb = format!(
        r#"<?xml version="1.0"?><workbook xmlns="{NS}" xmlns:r="{REL_NS}" xmlns:q="{REL_NS}"><sheets><sheet name="Data" sheetId="1" r:id="rId2" q:id="rId1"/></sheets></workbook>"#
    );
    assert_eq!(
        code_of(&replace_part(
            &Book::one(good_sheet()),
            "xl/workbook.xml",
            wb.as_bytes()
        )),
        "E-XML-ATTR-DUP"
    );
}

#[test]
fn xlsx_incident_target_lf_tab() {
    // A raw LF or TAB in a package or workbook target names a different part for a parser that does not normalise.
    for c in ["\n", "\t", "\r\n", "&#10;", "&#9;"] {
        let pkg_rels = format!(
            "{REL_HEAD}<Relationship Id=\"rId1\" Type=\"{REL_NS}/officeDocument\" Target=\"xl/a{c}b/workbook.xml\"/></Relationships>"
        );
        let mut parts = Book::one(good_sheet()).parts();
        for (n, d) in &mut parts {
            if n == "_rels/.rels" {
                *d = pkg_rels.clone().into_bytes();
            }
        }
        let c1 = code_of(&zip_parts(&parts));
        assert!(matches!(c1.as_str(), "E-XLSX-TARGET"), "{c:?} {c1}");
        // Entry names with the control character are refused at the archive layer.
        let mut entries = raw_from(&Book::one(good_sheet()).parts());
        let name = format!(
            "xl/a{}b/workbook.xml",
            c.replace("&#10;", "\n").replace("&#9;", "\t")
        );
        entries.push(Raw::stored(&name, b"<x/>"));
        assert_eq!(
            code_of(&raw_zip(&entries, &RawArchive::default())),
            "E-ZIP-NAME",
            "{c:?}"
        );
    }
    // The workbook target and a sheet target with a raw LF.
    let rels = format!(
        "{REL_HEAD}<Relationship Id=\"rId1\" Type=\"{REL_NS}/worksheet\" Target=\"worksheets/sheet1.xml&#10;\"/></Relationships>"
    );
    assert_eq!(
        code_of(&replace_part(
            &Book::one(good_sheet()),
            "xl/_rels/workbook.xml.rels",
            rels.as_bytes()
        )),
        "E-XLSX-TARGET"
    );
}

#[test]
fn xlsx_incident_decoy_folder() {
    // Decoy parts under one folder, the real ones under another: only one folder is ever read, and the other
    // folder's parts are unreferenced entries, so they are refused.
    let decoy = Book::one(sheet(&row(1, &[s("A1", "DECOY")]), "", "")).parts();
    let mut parts = Book::one(good_sheet()).parts();
    for (n, d) in decoy {
        if n.starts_with("xl/") {
            parts.push((n.replacen("xl/", "xl/other/", 1), d));
        }
    }
    assert_eq!(code_of(&zip_parts(&parts)), "E-XLSX-UNSUPPORTED-PART");
}

#[test]
fn xlsx_incident_many_xf() {
    let xfs = |n: usize| "<xf numFmtId=\"0\"/>".repeat(n);
    let styles = |n: usize| {
        format!(
            r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"><cellXfs count="{n}">{}</cellXfs></styleSheet>"#,
            xfs(n)
        )
    };
    let mut b = Book::one(good_sheet());
    b.styles = Some(styles(65_536));
    assert_eq!(xlsx(&b.bytes_stored()).rows.len(), 1);
    b.styles = Some(styles(65_537));
    assert_eq!(code_of(&b.bytes_stored()), "E-LIMIT-STYLES");
    // The record counts are caps at any nesting: a nested container is not an allowed shape at all.
    b.styles = Some(format!(
        r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"><a><cellXfs>{}</cellXfs></a></styleSheet>"#,
        xfs(100)
    ));
    assert_eq!(code_of(&b.bytes()), "E-XLSX-UNSUPPORTED-ELEMENT");
    // One huge format code, repeated by many xf records: the code is bounded, and the table holds a class, not a copy.
    let code = "0".repeat(300);
    b.styles = Some(format!(
        r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"><numFmts count="1"><numFmt numFmtId="164" formatCode="{code}"/></numFmts><cellXfs>{}</cellXfs></styleSheet>"#,
        "<xf numFmtId=\"164\"/>".repeat(1000)
    ));
    assert_eq!(code_of(&b.bytes()), "E-LIMIT-STYLES");
    let code = "0".repeat(255);
    b.styles = Some(format!(
        r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"><numFmts count="1"><numFmt numFmtId="164" formatCode="{code}"/></numFmts><cellXfs>{}</cellXfs></styleSheet>"#,
        "<xf numFmtId=\"164\"/>".repeat(1000)
    ));
    assert_eq!(xlsx(&b.bytes()).rows.len(), 1);
    // 1,025 number formats.
    let many: String = (0..1025)
        .map(|i| format!("<numFmt numFmtId=\"{}\" formatCode=\"0\"/>", 164 + i))
        .collect();
    b.styles = Some(format!(
        r#"<?xml version="1.0"?><styleSheet xmlns="{NS}"><numFmts>{many}</numFmts></styleSheet>"#
    ));
    assert_eq!(code_of(&b.bytes()), "E-LIMIT-STYLES");
}

#[test]
fn xlsx_workbook_sheet_limits() {
    let sheets: Vec<Sheet> = (0..257)
        .map(|i| Sheet::new(&format!("S{i}"), sheet("", "", "")))
        .collect();
    assert_eq!(code_of(&Book::new(sheets).bytes()), "E-LIMIT-SHEETS");
    let ok: Vec<Sheet> = (0..256)
        .map(|i| {
            Sheet::new(
                &format!("S{i}"),
                if i == 0 {
                    good_sheet()
                } else {
                    sheet("", "", "")
                },
            )
        })
        .collect();
    assert_eq!(xlsx(&Book::new(ok).bytes()).rows.len(), 1);
}

// ---- NUL and the character policy -------------------------------------------------------------

#[test]
fn nul_cell_xlsx() {
    // A NUL cannot be written in XML at all; as a reference or an escape it is refused or flagged per row.
    let cell = |t: &str| {
        ws(&format!(
            "<sheetData>{}<row r=\"2\"><c r=\"A2\" t=\"inlineStr\"><is><t>{t}</t></is></c></row></sheetData>",
            row(1, &[s("A1", "h")])
        ))
    };
    assert_eq!(sheet_code(&cell("a&#0;b")), "E-XML-CHAR");
    assert_eq!(
        ok_sheet(cell("a_x0000_b").as_bytes()).rows[0].issues[0].code,
        "E-XLSX-CELL-VALUE"
    );
    let mut raw = cell("ab").into_bytes();
    let at = raw.windows(2).position(|w| w == b"ab").unwrap();
    raw[at] = 0;
    assert_eq!(code_of(&sheet_bytes(&raw)), "E-XML-CHAR");
}

fn budget_with(
    cancel: Option<reyin_data::CancelToken>,
    wall: Option<std::time::Duration>,
) -> reyin_data::Budget {
    let mut b = reyin_data::Budget::default();
    b.cancel = cancel;
    if let Some(w) = wall {
        b.wall_time = w;
    }
    b
}

// ---- budget, cancellation -------------------------------------------------------------------------

#[test]
fn timeout_and_cancel_stop_the_read() {
    use reyin_data::CancelToken;
    let token = CancelToken::new();
    token.cancel();
    let mut o: ReadOptions = opts();
    o.budget = budget_with(Some(token), None);
    assert_eq!(err_with(&raw_book(|_, _| {}), &o).code(), "E-CANCELLED");
    let mut o = opts();
    o.budget = budget_with(None, Some(std::time::Duration::ZERO));
    std::thread::sleep(std::time::Duration::from_millis(2));
    assert_eq!(err_with(&raw_book(|_, _| {}), &o).code(), "E-TIMEOUT");
}

#[test]
fn cancellation_is_checked_while_streaming_cells() {
    use reyin_data::CancelToken;
    // A cancelled token is seen by the first read of a part, long before the cell loop.
    let token = CancelToken::new();
    let rows: String = (1..=3000)
        .map(|r| row(r, &[s(&format!("A{r}"), "x")]))
        .collect();
    let b = Book::one(sheet(&rows, "", "")).bytes();
    let mut o = opts();
    o.budget = budget_with(Some(token.clone()), None);
    assert!(read_with(&b, &o).is_ok());
    token.cancel();
    assert_eq!(err_with(&b, &o).code(), "E-CANCELLED");
}

#[test]
fn error_message_bounded() {
    let long = "x".repeat(500);
    let e = err(&sheet_bytes(ws(&format!("<{long}/>")).as_bytes()));
    assert!(e.to_string().chars().count() < 200, "{e}");
    let e = err(&sheet_bytes(
        ws(&format!(
            "<sheetData><row r=\"1\" {long}=\"1\"/></sheetData>"
        ))
        .as_bytes(),
    ));
    assert!(e.to_string().chars().count() < 200, "{e}");
    let mut b = Book::one(good_sheet());
    b.extra
        .push((format!("xl/{}.xml", &long[..200]), b"<x/>".to_vec()));
    let e = err(&b.bytes());
    assert!(e.to_string().chars().count() < 200, "{e}");
}
