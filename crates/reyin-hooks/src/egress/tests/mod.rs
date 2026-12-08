use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::*;

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn denied(text: &str) -> bool {
    !is_globally_reachable(ip(text))
}

/// First, last and one-outside address of every range of HK-E6.
#[test]
fn denied_ranges_table() {
    // (first, last, just before the range, just after the range)
    let v4: &[(&str, &str)] = &[
        ("0.0.0.0", "0.255.255.255"),
        ("10.0.0.0", "10.255.255.255"),
        ("100.64.0.0", "100.127.255.255"),
        ("127.0.0.0", "127.255.255.255"),
        ("169.254.0.0", "169.254.255.255"),
        ("172.16.0.0", "172.31.255.255"),
        ("192.0.0.0", "192.0.0.255"),
        ("192.0.2.0", "192.0.2.255"),
        ("192.88.99.0", "192.88.99.255"),
        ("192.168.0.0", "192.168.255.255"),
        ("198.18.0.0", "198.19.255.255"),
        ("198.51.100.0", "198.51.100.255"),
        ("203.0.113.0", "203.0.113.255"),
        ("224.0.0.0", "239.255.255.255"),
        ("240.0.0.0", "255.255.255.255"),
    ];
    for (first, last) in v4 {
        assert!(denied(first), "{first}");
        assert!(denied(last), "{last}");
        let before = Ipv4Addr::from(u32::from(first.parse::<Ipv4Addr>().unwrap()).wrapping_sub(1));
        let after = Ipv4Addr::from(u32::from(last.parse::<Ipv4Addr>().unwrap()).wrapping_add(1));
        // The neighbours are public unless they lie in a neighbouring denied range.
        for outside in [before, after] {
            let neighbour_denied = v4.iter().any(|(f, l)| {
                let (f, l): (Ipv4Addr, Ipv4Addr) = (f.parse().unwrap(), l.parse().unwrap());
                (u32::from(f)..=u32::from(l)).contains(&u32::from(outside))
            });
            assert_eq!(
                is_global_ipv4(outside),
                !neighbour_denied,
                "{outside} next to {first}"
            );
        }
    }
    for text in [
        "169.254.169.254",
        "100.100.100.200",
        "168.63.129.16",
        "255.255.255.255",
        "192.0.0.192",
    ] {
        assert!(denied(text), "{text}");
    }
    for text in [
        "::",
        "::1",
        "fc00::1",
        "fdff::1",
        "fd00:ec2::254",
        "fe80::1",
        "febf::1",
        "fec0::1",
        "ff02::1",
        "ff00::",
        "100::1",
        "100::ffff:ffff:ffff:ffff",
        "2001::1",
        "2001:db8::1",
        "2001:db8:ffff::1",
        "2002::1",
        "2002:7f00:1::1",
        "64:ff9b:1::1",
        "::2",
        "::ffff:0:1.2.3.4",
        "3fff::1",
        "5f00::1",
        "2001:1::1",
        "2001:20::1",
    ] {
        assert!(denied(text), "{text}");
    }
    // Public addresses are accepted.
    for text in [
        "8.8.8.8",
        "1.1.1.1",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "198.17.255.255",
        "198.20.0.0",
        "2606:4700:4700::1111",
        "2a00:1450:4001:81b::200e",
        "2400:cb00::1",
    ] {
        assert!(!denied(text), "{text}");
    }
}

#[test]
fn embedded_ipv4_rechecked() {
    // Mapped (as IPv6 text and as an IpAddr the resolver may return).
    assert!(denied("::ffff:127.0.0.1"));
    assert!(denied("::ffff:7f00:1"));
    assert!(denied("::ffff:10.1.2.3"));
    assert!(denied("::ffff:169.254.169.254"));
    assert!(!denied("::ffff:8.8.8.8"));
    // Compatible.
    assert!(denied("::127.0.0.1"));
    assert!(denied("::8.8.8.8"));
    // NAT64 well-known prefix: judged by the embedded address.
    assert!(denied("64:ff9b::7f00:1"));
    assert!(denied("64:ff9b::a00:1"));
    assert!(denied("64:ff9b::a9fe:a9fe"));
    assert!(!denied("64:ff9b::808:808"));
    // 6to4 and Teredo embed an address; both ranges are refused whole.
    assert!(denied("2002:7f00:1::1"));
    assert!(denied("2002:808:808::1"));
    assert!(denied("2001:0:4136:e378:8000:63bf:3fff:fdd2"));
    // The extraction itself.
    let v6 = |t: &str| t.parse::<Ipv6Addr>().unwrap();
    assert_eq!(
        embedded_ipv4(v6("::ffff:1.2.3.4")),
        Some(Ipv4Addr::new(1, 2, 3, 4))
    );
    assert_eq!(
        embedded_ipv4(v6("::1.2.3.4")),
        Some(Ipv4Addr::new(1, 2, 3, 4))
    );
    assert_eq!(
        embedded_ipv4(v6("64:ff9b::1.2.3.4")),
        Some(Ipv4Addr::new(1, 2, 3, 4))
    );
    assert_eq!(
        embedded_ipv4(v6("2002:102:304::1")),
        Some(Ipv4Addr::new(1, 2, 3, 4))
    );
    // Teredo client address is the bitwise complement of the last 32 bits.
    assert_eq!(
        embedded_ipv4(v6("2001:0:0:0:0:0:fefd:fcfb")),
        Some(Ipv4Addr::new(1, 2, 3, 4))
    );
    assert_eq!(embedded_ipv4(v6("2606:4700::1")), None);
}

#[test]
fn vet_keeps_only_global_and_unmaps() {
    let answer = [
        ip("10.0.0.1"),
        ip("::ffff:8.8.8.8"),
        ip("8.8.8.8"),
        ip("127.0.0.1"),
    ];
    assert_eq!(vet(&answer, &[]).unwrap(), vec![ip("8.8.8.8")]);
    assert_eq!(
        vet(&[ip("10.0.0.1"), ip("::1")], &[]).unwrap_err(),
        PolicyViolation::DeniedAddress
    );
    assert_eq!(vet(&[], &[]).unwrap_err(), PolicyViolation::DeniedAddress);
    let exceptions: Vec<IpNet> = vec!["10.0.0.0/24".parse().unwrap()];
    assert_eq!(
        vet(&[ip("10.0.0.7")], &exceptions).unwrap(),
        vec![ip("10.0.0.7")]
    );
    assert!(vet(&[ip("10.0.1.7")], &exceptions).is_err());
    // A mapped form of an excepted address is excepted; metadata never is by accident.
    assert_eq!(
        vet(&[ip("::ffff:10.0.0.7")], &exceptions).unwrap(),
        vec![ip("10.0.0.7")]
    );
    let many: Vec<IpAddr> = (1..=20).map(|n| ip(&format!("8.8.8.{n}"))).collect();
    assert_eq!(vet(&many, &[]).unwrap().len(), MAX_VETTED_ADDRESSES);
}

fn allow(patterns: &[&str]) -> Vec<AllowEntry> {
    patterns
        .iter()
        .map(|p| AllowEntry::host(p).unwrap())
        .collect()
}

#[test]
fn allowlist_exact_and_wildcard() {
    let list = allow(&["api.example.com", "*.shop.example.org"]);
    let check = |url: &str| {
        let url = check_url(url).unwrap();
        check_destination(url.endpoint(), &list, &[])
    };
    assert_eq!(check("https://api.example.com/x"), Ok(true));
    assert_eq!(
        check("https://API.example.com/x"),
        Ok(true),
        "host names are canonical lowercase"
    );
    assert_eq!(
        check("https://www.api.example.com/x"),
        Err(PolicyViolation::HostNotAllowed)
    );
    assert_eq!(check("https://a.shop.example.org/"), Ok(true));
    assert_eq!(check("https://a.b.shop.example.org/"), Ok(true));
    assert_eq!(
        check("https://shop.example.org/"),
        Err(PolicyViolation::HostNotAllowed),
        "a wildcard needs at least one label"
    );
    assert_eq!(
        check("https://evilshop.example.org/"),
        Err(PolicyViolation::HostNotAllowed)
    );
    assert_eq!(
        check("https://a.shop.example.org.evil.com/"),
        Err(PolicyViolation::HostNotAllowed)
    );
    assert_eq!(
        check("https://api.example.com:8443/"),
        Err(PolicyViolation::PortNotAllowed)
    );
    let with_port = vec![
        AllowEntry::host("api.example.com")
            .unwrap()
            .with_ports(&[8443])
            .unwrap(),
    ];
    let url = check_url("https://api.example.com:8443/").unwrap();
    assert_eq!(check_destination(url.endpoint(), &with_port, &[]), Ok(true));
}

#[test]
fn default_deny_and_global_list() {
    let url = check_url("https://api.example.com/").unwrap();
    assert_eq!(
        check_destination(url.endpoint(), &[], &[]),
        Err(PolicyViolation::HostNotAllowed)
    );
    // A host that only the global list allows is allowed, but is not the connection's own.
    assert_eq!(
        check_destination(url.endpoint(), &[], &allow(&["api.example.com"])),
        Ok(false)
    );
}

#[test]
fn allow_entry_grammar() {
    for bad in [
        "",
        "*.com",
        "*",
        "a..b",
        "-a.com",
        "a-.com",
        "A.com",
        "a.com.",
        "127.0.0.1",
        "1.2.3.4",
        "exa mple.com",
        "ex\u{e4}mple.com",
        "a.com/",
        "http://a.com",
        "*.a",
        "x.1",
    ] {
        assert!(AllowEntry::host(bad).is_err(), "{bad:?}");
    }
    assert!(AllowEntry::host("xn--bcher-kva.example").is_ok());
    assert!(
        AllowEntry::host("a.example")
            .unwrap()
            .with_ports(&[])
            .is_err()
    );
    assert!(
        AllowEntry::host("a.example")
            .unwrap()
            .with_ports(&[0])
            .is_err()
    );
}

#[test]
fn url_rejections() {
    let refused = |url: &str| check_url(url).unwrap_err();
    assert_eq!(
        refused("http://api.example.com/"),
        PolicyViolation::SchemeNotAllowed
    );
    assert_eq!(
        refused("http://127.0.0.1/"),
        PolicyViolation::SchemeNotAllowed
    );
    assert_eq!(
        refused("ftp://api.example.com/"),
        PolicyViolation::SchemeNotAllowed
    );
    assert_eq!(
        refused("wss://api.example.com/"),
        PolicyViolation::SchemeNotAllowed
    );
    assert_eq!(
        refused("https://user@api.example.com/"),
        PolicyViolation::UserinfoInUrl
    );
    assert_eq!(
        refused("https://user:pw@api.example.com/"),
        PolicyViolation::UserinfoInUrl
    );
    assert_eq!(
        refused("https://api.example.com@evil.com/"),
        PolicyViolation::UserinfoInUrl
    );
    assert_eq!(
        refused("https://api.example.com/#frag"),
        PolicyViolation::InvalidUrl
    );
    assert_eq!(refused("https:///path"), PolicyViolation::InvalidUrl);
    assert_eq!(refused("https://"), PolicyViolation::InvalidUrl);
    assert_eq!(
        refused("https://api.example.com:0/"),
        PolicyViolation::InvalidUrl
    );
    assert_eq!(
        refused("https://api.example.com:99999/"),
        PolicyViolation::InvalidUrl
    );
    assert_eq!(
        refused("https://api.example.com:/"),
        PolicyViolation::InvalidUrl
    );
    let long = format!("https://api.example.com/{}", "a".repeat(2048));
    assert_eq!(refused(&long), PolicyViolation::InvalidUrl);
    assert!(check_url(&format!("https://api.example.com/{}", "a".repeat(2000))).is_ok());
    for bad in [
        "https://api.example.com/a b",
        "https://api.example.com/a\r\nHost: evil",
        "https://api.example.com/a\0",
        "https://api.example.com\\@evil.com/",
        "https://api.example.com/%00",
        "https://api.example.com/a/%2e%2e/b",
        "https://api.example.com/a/%2E/b",
        "https://api.example.com/a/../b",
        "https://api.example.com/a/./b",
        "https://api.example.com/..",
        "https://api.example.com/a%2fb",
        "https://api.example.com/a%5cb",
        "https://api.example.com./",
        "https://api..example.com/",
        "https://b\u{fc}cher.example/",
    ] {
        assert!(check_url(bad).is_err(), "{bad:?}");
    }
    // The query may hold anything printable; the path rules apply to the path only.
    assert!(check_url("https://api.example.com/a?next=../x&y=%2e%2e").is_ok());
}

/// Every spelling of a loopback or private address as a host, and every way to hide one.
#[test]
fn ip_literal_forms() {
    for url in [
        "https://2130706433/",
        "https://0x7f.0.0.1/",
        "https://0x7f000001/",
        "https://017700000001/",
        "https://0177.0.0.1/",
        "https://127.1/",
        "https://127.0.1/",
        "https://[fe80::1%25eth0]/",
        "https://[fe80::1%eth0]/",
        "https://[::1%25lo]/",
        "https://1.1.1.1./",
        "https://%31.1.1.1/",
        "https://1.1.1.1%2f@evil/",
        "https://[::1/",
        "https://::1/",
    ] {
        assert!(check_url(url).is_err(), "{url}");
    }
    // Canonical literals parse, then need an explicit entry (HK-E4).
    let literal = |url: &str| check_url(url).unwrap();
    for url in [
        "https://127.0.0.1/",
        "https://169.254.169.254/latest/meta-data/",
        "https://[::1]/",
        "https://[fd00::1]/",
        "https://[::ffff:127.0.0.1]/",
        "https://[::ffff:7f00:1]/",
        "https://8.8.8.8/",
    ] {
        assert_eq!(
            check_destination(literal(url).endpoint(), &allow(&["api.example.com"]), &[]),
            Err(PolicyViolation::IpLiteral),
            "{url}"
        );
    }
    // The mapped form is unmapped by the parser and matches the listed IPv4 block.
    let listed = vec![AllowEntry::net("8.8.8.0/24".parse().unwrap())];
    assert_eq!(
        check_destination(
            literal("https://[::ffff:8.8.8.8]/").endpoint(),
            &listed,
            &[]
        ),
        Ok(true)
    );
    assert_eq!(
        check_destination(literal("https://8.8.8.8:8443/").endpoint(), &listed, &[]),
        Err(PolicyViolation::PortNotAllowed)
    );
    assert_eq!(
        check_destination(literal("https://8.8.9.9/").endpoint(), &listed, &[]),
        Err(PolicyViolation::IpLiteral)
    );
    // Listing a literal does not make a private address reachable: the vetting still runs.
    let listed_private = vec![AllowEntry::net("127.0.0.0/16".parse().unwrap())];
    let endpoint = literal("https://127.0.0.1/");
    assert_eq!(
        check_destination(endpoint.endpoint(), &listed_private, &[]),
        Ok(true)
    );
    assert_eq!(
        vet(&[ip("127.0.0.1")], &[]).unwrap_err(),
        PolicyViolation::DeniedAddress
    );
    // The global list never admits an IP literal.
    assert_eq!(
        check_destination(literal("https://8.8.8.8/").endpoint(), &[], &listed),
        Err(PolicyViolation::IpLiteral)
    );
}

#[test]
fn hostile_values_in_path_and_query_leave_path_unchanged() {
    let hostile = [
        "../",
        "..",
        "%2e%2e",
        "%2e%2e/",
        "?x=1",
        "#f",
        "@evil.com",
        "a/b",
        "a\\b",
        "a b",
        "a%00b",
        "\r\nHost: evil",
        "\u{202e}",
        "%",
        "%25",
        "a?b#c@d",
    ];
    for value in hostile {
        let built = UrlBuilder::new("api.example.com")
            .path_segment("orders")
            .path_segment(value)
            .query_pair("k", value)
            .build();
        match built {
            Ok(url) => {
                let endpoint = url.endpoint();
                assert_eq!(endpoint.host_text(), "api.example.com", "{value:?}");
                let (path, query) = endpoint
                    .path_and_query()
                    .split_once('?')
                    .expect("one query");
                let segments: Vec<&str> = path.split('/').collect();
                assert_eq!(segments.len(), 3, "{value:?}: {path}");
                assert_eq!(segments[1], "orders");
                assert!(
                    !query.contains('#') && query.matches('=').count() == 1,
                    "{query}"
                );
                assert!(!query.contains('&'));
            }
            // A value that would need an encoded slash, or is a dot segment, is refused
            // outright: the call fails instead of reaching a different path.
            Err(error) => {
                assert_eq!(error, PolicyViolation::InvalidUrl);
                assert!(
                    value.contains('/') || value.contains('\\') || value == "..",
                    "{value:?}"
                );
            }
        }
    }
    assert_eq!(
        UrlBuilder::new("api.example.com")
            .path_segment(".")
            .build()
            .unwrap_err(),
        PolicyViolation::InvalidUrl
    );
    assert_eq!(
        UrlBuilder::new("api.example.com")
            .path_segment("")
            .build()
            .unwrap_err(),
        PolicyViolation::InvalidUrl
    );
    // Hostile host text goes through the same check.
    for host in ["evil.com/x", "a@b", "a b", "evil.com#", "[::1", "a?b"] {
        assert!(UrlBuilder::new(host).build().is_err(), "{host}");
    }
    let url = UrlBuilder::new("api.example.com")
        .port(8443)
        .path_segment("v1")
        .path_segment("a b")
        .query_pair("q", "x y&z")
        .query_pair("n", "1")
        .build()
        .unwrap();
    assert_eq!(url.endpoint().path_and_query(), "/v1/a%20b?q=x%20y%26z&n=1");
    assert_eq!(url.endpoint().port(), 8443);
    // An IPv6 literal host is bracketed by the builder.
    assert!(UrlBuilder::new("2606:4700::1111").build().is_ok());
}

struct Stub(Vec<IpAddr>);

impl Resolver for Stub {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
    ) -> reyin_flow::BoxFuture<'a, std::io::Result<Vec<IpAddr>>> {
        Box::pin(async move { Ok(self.0.clone()) })
    }
}

#[tokio::test]
async fn vetting_resolver_applies_the_policy() {
    let resolver = |answer: Vec<IpAddr>| VettingResolver::new(Arc::new(Stub(answer)));
    let name = Host::Name("api.example.com".into());
    let got = resolver(vec![ip("10.0.0.1"), ip("8.8.8.8")])
        .resolve_vetted(&name, &[])
        .await
        .unwrap();
    assert_eq!(got, vec![ip("8.8.8.8")]);
    assert_eq!(
        resolver(vec![ip("169.254.169.254")])
            .resolve_vetted(&name, &[])
            .await,
        Err(ResolveError::Policy(PolicyViolation::DeniedAddress))
    );
    assert_eq!(
        resolver(vec![]).resolve_vetted(&name, &[]).await,
        Err(ResolveError::Failed)
    );
    // A literal host is vetted without a lookup.
    assert_eq!(
        resolver(vec![ip("8.8.8.8")])
            .resolve_vetted(&Host::Ip(ip("127.0.0.1")), &[])
            .await,
        Err(ResolveError::Policy(PolicyViolation::DeniedAddress))
    );
}

#[test]
fn scheme_table() {
    for (url, ok) in [
        ("https://api.example.com/", true),
        ("HTTPS://api.example.com/", true),
        ("http://api.example.com/", false),
        ("http://127.0.0.1/", false),
        ("http://[::1]/", false),
        ("ws://api.example.com/", false),
        ("wss://api.example.com/", false),
        ("ftp://api.example.com/", false),
        ("file:///etc/passwd", false),
        ("//api.example.com/", false),
        ("api.example.com/", false),
    ] {
        assert_eq!(check_url(url).is_ok(), ok, "{url}");
    }
}

/// The egress guard's global check and the mobile local-destination classifier
/// (`reyin_channel::destination`) never both accept an address. The two sets are
/// disjoint, not complements: CGNAT, multicast, documentation and reserved space are refused by
/// both; the classifier refuses every gateway form (NAT64, 6to4, Teredo), while egress refuses
/// 6to4 and Teredo and accepts NAT64 only with a global embedded address. The test sits here because
/// `reyin-hooks` depends on `reyin-channel`, so only this crate sees both checks.
#[test]
fn global_and_local_destinations_are_disjoint() {
    use reyin_channel::destination::{LocalKind, classify_local, is_local_destination};

    let both = |a: IpAddr| is_globally_reachable(a) && is_local_destination(a);
    let rows = [
        "127.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.5",
        "::ffff:192.168.1.5",
        "169.254.169.254",
        "fd00::1",
        "fe80::1",
        "8.8.8.8",
        "::ffff:8.8.8.8",
        "2606:4700::1111",
        "0.0.0.0",
        "::",
        "100.64.0.1",
        "224.0.0.1",
        "ff02::1",
        "255.255.255.255",
        "192.0.2.1",
        "2001:db8::1",
        "240.0.0.1",
        "::10.0.0.1",
        "::8.8.8.8",
        "64:ff9b::a00:1",
        "64:ff9b::808:808",
        "2002:c0a8:101::",
        "2002:808:808::1",
        "2001:0:4136:e378:8000:63bf:3f57:fefe",
    ];
    for text in rows {
        assert!(!both(ip(text)), "{text} passes both checks");
    }
    // The gateway forms that carry a private address are refused by both.
    for text in [
        "64:ff9b::a00:1",
        "2002:c0a8:101::",
        "2001:0:4136:e378:8000:63bf:3f57:fefe",
    ] {
        assert!(denied(text), "{text} passes egress");
        assert!(!is_local_destination(ip(text)), "{text} counts as local");
    }
    // `::1` is loopback for the classifier, judged before any unmapping.
    assert_eq!(classify_local(ip("::1")), Some(LocalKind::Loopback));
    // A sweep: two addresses in every IPv4 /16, bare and in each IPv6 form that carries one.
    for high in 0..=u16::MAX {
        for low in [0x0001_u16, 0xfffe] {
            let v4 = Ipv4Addr::from((u32::from(high) << 16) | u32::from(low));
            let o = v4.octets();
            let forms = [
                IpAddr::V4(v4),
                IpAddr::V6(v4.to_ipv6_mapped()),
                IpAddr::V6(v4.to_ipv6_compatible()),
                IpAddr::V6(Ipv6Addr::new(
                    0x64,
                    0xff9b,
                    0,
                    0,
                    0,
                    0,
                    u16::from_be_bytes([o[0], o[1]]),
                    u16::from_be_bytes([o[2], o[3]]),
                )),
                IpAddr::V6(Ipv6Addr::new(
                    0x2002,
                    u16::from_be_bytes([o[0], o[1]]),
                    u16::from_be_bytes([o[2], o[3]]),
                    0,
                    0,
                    0,
                    0,
                    1,
                )),
            ];
            for form in forms {
                assert!(!both(form), "{form} passes both checks");
            }
        }
    }
}
