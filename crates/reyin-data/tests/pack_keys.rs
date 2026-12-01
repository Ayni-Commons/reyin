//! The built-in key packs over entered and listed data, the use-time rules of
//! prompts and constants, and the canary (LP1 section 21: LP-K1, LP-K3, LP-805,
//! LP-810, LP-820, LP-827, LP-828).
#![allow(clippy::unwrap_used)]

mod pack_support;

use pack_support::*;
use reyin_data::pack::{
    BuiltinPacks, InstanceState, IssueKind, LabelPack, MemberInput, RowRange, SecretText,
    SkipReason, expand, group_rows,
};
use reyin_data::{Budget, Table, ValidateOptions};
use reyin_model::label::{VariableDecl, VariableKind};

const CANARY: &str = "CANARY-7f3a91c04b2e58d6-not-a-real-key";

fn private_decls(fingerprint_required: bool) -> Vec<VariableDecl> {
    vec![
        text("key_name", true),
        text("key_type", false),
        text("fingerprint", fingerprint_required),
        decl("key_text", VariableKind::Secret { multiline: false }, true),
    ]
}

fn public_decls(fingerprint_required: bool) -> Vec<VariableDecl> {
    vec![
        text("key_name", true),
        text("key_type", false),
        text("fingerprint", fingerprint_required),
        text("key_text", true),
    ]
}

fn fingerprint_decls() -> Vec<VariableDecl> {
    vec![text("key_name", true), text("fingerprint", true)]
}

fn ssh_decls() -> Vec<VariableDecl> {
    vec![text("key_name", true), text("key_text", true)]
}

fn expand_backup(table: &Table) -> reyin_data::pack::Expansion {
    let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap();
    let (a, b, c) = (
        private_decls(false),
        public_decls(false),
        fingerprint_decls(),
    );
    let inputs = vec![
        MemberInput::from_member(&pack.members[0], &a),
        MemberInput::from_member(&pack.members[1], &b),
        MemberInput::from_member(&pack.members[2], &c),
    ];
    let g = group_rows(table, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
    expand(
        table,
        &g,
        pack,
        &inputs,
        &ValidateOptions::default(),
        &Budget::default(),
    )
    .unwrap()
}

fn entered(fingerprint: &str) -> Table {
    Table::from_entered(
        ["key_name", "key_type", "public_key", "fingerprint"],
        [[
            "ci-signing",
            "Ed25519",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example",
            fingerprint,
        ]],
    )
    .unwrap()
}

mod pack {
    use super::*;

    #[test]
    fn entered_table_is_memory_only() {
        // LP-805: no source file hash, no path, no confirmation needed.
        let t = entered("SHA256:abc");
        assert!(t.source.sha256.is_empty());
        assert_eq!(t.source.byte_len, 0);
        assert!(t.header_decision.value == reyin_data::HeaderMode::Present);
        assert!(!t.header_decision.needs_confirmation);
        assert_eq!(t.source.name.as_deref(), Some("entered"));
    }

    #[test]
    fn entered_table_one_row_record() {
        let t = entered("SHA256:abc");
        let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap();
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        assert_eq!(g.groups.len(), 1);
        // Two rows are refused, never truncated (LP-101).
        let two = Table::from_entered(["key_name"], [["a"], ["b"]]).unwrap();
        assert!(group_rows(&two, &pack.data, RowRange::ALL, &Budget::default()).is_err());
        // Limits apply to entered values too.
        let big = "x".repeat(70_000);
        assert!(Table::from_entered(["a"], [[big]]).is_err());
    }

    #[test]
    fn vector_key_backup_set() {
        // LP-K1 at the data level: three entries, three prints; the private key is asked, never read.
        let e = expand_backup(&entered("SHA256:abc"));
        assert_eq!((e.entries, e.prints), (3, 3));
        for m in &e.members {
            assert_eq!(m.instances.len(), 1);
            assert_eq!(
                m.instances[0].state,
                InstanceState::Ready,
                "{}",
                m.member_id
            );
            assert!(
                m.missing_required.is_empty(),
                "{}: {:?}",
                m.member_id,
                m.missing_required
            );
        }
        let private = &e.members[0];
        assert_eq!(private.prompt_keys, ["key_text"]);
        assert!(
            !private.instances[0]
                .record
                .as_ref()
                .unwrap()
                .contains_key("key_text")
        );
        assert!(e.members[1].prompt_keys.is_empty());
        // The public member binds key_text to the public_key column: a public value.
        let public = e.members[1].instances[0].record.as_ref().unwrap();
        assert!(
            public["key_text"]
                .as_str()
                .unwrap()
                .starts_with("ssh-ed25519 ")
        );
        assert!(
            e.members
                .iter()
                .all(|m| m.instances.iter().all(|i| !i.contains_secrets))
        );
    }

    #[test]
    fn vector_key_backup_missing_fingerprint() {
        // LP-K2: the fingerprint label needs it; the group policy of the planner does the rest.
        let e = expand_backup(&entered(""));
        assert_eq!(e.members[2].instances[0].state, InstanceState::Invalid);
        assert_eq!(
            e.members[2].instances[0].issues[0].code,
            "E-REC-REQUIRED-EMPTY"
        );
        assert_eq!(e.members[2].instances[0].issues[0].kind, IssueKind::Data);
    }

    #[test]
    fn vector_key_list() {
        // LP-K3: 4 rows, row 3 without a fingerprint, row 4 without a public key.
        let t = Table::from_entered(
            ["key_name", "public_key", "fingerprint"],
            [
                ["a", "ssh-ed25519 AAAAEXAMPLE1", "SHA256:1"],
                ["b", "ssh-ed25519 AAAAEXAMPLE2", "SHA256:2"],
                ["c", "ssh-ed25519 AAAAEXAMPLE3", ""],
                ["d", "", "SHA256:4"],
            ],
        )
        .unwrap();
        let pack = BuiltinPacks::get("builtin-key-set-list").unwrap();
        let (a, b) = (ssh_decls(), fingerprint_decls());
        let inputs = vec![
            MemberInput::from_member(&pack.members[0], &a),
            MemberInput::from_member(&pack.members[1], &b),
        ];
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(
            &t,
            &g,
            pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap();
        let st = |m: usize| -> Vec<InstanceState> {
            e.members[m].instances.iter().map(|i| i.state).collect()
        };
        use InstanceState::*;
        assert_eq!(st(0), [Ready, Ready, Ready, Invalid]);
        assert_eq!(
            st(1),
            [Ready, Ready, Skipped(SkipReason::ConditionFalse), Ready]
        );
        assert_eq!(e.entries, 8);
        let ready: usize = e
            .members
            .iter()
            .flat_map(|m| &m.instances)
            .filter(|i| i.state == Ready)
            .count();
        assert_eq!(ready, 6);
        assert!(e.members.iter().all(|m| m.prompt_keys.is_empty()));
        assert!(
            !e.members
                .iter()
                .flat_map(|m| &m.instances)
                .any(|i| i.contains_secrets)
        );
    }

    #[test]
    fn prompt_requires_secret_variable() {
        // LP-810 at use: a prompt key must name a Secret variable of the bound template.
        let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap();
        let t = entered("SHA256:abc");
        let (b, c) = (public_decls(false), fingerprint_decls());
        let not_secret = private_decls(false)
            .into_iter()
            .map(|mut d| {
                if d.key == "key_text" {
                    d.kind = VariableKind::Text { max_len: None };
                }
                d
            })
            .collect::<Vec<_>>();
        let inputs = vec![
            MemberInput::from_member(&pack.members[0], &not_secret),
            MemberInput::from_member(&pack.members[1], &b),
            MemberInput::from_member(&pack.members[2], &c),
        ];
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(
            &t,
            &g,
            pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "E-PACK-PROMPT-KIND");
        let m: reyin_model::Error = e.into();
        assert_eq!(m.code.as_str(), "E_UNSUPPORTED_OPTION");
        // A key that is not in the template at all is refused the same way.
        let none: Vec<VariableDecl> = private_decls(false)
            .into_iter()
            .filter(|d| d.key != "key_text")
            .collect();
        let inputs = vec![
            MemberInput::from_member(&pack.members[0], &none),
            MemberInput::from_member(&pack.members[1], &b),
            MemberInput::from_member(&pack.members[2], &c),
        ];
        let e = expand(
            &t,
            &g,
            pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "E-PACK-PROMPT-KIND");
    }

    #[test]
    fn pack_use_const_secret() {
        // E-PACK-CONST-SECRET: a constant cannot fill a Secret variable.
        let mut pack = order_pack();
        pack.members[1].constants.insert(
            "sender".into(),
            reyin_data::pack::ConstValue::Text("x".into()),
        );
        let mut ret = return_decls();
        ret[2].kind = VariableKind::Secret { multiline: false };
        let (s, p) = (shipping_decls(), product_decls());
        let inputs = order_inputs(&pack, &s, &ret, &p);
        let t = d1();
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(
            &t,
            &g,
            &pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap_err();
        assert_eq!(e.code(), "E-PACK-CONST-SECRET");
        assert_eq!(e.pointer(), "/constants/sender");
        let m: reyin_model::Error = e.into();
        assert_eq!(m.code.as_str(), "E_UNSUPPORTED_OPTION");
    }

    #[test]
    fn secret_column_run_flags_secrets() {
        // LP-829: a user pack may bind a Secret variable to a data column; the instance says so.
        let json = r#"{ "format": "reyin-label-pack", "version": 1, "id": "wifi", "name": "Wi-Fi",
          "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
          "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
          "data": { "shape": "rows" },
          "members": [ { "id": "card", "title": "Card", "template": { "id": "t" }, "repeat": "perRow",
            "columns": [ { "key": "ssid", "column": { "by-header": "ssid" } },
                         { "key": "password", "column": { "by-header": "password" } } ] } ] }"#;
        let pack = LabelPack::parse(json.as_bytes()).unwrap();
        let decls = vec![
            text("ssid", true),
            decl("password", VariableKind::Secret { multiline: false }, true),
        ];
        let t = Table::from_entered(["ssid", "password"], [["Guest", CANARY]]).unwrap();
        let inputs = vec![MemberInput::from_member(&pack.members[0], &decls)];
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        let e = expand(
            &t,
            &g,
            &pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
        .unwrap();
        let inst = &e.members[0].instances[0];
        assert!(inst.contains_secrets);
        // The value is in the record (it must be printed) but never in Debug output.
        assert_eq!(inst.record.as_ref().unwrap()["password"], CANARY);
        let shown = format!("{e:?} {inst:?}");
        assert!(
            !shown.contains(CANARY) && !shown.contains("Guest"),
            "{shown}"
        );
    }

    fn wifi_pack(include: &str) -> LabelPack {
        let json = format!(
            r#"{{ "format": "reyin-label-pack", "version": 1, "id": "wifi", "name": "Wi-Fi",
          "created": "2026-11-18T00:00:00Z", "updated": "2026-11-18T00:00:00Z",
          "source": {{ "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" }},
          "data": {{ "shape": "rows" }},
          "members": [ {{ "id": "card", "title": "Card", "template": {{ "id": "t" }}, "repeat": "perRow",
            {include}
            "columns": [ {{ "key": "ssid", "column": {{ "by-header": "ssid" }} }},
                         {{ "key": "password", "column": {{ "by-header": "password" }} }},
                         {{ "key": "alias", "column": {{ "by-header": "password" }} }} ] }} ] }}"#
        );
        LabelPack::parse(json.as_bytes()).unwrap()
    }

    fn run_wifi(
        pack: &LabelPack,
        secret: &str,
    ) -> Result<reyin_data::pack::Expansion, reyin_data::pack::PackError> {
        let decls = vec![
            text("ssid", true),
            decl("password", VariableKind::Secret { multiline: false }, true),
            text("alias", false),
        ];
        let t = Table::from_entered(["ssid", "password"], [["Guest", secret]]).unwrap();
        let inputs = vec![MemberInput::from_member(&pack.members[0], &decls)];
        let g = group_rows(&t, &pack.data, RowRange::ALL, &Budget::default()).unwrap();
        expand(
            &t,
            &g,
            pack,
            &inputs,
            &ValidateOptions::default(),
            &Budget::default(),
        )
    }

    #[test]
    fn include_on_secret_refused() {
        // M1: an include may not read a Secret key or its column, so the state of an entry never depends on the secret.
        for inc in [
            r#""include": { "op": "starts_with", "path": "value.password", "value": "A" },"#,
            r#""include": { "exists": "value.password" },"#,
            r#""include": { "not": { "op": "eq", "path": "value.password", "value": "x" } },"#,
            r#""include": { "nonEmpty": { "by-header": "password" } },"#,
            r#""include": { "empty": { "by-header": "password" } },"#,
            // A second key bound to the same column as the secret.
            r#""include": { "op": "contains", "path": "value.alias", "value": "a" },"#,
        ] {
            let pack = wifi_pack(inc);
            for secret in [CANARY, "other value", ""] {
                let e = run_wifi(&pack, secret).unwrap_err();
                assert_eq!(e.code(), "E-PACK-INCLUDE-SECRET", "{inc}");
            }
        }
        // An include on a non-secret column is fine, and the plan states do not depend on the secret value.
        let pack =
            wifi_pack(r#""include": { "op": "eq", "path": "value.ssid", "value": "Guest" },"#);
        let a = run_wifi(&pack, CANARY).unwrap();
        let b = run_wifi(&pack, "a completely different secret").unwrap();
        let shape = |e: &reyin_data::pack::Expansion| {
            e.members[0]
                .instances
                .iter()
                .map(|i| (i.state, i.copies, i.issues.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&a), shape(&b));
    }

    #[test]
    fn copies_and_group_key_on_secret_refused() {
        // N1: the copy count, the copies state and the group structure never derive from a secret.
        let copies =
            wifi_pack(r#""copies": { "column": { "by-header": "password" }, "max": 50 },"#);
        for secret in ["3", "x", CANARY, ""] {
            assert_eq!(
                run_wifi(&copies, secret).unwrap_err().code(),
                "E-PACK-SECRET-DERIVED"
            );
        }
        let mut grouped = wifi_pack("");
        grouped.data = reyin_data::pack::DataSpec::new(
            reyin_data::pack::Shape::Grouped,
            vec![reyin_data::ColumnRef::ByHeader("password".into())],
        );
        grouped.members[0].repeat = reyin_data::pack::Repeat::PerLine;
        for secret in ["a", CANARY] {
            assert_eq!(
                run_wifi(&grouped, secret).unwrap_err().code(),
                "E-PACK-SECRET-DERIVED"
            );
        }
    }

    // ---- the canary (LP-827, LP-828) -------------------------------------------------------

    /// Variants of `needle` a careless writer might leave: base64 (standard and URL-safe), hex, UTF-16LE.
    fn forms(needle: &str) -> Vec<Vec<u8>> {
        const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        fn b64(data: &[u8], alphabet: &[u8; 64]) -> Vec<u8> {
            let mut out = Vec::new();
            for chunk in data.chunks(3) {
                let n = chunk
                    .iter()
                    .enumerate()
                    .fold(0u32, |a, (i, b)| a | (u32::from(*b) << (16 - 8 * i)));
                for i in 0..=chunk.len() {
                    out.push(alphabet[((n >> (18 - 6 * i)) & 63) as usize]);
                }
            }
            out
        }
        let url: Vec<u8> = STD
            .iter()
            .map(|c| match c {
                b'+' => b'-',
                b'/' => b'_',
                c => *c,
            })
            .collect();
        let url: [u8; 64] = url.try_into().unwrap();
        let bytes = needle.as_bytes();
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let utf16: Vec<u8> = needle.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut v = vec![
            bytes.to_vec(),
            hex.to_uppercase().into_bytes(),
            hex.into_bytes(),
            utf16,
        ];
        // Every alignment of the base64 form, since the needle may sit at any offset.
        for skip in 0..3 {
            let tail = &bytes[skip..];
            v.push(b64(tail, STD));
            v.push(b64(tail, &url));
        }
        v
    }

    /// Whether any 12-byte window of any form of `needle` occurs in `hay`.
    fn leaks(hay: &[u8], needle: &str) -> bool {
        forms(needle)
            .iter()
            .any(|f| f.windows(12).any(|w| hay.windows(12).any(|h| h == w)))
    }

    fn scan_dir(dir: &std::path::Path, needle: &str) -> bool {
        let mut found = false;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found |= scan_dir(&path, needle);
            } else {
                found |= leaks(&std::fs::read(&path).unwrap(), needle);
            }
        }
        found
    }

    #[test]
    fn canary_no_key_material_in_any_pack_or_plan() {
        let secret = SecretText::new(CANARY.to_owned());
        // The built-in backup set planned over an entered row; the secret is held outside every plan structure.
        let e = expand_backup(&entered("SHA256:abc"));
        let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap();
        let dir = std::env::temp_dir().join(format!("reyin-canary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let packs = reyin_data::pack::FsPackStore::new(dir.join("label-packs"));
        let dup = reyin_data::pack::duplicate_pack(
            pack,
            "my-backup",
            "My backup",
            "2026-11-19T08:00:00Z",
        )
        .unwrap();
        reyin_data::pack::PackStore::save(&packs, &dup).unwrap();
        let binds = reyin_data::pack::FsBindingStore::new(dir.join("label-pack-bindings"));
        let mut b = reyin_data::pack::PackBindings::new("my-backup");
        b.printers.insert("card".into(), "printer-1".into());
        binds.save(&b).unwrap();
        // 1. Positive control: the scanner does find the canary when something writes it.
        let probe = dir.join("probe");
        std::fs::create_dir_all(&probe).unwrap();
        std::fs::write(probe.join("leak.bin"), format!("xx{CANARY}yy")).unwrap();
        assert!(
            scan_dir(&dir, CANARY),
            "the scanner must detect a deliberate leak"
        );
        std::fs::remove_dir_all(&probe).unwrap();
        // 2. Nothing the product wrote holds the canary or its forms.
        assert!(!scan_dir(&dir, CANARY));
        // 3. Nothing in the plan, the pack or any rendering of them does.
        let everything = format!(
            "{e:?}\n{e:#?}\n{}\n{}\n{}\n{secret:?}\n{secret}\n{pack:?}",
            String::from_utf8(pack.to_bytes()).unwrap(),
            pack.digest(),
            serde_json::to_string(&e.members[0].instances[0].record).unwrap(),
        );
        assert!(!leaks(everything.as_bytes(), CANARY));
        // 4. No private key material shape in any built-in pack or in the plan records.
        for p in BuiltinPacks::list() {
            for s in String::from_utf8(p.to_bytes()).unwrap().split('"') {
                assert!(reyin_data::pack::key_material_shape(s).is_none());
                assert!(!reyin_data::pack::looks_like_private_key(s));
            }
        }
        for m in &e.members {
            for i in &m.instances {
                for v in i.record.iter().flat_map(|r| r.values()) {
                    assert!(!reyin_data::pack::looks_like_private_key(
                        v.as_str().unwrap_or("")
                    ));
                }
            }
        }
        // 5. The secret itself stays usable by the one place that renders it.
        assert!(secret.ct_eq(CANARY));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
