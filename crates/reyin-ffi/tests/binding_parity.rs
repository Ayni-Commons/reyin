//! Keeps `docs/guides/binding-parity.md` true: every name in its operations table is declared
//! by that binding, and the Node.js and Dart error code lists equal its error code table. The C
//! status column is checked against the ABI mapping in `status.rs`.

#[path = "support/parity_page.rs"]
mod parity_page;

use parity_page::{page, root, rows};
use std::{collections::BTreeSet, fs};

fn read(paths: &[&str]) -> String {
    paths
        .iter()
        .map(|path| fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}")))
        .collect()
}

/// The names written in backticks in a cell.
fn names(cell: &str) -> impl Iterator<Item = &str> {
    cell.split('`').skip(1).step_by(2)
}

/// Whether `name` is declared: a call shape `name(`, a Dart getter `get name` or a field `name;`.
fn declared(surface: &str, name: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    surface.match_indices(name).any(|(at, _)| {
        let before = surface[..at].chars().next_back();
        let after = surface[at + name.len()..].chars().next();
        !before.is_some_and(ident)
            && (matches!(after, Some('(' | ';')) || surface[..at].ends_with("get "))
    })
}

#[test]
fn every_listed_operation_is_declared_by_its_binding() {
    let Some(page) = page() else { return };
    let surfaces = [
        ("C", read(&["crates/reyin-ffi/include/reyin.h"])),
        ("Node.js", read(&["bindings/node/index.d.ts"])),
        (
            "Python",
            read(&[
                "bindings/python/python/reyin/__init__.py",
                "bindings/python/python/reyin/_async.py",
                "bindings/python/python/reyin/sync.py",
                "bindings/python/python/reyin/qr.py",
            ]),
        ),
        (
            "Dart",
            read(&[
                "bindings/dart/reyin/lib/src/impl_reyin.dart",
                "bindings/dart/reyin/lib/src/impl_services.dart",
            ]),
        ),
    ];
    let table = rows(&page, "## Operations");
    assert!(table.len() > 20, "operations table not found");
    for row in &table {
        assert_eq!(row.len(), 5, "{row:?}");
        for ((binding, surface), cell) in surfaces.iter().zip(&row[1..]) {
            assert!(
                cell == "—" || names(cell).next().is_some(),
                "{}: {binding} cell is neither a name nor a dash",
                row[0]
            );
            for name in names(cell) {
                let name = name.rsplit('.').next().unwrap_or(name);
                assert!(
                    declared(surface, name),
                    "{}: {binding} declares no `{name}`",
                    row[0]
                );
            }
        }
    }
}

#[test]
fn node_and_dart_error_codes_match_the_page() {
    let Some(page) = page() else { return };
    let table = rows(&page, "## Error codes");
    let expected: BTreeSet<(String, String)> = table
        .iter()
        .map(|row| {
            // The code is the first word: a binding-level row adds a note after it.
            let code = row[0].split_whitespace().next().unwrap_or_default();
            (
                code.trim_matches('`').into(),
                row[2].trim_matches('`').into(),
            )
        })
        .collect();
    let codes: BTreeSet<String> = expected.iter().map(|(code, _)| code.clone()).collect();

    let node = read(&["bindings/node/index.d.ts"]);
    // Node.js reports the registry's `ErrorCode` and its own `NodeErrorCode` additions.
    let node_codes: BTreeSet<String> = ["export type ErrorCode =", "export type NodeErrorCode ="]
        .iter()
        .flat_map(|start| {
            let union = node
                .split(start)
                .nth(1)
                .and_then(|rest| rest.split(';').next())
                .unwrap_or_else(|| panic!("Node.js `{start}` type"));
            // The string literals of the union that look like `'E_[A-Z_]+'`.
            union
                .split('\'')
                .skip(1)
                .step_by(2)
                .filter(|text| {
                    text.strip_prefix("E_").is_some_and(|rest| {
                        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_uppercase() || c == '_')
                    })
                })
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(node_codes, codes, "Node.js ErrorCode differs from the page");

    // Enum values are written `name('E_CODE'),` (the last one ends in `;`).
    let dart = read(&["bindings/dart/reyin/lib/src/api/errors.dart"]);
    let dart_codes: BTreeSet<(String, String)> = dart
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once("('")?;
            let code = rest
                .strip_suffix("'),")
                .or_else(|| rest.strip_suffix("');"))?;
            Some((code.into(), name.into()))
        })
        .collect();
    assert_eq!(dart_codes, expected, "Dart ErrorCode differs from the page");
}
