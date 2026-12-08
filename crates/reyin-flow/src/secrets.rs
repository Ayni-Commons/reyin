//! Credential shapes. Used to refuse a credential written into a flow file and to keep
//! credential-looking keys out of reports.
//!
//! Nothing here reads, stores or hashes a secret: the functions only answer "does this
//! text look like a credential", from the text alone.

/// Header names a flow file may never set, whatever the value: credentials, the
/// connection's own routing, framing and hop-by-hop headers, and the headers some
/// servers use to override the method or the path.
const FORBIDDEN_HEADERS: [&str; 24] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    "expect",
    "forwarded",
    "via",
    "x-http-method",
    "x-http-method-override",
    "x-method-override",
    "x-original-url",
    "x-rewrite-url",
    "x-original-host",
    "x-real-ip",
    "x-envoy-original-path",
];

/// Substrings that mark a name as a credential name.
const CREDENTIAL_PARTS: [&str; 14] = [
    "token",
    "secret",
    "key",
    "password",
    "passwd",
    "passphrase",
    "passcode",
    "signature",
    "credential",
    "bearer",
    "jwt",
    "authorization",
    "apikey",
    "privkey",
];

/// Short words that mark a credential name only as a whole word (so `author` and
/// `design` are fine): `auth`, `pass`, `pwd`, `pw`, `sig`, `sign`, `otp`.
const CREDENTIAL_WORDS: [&str; 7] = ["auth", "pass", "pwd", "pw", "sig", "sign", "otp"];

/// Words of a name, split at anything that is not a letter or digit and at camelCase
/// boundaries, in lower case.
fn name_words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// `name` looks like the name of a credential header, query key or field. A heuristic:
/// names written with look-alike non-ASCII letters, or in another language, are not
/// recognised; the credential-shape and entropy rules still apply to their values.
pub(crate) fn credential_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    CREDENTIAL_PARTS.iter().any(|p| n.contains(p))
        || name_words(name)
            .iter()
            .any(|w| CREDENTIAL_WORDS.contains(&w.as_str()))
}

/// `name` (any case) is a header a flow file may not set.
pub(crate) fn forbidden_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    FORBIDDEN_HEADERS.contains(&n.as_str()) || n.starts_with("x-forwarded-")
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=' | '.')
}

/// Token family prefixes, separated by spaces. One literal on purpose: as an array of short literals
/// the compiler can lay them out back to back in the binary (`xoxb-xoxa-xoxp-...`), and that run
/// reads as a credential to the release asset scan. `sk-` is not last, so no literal the linker
/// places after this one can extend it; no leading or trailing space (an empty prefix matches all).
const PREFIXES: &str = "sk- sk_live_ sk_test_ rk_live_ ghp_ gho_ ghu_ ghs_ ghr_ github_pat_ xoxb- xoxa- xoxp- xoxr- xoxs- shpat_ shpss_ shpca_ shppa_ whsec_ glpat- npm_";

fn hex_tail(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A prefix-anchored credential shape somewhere in `s` (well-known token families,
/// JWTs, private key armour, `Bearer`/`Basic` followed by a token). Prefix based, so
/// ordinary prose and hashes do not match.
pub(crate) fn strict_secret_shape(s: &str) -> bool {
    if s.len() < 8 {
        return false;
    }
    if s.contains("-----BEGIN") {
        return true;
    }
    let mut prev_scheme = false;
    for tok in s.split(|c: char| !token_char(c)).filter(|t| !t.is_empty()) {
        let lower = tok.to_ascii_lowercase();
        if prev_scheme
            && tok.len() >= 16
            && tok.bytes().any(|b| b.is_ascii_digit())
            && tok.bytes().any(|b| b.is_ascii_alphabetic())
        {
            return true;
        }
        prev_scheme = lower == "bearer" || lower == "basic";
        if PREFIXES
            .split(' ')
            .any(|p| tok.starts_with(p) && tok.len() >= p.len() + 16)
        {
            return true;
        }
        let b = tok.as_bytes();
        if tok.len() == 20
            && (tok.starts_with("AKIA") || tok.starts_with("ASIA"))
            && b[4..]
                .iter()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            return true;
        }
        if tok.starts_with("AIza") && tok.len() >= 30 {
            return true;
        }
        if tok.len() == 43
            && (tok.starts_with("ck_") || tok.starts_with("cs_"))
            && hex_tail(&tok[3..])
        {
            return true;
        }
        if tok.starts_with("eyJ") && tok.len() >= 30 && tok.matches('.').count() == 2 {
            return true;
        }
    }
    false
}

/// A long opaque token: 32 or more characters of base64 or hex alphabet with mixed
/// classes. Applied only to values that are supposed to be harmless text (header and
/// query values), where such a string is almost always a pasted credential.
pub(crate) fn high_entropy_token(s: &str) -> bool {
    if s.len() < 32 || s.contains("{{") {
        return false;
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
    {
        return false;
    }
    let digit = s.bytes().any(|b| b.is_ascii_digit());
    let lower = s.bytes().any(|b| b.is_ascii_lowercase());
    let upper = s.bytes().any(|b| b.is_ascii_uppercase());
    (digit && lower && upper) || (hex_tail(s) && digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prefix_table_keeps_every_family_and_is_not_itself_a_secret() {
        let prefixes: Vec<&str> = PREFIXES.split(' ').collect();
        assert_eq!(prefixes.len(), 22);
        assert!(prefixes.iter().all(|p| !p.is_empty()));
        assert!(!strict_secret_shape(PREFIXES));
        assert!(strict_secret_shape(concat!(
            "xoxa-",
            "1234567890-abcdefghij"
        )));
    }
}
