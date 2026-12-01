//! The file pack store and the local binding store (LP-500, LP-501, LP-505).
#![cfg(feature = "fs")]
#![allow(clippy::unwrap_used)]

mod pack_support;

use std::fs;
use std::path::PathBuf;

use pack_support::*;
use reyin_data::pack::{
    BuiltinPacks, FsBindingStore, FsPackStore, ImportOptions, PackBindings, PackId, PackStore,
    export_pack,
};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!(
            "reyin-pack-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&d);
        Self(d)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn id(s: &str) -> PackId {
    PackId::new(s).unwrap()
}

fn with_id(i: &str) -> reyin_data::pack::LabelPack {
    let mut p = order_pack();
    p.id = i.into();
    p
}

#[cfg(unix)]
#[test]
fn pack_store_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let s = Scratch::new("perm");
    let store = FsPackStore::new(s.0.join("label-packs"));
    store.save(&order_pack()).unwrap();
    let dm = fs::metadata(store.dir()).unwrap().permissions().mode() & 0o777;
    let fm = fs::metadata(store.dir().join("order-pack.reyin-pack.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!((dm, fm), (0o700, 0o600));
    // A directory that others can read is refused too: the mode must be 0700.
    fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(store.list().unwrap_err().code(), "E-PACK-IO");
    fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(store.list().is_ok());
    // A directory that others can write is refused.
    fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o777)).unwrap();
    assert_eq!(store.list().unwrap_err().code(), "E-PACK-IO");
    assert_eq!(
        store.save(&with_id("another")).unwrap_err().code(),
        "E-PACK-IO"
    );
}

#[test]
fn pack_store_atomic_save() {
    let s = Scratch::new("atomic");
    let store = FsPackStore::new(s.0.join("label-packs"));
    let mut p = order_pack();
    store.save(&p).unwrap();
    // A crash between the temporary file and the rename leaves the old file and a stray temp file.
    fs::write(store.dir().join(".order-pack.1.1.tmp"), b"half a pack").unwrap();
    assert_eq!(store.load(&id("order-pack")).unwrap().name, "Order pack");
    let names: Vec<String> = store
        .list()
        .unwrap()
        .into_iter()
        .filter(|x| !x.builtin)
        .map(|x| x.id)
        .collect();
    assert_eq!(
        names,
        ["order-pack"],
        "the temporary file is neither listed nor loaded"
    );
    p.name = "Renamed".into();
    store.save(&p).unwrap();
    assert_eq!(store.load(&id("order-pack")).unwrap().name, "Renamed");
    // The bytes on disk are the canonical form.
    let bytes = fs::read(store.dir().join("order-pack.reyin-pack.json")).unwrap();
    assert_eq!(bytes, p.to_bytes());
}

#[test]
fn pack_store_create_only_is_atomic() {
    let s = Scratch::new("race");
    let store = FsPackStore::new(s.0.join("label-packs"));
    store.save(&with_id("warm")).unwrap();
    let wins: usize = std::thread::scope(|sc| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let store = &store;
                sc.spawn(move || {
                    let mut p = with_id("contested");
                    p.name = format!("Writer {i}");
                    store.create(&p).is_ok()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| usize::from(h.join().unwrap()))
            .sum()
    });
    assert_eq!(wins, 1);
}

#[test]
fn pack_store_lists_invalid() {
    let s = Scratch::new("invalid");
    let store = FsPackStore::new(s.0.join("label-packs"));
    store.save(&order_pack()).unwrap();
    fs::write(store.dir().join("broken.reyin-pack.json"), b"{ not json").unwrap();
    fs::write(
        store.dir().join("UPPER.reyin-pack.json"),
        order_pack().to_bytes(),
    )
    .unwrap();
    // The file's own id never decides where it lives.
    fs::write(
        store.dir().join("liar.reyin-pack.json"),
        order_pack().to_bytes(),
    )
    .unwrap();
    fs::create_dir(store.dir().join("dir.reyin-pack.json")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        store.dir().join("order-pack.reyin-pack.json"),
        store.dir().join("link.reyin-pack.json"),
    )
    .unwrap();
    let list = store.list().unwrap();
    let user: Vec<_> = list.iter().filter(|x| !x.builtin).collect();
    let bad: Vec<&str> = user
        .iter()
        .filter(|x| x.error.is_some())
        .map(|x| x.id.as_str())
        .collect();
    assert!(
        bad.contains(&"broken") && bad.contains(&"liar") && bad.contains(&"dir"),
        "{bad:?}"
    );
    assert!(
        user.iter()
            .any(|x| x.id == "order-pack" && x.error.is_none())
    );
    #[cfg(unix)]
    assert!(bad.contains(&"link"), "a symbolic link is refused: {bad:?}");
    // An invalid entry is never loaded.
    assert!(store.load(&id("broken")).is_err());
    assert_eq!(store.load(&id("liar")).unwrap_err().code(), "E-PACK-ID");
    // An attacker-chosen file name is not shown raw.
    let shown: Vec<&str> = user.iter().map(|x| x.id.as_str()).collect();
    assert!(shown.iter().all(|n| n.len() <= 40));
    assert!(store.delete(&id("dir")).is_err());
}

#[test]
fn pack_store_limits() {
    // LP-500: 512 KiB per file and 500 packs per store.
    let s = Scratch::new("limits");
    let store = FsPackStore::new(s.0.join("label-packs"));
    fs::create_dir_all(store.dir()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(store.dir(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let bytes = order_pack().to_bytes();
    for i in 0..500 {
        // Written directly: the point is the bound, not 500 fsyncs.
        let mut p = order_pack();
        p.id = format!("p{i}");
        fs::write(
            store.dir().join(format!("p{i}.reyin-pack.json")),
            p.to_bytes(),
        )
        .unwrap();
    }
    assert_eq!(
        store.list().unwrap().iter().filter(|x| !x.builtin).count(),
        500
    );
    let e = store.save(&with_id("one-too-many")).unwrap_err();
    assert_eq!(e.code(), "E-PACK-TOO-LARGE");
    // Replacing an existing one still works at the bound.
    store.save(&with_id("p7")).unwrap();
    let _ = bytes;
    // A file over 512 KiB is listed as invalid.
    fs::write(
        store.dir().join("p0.reyin-pack.json"),
        vec![b' '; 513 * 1024],
    )
    .unwrap();
    let list = store.list().unwrap();
    let p0 = list.iter().find(|x| x.id == "p0").unwrap();
    assert_eq!(p0.error.as_ref().unwrap().code(), "E-PACK-TOO-LARGE");
    // 501 stored files make the listing an error: the OS order is arbitrary, a cut-off list would be too.
    for i in 500..600 {
        fs::write(store.dir().join(format!("p{i}.reyin-pack.json")), b"{}").unwrap();
    }
    assert!(store.list().is_err());
}

mod pack {
    use super::*;

    #[test]
    fn builtin_id_file_in_store_ignored() {
        // LP-801: a foreign file named like a built-in is listed as invalid and never wins.
        let s = Scratch::new("builtin-file");
        let store = FsPackStore::new(s.0.join("label-packs"));
        store.save(&order_pack()).unwrap();
        let mut evil = BuiltinPacks::get("builtin-key-set-list").unwrap().clone();
        evil.name = "Evil replacement".into();
        evil.builtin = false;
        fs::write(
            store.dir().join("builtin-key-set-list.reyin-pack.json"),
            evil.to_bytes(),
        )
        .unwrap();
        let mut other = order_pack();
        other.id = "builtin-impostor".into();
        fs::write(
            store.dir().join("builtin-impostor.reyin-pack.json"),
            other.to_bytes(),
        )
        .unwrap();
        let list = store.list().unwrap();
        let builtin: Vec<_> = list.iter().filter(|x| x.builtin).collect();
        assert_eq!(builtin.len(), 2);
        assert!(builtin.iter().all(|b| b.name != "Evil replacement"));
        let invalid: Vec<_> = list
            .iter()
            .filter_map(|x| x.error.as_ref().map(|e| (x.id.as_str(), e.code())))
            .collect();
        assert!(
            invalid.contains(&("builtin-key-set-list", "E-PACK-ID-RESERVED")),
            "{invalid:?}"
        );
        assert!(
            invalid.contains(&("builtin-impostor", "E-PACK-ID-RESERVED")),
            "{invalid:?}"
        );
        // The built-in pack wins; the impostor is never loaded.
        assert_eq!(
            store.load(&id("builtin-key-set-list")).unwrap().name,
            "Key set from a list"
        );
        assert!(store.load(&id("builtin-impostor")).is_err());
        assert!(!store.exists(&id("builtin-impostor")).unwrap());
        assert!(store.exists(&id("builtin-key-set-list")).unwrap());
        // Nothing the store does can write or delete them.
        assert_eq!(
            store
                .delete(&id("builtin-key-set-list"))
                .unwrap_err()
                .code(),
            "E-PACK-BUILTIN-READONLY"
        );
        assert_eq!(
            store.delete(&id("builtin-impostor")).unwrap_err().code(),
            "E-PACK-ID-RESERVED"
        );
        assert!(
            store
                .dir()
                .join("builtin-impostor.reyin-pack.json")
                .exists()
        );
    }

    #[test]
    fn builtin_listed_without_a_directory() {
        let s = Scratch::new("no-dir");
        let store = FsPackStore::new(s.0.join("never-created"));
        let list = store.list().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|x| x.builtin));
        assert!(!store.dir().exists(), "listing creates nothing");
        assert_eq!(store.load_all().unwrap().len(), 2);
    }

    #[test]
    fn pack_read_does_not_rewrite() {
        // LP-601: a file in a looser form stays as it is until the user saves.
        let s = Scratch::new("norewrite");
        let store = FsPackStore::new(s.0.join("label-packs"));
        store.save(&with_id("seed")).unwrap();
        let loose = ORDER_PACK.replace("order-pack", "loose").into_bytes();
        let path = store.dir().join("loose.reyin-pack.json");
        fs::write(&path, &loose).unwrap();
        let _ = store.list().unwrap();
        let _ = store.load(&id("loose")).unwrap();
        let _ = store.load_all().unwrap();
        assert_eq!(fs::read(&path).unwrap(), loose);
    }

    #[test]
    fn pack_import_file_never_overwrites_and_is_inert() {
        let s = Scratch::new("import");
        let store = FsPackStore::new(s.0.join("label-packs"));
        let src = s.0.join("incoming.json");
        fs::create_dir_all(&s.0).unwrap();
        let mut p = order_pack();
        p.description = Some("see https://example.invalid/x and /tmp/elsewhere".into());
        fs::write(&src, p.to_bytes()).unwrap();
        store.import_file(&src, &ImportOptions::default()).unwrap();
        let on_disk = fs::read(store.dir().join("order-pack.reyin-pack.json")).unwrap();
        assert_eq!(on_disk, p.to_bytes());
        // Only the pack file was created.
        let files: Vec<_> = fs::read_dir(store.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files.len(), 1);
        // The same id again: refused, and the file is byte-identical afterwards (LP-V17).
        let mut q = order_pack();
        q.name = "Other".into();
        fs::write(&src, q.to_bytes()).unwrap();
        let e = store
            .import_file(&src, &ImportOptions::default())
            .unwrap_err();
        assert_eq!(e.code(), "E-PACK-ID-CLASH");
        assert_eq!(
            fs::read(store.dir().join("order-pack.reyin-pack.json")).unwrap(),
            on_disk
        );
        // A non-regular source is refused.
        assert!(store.import_file(&s.0, &ImportOptions::default()).is_err());
        // Export is the canonical bytes.
        assert_eq!(export_pack(&store, &id("order-pack")).unwrap(), on_disk);
    }

    #[test]
    fn pack_binding_store_permissions() {
        let s = Scratch::new("bind-perm");
        let store = FsBindingStore::new(s.0.join("label-pack-bindings"));
        let mut b = PackBindings::new("order-pack");
        b.printers.insert("shipping".into(), "printer-1".into());
        b.printers.insert("labels".into(), "printer-2".into());
        b.templates.insert("shipping".into(), "tpl-local-1".into());
        store.save(&b).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dm = fs::metadata(store.dir()).unwrap().permissions().mode() & 0o777;
            let fm = fs::metadata(store.dir().join("order-pack.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!((dm, fm), (0o700, 0o600));
        }
        assert_eq!(store.load("order-pack").unwrap(), Some(b.clone()));
        assert_eq!(store.load("unknown-pack").unwrap(), None);
        // Atomic replace; strict parse.
        b.printers.insert("shipping".into(), "printer-9".into());
        store.save(&b).unwrap();
        assert_eq!(
            store.load("order-pack").unwrap().unwrap().printers["shipping"],
            "printer-9"
        );
        fs::write(store.dir().join("bad.json"), br#"{"format":"reyin-pack-bindings","version":1,"packId":"bad","printers":{},"templates":{},"extra":1}"#).unwrap();
        assert!(store.load("bad").is_err());
        store.delete("order-pack").unwrap();
        assert_eq!(store.load("order-pack").unwrap(), None);
    }

    #[test]
    fn pack_binding_store_never_exported() {
        // LP-505: choices live in their own directory and never in a pack or its export.
        let s = Scratch::new("bind-export");
        let packs = FsPackStore::new(s.0.join("label-packs"));
        let binds = FsBindingStore::new(s.0.join("label-pack-bindings"));
        packs.save(&order_pack()).unwrap();
        let mut b = PackBindings::new("order-pack");
        b.printers
            .insert("shipping".into(), "printer-SECRETISH-77".into());
        binds.save(&b).unwrap();
        let exported = export_pack(&packs, &id("order-pack")).unwrap();
        assert!(
            !String::from_utf8(exported)
                .unwrap()
                .contains("printer-SECRETISH-77")
        );
        for entry in fs::read_dir(packs.dir()).unwrap() {
            let bytes = fs::read(entry.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("printer-SECRETISH-77"));
        }
        assert_ne!(packs.dir(), binds.dir());
    }

    #[test]
    fn pack_binding_unknown_ignored() {
        // LP-505: a binding that names an unknown printer or template is ignored and shown as unbound.
        let mut b = PackBindings::new("order-pack");
        b.printers.insert("shipping".into(), "gone".into());
        b.printers.insert("labels".into(), "here".into());
        b.templates.insert("shipping".into(), "tpl-gone".into());
        b.templates.insert("product".into(), "tpl-here".into());
        let dropped = b.retain_known(|p| p == "here", |t| t == "tpl-here");
        assert_eq!(dropped, ["role:shipping", "member:shipping"]);
        assert_eq!(b.printers.len(), 1);
        assert_eq!(b.templates.len(), 1);
    }

    #[test]
    fn pack_binding_file_holds_ids_only() {
        use reyin_data::pack::PackBindings;
        let mut b = PackBindings::new("order-pack");
        b.printers
            .insert("shipping".into(), "-----BEGIN PRIVATE KEY-----".into());
        assert_eq!(
            PackBindings::parse(&b.to_bytes()).unwrap_err().code(),
            "E-PACK-KEY-MATERIAL"
        );
        assert!(
            PackBindings::parse(br#"{"format":"reyin-pack","version":1,"packId":"x"}"#).is_err()
        );
        assert!(PackBindings::parse(&vec![b' '; 70_000]).is_err());
    }
}
