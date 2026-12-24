//! Preset stores (F2-040 to F2-044): the in-memory store, the file
//! store (feature `fs`), import rules and hostile directory contents.
#![allow(clippy::unwrap_used, clippy::field_reassign_with_default)]

use reyin_data::{
    ColumnBinding, ColumnMapping, ColumnRef, ImportOptions, MAX_STORE_ENTRIES, MappingPreset,
    MemoryPresetStore, PresetId, PresetStore, import_preset,
};

fn preset(id: &str) -> MappingPreset {
    let mut p = MappingPreset::new(id, format!("Preset {id}"));
    p.created = "2026-11-16T10:00:00Z".into();
    p.updated = "2026-11-16T10:00:00Z".into();
    p.mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "sku",
        ColumnRef::ByHeader("SKU".into()),
    )]);
    p
}

fn id(s: &str) -> PresetId {
    PresetId::new(s).unwrap()
}

fn with_x_field(p: &MappingPreset) -> Vec<u8> {
    let text = String::from_utf8(p.to_bytes()).unwrap();
    text.replacen('{', "{\n  \"x-note\": \"foreign\",", 1)
        .into_bytes()
}

// ---- memory store ------------------------------------------------------------

#[test]
fn memory_store_basics() {
    let s = MemoryPresetStore::new();
    assert!(s.list().unwrap().is_empty());
    for n in ["b", "a", "c"] {
        s.save(&preset(n)).unwrap();
    }
    let ids: Vec<String> = s.list().unwrap().into_iter().map(|e| e.id).collect();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(s.load(&id("b")).unwrap(), preset("b"));
    assert!(s.exists(&id("a")).unwrap() && !s.exists(&id("z")).unwrap());
    // Replace under the same id.
    let mut p = preset("a");
    p.name = "Renamed".into();
    s.save(&p).unwrap();
    assert_eq!(s.load(&id("a")).unwrap().name, "Renamed");
    s.delete(&id("a")).unwrap();
    assert_eq!(s.load(&id("a")).unwrap_err().code(), "E-PRESET-IO");
    assert_eq!(s.delete(&id("a")).unwrap_err().code(), "E-PRESET-IO");
    assert_eq!(s.load_all().unwrap().len(), 2);
}

#[test]
fn memory_store_validates_and_is_bounded() {
    let s = MemoryPresetStore::new();
    let mut bad = preset("ok");
    bad.name = String::new();
    assert_eq!(s.save(&bad).unwrap_err().code(), "E-PRESET-FIELD-TYPE");
    assert!(s.list().unwrap().is_empty());
    let mut bad = preset("ok");
    bad.mapping = ColumnMapping::new(vec![ColumnBinding::new("sku", ColumnRef::Index(5000))]);
    assert_eq!(s.save(&bad).unwrap_err().code(), "E-PRESET-COLUMN");
    for i in 0..MAX_STORE_ENTRIES {
        s.save(&preset(&format!("p{i}"))).unwrap();
    }
    assert_eq!(
        s.save(&preset("one-more")).unwrap_err().code(),
        "E-PRESET-LIMIT"
    );
    s.save(&preset("p0")).unwrap(); // replacing is not growing
    assert_eq!(s.list().unwrap().len(), MAX_STORE_ENTRIES);
}

// ---- import rules --------------------------------------------------------------

#[test]
fn import_never_overwrites_unasked_and_writes_canonical_bytes() {
    let s = MemoryPresetStore::new();
    s.save(&preset("mine")).unwrap();
    let foreign = with_x_field(&preset("mine"));
    let e = import_preset(&s, &foreign, &ImportOptions::default()).unwrap_err();
    assert_eq!(e.code(), "E-PRESET-EXISTS");
    assert_eq!(s.load(&id("mine")).unwrap(), preset("mine"), "untouched");
    // Under a new id it is imported, `x-` fields dropped.
    let mut o = ImportOptions::default();
    o.rename = Some(id("theirs"));
    let p = import_preset(&s, &foreign, &o).unwrap();
    assert_eq!(p.id, "theirs");
    assert!(
        !String::from_utf8(s.load(&id("theirs")).unwrap().to_bytes())
            .unwrap()
            .contains("x-note")
    );
    // Replacing is possible only when asked.
    let mut o = ImportOptions::default();
    o.replace = true;
    let mut changed = preset("mine");
    changed.name = "Changed".into();
    import_preset(&s, &changed.to_bytes(), &o).unwrap();
    assert_eq!(s.load(&id("mine")).unwrap().name, "Changed");
}

#[test]
fn import_is_inert_and_strict() {
    let s = MemoryPresetStore::new();
    for bad in [&b"[]"[..], b"{}", b"\xFF", b"{\"id\":\"a\",\"id\":\"b\"}"] {
        assert!(import_preset(&s, bad, &ImportOptions::default()).is_err());
    }
    assert!(s.list().unwrap().is_empty());
    // Paths and URLs inside are only data.
    let mut p = preset("web");
    p.mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "sku",
        ColumnRef::ByHeader("https://x.test/a?b=../../etc/passwd".into()),
    )]);
    p.ignore = vec!["file:///etc/passwd".into(), "$(id)".into()];
    import_preset(&s, &p.to_bytes(), &ImportOptions::default()).unwrap();
    assert_eq!(s.load(&id("web")).unwrap(), p);
}

#[test]
fn preset_ids_cannot_be_paths() {
    for bad in [
        "",
        "..",
        ".",
        "../a",
        "a/b",
        "a\\b",
        "/abs",
        "A",
        "a b",
        "a.json",
        "a\u{0}b",
        &"a".repeat(64),
    ] {
        assert_eq!(
            PresetId::new(bad).unwrap_err().code(),
            "E-PRESET-ID",
            "{bad:?}"
        );
    }
}

#[test]
fn windows_device_names_are_not_ids() {
    // S-2: refused on every platform so a preset file is portable.
    let mut names: Vec<String> = ["con", "prn", "aux", "nul"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    for d in 1..=9 {
        names.push(format!("com{d}"));
        names.push(format!("lpt{d}"));
    }
    for n in &names {
        assert_eq!(PresetId::new(n).unwrap_err().code(), "E-PRESET-ID", "{n}");
        let e = MappingPreset::new(n, "x").validate().unwrap_err();
        assert_eq!(e.code(), "E-PRESET-ID", "{n}");
    }
    // Near misses are fine.
    for ok in ["console", "com", "com10", "com0", "nul-1", "aux2", "lpt"] {
        assert!(PresetId::new(ok).is_ok(), "{ok}");
    }
}

#[test]
fn memory_create_is_exclusive_under_concurrency() {
    let s = std::sync::Arc::new(MemoryPresetStore::new());
    let results: Vec<_> = (0..8)
        .map(|t| {
            let s = s.clone();
            std::thread::spawn(move || {
                let mut p = preset("race");
                p.name = format!("writer {t}");
                import_preset(&*s, &p.to_bytes(), &ImportOptions::default()).map(|_| t)
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    let winners: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    for r in results.iter().filter_map(|r| r.as_ref().err()) {
        assert_eq!(r.code(), "E-PRESET-EXISTS");
    }
    assert_eq!(
        s.load(&id("race")).unwrap().name,
        format!("writer {}", winners[0])
    );
}

// ---- file store ---------------------------------------------------------------------

#[cfg(feature = "fs")]
mod fs_store {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use reyin_data::{FsPresetStore, MAX_PRESET_BYTES};

    /// A unique scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!(
                "reyin-data-store-{name}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn dir(&self) -> PathBuf {
            self.0.join("mapping-presets")
        }
        fn store(&self) -> FsPresetStore {
            FsPresetStore::new(self.dir())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn file(dir: &Path, id: &str) -> PathBuf {
        dir.join(format!("{id}.reyin-mapping.json"))
    }

    #[test]
    fn save_load_list_delete() {
        let sc = Scratch::new("basic");
        let s = sc.store();
        assert!(
            s.list().unwrap().is_empty(),
            "a missing directory lists empty"
        );
        assert!(!sc.dir().exists(), "reading never creates the directory");
        assert_eq!(s.load(&id("a")).unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.delete(&id("a")).unwrap_err().code(), "E-PRESET-IO");
        assert!(!s.exists(&id("a")).unwrap());
        assert!(!sc.dir().exists());
        for n in ["b", "a"] {
            s.save(&preset(n)).unwrap();
        }
        let list = s.list().unwrap();
        assert_eq!(
            list.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(list.iter().all(|e| e.error.is_none() && e.bindings == 1));
        assert_eq!(s.load(&id("a")).unwrap(), preset("a"));
        // The bytes on disk are the canonical form.
        assert_eq!(
            fs::read(file(&sc.dir(), "a")).unwrap(),
            preset("a").to_bytes()
        );
        s.delete(&id("a")).unwrap();
        assert_eq!(s.list().unwrap().len(), 1);
        assert_eq!(s.load_all().unwrap(), vec![preset("b")]);
    }

    #[test]
    fn store_atomic_save_leaves_no_temporary_files() {
        let sc = Scratch::new("atomic");
        let s = sc.store();
        let mut p = preset("a");
        for i in 0..5 {
            p.name = format!("Version {i}");
            s.save(&p).unwrap();
        }
        let names: Vec<String> = fs::read_dir(sc.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["a.reyin-mapping.json"]);
        assert_eq!(s.load(&id("a")).unwrap().name, "Version 4");
    }

    #[test]
    fn concurrent_saves_of_one_id_leave_a_whole_file() {
        let sc = Scratch::new("threads");
        let s = std::sync::Arc::new(sc.store());
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let s = s.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let mut p = preset("shared");
                        p.name = format!("writer {t} round {i}");
                        p.description = Some("x".repeat(400));
                        s.save(&p).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let p = s.load(&id("shared")).unwrap();
        assert!(p.name.starts_with("writer "));
        assert_eq!(
            fs::read_dir(sc.dir()).unwrap().count(),
            1,
            "no temporary file is left"
        );
    }

    #[test]
    fn invalid_presets_are_rejected_before_anything_is_written() {
        let sc = Scratch::new("invalid");
        let s = sc.store();
        let mut p = preset("ok");
        p.name = String::new();
        assert_eq!(s.save(&p).unwrap_err().code(), "E-PRESET-FIELD-TYPE");
        let mut p = preset("Bad Id");
        p.name = "n".into();
        assert_eq!(s.save(&p).unwrap_err().code(), "E-PRESET-ID");
        assert!(!sc.dir().exists(), "nothing was created");
    }

    #[cfg(unix)]
    #[test]
    fn store_permissions_unix() {
        use std::os::unix::fs::PermissionsExt;
        let sc = Scratch::new("perm");
        let s = sc.store();
        s.save(&preset("a")).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&sc.dir()), 0o700);
        assert_eq!(mode(&file(&sc.dir(), "a")), 0o600);
        // A replaced file keeps the owner-only mode too.
        s.save(&preset("a")).unwrap();
        assert_eq!(mode(&file(&sc.dir(), "a")), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn store_rejects_symlink() {
        use std::os::unix::fs::symlink;
        let sc = Scratch::new("symlink");
        let s = sc.store();
        s.save(&preset("real")).unwrap();
        // A link to a perfectly valid preset elsewhere.
        let outside = sc.0.join("outside.json");
        fs::write(&outside, preset("link").to_bytes()).unwrap();
        symlink(&outside, file(&sc.dir(), "link")).unwrap();
        // ST-02: list reports E-PRESET-IO and never loads it.
        let list = s.list().unwrap();
        let link = list.iter().find(|e| e.id == "link").unwrap();
        assert_eq!(link.error.as_ref().unwrap().code(), "E-PRESET-IO");
        assert!(link.name.is_empty());
        assert!(
            list.iter()
                .find(|e| e.id == "real")
                .unwrap()
                .error
                .is_none()
        );
        assert_eq!(s.load(&id("link")).unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.load_all().unwrap().len(), 1);
        // Saving over a link is refused and leaves the target alone.
        let before = fs::read(&outside).unwrap();
        assert_eq!(s.save(&preset("link")).unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(fs::read(&outside).unwrap(), before);
        assert!(
            fs::symlink_metadata(file(&sc.dir(), "link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        // Deleting through a link is refused too.
        assert_eq!(s.delete(&id("link")).unwrap_err().code(), "E-PRESET-IO");
        assert!(outside.exists());
        // A dangling link and a link to a directory.
        symlink(sc.0.join("nowhere"), file(&sc.dir(), "dangling")).unwrap();
        symlink(&sc.0, file(&sc.dir(), "dir")).unwrap();
        let list = s.list().unwrap();
        for n in ["dangling", "dir"] {
            let e = list.iter().find(|e| e.id == n).unwrap();
            assert_eq!(e.error.as_ref().unwrap().code(), "E-PRESET-IO", "{n}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_store_directory_is_refused() {
        use std::os::unix::fs::symlink;
        let sc = Scratch::new("dirlink");
        let real = sc.0.join("elsewhere");
        fs::create_dir_all(&real).unwrap();
        fs::write(file(&real, "x"), preset("x").to_bytes()).unwrap();
        symlink(&real, sc.dir()).unwrap();
        let s = sc.store();
        assert_eq!(s.list().unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.load(&id("x")).unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.save(&preset("y")).unwrap_err().code(), "E-PRESET-IO");
        assert!(!file(&real, "y").exists());
    }

    #[test]
    fn non_regular_files_are_reported_not_loaded() {
        let sc = Scratch::new("nonreg");
        let s = sc.store();
        s.save(&preset("ok")).unwrap();
        fs::create_dir(file(&sc.dir(), "adir")).unwrap();
        let list = s.list().unwrap();
        let e = list.iter().find(|e| e.id == "adir").unwrap();
        assert_eq!(e.error.as_ref().unwrap().code(), "E-PRESET-IO");
        assert_eq!(s.save(&preset("adir")).unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.delete(&id("adir")).unwrap_err().code(), "E-PRESET-IO");
        assert!(file(&sc.dir(), "adir").is_dir());
    }

    #[test]
    fn store_list_reports_invalid() {
        // One bad file must not hide the rest (F2-042).
        let sc = Scratch::new("invalidlist");
        let s = sc.store();
        s.save(&preset("good")).unwrap();
        fs::write(file(&sc.dir(), "garbage"), b"\xFF\xFEnot json").unwrap();
        fs::write(
            file(&sc.dir(), "newer"),
            String::from_utf8(preset("newer").to_bytes())
                .unwrap()
                .replace("\"version\": 1", "\"version\": 7"),
        )
        .unwrap();
        fs::write(file(&sc.dir(), "UPPER"), preset("upper").to_bytes()).unwrap();
        fs::write(file(&sc.dir(), ""), preset("empty").to_bytes()).unwrap();
        fs::write(file(&sc.dir(), "big"), vec![b' '; MAX_PRESET_BYTES + 1]).unwrap();
        // The file's own id must match its name: no preset can pose as another.
        fs::write(file(&sc.dir(), "posing"), preset("victim").to_bytes()).unwrap();
        let list = s.list().unwrap();
        let code = |n: &str| {
            list.iter()
                .find(|e| e.id == n)
                .unwrap()
                .error
                .as_ref()
                .map(|e| e.code().to_owned())
        };
        assert_eq!(code("good"), None);
        assert_eq!(code("garbage").as_deref(), Some("E-PRESET-SYNTAX"));
        assert_eq!(code("newer").as_deref(), Some("E-PRESET-VERSION-NEWER"));
        assert_eq!(code("UPPER").as_deref(), Some("E-PRESET-ID"));
        assert_eq!(code("").as_deref(), Some("E-PRESET-ID"));
        assert_eq!(code("big").as_deref(), Some("E-PRESET-TOO-LARGE"));
        assert_eq!(code("posing").as_deref(), Some("E-PRESET-ID"));
        assert_eq!(s.load(&id("posing")).unwrap_err().code(), "E-PRESET-ID");
        assert_eq!(s.load_all().unwrap(), vec![preset("good")]);
    }

    #[test]
    fn store_only_reads_its_dir() {
        let sc = Scratch::new("onlydir");
        let s = sc.store();
        s.save(&preset("a")).unwrap();
        // Files elsewhere, in a sub-directory, or with another suffix are ignored.
        fs::write(sc.0.join("b.reyin-mapping.json"), preset("b").to_bytes()).unwrap();
        fs::create_dir(sc.dir().join("sub")).unwrap();
        fs::write(
            sc.dir().join("sub").join("c.reyin-mapping.json"),
            preset("c").to_bytes(),
        )
        .unwrap();
        fs::write(sc.dir().join("d.json"), preset("d").to_bytes()).unwrap();
        fs::write(
            sc.dir().join("e.reyin-mapping.json.bak"),
            preset("e").to_bytes(),
        )
        .unwrap();
        fs::write(sc.dir().join(".a.1.2.tmp"), b"half a file").unwrap();
        let ids: Vec<String> = s.list().unwrap().into_iter().map(|e| e.id).collect();
        assert_eq!(ids, ["a"]);
        assert_eq!(s.load(&id("b")).unwrap_err().code(), "E-PRESET-IO");
    }

    #[test]
    fn store_limits() {
        let sc = Scratch::new("limits");
        let s = sc.store();
        s.save(&preset("seed")).unwrap();
        for i in 0..MAX_STORE_ENTRIES - 1 {
            fs::write(
                file(&sc.dir(), &format!("p{i}")),
                preset(&format!("p{i}")).to_bytes(),
            )
            .unwrap();
        }
        assert_eq!(s.list().unwrap().len(), MAX_STORE_ENTRIES);
        // A new id is refused at 1,000; replacing one is not growing.
        assert_eq!(
            s.save(&preset("one-more")).unwrap_err().code(),
            "E-PRESET-LIMIT"
        );
        assert!(!file(&sc.dir(), "one-more").exists());
        s.save(&preset("p0")).unwrap();
        // Files that are not presets do not count toward the bound (S-6) ...
        for i in 0..200 {
            fs::write(sc.dir().join(format!("stray-{i}")), b"x").unwrap();
        }
        assert_eq!(s.list().unwrap().len(), MAX_STORE_ENTRIES);
        // ... but more than 1,000 preset-named files is an error, never a silent partial list.
        fs::write(file(&sc.dir(), "p-extra"), preset("p-extra").to_bytes()).unwrap();
        assert_eq!(s.list().unwrap_err().code(), "E-PRESET-LIMIT");
    }

    #[test]
    fn import_requires_explicit_path_and_rewrites_canonical() {
        let sc = Scratch::new("import");
        let s = sc.store();
        let src = sc.0.join("shared.json");
        let foreign = with_x_field(&preset("shared"));
        fs::write(&src, &foreign).unwrap();
        // Nothing is discovered on its own.
        assert!(s.list().unwrap().is_empty());
        let p = s.import_file(&src, &ImportOptions::default()).unwrap();
        assert_eq!(p.id, "shared");
        let stored = fs::read(file(&sc.dir(), "shared")).unwrap();
        assert_eq!(
            stored,
            preset("shared").to_bytes(),
            "canonical bytes, not the foreign ones"
        );
        assert_ne!(stored, foreign);
        // Importing the same id again is refused unless asked.
        assert_eq!(
            s.import_file(&src, &ImportOptions::default())
                .unwrap_err()
                .code(),
            "E-PRESET-EXISTS"
        );
        // A missing path, a directory and an oversize file are errors.
        assert_eq!(
            s.import_file(&sc.0.join("none"), &ImportOptions::default())
                .unwrap_err()
                .code(),
            "E-PRESET-IO"
        );
        assert_eq!(
            s.import_file(&sc.0, &ImportOptions::default())
                .unwrap_err()
                .code(),
            "E-PRESET-IO"
        );
        let big = sc.0.join("big.json");
        fs::write(&big, vec![b' '; MAX_PRESET_BYTES + 1]).unwrap();
        assert_eq!(
            s.import_file(&big, &ImportOptions::default())
                .unwrap_err()
                .code(),
            "E-PRESET-TOO-LARGE"
        );
    }

    #[cfg(unix)]
    #[test]
    fn import_refuses_a_symlinked_source() {
        let sc = Scratch::new("importlink");
        let s = sc.store();
        let real = sc.0.join("real.json");
        fs::write(&real, preset("shared").to_bytes()).unwrap();
        let link = sc.0.join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            s.import_file(&link, &ImportOptions::default())
                .unwrap_err()
                .code(),
            "E-PRESET-IO"
        );
        assert!(s.list().unwrap().is_empty());
    }

    #[test]
    fn hostile_content_is_bounded_and_errors_do_not_name_paths() {
        let sc = Scratch::new("hostile");
        let s = sc.store();
        s.save(&preset("ok")).unwrap();
        fs::write(file(&sc.dir(), "deep"), "[".repeat(100_000)).unwrap();
        fs::write(
            file(&sc.dir(), "wide"),
            format!("{{{}}}", "\"a\":1,".repeat(30_000)),
        )
        .unwrap();
        fs::write(file(&sc.dir(), "nul"), vec![0u8; 4096]).unwrap();
        let list = s.list().unwrap();
        for n in ["deep", "wide", "nul"] {
            let e = list
                .iter()
                .find(|e| e.id == n)
                .unwrap()
                .error
                .as_ref()
                .unwrap();
            assert!(e.code().starts_with("E-PRESET-"), "{n}");
        }
        // No error mentions the scratch directory (F1-088: no paths).
        let root = sc.0.to_string_lossy().into_owned();
        let all = format!("{list:?}");
        assert!(!all.contains(&root));
        let e = s.load(&id("missing")).unwrap_err().to_string();
        assert!(!e.contains(&root));
        let e = FsPresetStore::new(sc.0.join("a").join("b").join("nodir"))
            .load(&id("x"))
            .unwrap_err()
            .to_string();
        assert!(!e.contains(&root));
    }

    #[test]
    fn concurrent_imports_without_replace_let_exactly_one_win() {
        // Create-only is atomic; a preset saved meanwhile is never replaced.
        let sc = Scratch::new("createrace");
        let s = std::sync::Arc::new(sc.store());
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let s = s.clone();
                std::thread::spawn(move || {
                    let mut p = preset("race");
                    p.name = format!("writer {t}");
                    import_preset(&*s, &p.to_bytes(), &ImportOptions::default()).map(|_| t)
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let winners: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(winners.len(), 1, "{results:?}");
        for r in results.iter().filter_map(|r| r.as_ref().err()) {
            assert_eq!(r.code(), "E-PRESET-EXISTS");
        }
        assert_eq!(
            s.load(&id("race")).unwrap().name,
            format!("writer {}", winners[0])
        );
        assert_eq!(
            fs::read_dir(sc.dir()).unwrap().count(),
            1,
            "no temporary file left"
        );
        // A save landing between an import's check and write would have been lost
        // before: now the create fails and the saved preset survives.
        let mut mine = preset("race");
        mine.name = "saved by the daemon".into();
        s.save(&mine).unwrap();
        assert_eq!(
            import_preset(&*s, &preset("race").to_bytes(), &ImportOptions::default())
                .unwrap_err()
                .code(),
            "E-PRESET-EXISTS"
        );
        assert_eq!(s.load(&id("race")).unwrap().name, "saved by the daemon");
    }

    #[test]
    fn listed_names_of_invalid_entries_are_sanitised() {
        // S-4: an attacker-chosen file name never reaches output raw.
        let sc = Scratch::new("names");
        let s = sc.store();
        s.save(&preset("ok")).unwrap();
        // Windows refuses control characters in a file name and turns `nul` into the null
        // device, so there such names cannot reach the list; the rest of the evil name can.
        let controls = if cfg!(windows) {
            "]0;pwn"
        } else {
            "\u{1b}]0;pwn\u{7}"
        };
        let evil = format!("{controls}\u{202e}evil{}", "x".repeat(200));
        fs::write(file(&sc.dir(), &evil), b"{}").unwrap();
        let reserved = !cfg!(windows);
        if reserved {
            fs::write(file(&sc.dir(), "nul"), preset("nul").to_bytes()).unwrap();
        }
        let list = s.list().unwrap();
        for e in &list {
            assert!(
                !e.id.chars().any(|c| c.is_control() || c == '\u{202e}'),
                "{:?}",
                e.id
            );
            assert!(e.id.chars().count() <= 40, "{:?}", e.id);
        }
        let bad = list.iter().filter(|e| e.error.is_some()).count();
        assert_eq!(
            bad,
            1 + usize::from(reserved),
            "the evil name and the reserved name are reported, not loaded"
        );
        assert!(list.iter().any(|e| e.id == "ok" && e.error.is_none()));
    }

    #[test]
    fn stale_temporary_files_are_swept_and_never_counted() {
        // Create-only stays atomic.
        let sc = Scratch::new("stale");
        let s = sc.store();
        s.save(&preset("ok")).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 3600);
        for i in 0..1200 {
            let f = fs::File::create(sc.dir().join(format!(".x.{i}.0.tmp"))).unwrap();
            f.set_modified(old).unwrap();
        }
        let fresh = sc.dir().join(".y.1.1.tmp");
        fs::write(&fresh, b"in flight").unwrap();
        // 1,200 leftovers do not break list or a new save.
        assert_eq!(s.list().unwrap().len(), 1);
        s.save(&preset("second")).unwrap();
        let temps = fs::read_dir(sc.dir())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(temps, 1, "old ones swept, the fresh one kept");
        assert!(fresh.exists());
        assert_eq!(s.list().unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_store_directory_writable_by_others_is_refused() {
        // S-3.
        use std::os::unix::fs::PermissionsExt;
        let sc = Scratch::new("perms-open");
        let s = sc.store();
        s.save(&preset("a")).unwrap();
        fs::set_permissions(sc.dir(), fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(s.list().unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.load(&id("a")).unwrap_err().code(), "E-PRESET-IO");
        assert_eq!(s.save(&preset("b")).unwrap_err().code(), "E-PRESET-IO");
        fs::set_permissions(sc.dir(), fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            s.list().unwrap_err().code(),
            "E-PRESET-IO",
            "group-writable too"
        );
        // Readable by others but not writable is fine.
        fs::set_permissions(sc.dir(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(s.list().unwrap().len(), 1);
    }
}
