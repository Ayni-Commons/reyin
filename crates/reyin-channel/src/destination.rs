//! Address forms and the local-destination classifier (mobile print paths).
//!
//! Two questions are asked of a resolved address in the workspace, and they are kept apart:
//!
//! - **Is it globally reachable?** `reyin-hooks`' egress guard (automation requests) allows only
//!   such addresses. It refuses any IPv6 form whose embedded IPv4 address is not global, using
//!   [`embedded_v4_any`].
//! - **Is it a local destination?** The mobile editor's print paths (a print server over plain
//!   HTTP, a network printer on port 9100) allow only loopback, private and link-local
//!   addresses: [`classify_local`] and [`is_local_destination`].
//!
//! The two sets are disjoint but not complements: shared CGNAT space, multicast, broadcast,
//! documentation and reserved space are refused by both. The gateway forms differ: the
//! classifier refuses every NAT64, 6to4 and Teredo address, while egress refuses 6to4 and
//! Teredo and accepts NAT64 only when its embedded address is itself global.
//!
//! The classifier also refuses the cloud instance-metadata addresses (`169.254.169.254`,
//! `fd00:ec2::254`), which lie inside the link-local and unique local ranges but are never
//! printers. It is used by the editor's network printer entry and mobile print paths and by the raw
//! TCP printer transport's connect step; a server or desktop host that decides other
//! destinations needs its own review before reusing it.
//!
//! The two address helpers have separate contracts on purpose. A security review found that
//! unmapping the IPv4-compatible form too would turn `::1` into `0.0.0.1`, and that judging a
//! NAT64, 6to4 or Teredo address by the IPv4 address it carries would let a gateway address
//! count as local; both must stay refused:
//!
//! - [`unmap_v4`] unmaps the IPv4-mapped form (`::ffff:a.b.c.d`) only. It is the one form that
//!   names the same host as the IPv4 address, so it is the only one either check judges as the
//!   IPv4 address it carries.
//! - [`embedded_v4_any`] extracts the IPv4 address from all five forms that carry one. It is for
//!   **deny decisions only**: a 6to4, Teredo or NAT64 address leaves the local network through a
//!   gateway, so its embedded address must never make it count as local.
//!
//! ```
//! use reyin_channel::destination::{classify_local, is_local_destination, LocalKind};
//!
//! assert_eq!(classify_local("192.168.1.5".parse().unwrap()), Some(LocalKind::Private));
//! assert_eq!(classify_local("::1".parse().unwrap()), Some(LocalKind::Loopback));
//! assert!(!is_local_destination("8.8.8.8".parse().unwrap()));
//! assert!(!is_local_destination("64:ff9b::a00:1".parse().unwrap())); // 10.0.0.1 through NAT64
//! ```

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The IPv4-mapped prefix `::ffff:0:0/96`.
const MAPPED: (Ipv6Addr, u8) = (Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0), 96);
/// The deprecated IPv4-compatible prefix `::/96`.
const COMPATIBLE: (Ipv6Addr, u8) = (Ipv6Addr::UNSPECIFIED, 96);
/// The NAT64 well-known prefix `64:ff9b::/96`.
const NAT64: (Ipv6Addr, u8) = (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96);

/// Local IPv4 ranges and what they are.
const LOCAL_V4: &[([u8; 4], u8, LocalKind)] = &[
    ([127, 0, 0, 0], 8, LocalKind::Loopback),
    ([10, 0, 0, 0], 8, LocalKind::Private),
    ([172, 16, 0, 0], 12, LocalKind::Private),
    ([192, 168, 0, 0], 16, LocalKind::Private),
    ([169, 254, 0, 0], 16, LocalKind::LinkLocal),
];

/// Cloud instance-metadata addresses inside the local ranges. Never a printer, always refused.
const METADATA_V4: Ipv4Addr = Ipv4Addr::new(169, 254, 169, 254);
/// The IPv6 instance-metadata address (`fd00:ec2::254`).
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);

/// Local IPv6 ranges (besides `::1`) and what they are.
const LOCAL_V6: &[(Ipv6Addr, u8, LocalKind)] = &[
    (
        Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0),
        7,
        LocalKind::Private,
    ),
    (
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0),
        10,
        LocalKind::LinkLocal,
    ),
];

fn in_v4(ip: Ipv4Addr, net: [u8; 4], prefix: u8) -> bool {
    let mask = u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0);
    (u32::from(ip) & mask) == (u32::from(Ipv4Addr::from(net)) & mask)
}

fn in_v6(ip: Ipv6Addr, (net, prefix): (Ipv6Addr, u8)) -> bool {
    let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
    (u128::from(ip) & mask) == (u128::from(net) & mask)
}

/// The address an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) names, as IPv4; every other
/// address unchanged. No other embedded form is unmapped.
#[must_use]
pub fn unmap_v4(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// The IPv4 address embedded in an IPv6 address, for every form that carries one:
/// IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible (`::/96`), NAT64 (`64:ff9b::/96`), 6to4
/// (`2002::/16`, the address in bits 16 to 47) and Teredo (`2001::/32`, the client address in
/// the last 32 bits, inverted).
///
/// **For deny decisions only.** An address must be refused when its embedded address is
/// refused; an embedded address never makes an address acceptable. Note that `::1` and `::`
/// lie in the compatible range and yield `0.0.0.1` and `0.0.0.0`.
#[must_use]
pub fn embedded_v4_any(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = ip.segments();
    let low = || {
        let o = ip.octets();
        Ipv4Addr::new(o[12], o[13], o[14], o[15])
    };
    if in_v6(ip, MAPPED) || in_v6(ip, COMPATIBLE) || in_v6(ip, NAT64) {
        return Some(low());
    }
    if s[0] == 0x2002 {
        let o = ip.octets();
        return Some(Ipv4Addr::new(o[2], o[3], o[4], o[5]));
    }
    if s[0] == 0x2001 && s[1] == 0 {
        let o = ip.octets();
        return Some(Ipv4Addr::new(!o[12], !o[13], !o[14], !o[15]));
    }
    None
}

/// What kind of local destination an address is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalKind {
    /// This device: `127.0.0.0/8` or `::1`.
    Loopback,
    /// A private network: `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, or unique local
    /// IPv6 `fc00::/7`.
    Private,
    /// The link: `169.254.0.0/16` or `fe80::/10`.
    LinkLocal,
}

/// Classifies a resolved address as a local destination, or `None` when it is not one.
///
/// Rules, in order: `::1` is loopback (judged before any unmapping); an IPv4-mapped address is
/// judged as the IPv4 address it names ([`unmap_v4`]); any other IPv6 form with an embedded
/// IPv4 address ([`embedded_v4_any`]: compatible, NAT64, 6to4, Teredo, and `::`) is refused.
/// Allowed: loopback, private IPv4, unique local IPv6, link-local. Everything else is refused,
/// including unspecified (`0.0.0.0`, `::`), multicast, broadcast, shared CGNAT space
/// (`100.64.0.0/10`) and the instance-metadata addresses `169.254.169.254` and
/// `fd00:ec2::254`.
#[must_use]
pub fn classify_local(ip: IpAddr) -> Option<LocalKind> {
    if ip == IpAddr::V6(Ipv6Addr::LOCALHOST) {
        return Some(LocalKind::Loopback);
    }
    match unmap_v4(ip) {
        IpAddr::V4(v4) if v4 == METADATA_V4 => None,
        IpAddr::V4(v4) => LOCAL_V4
            .iter()
            .find(|&&(net, prefix, _)| in_v4(v4, net, prefix))
            .map(|&(_, _, kind)| kind),
        IpAddr::V6(v6) => {
            if v6 == METADATA_V6 || embedded_v4_any(v6).is_some() {
                return None;
            }
            LOCAL_V6
                .iter()
                .find(|&&(net, prefix, _)| in_v6(v6, (net, prefix)))
                .map(|&(_, _, kind)| kind)
        }
    }
}

/// The only ports a printer connection may use on the loopback address: 9100 to 9109
/// (raw printing, with room for a second queue or a simulator), 515 (LPD) and 631 (IPP).
/// Any other loopback port is a different local service, never a printer.
pub const LOOPBACK_PRINTER_PORTS: [u16; 12] = [
    9100, 9101, 9102, 9103, 9104, 9105, 9106, 9107, 9108, 9109, 515, 631,
];

/// Whether a resolved address is a local destination ([`classify_local`] is `Some`).
#[must_use]
pub fn is_local_destination(ip: IpAddr) -> bool {
    classify_local(ip).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap_or_else(|_| panic!("{text}"))
    }

    #[test]
    fn local_destination_table() {
        let rows: &[(&str, Option<LocalKind>)] = &[
            // Loopback, both families; `::1` before any unmapping.
            ("127.0.0.1", Some(LocalKind::Loopback)),
            ("127.255.255.254", Some(LocalKind::Loopback)),
            ("::1", Some(LocalKind::Loopback)),
            ("::ffff:127.0.0.1", Some(LocalKind::Loopback)),
            // Private IPv4, range edges.
            ("10.0.0.0", Some(LocalKind::Private)),
            ("10.255.255.255", Some(LocalKind::Private)),
            ("172.16.0.0", Some(LocalKind::Private)),
            ("172.31.255.255", Some(LocalKind::Private)),
            ("192.168.0.0", Some(LocalKind::Private)),
            ("192.168.255.255", Some(LocalKind::Private)),
            ("::ffff:192.168.1.5", Some(LocalKind::Private)),
            // Unique local and link-local.
            ("fd00::1", Some(LocalKind::Private)),
            ("fc00::", Some(LocalKind::Private)),
            (
                "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                Some(LocalKind::Private),
            ),
            ("169.254.1.1", Some(LocalKind::LinkLocal)),
            ("169.254.169.253", Some(LocalKind::LinkLocal)),
            ("fe80::1", Some(LocalKind::LinkLocal)),
            ("febf:ffff::1", Some(LocalKind::LinkLocal)),
            // Just outside the private ranges.
            ("9.255.255.255", None),
            ("11.0.0.0", None),
            ("172.15.255.255", None),
            ("172.32.0.0", None),
            ("192.167.255.255", None),
            ("192.169.0.0", None),
            ("fbff:ffff::1", None),
            ("fe00::1", None),
            ("fec0::1", None),
            // Public, mapped public, unspecified, multicast, broadcast, CGNAT.
            ("8.8.8.8", None),
            ("::ffff:8.8.8.8", None),
            ("0.0.0.0", None),
            ("0.1.2.3", None),
            ("::", None),
            ("224.0.0.1", None),
            ("239.255.255.250", None),
            ("ff02::1", None),
            ("255.255.255.255", None),
            ("100.64.0.1", None),
            ("100.127.255.254", None),
            // Instance-metadata addresses, in every spelling.
            ("169.254.169.254", None),
            ("::ffff:169.254.169.254", None),
            ("fd00:ec2::254", None),
            ("fd00:ec2::253", Some(LocalKind::Private)),
            // Documentation and reserved space.
            ("192.0.2.1", None),
            ("2001:db8::1", None),
            ("240.0.0.1", None),
            // Embedded forms never count as local, whatever they carry.
            ("::10.0.0.1", None),
            ("::127.0.0.1", None),
            ("64:ff9b::a00:1", None),
            ("64:ff9b::808:808", None),
            ("2002:c0a8:101::", None),
            ("2002:7f00:1::1", None),
            ("2001:0:4136:e378:8000:63bf:3f57:fefe", None),
            // Global unicast IPv6.
            ("2606:4700::1111", None),
        ];
        for &(text, want) in rows {
            assert_eq!(classify_local(ip(text)), want, "{text}");
            assert_eq!(is_local_destination(ip(text)), want.is_some(), "{text}");
        }
    }

    #[test]
    fn unmap_v4_unmaps_the_mapped_form_only() {
        assert_eq!(unmap_v4(ip("::ffff:10.0.0.1")), ip("10.0.0.1"));
        for other in [
            "::1",
            "::",
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "2002:c0a8:101::",
            "fd00::1",
            "10.0.0.1",
        ] {
            assert_eq!(unmap_v4(ip(other)), ip(other), "{other}");
        }
    }

    #[test]
    fn embedded_v4_any_extracts_all_five_forms() {
        let v6 = |t: &str| t.parse::<Ipv6Addr>().unwrap_or_else(|_| panic!("{t}"));
        let v4 = Ipv4Addr::new;
        assert_eq!(embedded_v4_any(v6("::ffff:1.2.3.4")), Some(v4(1, 2, 3, 4)));
        assert_eq!(embedded_v4_any(v6("::1.2.3.4")), Some(v4(1, 2, 3, 4)));
        assert_eq!(
            embedded_v4_any(v6("64:ff9b::1.2.3.4")),
            Some(v4(1, 2, 3, 4))
        );
        assert_eq!(
            embedded_v4_any(v6("2002:c0a8:101::")),
            Some(v4(192, 168, 1, 1))
        );
        assert_eq!(
            embedded_v4_any(v6("2001:0:4136:e378:8000:63bf:3fff:fdd2")),
            Some(v4(192, 0, 2, 45))
        );
        // `::1` and `::` lie in the compatible range: why `::1` is judged first.
        assert_eq!(embedded_v4_any(Ipv6Addr::LOCALHOST), Some(v4(0, 0, 0, 1)));
        assert_eq!(embedded_v4_any(Ipv6Addr::UNSPECIFIED), Some(v4(0, 0, 0, 0)));
        assert_eq!(embedded_v4_any(v6("fd00::1")), None);
        assert_eq!(embedded_v4_any(v6("2606:4700::1111")), None);
    }
}
