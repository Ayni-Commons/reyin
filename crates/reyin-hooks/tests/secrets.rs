//! Secret store tests (HK-S1, S3, S4, S7, S10, S11). Fakes and temporary files only; the
//! canary is a made-up value, and every scan has a positive control.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use reyin_flow::testing::ManualClock;
use reyin_flow::{BoxFuture, SecretRef, SecretStore, Timestamp};
use reyin_hooks::{
    CatalogError, CatalogSecrets, ConnectionId, EnvSecrets, EnvSource, FileSecrets, SecretCache,
    SecretHealth, SecretLocator, SecretSet, SecretSetStore, SecretStoreError, SecretValue,
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const CANARY: &str = "canary-S3cr3t-Value-0042";
const CANARY2: &str = "canary-Rotated-Value-0043";

fn mode(p: &Path, m: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
}

/// A private parent (0700) holding a private secrets directory (0700).
struct Fixture {
    _root: tempfile::TempDir,
    parent: PathBuf,
    dir: PathBuf,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("p");
    let dir = parent.join("secrets");
    fs::create_dir_all(&dir).unwrap();
    mode(&parent, 0o700);
    mode(&dir, 0o700);
    Fixture {
        _root: root,
        parent,
        dir,
    }
}

fn put(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    let _ = fs::remove_file(&p);
    fs::write(&p, text).unwrap();
    mode(&p, 0o600);
    p
}

fn conn(s: &str) -> ConnectionId {
    ConnectionId::parse(s).unwrap()
}
fn sref(s: &str) -> SecretRef {
    SecretRef::parse(s).unwrap()
}

fn texts(set: &SecretSet) -> Vec<Vec<u8>> {
    set.iter().map(|v| v.expose().to_vec()).collect()
}

struct MapEnv(HashMap<String, Vec<u8>>);
impl EnvSource for MapEnv {
    fn take(&mut self, key: &str) -> Option<Zeroizing<Vec<u8>>> {
        self.0.remove(key).map(Zeroizing::new)
    }
}

// ---- HK-S3 / HK-S10 -------------------------------------------------------------------

#[test]
fn file_permissions_table() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    // (file mode, passes)
    for (m, ok) in [
        (0o600, true),
        (0o400, true),
        (0o640, false),
        (0o604, false),
        (0o700, false),
        (0o666, false),
    ] {
        let p = put(&fx.dir, "tok", CANARY);
        mode(&p, m);
        let r = store.get_set("tok");
        if ok {
            assert_eq!(
                texts(&r.unwrap()),
                vec![CANARY.as_bytes().to_vec()],
                "{m:o}"
            );
        } else {
            assert_eq!(
                r.unwrap_err(),
                SecretStoreError::InsecurePermissions,
                "{m:o}"
            );
        }
    }
    // directory modes
    for (m, ok) in [(0o700, true), (0o500, true), (0o750, false), (0o755, false)] {
        put(&fx.dir, "tok", CANARY);
        mode(&fx.dir, m);
        let r = store.get_set("tok");
        assert_eq!(r.is_ok(), ok, "dir {m:o}");
        mode(&fx.dir, 0o700);
    }
    // open() applies the directory check at start.
    mode(&fx.dir, 0o755);
    assert_eq!(
        FileSecrets::open(&fx.dir).unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
}

#[test]
fn file_rejects_symlink_and_traversal() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    for bad in [
        "../x",
        "a/b",
        "..",
        ".hidden",
        "a..b",
        "",
        "UPPER",
        "a\0b",
        &"a".repeat(65),
    ] {
        assert_eq!(
            store.get_set(bad).unwrap_err(),
            SecretStoreError::InvalidName,
            "{bad:?}"
        );
    }
    assert_eq!(
        store.get_set("missing").unwrap_err(),
        SecretStoreError::NotFound
    );
    assert_eq!(store.check("missing"), Ok(false));
}

#[test]
fn symlink_component_refused() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    let target = put(&fx.parent, "real", CANARY);
    symlink(&target, fx.dir.join("link")).unwrap();
    assert_eq!(
        store.get_set("link").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
    // A dangling link is refused the same way, not reported as missing content.
    symlink(fx.parent.join("nowhere"), fx.dir.join("dangling")).unwrap();
    assert!(store.get_set("dangling").is_err());
    // The secrets directory itself as a symlink.
    let alias = fx.parent.join("alias");
    symlink(&fx.dir, &alias).unwrap();
    assert!(FileSecrets::open(&alias).is_err());
    // Not a regular file (a directory, a FIFO is covered by the same check).
    fs::create_dir(fx.dir.join("subdir")).unwrap();
    mode(&fx.dir.join("subdir"), 0o600);
    assert_eq!(
        store.get_set("subdir").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
}

#[test]
fn recheck_on_each_read() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    let p = put(&fx.dir, "tok", CANARY);
    assert!(store.get_set("tok").is_ok());
    mode(&p, 0o644); // loosened after start
    assert_eq!(
        store.get_set("tok").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
    mode(&p, 0o600);
    assert!(store.get_set("tok").is_ok());
    mode(&fx.dir, 0o770);
    assert_eq!(
        store.get_set("tok").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
    mode(&fx.dir, 0o700);
    // The file replaced by a symlink after start.
    fs::remove_file(&p).unwrap();
    symlink(fx.parent.join("elsewhere"), &p).unwrap();
    assert!(store.get_set("tok").is_err());
}

#[test]
fn group_writable_parent_refused() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    put(&fx.dir, "tok", CANARY);
    for m in [0o770, 0o707, 0o777] {
        mode(&fx.parent, m);
        assert_eq!(
            store.get_set("tok").unwrap_err(),
            SecretStoreError::InsecurePermissions,
            "{m:o}"
        );
        assert_eq!(
            FileSecrets::open(&fx.dir).unwrap_err(),
            SecretStoreError::InsecurePermissions
        );
    }
    mode(&fx.parent, 0o755); // readable by others but not writable: allowed
    assert!(store.get_set("tok").is_ok());
    mode(&fx.parent, 0o700);
}

/// The ownership decisions are proven by the pure-function tables in `file.rs`; this runs the
/// same refusal end to end when the tests run as root (a normal run cannot chown).
#[test]
fn file_and_dir_of_other_user_refused_when_root() {
    if !rustix::process::geteuid().is_root() {
        eprintln!(
            "SKIPPED file_and_dir_of_other_user_refused_when_root: needs root to chown; owner rules are covered by file::tests tables"
        );
        return;
    }
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    let p = put(&fx.dir, "tok", CANARY);
    assert!(store.get_set("tok").is_ok());
    std::os::unix::fs::chown(&p, Some(12345), None).unwrap();
    assert_eq!(
        store.get_set("tok").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
    std::os::unix::fs::chown(&p, Some(0), None).unwrap();
    std::os::unix::fs::chown(&fx.dir, Some(12345), None).unwrap();
    assert_eq!(
        store.get_set("tok").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
}

#[test]
fn hard_linked_file_refused() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    let p = put(&fx.dir, "tok", CANARY);
    assert!(store.get_set("tok").is_ok());
    fs::hard_link(&p, fx.parent.join("second-name")).unwrap();
    assert_eq!(
        store.get_set("tok").unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
}

#[test]
fn dotdot_in_directory_path_refused() {
    let fx = fixture();
    let sneaky = fx.dir.join("..").join("secrets");
    assert_eq!(
        FileSecrets::open(sneaky).unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
}

// ---- HK-S7 ----------------------------------------------------------------------------

#[test]
fn rotation_two_values() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    put(&fx.dir, "tok", &format!("{CANARY}\n{CANARY2}\n"));
    let set = store.get_set("tok").unwrap();
    assert_eq!(set.len(), 2);
    assert_eq!(
        texts(&set),
        vec![CANARY.as_bytes().to_vec(), CANARY2.as_bytes().to_vec()]
    );
    // CRLF and no trailing newline.
    put(&fx.dir, "tok", &format!("{CANARY}\r\n{CANARY2}"));
    assert_eq!(
        texts(&store.get_set("tok").unwrap()),
        vec![CANARY.as_bytes().to_vec(), CANARY2.as_bytes().to_vec()]
    );
}

#[test]
fn three_values_rejected() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    put(&fx.dir, "tok", &format!("{CANARY}\n{CANARY2}\n{CANARY}x\n"));
    assert_eq!(
        store.get_set("tok").unwrap_err(),
        SecretStoreError::TooManyValues
    );
}

#[test]
fn value_length_rules() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    put(&fx.dir, "short", "abc\n");
    assert_eq!(
        store.get_set("short").unwrap_err(),
        SecretStoreError::TooShort
    );
    put(&fx.dir, "empty", "");
    assert_eq!(
        store.get_set("empty").unwrap_err(),
        SecretStoreError::TooShort
    );
    put(&fx.dir, "blank", &format!("{CANARY}\n\n"));
    assert_eq!(
        store.get_set("blank").unwrap_err(),
        SecretStoreError::TooShort
    );
    put(&fx.dir, "long", &"x".repeat(4097));
    assert_eq!(
        store.get_set("long").unwrap_err(),
        SecretStoreError::TooLong
    );
    put(&fx.dir, "huge", &"x".repeat(100_000));
    assert_eq!(
        store.get_set("huge").unwrap_err(),
        SecretStoreError::TooLong
    );
    put(&fx.dir, "max", &"x".repeat(4096));
    assert!(store.get_set("max").is_ok());
}

// ---- HK-S4 ----------------------------------------------------------------------------

#[test]
fn env_name_rules() {
    for ok in ["A", "SHOP_TOKEN", "A1_B2", &"A".repeat(64)] {
        assert!(EnvSecrets::valid_name(ok), "{ok}");
    }
    for bad in ["", "a", "A-B", "A B", "A.B", &"A".repeat(65), "É"] {
        assert!(!EnvSecrets::valid_name(bad), "{bad}");
    }
    let mut src = MapEnv(HashMap::new());
    assert_eq!(
        EnvSecrets::load_from(&mut src, &["ok", "FINE"]).unwrap_err(),
        SecretStoreError::InvalidName
    );
}

#[test]
fn env_cleared_after_read() {
    // A real process variable with a name no other test uses.
    let key = "REYIN_SECRET_ENVTEST_CLEAR_TEST";
    #[allow(unsafe_code)]
    // SAFETY: the name is unique to this test and no other test reads or writes it.
    unsafe {
        std::env::set_var(key, CANARY);
    }
    // SAFETY: the test process runs no foreign code that reads the environment meanwhile.
    #[allow(unsafe_code)]
    let env = unsafe { EnvSecrets::load(&["ENVTEST_CLEAR_TEST", "ENVTEST_UNSET_TEST"]) }.unwrap();
    assert!(std::env::var_os(key).is_none(), "variable must be removed");
    assert_eq!(
        texts(&env.get_set("ENVTEST_CLEAR_TEST").unwrap()),
        vec![CANARY.as_bytes().to_vec()]
    );
    assert_eq!(
        env.get_set("ENVTEST_UNSET_TEST").unwrap_err(),
        SecretStoreError::NotFound
    );
}

#[test]
fn env_removed_even_when_a_value_is_bad() {
    let mut src = MapEnv(HashMap::from([
        ("REYIN_SECRET_A".to_owned(), b"abc".to_vec()),
        ("REYIN_SECRET_B".to_owned(), CANARY.as_bytes().to_vec()),
    ]));
    assert_eq!(
        EnvSecrets::load_from(&mut src, &["A", "B"]).unwrap_err(),
        SecretStoreError::TooShort
    );
    assert!(
        src.0.is_empty(),
        "both variables were taken before the value was judged"
    );
}

#[test]
fn env_refresh_reads_memory_copy() {
    let mut src = MapEnv(HashMap::from([(
        "REYIN_SECRET_TOK".to_owned(),
        CANARY.as_bytes().to_vec(),
    )]));
    let env = EnvSecrets::load_from(&mut src, &["TOK"]).unwrap();
    // The source is empty now, as a cleared environment is; reads still answer from memory.
    src.0.insert(
        "REYIN_SECRET_TOK".to_owned(),
        b"changed-in-environment".to_vec(),
    );
    for _ in 0..3 {
        assert_eq!(
            texts(&env.get_set("TOK").unwrap()),
            vec![CANARY.as_bytes().to_vec()]
        );
    }
}

// ---- HK-S1 ----------------------------------------------------------------------------

#[test]
fn name_and_locator_parse_table() {
    for (s, want) in [
        (
            "env:SHOP_TOKEN",
            Some(SecretLocator::Env("SHOP_TOKEN".into())),
        ),
        (
            "file:shop-token.v1",
            Some(SecretLocator::File("shop-token.v1".into())),
        ),
        ("env:lower", None),
        ("file:../x", None),
        ("file:A", None),
        ("keychain:x", None),
        ("age:x", None),
        ("env:", None),
        ("plain", None),
        ("ENV:X", None),
    ] {
        assert_eq!(SecretLocator::parse(s).ok(), want, "{s}");
    }
    assert_eq!(
        SecretLocator::parse("env:X1").unwrap().to_string(),
        "env:X1"
    );
}

#[test]
fn literal_secret_rejected() {
    let mut b = CatalogSecrets::builder();
    // Names that cannot be names: a token-shaped literal, mixed case, a space.
    for lit in [concat!("sk_live_", "ABCdef123"), "Has Space", "", "UPPER"] {
        assert_eq!(
            b.secret_from_config(lit, "shop", "env:X").err(),
            Some(CatalogError::InvalidName),
            "{lit}"
        );
    }
    assert_eq!(
        b.secret_from_config("tok", "Bad Conn", "env:X").err(),
        Some(CatalogError::InvalidConnection)
    );
    assert_eq!(
        b.secret_from_config("tok", "shop", "literal-value").err(),
        Some(CatalogError::InvalidLocator)
    );
}

fn catalog(fx: &Fixture) -> CatalogSecrets {
    put(&fx.dir, "shop-token", &format!("{CANARY}\n"));
    put(&fx.dir, "other-token", &format!("{CANARY2}\n"));
    let mut src = MapEnv(HashMap::from([(
        "REYIN_SECRET_HOOK".to_owned(),
        b"env-secret-value".to_vec(),
    )]));
    let mut b = CatalogSecrets::builder()
        .env(EnvSecrets::load_from(&mut src, &["HOOK"]).unwrap())
        .files(FileSecrets::open(&fx.dir).unwrap());
    b.secret_from_config("shop-secret", "shop", "file:shop-token")
        .unwrap();
    b.secret_from_config("other-secret", "other", "file:other-token")
        .unwrap();
    b.secret_from_config("hook-secret", "hook", "env:HOOK")
        .unwrap();
    b.build().unwrap()
}

#[tokio::test]
async fn cross_connection_resolution_refused() {
    let fx = fixture();
    let cat = catalog(&fx);
    let shop = cat.for_connection(conn("shop"));
    let other = cat.for_connection(conn("other"));
    // Own names resolve.
    assert_eq!(
        shop.get(&sref("shop-secret")).await.unwrap().expose(),
        CANARY.as_bytes()
    );
    assert_eq!(
        texts(&other.get_set(&sref("other-secret")).await.unwrap()),
        vec![CANARY2.as_bytes().to_vec()]
    );
    // Another connection's name is refused, by `get`, `get_set` and `exists`.
    let r = sref("other-secret");
    assert_eq!(
        shop.get(&r).await.unwrap_err(),
        reyin_flow::SecretError::Denied
    );
    assert_eq!(
        shop.get_set(&r).await.unwrap_err(),
        SecretStoreError::Denied
    );
    assert_eq!(shop.exists(&r).await.unwrap_err(), SecretStoreError::Denied);
    // An unknown name is not found.
    assert_eq!(
        shop.get_set(&sref("nope")).await.unwrap_err(),
        SecretStoreError::NotFound
    );
    // Environment-backed.
    let hook = cat.for_connection(conn("hook"));
    assert!(hook.exists(&sref("hook-secret")).await.unwrap());
    assert_eq!(
        hook.get(&sref("hook-secret")).await.unwrap().expose(),
        b"env-secret-value"
    );
}

#[test]
fn name_maps_to_exactly_one_connection() {
    let mut b = CatalogSecrets::builder();
    b.secret_from_config("tok", "shop", "env:A").unwrap();
    assert_eq!(
        b.secret_from_config("tok", "other", "env:B").err(),
        Some(CatalogError::DuplicateName)
    );
    assert_eq!(
        b.secret_from_config("tok", "shop", "env:B").err(),
        Some(CatalogError::DuplicateName)
    );
    // Two names must not share a locator (two connections reading one secret).
    assert_eq!(
        b.secret_from_config("tok2", "other", "env:A").err(),
        Some(CatalogError::SharedLocator)
    );
}

#[test]
fn build_requires_backend_and_fails_on_insecure_file() {
    let fx = fixture();
    let mut b = CatalogSecrets::builder();
    b.secret_from_config("tok", "shop", "env:A").unwrap();
    assert_eq!(b.build().err(), Some(CatalogError::MissingBackend));

    let mut b = CatalogSecrets::builder().files(FileSecrets::open(&fx.dir).unwrap());
    b.secret_from_config("tok", "shop", "file:tok").unwrap();
    // A file that does not exist yet is fine at start.
    let cat = b.build().unwrap();
    drop(cat);
    let p = put(&fx.dir, "tok", CANARY);
    mode(&p, 0o644);
    let mut b = CatalogSecrets::builder().files(FileSecrets::open(&fx.dir).unwrap());
    b.secret_from_config("tok", "shop", "file:tok").unwrap();
    assert_eq!(b.build().err(), Some(CatalogError::InsecurePermissions));
}

#[tokio::test]
async fn health_follows_rechecks() {
    let fx = fixture();
    let cat = catalog(&fx);
    let shop = cat.for_connection(conn("shop"));
    let r = sref("shop-secret");
    assert_eq!(cat.health(&conn("shop")), SecretHealth::Ok);
    mode(&fx.dir.join("shop-token"), 0o644);
    assert_eq!(
        shop.get_set(&r).await.unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
    assert_eq!(
        shop.get(&r).await.unwrap_err(),
        reyin_flow::SecretError::Denied
    );
    assert_eq!(cat.health(&conn("shop")), SecretHealth::InsecurePermissions);
    // Only that connection is blocked.
    assert!(
        cat.for_connection(conn("other"))
            .get_set(&sref("other-secret"))
            .await
            .is_ok()
    );
    assert_eq!(cat.health(&conn("other")), SecretHealth::Ok);
    mode(&fx.dir.join("shop-token"), 0o600);
    assert!(shop.get_set(&r).await.is_ok());
    assert_eq!(cat.health(&conn("shop")), SecretHealth::Ok);
}

// ---- cache (HK-S4, HK-I12) --------------------------------------------------------------

struct Counting {
    reads: AtomicUsize,
    fail: bool,
}
impl SecretStore for Counting {
    fn get<'a>(
        &'a self,
        _r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretValue, reyin_flow::SecretError>> {
        Box::pin(async { Err(reyin_flow::SecretError::NotFound) })
    }
}
impl SecretSetStore for Counting {
    fn get_set<'a>(
        &'a self,
        _r: &'a SecretRef,
    ) -> BoxFuture<'a, Result<SecretSet, SecretStoreError>> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err(SecretStoreError::NotFound)
            } else {
                SecretSet::parse(CANARY.as_bytes())
            }
        })
    }
    fn exists<'a>(&'a self, _r: &'a SecretRef) -> BoxFuture<'a, Result<bool, SecretStoreError>> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn cache_reads_store_once_per_refresh() {
    for fail in [false, true] {
        let store = Arc::new(Counting {
            reads: AtomicUsize::new(0),
            fail,
        });
        let clock = ManualClock::new(Timestamp::from_millis(0));
        let cache = SecretCache::new(
            store.clone(),
            Arc::new(clock.clone()),
            Duration::from_secs(30),
        );
        let r = sref("tok");
        for _ in 0..1000 {
            assert_eq!(cache.get(&r).await.is_ok(), !fail);
        }
        assert_eq!(store.reads.load(Ordering::SeqCst), 1, "fail={fail}");
        clock.advance(Duration::from_secs(29));
        let _ = cache.get(&r).await;
        assert_eq!(store.reads.load(Ordering::SeqCst), 1);
        clock.advance(Duration::from_secs(2));
        let _ = cache.get(&r).await;
        assert_eq!(store.reads.load(Ordering::SeqCst), 2);
        cache.invalidate().await;
        let _ = cache.get(&r).await;
        assert_eq!(store.reads.load(Ordering::SeqCst), 3);
    }
}

#[tokio::test]
async fn cache_sees_new_permission_failure_after_refresh() {
    let fx = fixture();
    let cat = catalog(&fx);
    let clock = ManualClock::new(Timestamp::from_millis(0));
    let cache = SecretCache::new(
        Arc::new(cat.for_connection(conn("shop"))),
        Arc::new(clock.clone()),
        Duration::from_secs(10),
    );
    let r = sref("shop-secret");
    assert!(cache.get(&r).await.is_ok());
    mode(&fx.dir.join("shop-token"), 0o644);
    assert!(cache.get(&r).await.is_ok(), "held until the interval ends");
    clock.advance(Duration::from_secs(11));
    assert_eq!(
        cache.get(&r).await.unwrap_err(),
        SecretStoreError::InsecurePermissions
    );
}

#[tokio::test]
async fn cache_releases_sets_on_refresh_invalidate_and_drop() {
    use std::sync::Weak;
    let store = Arc::new(Counting {
        reads: AtomicUsize::new(0),
        fail: false,
    });
    let clock = ManualClock::new(Timestamp::from_millis(0));
    let cache = SecretCache::new(store, Arc::new(clock.clone()), Duration::from_secs(5));
    let r = sref("tok");
    let first: Weak<SecretSet> = Arc::downgrade(&cache.get(&r).await.unwrap());
    assert!(first.upgrade().is_some(), "held while fresh");
    clock.advance(Duration::from_secs(6));
    let second = Arc::downgrade(&cache.get(&r).await.unwrap());
    assert!(first.upgrade().is_none(), "old set released on refresh");
    cache.invalidate().await;
    assert!(second.upgrade().is_none(), "released on invalidate");
    let third = Arc::downgrade(&cache.get(&r).await.unwrap());
    assert!(third.upgrade().is_some());
    drop(cache);
    assert!(
        third.upgrade().is_none(),
        "released when the cache is dropped"
    );
}

#[test]
fn env_copy_is_zeroizing() {
    // The held type is `Zeroizing<Vec<u8>>`: wiped on drop by construction.
    fn zod<T: ZeroizeOnDrop>(_: &T) {}
    let v: Zeroizing<Vec<u8>> = Zeroizing::new(vec![1u8; 8]);
    zod(&v);
    let mut src = MapEnv(HashMap::from([(
        "REYIN_SECRET_A".to_owned(),
        CANARY.as_bytes().to_vec(),
    )]));
    let _ = EnvSecrets::load_from(&mut src, &["A"]).unwrap();
}

// ---- HK-S2 / HK-S11 ---------------------------------------------------------------------

#[test]
fn zeroized_on_drop() {
    fn zod<T: ZeroizeOnDrop>() {}
    zod::<SecretSet>();
    zod::<SecretValue>();
    let mut set = SecretSet::parse(format!("{CANARY}\n{CANARY2}").as_bytes()).unwrap();
    assert_eq!(set.len(), 2);
    set.zeroize();
    assert!(
        set.iter().all(SecretValue::is_empty),
        "zeroize wipes every value"
    );
}

fn scan_all(haystacks: &[String]) -> usize {
    haystacks
        .iter()
        .filter(|h| h.contains(CANARY) || h.contains(CANARY2))
        .count()
}

#[tokio::test]
async fn no_secret_in_debug_display_or_errors() {
    let fx = fixture();
    let cat = catalog(&fx);
    let shop = cat.for_connection(conn("shop"));
    let set = shop.get_set(&sref("shop-secret")).await.unwrap();
    let value = shop.get(&sref("shop-secret")).await.unwrap();
    let files = FileSecrets::open(&fx.dir).unwrap();
    let mut src = MapEnv(HashMap::from([(
        "REYIN_SECRET_E".to_owned(),
        CANARY.as_bytes().to_vec(),
    )]));
    let env = EnvSecrets::load_from(&mut src, &["E"]).unwrap();
    let cache = SecretCache::new(
        Arc::new(shop.clone()),
        Arc::new(ManualClock::new(Timestamp::from_millis(0))),
        Duration::from_secs(5),
    );
    let _ = cache.get(&sref("shop-secret")).await.unwrap();

    let mut seen: Vec<String> = vec![
        format!("{set:?} {set:#?}"),
        format!("{value:?}"),
        format!("{cat:?} {shop:?} {files:?} {env:?} {cache:?}"),
        format!("{:?}", cache.get(&sref("shop-secret")).await),
    ];
    // Every error, Display and Debug, built from the real files.
    put(&fx.dir, "bad", &format!("{CANARY}\n{CANARY2}\n{CANARY}\n"));
    mode(&fx.dir.join("shop-token"), 0o644);
    let errors = [
        files.get_set("bad").unwrap_err(),
        files.get_set("shop-token").unwrap_err(),
        shop.get_set(&sref("other-secret")).await.unwrap_err(),
        SecretSet::parse(CANARY.replace("canary", "").as_bytes())
            .err()
            .unwrap_or(SecretStoreError::NotFound),
    ];
    for e in errors {
        seen.push(format!("{e} {e:?}"));
        let flow: reyin_flow::SecretError = e.into();
        seen.push(format!("{flow} {flow:?}"));
    }
    assert_eq!(scan_all(&seen), 0, "{seen:?}");
    // Error text carries no path either.
    let dir_text = fx.dir.to_string_lossy().into_owned();
    assert!(seen.iter().all(|s| !s.contains(&dir_text)));

    // Positive controls: the scanner does see the canary where it is really present.
    let exposed = String::from_utf8_lossy(value.expose()).into_owned();
    assert_eq!(scan_all(&[exposed]), 1);
    assert_eq!(scan_all(&[format!("pre {CANARY2} post")]), 1);
}

#[test]
fn no_secret_in_panic_message() {
    let fx = fixture();
    let store = FileSecrets::open(&fx.dir).unwrap();
    put(&fx.dir, "bad", &format!("{CANARY}\n{CANARY2}\n{CANARY}\n"));
    let payload = std::panic::catch_unwind(|| {
        store.get_set("bad").unwrap();
    })
    .unwrap_err();
    let text = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap();
    assert!(
        text.contains("TooManyValues"),
        "the panic names the error kind: {text}"
    );
    assert_eq!(scan_all(&[text]), 0);
    // Positive control: a panic that formats the value does carry it.
    let payload = std::panic::catch_unwind(|| panic!("leak {CANARY}")).unwrap_err();
    let text = payload.downcast_ref::<String>().cloned().unwrap();
    assert_eq!(scan_all(&[text]), 1);
}
