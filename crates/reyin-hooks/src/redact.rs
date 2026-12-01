//! Redaction types: a wrapper that hides its content and a URL that shows only its origin.

use std::fmt;

use zeroize::Zeroize;

/// The text printed in place of a hidden value.
pub const REDACTED: &str = "[redacted]";

/// Wraps a value that may carry a secret (a header, a URL, a body). `Debug` and `Display`
/// print `[redacted]`. There is no `Serialize`, `PartialEq` or `Hash`; the content leaves
/// the wrapper only through [`Redacted::expose`] or [`Redacted::into_inner`], a decision
/// made at one visible place.
///
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>() {}
/// needs_serialize::<reyin_hooks::Redacted<String>>();
/// ```
pub struct Redacted<T>(T);

impl<T> Redacted<T> {
    /// Wraps a value.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Borrows the value.
    #[must_use]
    pub const fn expose(&self) -> &T {
        &self.0
    }

    /// Gives the value back.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> fmt::Debug for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T> fmt::Display for Redacted<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T: Zeroize> Zeroize for Redacted<T> {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Clone> Clone for Redacted<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// A URL reduced to what a log may show: scheme, host and port. User information, path,
/// query and fragment are dropped (they can hold a token). Text that is not a plain
/// `scheme://host[:port]...` shows as `[invalid-url]`; the input is never repeated.
#[derive(Clone, PartialEq, Eq)]
pub struct LoggedUrl(String);

impl LoggedUrl {
    /// Reduces a URL. Never fails and never panics.
    #[must_use]
    pub fn new(url: &str) -> Self {
        Self(Self::reduce(url).unwrap_or_else(|| "[invalid-url]".to_owned()))
    }

    fn reduce(url: &str) -> Option<String> {
        let (scheme, rest) = url.split_once("://")?;
        let scheme_ok = !scheme.is_empty()
            && scheme.len() <= 16
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        if !scheme_ok {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        // User information ends at the last `@`; everything before it is dropped.
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host_ok = valid_host_port(host_port);
        host_ok.then(|| format!("{}://{}", scheme.to_ascii_lowercase(), host_port))
    }

    /// The reduced text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `host`, `host:port`, `[v6]` or `[v6]:port`. The port is 1 to 5 digits, a bracket holds only
/// hex digits, `:` and `.`, a name only letters, digits, `.` and `-`. Nothing else passes.
fn valid_host_port(hp: &str) -> bool {
    let port_ok = |p: &str| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = hp.strip_prefix('[') {
        let Some((inner, after)) = rest.split_once(']') else {
            return false;
        };
        let inner_ok = !inner.is_empty()
            && inner.len() <= 45
            && inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'));
        let port_ok = after.is_empty() || after.strip_prefix(':').is_some_and(port_ok);
        return inner_ok && port_ok;
    }
    let (host, port) = hp.split_once(':').map_or((hp, None), |(h, p)| (h, Some(p)));
    !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        && port.is_none_or(port_ok)
}

impl fmt::Display for LoggedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for LoggedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_debug_display() {
        let r = Redacted::new("canary-ABC123".to_owned());
        assert_eq!(format!("{r:?}"), "[redacted]");
        assert_eq!(format!("{r}"), "[redacted]");
        assert_eq!(format!("{:#?}", Some(&r)), "Some(\n    [redacted],\n)");
        assert_eq!(r.expose(), "canary-ABC123");
        assert_eq!(r.into_inner(), "canary-ABC123");
    }

    #[test]
    fn url_display_host_only() {
        let cases = [
            (
                "https://shop.example.com/admin/orders?token=CANARY#frag",
                "https://shop.example.com",
            ),
            (
                "HTTPS://user:CANARY@Shop.example.com:8443/p",
                "https://Shop.example.com:8443",
            ),
            ("http://[::1]:8633/hooks/CANARY", "http://[::1]:8633"),
            ("https://a@b@host.test?x=CANARY", "https://host.test"),
            ("https://host.test:443/CANARY", "https://host.test:443"),
            ("https://[2001:db8::1]:8443/x", "https://[2001:db8::1]:8443"),
        ];
        for (input, want) in cases {
            let got = LoggedUrl::new(input);
            assert_eq!(got.as_str(), want);
            assert!(!format!("{got} {got:?}").contains("CANARY"));
        }
    }

    #[test]
    fn url_garbage_is_not_repeated() {
        for input in [
            "",
            "no scheme CANARY",
            "://x",
            "1http://x",
            "http://",
            "http://ho st/CANARY",
            "http://é/CANARY",
        ] {
            let got = LoggedUrl::new(input);
            assert_eq!(got.as_str(), "[invalid-url]", "{input}");
        }
    }
}
