//! Presets load, validate and verify their own sample deliveries (WH-15, HK-S9).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::UNIX_EPOCH;

use reyin_hooks::preset::{
    AuthSlot, PlatformPreset, PresetError, Presets, ScopeStatus, VerifyStatus, is_read_scope,
};
use reyin_hooks::verify::{HeaderView, Scheme, verify};
use reyin_hooks::{SecretSet, SecretValue};

fn builtin() -> Presets {
    Presets::builtin().unwrap()
}

#[test]
fn shopify_woocommerce_load_and_verify() {
    let p = builtin();
    assert_eq!(p.ids().collect::<Vec<_>>(), ["shopify", "woocommerce"]);
    let shopify = p.get("shopify").unwrap();
    assert_eq!(shopify.verify_config().scheme, Scheme::Shopify);
    assert_eq!(shopify.topic_header(), Some("X-Shopify-Topic"));
    assert_eq!(shopify.delivery_id_header(), Some("X-Shopify-Webhook-Id"));

    // A secret of the length the store allows (the published vectors run in the crate).
    let secret = SecretSet::new(vec![SecretValue::from_slice(b"hush-hush").unwrap()]).unwrap();
    let body = b"{}";
    let sig = {
        use base64::Engine as _;
        use hmac::{Hmac, Mac};
        let mut m = <Hmac<sha2::Sha256> as Mac>::new_from_slice(b"hush-hush").unwrap();
        m.update(body);
        base64::engine::general_purpose::STANDARD.encode(m.finalize().into_bytes())
    };
    let hs = [
        ("x-shopify-hmac-sha256", sig.as_str()),
        ("X-Shopify-Webhook-Id", "wh-1"),
    ];
    let view = HeaderView::from_strs(&hs).unwrap();
    let v = verify(shopify.verify_config(), &view, body, &secret, UNIX_EPOCH).unwrap();
    assert_eq!(v.delivery_id(), Some("wh-1"));
    assert!(!v.id_signed());

    let woo = p.get("woocommerce").unwrap();
    assert_eq!(woo.verify_config().scheme, Scheme::WooCommerce);
    assert_eq!(woo.topic_header(), Some("X-WC-Webhook-Topic"));
    assert_eq!(woo.delivery_id_header(), None);
}

#[test]
fn unverified_labelled() {
    let p = builtin();
    for id in ["shopify", "woocommerce"] {
        let pr = p.get(id).unwrap();
        assert!(pr.has_unverified());
        assert_eq!(pr.status("signature"), Some(VerifyStatus::Verified));
        // Poll paths, rates and field maps are not verified against a primary source.
        for g in ["poll", "rate", "field_map", "scopes"] {
            assert_eq!(pr.status(g), Some(VerifyStatus::Unverified), "{id} {g}");
        }
    }
}

#[test]
fn declared_scopes_are_read_only() {
    let p = builtin();
    for id in ["shopify", "woocommerce"] {
        assert!(
            p.get(id).unwrap().scopes().iter().all(|s| is_read_scope(s)),
            "{id}"
        );
    }
    for bad in [
        "write_orders",
        "read_write",
        "orders:write",
        "admin",
        "",
        "orders",
        "read_orders_write",
    ] {
        assert!(!is_read_scope(bad), "{bad}");
    }
    for ok in ["read", "read_orders", "read_fulfillments", "orders:read"] {
        assert!(is_read_scope(ok), "{ok}");
    }
    let json = std::str::from_utf8(include_bytes!("../presets/shopify.json")).unwrap();
    let wide = json.replace("\"read_orders\"", "\"write_orders\"");
    assert_eq!(
        PlatformPreset::from_json(wide.as_bytes()).unwrap_err(),
        PresetError::WriteScope
    );
}

#[test]
fn wide_scope_reported() {
    let p = builtin();
    let s = p.get("shopify").unwrap();
    assert_eq!(s.check_token_scopes(&["read_orders"]), ScopeStatus::Ok);
    assert_eq!(
        s.check_token_scopes(&["read_orders", "write_orders"]),
        ScopeStatus::TooWide
    );
    assert_eq!(
        p.get("woocommerce")
            .unwrap()
            .check_token_scopes(&["read_write"]),
        ScopeStatus::TooWide
    );
}

#[test]
fn no_write_action_in_v1() {
    let p = builtin();
    for id in ["shopify", "woocommerce"] {
        assert_eq!(p.get(id).unwrap().poll().unwrap().method, "GET");
    }
    let json = std::str::from_utf8(include_bytes!("../presets/shopify.json")).unwrap();
    let post = json.replace("\"method\": \"GET\"", "\"method\": \"POST\"");
    assert_eq!(
        PlatformPreset::from_json(post.as_bytes()).unwrap_err(),
        PresetError::BadPoll
    );
    // A preset has no `actions` section: unknown fields are refused.
    let with_action = json.replacen('{', "{ \"actions\": [], ", 1);
    assert_eq!(
        PlatformPreset::from_json(with_action.as_bytes()).unwrap_err(),
        PresetError::Parse
    );
}

fn shopify_json() -> String {
    std::str::from_utf8(include_bytes!("../presets/shopify.json"))
        .unwrap()
        .to_owned()
}

#[test]
fn literal_endpoint_and_credentials_refused() {
    let j = shopify_json();
    let url = j.replace("{shop}.myshopify.com", "https://evil.example/");
    assert_eq!(
        PlatformPreset::from_json(url.as_bytes()).unwrap_err(),
        PresetError::LiteralEndpoint
    );
    let bare = j.replace("{shop}.myshopify.com", "evil.example");
    assert_eq!(
        PlatformPreset::from_json(bare.as_bytes()).unwrap_err(),
        PresetError::BadHostPattern
    );
    let secret = j.replace("\"{secret}\"", "\"fake-literal-credential\"");
    assert_eq!(
        PlatformPreset::from_json(secret.as_bytes()).unwrap_err(),
        PresetError::BadAuth
    );
    let host_hdr = j.replace("X-Shopify-Access-Token", "Host");
    assert_eq!(
        PlatformPreset::from_json(host_hdr.as_bytes()).unwrap_err(),
        PresetError::BadAuth
    );
    let abs = j.replace("/admin/api/{api_version}/orders.json", "https://x/orders");
    assert_eq!(
        PlatformPreset::from_json(abs.as_bytes()).unwrap_err(),
        PresetError::BadPoll
    );
}

#[test]
fn version_and_status_rules() {
    let j = shopify_json();
    assert_eq!(
        PlatformPreset::from_json(
            j.replace("\"version\": 1,\n  \"id\"", "\"version\": 2,\n  \"id\"")
                .as_bytes()
        )
        .unwrap_err(),
        PresetError::UnknownVersion
    );
    let no_poll_status = j.replace("\"poll\": \"unverified\",", "");
    assert_eq!(
        PlatformPreset::from_json(no_poll_status.as_bytes()).unwrap_err(),
        PresetError::BadStatus
    );
    assert_eq!(
        PlatformPreset::from_json(b"not json").unwrap_err(),
        PresetError::Parse
    );
    assert_eq!(
        PlatformPreset::from_json(&vec![b' '; 70_000]).unwrap_err(),
        PresetError::TooLarge
    );
    let bad_scheme = j.replace("\"scheme\": \"shopify\"", "\"scheme\": \"sha1\"");
    assert!(matches!(
        PlatformPreset::from_json(bad_scheme.as_bytes()),
        Err(PresetError::Scheme(_))
    ));
    let ptr = j.replace("\"/id\"", "\"id\"");
    assert_eq!(
        PlatformPreset::from_json(ptr.as_bytes()).unwrap_err(),
        PresetError::BadPoll
    );
}

#[test]
fn shop_value_is_one_dns_label() {
    let p = builtin();
    let s = p.get("shopify").unwrap();
    assert_eq!(s.source_host("my-shop").unwrap(), "my-shop.myshopify.com");
    for bad in [
        "",
        "a.b",
        "*",
        "A",
        "-a",
        "a-",
        "a/b",
        "a@evil.com",
        &"a".repeat(64),
    ] {
        assert_eq!(s.source_host(bad), Err(PresetError::BadShop), "{bad}");
    }
    assert_eq!(
        p.get("woocommerce").unwrap().source_host("x"),
        Err(PresetError::BadHostPattern)
    );
}

#[test]
fn auth_slots_are_declared() {
    let p = builtin();
    assert!(matches!(
        p.get("shopify").unwrap().auth(),
        Some(AuthSlot::Header { .. })
    ));
    assert!(matches!(
        p.get("woocommerce").unwrap().auth(),
        Some(AuthSlot::Basic)
    ));
}

#[test]
fn user_directory_overrides_and_rejects_links() {
    let dir = tempfile::tempdir().unwrap();
    let mut custom = shopify_json().replace(
        "\"display_name\": \"Shopify\"",
        "\"display_name\": \"Mine\"",
    );
    custom.push('\n');
    std::fs::write(dir.path().join("a.json"), &custom).unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "x").unwrap();
    let mut p = builtin();
    p.load_dir(dir.path()).unwrap();
    assert_eq!(p.get("shopify").unwrap().display_name(), "Mine");

    std::fs::write(dir.path().join("b.json"), "{}").unwrap();
    assert_eq!(builtin().load_dir(dir.path()), Err(PresetError::Parse));

    #[cfg(unix)]
    {
        let d2 = tempfile::tempdir().unwrap();
        std::fs::write(d2.path().join("real.txt"), &custom).unwrap();
        std::os::unix::fs::symlink(d2.path().join("real.txt"), d2.path().join("l.json")).unwrap();
        assert_eq!(builtin().load_dir(d2.path()), Err(PresetError::Io));
    }
}

#[test]
fn scope_and_poll_path_rules() {
    for bad in [
        "read_admin",
        "read_manage_orders",
        "admin:read",
        "read_orders_write",
    ] {
        assert!(!is_read_scope(bad), "{bad}");
    }
    let j = shopify_json();
    let up = j.replace(
        "/admin/api/{api_version}/orders.json",
        "/admin/../orders.json",
    );
    assert_eq!(
        PlatformPreset::from_json(up.as_bytes()).unwrap_err(),
        PresetError::BadPoll
    );
    let dbl = j.replace(
        "/admin/api/{api_version}/orders.json",
        "/admin//orders.json",
    );
    assert_eq!(
        PlatformPreset::from_json(dbl.as_bytes()).unwrap_err(),
        PresetError::BadPoll
    );
}

#[test]
fn user_preset_cannot_downgrade_a_builtin_scheme() {
    let j = shopify_json();
    // Each of these replaces the built-in id with a weaker or different verification.
    for scheme in [
        r#"{ "scheme": "hmac", "signature_header": "x-sig", "signed_parts": ["body"] }"#,
        r#"{ "scheme": "woocommerce" }"#,
        r#"{ "scheme": "shopify", "tolerance_secs": 86400 }"#,
        r#"{ "scheme": "hmac", "signature_header": "x-sig", "signed_parts": ["id", "body"], "id_header": "x-id" }"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let custom = j.replace(r#"{ "scheme": "shopify" }"#, scheme);
        std::fs::write(dir.path().join("s.json"), custom).unwrap();
        let mut p = builtin();
        assert_eq!(
            p.load_dir(dir.path()),
            Err(PresetError::SchemeChanged),
            "{scheme}"
        );
        // Nothing was replaced.
        assert_eq!(
            p.get("shopify").unwrap().verify_config().scheme,
            Scheme::Shopify
        );
    }
}

#[test]
fn user_presets_with_one_id_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.json"), shopify_json()).unwrap();
    std::fs::write(dir.path().join("b.json"), shopify_json()).unwrap();
    assert_eq!(
        builtin().load_dir(dir.path()),
        Err(PresetError::DuplicateId)
    );
}

#[test]
fn user_preset_file_over_the_cap_is_refused_from_the_handle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big.json"), vec![b' '; 70_000]).unwrap();
    assert_eq!(builtin().load_dir(dir.path()), Err(PresetError::TooLarge));
}
