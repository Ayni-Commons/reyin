#![allow(clippy::unwrap_used)]

//! Golden resolved documents for every built-in template with its sample data.
//!
//! Regenerate with `REYIN_BLESS=1 cargo test -p reyin-templates --test golden` and
//! review the diff — the outputs must change only when a template or the engine's
//! output intentionally changes.

use std::path::PathBuf;

use reyin_templates::{Engine, RenderContext, builtin};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden_path(id: &str) -> PathBuf {
    let name = id.strip_prefix("builtin:").expect("builtin id");
    golden_dir().join(format!("{name}.resolved.json"))
}

#[test]
fn builtins_match_goldens() {
    let engine = Engine::new();
    let mut checked = 0usize;
    for info in builtin::list() {
        let tpl = builtin::get(info.id).unwrap_or_else(|| panic!("{} loads", info.id));
        let sample = builtin::sample(info.id).unwrap_or_else(|| panic!("{} sample", info.id));
        let mut ctx = RenderContext::fixed();
        let outcome = engine
            .resolve(&tpl, std::slice::from_ref(&sample), &mut ctx)
            .unwrap_or_else(|e| panic!("{} resolves: {e}", info.id));
        assert_eq!(outcome.labels.len(), 1, "{} one label", info.id);

        let rendered =
            serde_json::to_string_pretty(&outcome.labels[0].document).expect("document serializes");

        let path = golden_path(info.id);
        if std::env::var_os("REYIN_BLESS").is_some() {
            std::fs::create_dir_all(golden_dir()).expect("golden dir");
            std::fs::write(&path, format!("{rendered}\n")).expect("write golden");
        }
        let expected = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e} (run with REYIN_BLESS=1)", path.display()));
        assert_eq!(
            rendered.trim_end(),
            expected.trim_end(),
            "{} resolved document drifted (bless with REYIN_BLESS=1 after review)",
            info.id
        );
        checked += 1;
    }
    assert_eq!(checked, builtin::list().len());
}
