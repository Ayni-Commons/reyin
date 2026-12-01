//! Rate limits, the per-source table and the auth-failure penalty (HK-I6, HK-I8, HK-I13).
//!
//! Time is a monotonic [`Duration`] from the injected clock. Every table is bounded.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ipnet::IpNet;

/// A request was refused by a limit; the caller answers 429 with this `Retry-After`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limited {
    pub retry_after: Duration,
}

/// A token bucket.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Bucket {
    tokens: f64,
    last: Duration,
}

impl Bucket {
    pub fn full(burst: u32, now: Duration) -> Self {
        Self {
            tokens: f64::from(burst),
            last: now,
        }
    }

    /// Takes one token, refilling at `per_sec` up to `burst`.
    pub fn take(&mut self, per_sec: f64, burst: u32, now: Duration) -> Result<(), Limited> {
        let elapsed = now.saturating_sub(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * per_sec).min(f64::from(burst));
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Ok(())
        } else {
            let wait = ((1.0 - self.tokens) / per_sec).ceil().max(1.0);
            Err(Limited {
                retry_after: Duration::from_secs_f64(wait),
            })
        }
    }
}

/// A bounded map that drops the least recently used entry when full.
pub(crate) struct Lru<K, V> {
    cap: usize,
    stamp: u64,
    map: HashMap<K, (V, u64)>,
    order: BTreeMap<u64, K>,
}

impl<K: Hash + Eq + Clone, V> Lru<K, V> {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            stamp: 0,
            map: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    pub fn get_mut(&mut self, k: &K) -> Option<&mut V> {
        self.stamp += 1;
        let stamp = self.stamp;
        let (v, old) = self.map.get_mut(k)?;
        self.order.remove(old);
        *old = stamp;
        self.order.insert(stamp, k.clone());
        Some(v)
    }

    pub fn get_or_insert_with(&mut self, k: &K, make: impl FnOnce() -> V) -> &mut V {
        if !self.map.contains_key(k) {
            while self.map.len() >= self.cap {
                let Some((_, oldest)) = self.order.pop_first() else {
                    break;
                };
                self.map.remove(&oldest);
            }
            self.stamp += 1;
            self.order.insert(self.stamp, k.clone());
            self.map.insert(k.clone(), (make(), self.stamp));
        }
        match self.get_mut(k) {
            Some(v) => v,
            None => unreachable!("the key was just inserted"),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// What the table keeps of one source.
struct SourceState {
    bucket: Bucket,
    /// Connections at accept, before the handshake (a separate bucket: the request bucket is
    /// charged again after it, so one request must not cost two tokens).
    conn_bucket: Bucket,
    fails: VecDeque<Duration>,
    penalty_until: Option<Duration>,
    inflight: u32,
}

/// The parameters of the source table.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceParams {
    pub rate: f64,
    pub burst: u32,
    pub per_source: u32,
    pub fail_threshold: u32,
    pub fail_window: Duration,
    pub penalty: Duration,
}

/// Per-source rate, open requests and the auth-failure penalty. Keyed by address, bounded by
/// the least-recently-seen rule.
pub(crate) struct SourceTable {
    params: SourceParams,
    lru: Lru<IpAddr, SourceState>,
}

/// The key a source is limited under (HK-I13). An IPv6 client usually owns a whole
/// `/64`, so one address per request would give it 2^64 buckets: every IPv6 address is
/// keyed by its `/64` prefix. An IPv4 address (also an IPv4-mapped IPv6 one) is its own key.
/// Every entry point of [`SourceTable`] applies it, so the per-source cap, the rate bucket
/// and the penalty all agree.
pub(crate) fn source_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let mut o = v6.octets();
            o[8..].fill(0);
            IpAddr::V6(std::net::Ipv6Addr::from(o))
        }
        v4 => v4,
    }
}

impl SourceTable {
    pub fn new(params: SourceParams, size: usize) -> Self {
        Self {
            params,
            lru: Lru::new(size),
        }
    }

    fn state(&mut self, ip: IpAddr, now: Duration) -> &mut SourceState {
        let ip = source_key(ip);
        let burst = self.params.burst;
        self.lru.get_or_insert_with(&ip, || SourceState {
            bucket: Bucket::full(burst, now),
            conn_bucket: Bucket::full(burst, now),
            fails: VecDeque::new(),
            penalty_until: None,
            inflight: 0,
        })
    }

    /// Checks the penalty and the rate of a source and takes one request token.
    pub fn check(&mut self, ip: IpAddr, now: Duration) -> Result<(), Limited> {
        let p = self.params;
        let st = self.state(ip, now);
        if let Some(until) = st.penalty_until {
            if now < until {
                return Err(Limited {
                    retry_after: until - now,
                });
            }
            st.penalty_until = None;
            st.fails.clear();
        }
        st.bucket.take(p.rate, p.burst, now)
    }

    /// The per-source gate at accept (direct exposure), before any shared token is taken and
    /// before the handshake: refuses a source under the auth-failure penalty and a source over
    /// its own connection rate, so one address cannot drain the shared connection bucket and
    /// starve every other sender (HK-I6, HK-I13). It takes one token of the source only.
    pub fn admit_conn(&mut self, ip: IpAddr, now: Duration) -> Result<(), Limited> {
        let p = self.params;
        let st = self.state(ip, now);
        if let Some(until) = st.penalty_until
            && now < until
        {
            return Err(Limited {
                retry_after: until - now,
            });
        }
        st.conn_bucket.take(p.rate, p.burst, now)
    }

    /// Counts one open request of the source; false at the per-source cap.
    pub fn enter(&mut self, ip: IpAddr, now: Duration) -> bool {
        let cap = self.params.per_source;
        let st = self.state(ip, now);
        if st.inflight >= cap {
            return false;
        }
        st.inflight += 1;
        true
    }

    pub fn leave(&mut self, ip: IpAddr) {
        if let Some(st) = self.lru.get_mut(&source_key(ip)) {
            st.inflight = st.inflight.saturating_sub(1);
        }
    }

    /// Records an authentication failure; after the threshold within the window the penalty
    /// starts.
    pub fn record_auth_failure(&mut self, ip: IpAddr, now: Duration) {
        let p = self.params;
        let st = self.state(ip, now);
        st.fails.push_back(now);
        while st
            .fails
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= p.fail_window)
        {
            st.fails.pop_front();
        }
        if st.fails.len() >= p.fail_threshold as usize {
            st.penalty_until = Some(now + p.penalty);
            st.fails.clear();
        }
    }
}

/// Closes the count of one open request of a source when dropped.
pub(crate) struct InflightGuard {
    table: Arc<Mutex<SourceTable>>,
    ip: IpAddr,
}

impl InflightGuard {
    pub fn try_new(table: &Arc<Mutex<SourceTable>>, ip: IpAddr, now: Duration) -> Option<Self> {
        let ok = table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .enter(ip, now);
        ok.then(|| Self {
            table: Arc::clone(table),
            ip,
        })
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .leave(self.ip);
    }
}

/// The per-route rate limit (HK-I13), keyed by the connection **name in the path**, known or
/// not, so the answer does not depend on whether the connection exists. Bounded; a name
/// that falls out of the table starts with a full bucket again (this only ever allows more
/// requests, never fewer).
pub(crate) struct RouteLimiter {
    rate: f64,
    burst: u32,
    buckets: Lru<String, Bucket>,
}

impl RouteLimiter {
    pub fn new(per_min: u32, burst: u32) -> Self {
        Self {
            rate: f64::from(per_min) / 60.0,
            burst,
            buckets: Lru::new(1024),
        }
    }

    pub fn take(&mut self, name: &str, now: Duration) -> Result<(), Limited> {
        let burst = self.burst;
        let rate = self.rate;
        self.buckets
            .get_or_insert_with(&name.to_owned(), || Bucket::full(burst, now))
            .take(rate, burst, now)
    }
}

/// The key of a request whose forwarded address cannot be read. It is derived from the
/// bytes of the entry, in the high 64 bits of an address under the discard-only prefix
/// `0100::/16` (so it survives the `/64` keying and no real client can have it): senders
/// whose header differs get different buckets and one malformed sender does not use up the
/// limit of everybody else, while the same text always lands in the same bucket, so the
/// per-source limits are never switched off. The entry the trusted proxy wrote cannot be
/// rotated by a client (the right-most entry is the proxy's), and the table is bounded.
pub(crate) fn unreadable_source(raw: &[u8]) -> IpAddr {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(raw);
    let mut o = [0u8; 16];
    o[0] = 0x01;
    o[2..8].copy_from_slice(&d[..6]);
    IpAddr::V6(std::net::Ipv6Addr::from(o))
}

/// Reads one forwarded entry: an address, optionally in brackets, with a port, with an IPv6
/// zone. Proxies and load balancers commonly write `203.0.113.7:51234` or `[2001:db8::1]:443`.
fn parse_forwarded(raw: &[u8]) -> Option<IpAddr> {
    let t = std::str::from_utf8(raw).ok()?.trim_matches([' ', '\t']);
    if let Ok(ip) = t.parse::<IpAddr>() {
        return Some(ip.to_canonical());
    }
    if let Ok(sa) = t.parse::<std::net::SocketAddr>() {
        return Some(sa.ip().to_canonical());
    }
    // `[v6]` without a port, or with a zone id.
    let inner = t.strip_prefix('[').and_then(|r| r.split_once(']'))?.0;
    let inner = inner.split_once('%').map_or(inner, |(a, _)| a);
    inner.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())
}

/// Finds the source address of a request (HK-I8).
///
/// `peer` is the TCP peer (`None` for a Unix socket). The header is read only when the peer
/// is a trusted proxy: from the right, the first address outside `trusted` wins, and entries
/// to the left of it are never looked at. If that entry is not an address (or not text) the
/// source is [`unreadable_source`] of its bytes (fail closed, one key per distinct text). A header that is absent, or holds only
/// trusted addresses, makes the source unknowable (`None`). With `tunnel`, an untrusted
/// loopback peer is not a source either (`None`): a tunnel's own peer must be listed in
/// `trusted` (the configuration check enforces it), so the loopback address is never a client.
pub(crate) fn source_from(
    peer: Option<IpAddr>,
    forwarded: &[&[u8]],
    trusted: &[IpNet],
    unix_peer_is_proxy: bool,
    tunnel: bool,
) -> Option<IpAddr> {
    let is_trusted = |ip: IpAddr| trusted.iter().any(|n| n.contains(&ip.to_canonical()));
    let from_proxy = match peer {
        Some(ip) => is_trusted(ip),
        None => unix_peer_is_proxy,
    };
    if !from_proxy {
        let ip = peer.map(|ip| ip.to_canonical());
        return if tunnel && ip.is_some_and(|i| i.is_loopback()) {
            None
        } else {
            ip.map(source_key)
        };
    }
    for line in forwarded.iter().rev() {
        for raw in line.rsplit(|b| *b == b',') {
            match parse_forwarded(raw) {
                Some(ip) if is_trusted(ip) => {}
                Some(ip) => return Some(source_key(ip)),
                None => return Some(unreadable_source(raw.trim_ascii())),
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn bucket_refills() {
        let mut b = Bucket::full(2, s(0));
        assert!(b.take(1.0, 2, s(0)).is_ok());
        assert!(b.take(1.0, 2, s(0)).is_ok());
        let e = b.take(1.0, 2, s(0)).unwrap_err();
        assert_eq!(e.retry_after, s(1));
        assert!(b.take(1.0, 2, s(1)).is_ok());
    }

    #[test]
    fn lru_is_bounded() {
        let mut l: Lru<u32, u32> = Lru::new(3);
        for i in 0..10 {
            *l.get_or_insert_with(&i, || i) += 0;
        }
        assert_eq!(l.len(), 3);
        assert!(l.get_mut(&9).is_some());
        assert!(l.get_mut(&0).is_none());
    }

    fn params() -> SourceParams {
        SourceParams {
            rate: 20.0,
            burst: 40,
            per_source: 2,
            fail_threshold: 3,
            fail_window: s(60),
            penalty: s(300),
        }
    }

    #[test]
    fn penalty_after_threshold_then_expires() {
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        let mut t = SourceTable::new(params(), 16);
        for _ in 0..3 {
            t.check(ip, s(0)).unwrap();
            t.record_auth_failure(ip, s(0));
        }
        assert_eq!(t.check(ip, s(1)).unwrap_err().retry_after, s(299));
        t.check(ip, s(301)).unwrap();
    }

    #[test]
    fn failures_outside_the_window_do_not_count() {
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        let mut t = SourceTable::new(params(), 16);
        t.record_auth_failure(ip, s(0));
        t.record_auth_failure(ip, s(30));
        t.record_auth_failure(ip, s(100));
        t.check(ip, s(101)).unwrap();
    }

    #[test]
    fn connection_gate_is_per_source_and_honours_the_penalty() {
        let a: IpAddr = "203.0.113.5".parse().unwrap();
        let b: IpAddr = "203.0.113.6".parse().unwrap();
        let mut t = SourceTable::new(params(), 16);
        // One source uses its own burst (40) and is then refused; another is not affected.
        for _ in 0..40 {
            t.admit_conn(a, s(0)).unwrap();
        }
        assert!(t.admit_conn(a, s(0)).is_err());
        t.admit_conn(b, s(0)).unwrap();
        // The connection bucket is not the request bucket: draining one leaves the other full.
        t.check(b, s(0)).unwrap();
        // A source under the auth-failure penalty is refused at accept, until it ends.
        for _ in 0..3 {
            t.record_auth_failure(b, s(1));
        }
        assert_eq!(t.admit_conn(b, s(2)).unwrap_err().retry_after, s(299));
        t.admit_conn(b, s(302)).unwrap();
        // The gate refills.
        t.admit_conn(a, s(10)).unwrap();
    }

    #[test]
    fn per_source_cap() {
        let ip: IpAddr = "203.0.113.5".parse().unwrap();
        let t = Arc::new(Mutex::new(SourceTable::new(params(), 16)));
        let a = InflightGuard::try_new(&t, ip, s(0)).unwrap();
        let _b = InflightGuard::try_new(&t, ip, s(0)).unwrap();
        assert!(InflightGuard::try_new(&t, ip, s(0)).is_none());
        drop(a);
        assert!(InflightGuard::try_new(&t, ip, s(0)).is_some());
    }

    #[test]
    fn source_header_only_from_trusted_peers() {
        let trusted: Vec<IpNet> = vec![
            "127.0.0.1/32".parse().unwrap(),
            "10.0.0.0/8".parse().unwrap(),
        ];
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let evil: IpAddr = "198.51.100.9".parse().unwrap();
        let f = |peer, lines: &[&[u8]], unix| source_from(peer, lines, &trusted, unix, false);
        assert_eq!(
            f(Some(lo), &[b"1.1.1.1, 203.0.113.7, 10.0.0.4"], false),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(f(Some(evil), &[b"1.1.1.1"], false), Some(evil));
        assert_eq!(f(Some(lo), &[b"10.1.1.1"], false), None);
        assert_eq!(f(Some(lo), &[], false), None);
        // The right-most untrusted entry is unusable: a key of its own text, never "off" (L2)
        // and never one bucket for every unreadable sender.
        assert_eq!(
            f(Some(lo), &[b"nonsense"], false),
            Some(unreadable_source(b"nonsense"))
        );
        assert_eq!(
            f(Some(lo), &[b"203.0.113.7, \x80"], false),
            Some(unreadable_source(b"\x80"))
        );
        assert_ne!(unreadable_source(b"nonsense"), unreadable_source(b"other"));
        // A port or a bracket does not make an address unreadable.
        assert_eq!(
            f(Some(lo), &[b"203.0.113.7:51234"], false),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(
            f(Some(lo), &[b"[2001:db8::1]:443"], false),
            Some("2001:db8::".parse().unwrap())
        );
        assert_eq!(
            f(Some(lo), &[b"[2001:db8::1%eth0]"], false),
            Some("2001:db8::".parse().unwrap())
        );
        // Junk to the left of a good right-most entry does not matter.
        assert_eq!(
            f(Some(lo), &[b"\x80junk, 203.0.113.7"], false),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(
            f(Some(lo), &[b"1.1.1.1", b"203.0.113.7"], false),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(
            f(None, &[b"203.0.113.7"], true),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(f(None, &[b"203.0.113.7"], false), None);
        // Tunnel: an untrusted loopback peer is no source (M2).
        let t = |peer| source_from(peer, &[b"203.0.113.7"], &[], false, true);
        assert_eq!(t(Some(lo)), None);
        assert_eq!(t(Some("::ffff:127.0.0.1".parse().unwrap())), None);
        assert_eq!(t(Some(evil)), Some(evil));
    }

    #[test]
    fn ipv6_sources_share_a_bucket_per_64() {
        let params = SourceParams {
            rate: 0.001,
            burst: 2,
            per_source: 2,
            fail_threshold: 3,
            fail_window: s(60),
            penalty: s(60),
        };
        let mut t = SourceTable::new(params, 64);
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:eeee:dddd:cccc".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        // Two addresses of one /64 draw from one bucket (a client cannot get a bucket per
        // address) while another /64 has its own.
        assert!(t.check(a, s(0)).is_ok());
        assert!(t.check(b, s(0)).is_ok());
        assert!(t.check(a, s(0)).is_err());
        assert!(t.check(other, s(0)).is_ok());
        // The in-flight cap and the penalty use the same key.
        assert!(t.enter(a, s(0)));
        assert!(t.enter(b, s(0)));
        assert!(!t.enter(a, s(0)));
        t.leave(b);
        assert!(t.enter(a, s(0)));
        for _ in 0..3 {
            t.record_auth_failure(a, s(1));
        }
        assert!(t.check(b, s(2)).is_err());
        // IPv4 and an IPv4-mapped address are one key; IPv4 keeps its own address.
        assert_eq!(
            source_key("::ffff:192.0.2.1".parse().unwrap()),
            "192.0.2.1".parse::<IpAddr>().unwrap()
        );
        assert_ne!(
            source_key("192.0.2.1".parse().unwrap()),
            source_key("192.0.2.2".parse().unwrap())
        );
    }

    #[test]
    fn unreadable_keys_survive_the_64_masking() {
        let k = unreadable_source(b"x");
        assert_eq!(source_key(k), k);
        assert_ne!(
            source_key(unreadable_source(b"x")),
            source_key(unreadable_source(b"y"))
        );
        assert!(!k.is_loopback());
    }
}
