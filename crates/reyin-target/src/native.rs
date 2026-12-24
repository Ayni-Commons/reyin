//! The native host of the mobile surface: the editor operations Reyin's own code asks of
//! iOS or Android.
//!
//! This module is the contract only. Every call starts in Rust; the native side schedules its
//! work and answers later, on any thread, so each operation returns a future and Rust never
//! waits on the UI thread. Bluetooth LE is not here: it is `reyin-transport-ble`'s `HostBle`.
//! Everything the native side hands back is untrusted: a path is checked (absolute,
//! canonicalised, inside the expected folder) and a picked file is read by Rust, bounded.
//! Everything Rust hands to it is checked first: [`ConfirmRequest`] and [`ExternalUrl`] can only
//! be built from text that a C string, an alert and the platform URL parsers read the same way.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

/// The longest confirmation text, in bytes, a [`ConfirmRequest`] accepts (4 KiB).
pub const MAX_CONFIRM_TEXT_BYTES: usize = 4096;

/// The longest title or button word, in bytes, a [`ConfirmRequest`] accepts.
pub const MAX_CONFIRM_WORD_BYTES: usize = 128;

/// The longest address, in bytes, an [`ExternalUrl`] accepts (2 KiB).
pub const MAX_EXTERNAL_URL_BYTES: usize = 2048;

/// The longest file name, in bytes, a [`SaveName`] accepts.
pub const MAX_SAVE_NAME_BYTES: usize = 128;

/// A future returned by a [`NativeHost`] operation.
pub type NativeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The identifier of one bridge request. The native host mints it (process-wide, never
/// reused); the editor keeps it only to [`NativeHost::cancel`] the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(u64);

impl RequestId {
    /// Wraps a host-minted identifier.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// The raw identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A request a person answers (a picker or an alert): its identifier and its answer.
///
/// Dropping `answer` before it is ready is the same as [`NativeHost::cancel`] with `id`: the
/// implementation's future cancels the request on drop, so a screen that goes away never
/// leaves a picker or an alert on screen.
pub struct Pending<'a, T> {
    /// The identifier to pass to [`NativeHost::cancel`].
    pub id: RequestId,
    /// The answer. It has no deadline: only a person, a cancel or a drop ends it.
    pub answer: NativeFuture<'a, T>,
}

/// Why a native operation failed: a fixed category, never the native diagnostic text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeError {
    /// The operation took longer than its deadline (operations that have one).
    Timeout,
    /// The thing the request was about is gone (a screen closed, the app moved away).
    Gone,
    /// Another request of the same kind is already on screen.
    Busy,
    /// The person or the system refused a permission.
    Permission,
    /// Rust cancelled the request with [`NativeHost::cancel`].
    Cancelled,
    /// Anything else on the native side.
    Internal,
}

impl fmt::Display for NativeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Timeout => "the native operation timed out",
            Self::Gone => "the native request's subject is gone",
            Self::Busy => "another native request of the same kind is on screen",
            Self::Permission => "a permission was refused",
            Self::Cancelled => "the native request was cancelled",
            Self::Internal => "the native operation failed",
        })
    }
}

impl std::error::Error for NativeError {}

/// The app's own folders, handed over by the native host once at launch. The storage door
/// checks each is absolute and canonicalises it before use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    /// Library, settings and the print queue text (`Library/Application Support/Reyin/` on
    /// iOS, `filesDir/Reyin/` on Android). Not visible to the person.
    pub support: PathBuf,
    /// Saved label files (`Documents/` on iOS, `filesDir/labels/` on Android). Writable from
    /// outside the app on iOS: nothing read from it is trusted.
    pub documents: PathBuf,
    /// The folder the picker copies chosen files into (`tmp/reyin-picks/` on iOS,
    /// `cacheDir/reyin-picks/` on Android).
    pub picks: PathBuf,
}

/// A kind of file the picker offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    /// A saved label (`.reyin.json`).
    LabelJson,
    /// A data file for variables.
    Csv,
    /// A PNG image.
    Png,
    /// A JPEG image.
    Jpeg,
}

/// The text of a native confirmation window, built in Rust from display data only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmRequest {
    title: String,
    text: String,
    confirm: String,
    cancel: String,
}

/// Whether a character may not reach a native alert: NUL and every other C0 or C1 control
/// (`\n` is decided by the caller), and the bidirectional embeddings, overrides and isolates
/// (U+202A to U+202E, U+2066 to U+2069) that can reorder the text a person reads.
fn is_refused_char(c: char) -> bool {
    c.is_control()
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

impl ConfirmRequest {
    /// A confirmation, or `None` when the text is longer than [`MAX_CONFIRM_TEXT_BYTES`], a
    /// title or button word is longer than [`MAX_CONFIRM_WORD_BYTES`], a button word is empty,
    /// or any part holds NUL, another control character or a bidirectional override or isolate
    /// (only the text may hold `\n`). The caller still cleans and caps names for display
    /// before building the text.
    #[must_use]
    pub fn new(title: &str, text: &str, confirm: &str, cancel: &str) -> Option<Self> {
        let word_ok =
            |w: &str| w.len() <= MAX_CONFIRM_WORD_BYTES && !w.chars().any(is_refused_char);
        let text_ok = !text.chars().any(|c| c != '\n' && is_refused_char(c));
        if text.len() > MAX_CONFIRM_TEXT_BYTES
            || !text_ok
            || !word_ok(title)
            || !word_ok(confirm)
            || !word_ok(cancel)
            || confirm.is_empty()
            || cancel.is_empty()
        {
            return None;
        }
        Some(Self {
            title: title.to_owned(),
            text: text.to_owned(),
            confirm: confirm.to_owned(),
            cancel: cancel.to_owned(),
        })
    }

    /// The window title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The message.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The word on the button that confirms.
    #[must_use]
    pub fn confirm_word(&self) -> &str {
        &self.confirm
    }

    /// The word on the button that cancels.
    #[must_use]
    pub fn cancel_word(&self) -> &str {
        &self.cancel
    }
}

/// An `http` or `https` address checked before it reaches the native side, which receives
/// [`ExternalUrl::as_str`] and parses it again (`URL(string:)` on iOS, `Uri.parse` on Android).
///
/// The text is kept to a narrow grammar that leaves those parsers little room to disagree: at most
/// [`MAX_EXTERNAL_URL_BYTES`] bytes; a lower-case `http://` or `https://` prefix; a non-empty
/// host part made of letters, digits, `-`, `.`, `:` (a port) and `[` `]` (an IPv6 literal),
/// with no user information (`@`); then only printable ASCII from RFC 3986's unreserved and
/// reserved sets, with every `%` followed by two hexadecimal digits. No spaces, no
/// backslashes, no control characters, no non-ASCII text.
///
/// The host part is checked by character only, not parsed: text such as `:` or `a:b` passes.
/// The native side must still refuse an address for which its own parser finds no host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalUrl(String);

impl ExternalUrl {
    /// The checked address, or `None` when `text` is outside the grammar above.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_EXTERNAL_URL_BYTES {
            return None;
        }
        let rest = text
            .strip_prefix("https://")
            .or_else(|| text.strip_prefix("http://"))?;
        let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let host = &rest[..host_end];
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-.:[]".contains(&b))
        {
            return None;
        }
        let bytes = rest.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            let allowed = b.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&b);
            if !allowed {
                return None;
            }
            if b == b'%'
                && !(bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                    && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
            {
                return None;
            }
        }
        Some(Self(text.to_owned()))
    }

    /// The address as checked, the one string the native side receives.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The name offered to the person in the save window: one file name, never a path.
///
/// It is non-empty, at most [`MAX_SAVE_NAME_BYTES`] bytes, not `.` or `..`, with no `/`, none of
/// the control or bidirectional characters a [`ConfirmRequest`] refuses, and none of the
/// directional marks or line and paragraph separators that also reorder or break text.
/// The same rules judge the name the
/// native side answers with, which is untrusted (the person or the provider may have changed
/// it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveName(String);

impl SaveName {
    /// The name, or `None` when `text` breaks the rules above.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        // The marks and separators are allowed in a confirmation but not in a name, which is
        // shown back to the person and may come from outside.
        let refused = |c: char| {
            is_refused_char(c)
                || matches!(
                    c,
                    '\u{200E}' | '\u{200F}' | '\u{61C}' | '\u{2028}' | '\u{2029}'
                )
        };
        let ok = !text.is_empty()
            && text.len() <= MAX_SAVE_NAME_BYTES
            && !matches!(text, "." | "..")
            && !text.contains('/')
            && !text.chars().any(refused);
        ok.then(|| Self(text.to_owned()))
    }

    /// The checked name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How a [`NativeHost::save_file`] ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveAnswer {
    /// The person closed the save window, or the copy failed: nothing was saved.
    Closed,
    /// The file was saved. `name` is the document's final display name, `None` when the native
    /// side gave none or one that breaks the [`SaveName`] rules (the save still counts).
    Saved {
        /// The final display name, checked.
        name: Option<String>,
    },
}

/// The editor operations of the native host on the mobile surface. The page never reaches
/// them: every call starts in Rust.
///
/// Deadlines: [`NativeHost::paths`] and [`NativeHost::open_url`] have a host-side deadline
/// (its value is set by `reyin-mobile-host` in MO-3) and answer [`NativeError::Timeout`] when
/// the native side does not answer in time, so a silent native side never hangs launch.
/// [`NativeHost::pick_file`] and [`NativeHost::confirm`] have none: a person answers them.
///
/// Picked-file copies: the editor deletes a delivered copy after reading it, whatever the
/// outcome. A copy the native side delivers after its request was cancelled or its
/// [`Pending::answer`] dropped has no editor caller left; `reyin-mobile-host`, which owns the
/// request table, deletes it when it lies inside [`AppPaths::picks`] and ignores it otherwise.
/// The editor also sweeps [`AppPaths::picks`] at launch.
pub trait NativeHost: Send + Sync {
    /// The app's folders. Asked once, at launch. Has a host-side deadline.
    fn paths(&self) -> NativeFuture<'_, Result<AppPaths, NativeError>>;

    /// Shows the system file picker for these kinds of file. The answer is the path of the
    /// copy in [`AppPaths::picks`], or `None` when the person closed the picker without a
    /// choice. The editor deletes a delivered copy after reading it; a late copy is deleted by
    /// the host (see the trait documentation).
    fn pick_file(&self, types: &[ContentType])
    -> Pending<'_, Result<Option<PathBuf>, NativeError>>;

    /// Shows a native confirmation window. The answer is `true` only when the person pressed
    /// the confirm button.
    fn confirm(&self, request: &ConfirmRequest) -> Pending<'_, Result<bool, NativeError>>;

    /// Ends a pending [`NativeHost::pick_file`] or [`NativeHost::confirm`]: the native side
    /// dismisses it and its answer becomes [`NativeError::Cancelled`]. An unknown or finished
    /// identifier is ignored. Dropping [`Pending::answer`] does the same.
    fn cancel(&self, id: RequestId);

    /// Opens a checked `http` or `https` address in the system browser. The native side
    /// receives [`ExternalUrl::as_str`] and refuses any other scheme as well. Has a host-side
    /// deadline.
    fn open_url(&self, url: &ExternalUrl) -> NativeFuture<'_, Result<(), NativeError>>;

    /// Shows the system save window for the file at `source` (a regular file Rust wrote in
    /// [`AppPaths::picks`]) under the suggested `name`; the native side copies it where the
    /// person chose. The editor deletes `source` after every outcome. A save that fails, or
    /// whose request was cancelled or dropped while the window was open, leaves no document
    /// behind: the native side removes what it created. Has no deadline.
    fn save_file(
        &self,
        source: &Path,
        name: &SaveName,
    ) -> Pending<'_, Result<SaveAnswer, NativeError>>;

    /// Moves the app to the background; it never ends it. Sends nothing back.
    fn leave(&self);

    /// Tells the native side the colour of the page's background, `0xRRGGBB`, so the system
    /// bars around the page can take it and show dark or light icons that read on it. Rust
    /// sends it each time the theme changes; it sends nothing back. A host with no bars to
    /// paint (the default) ignores it. The colour is one the editor computed from its own
    /// style sheet, never from a file or the network.
    fn system_bars(&self, _page_rgb: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    /// A scripted host: answers at once, records cancels and answers a cancelled request with
    /// `Cancelled`.
    #[derive(Default)]
    struct Fake {
        cancelled: Mutex<Vec<RequestId>>,
        left: Mutex<usize>,
        bars: Mutex<Vec<u32>>,
    }

    impl NativeHost for Fake {
        fn paths(&self) -> NativeFuture<'_, Result<AppPaths, NativeError>> {
            // Below the temporary folder, which is absolute on every platform: `/app` has no
            // drive, so on Windows it would be relative.
            let app = std::env::temp_dir().join("app");
            Box::pin(async move {
                Ok(AppPaths {
                    support: app.join("Library/Application Support/Reyin"),
                    documents: app.join("Documents"),
                    picks: app.join("tmp/reyin-picks"),
                })
            })
        }

        fn pick_file(
            &self,
            _types: &[ContentType],
        ) -> Pending<'_, Result<Option<PathBuf>, NativeError>> {
            Pending {
                id: RequestId::new(7),
                answer: Box::pin(async { Ok(None) }),
            }
        }

        fn confirm(&self, request: &ConfirmRequest) -> Pending<'_, Result<bool, NativeError>> {
            let yes = request.confirm_word() == "Print";
            let id = RequestId::new(8);
            Pending {
                id,
                answer: Box::pin(async move {
                    let cancelled = self
                        .cancelled
                        .lock()
                        .map_or(true, |list| list.contains(&id));
                    if cancelled {
                        Err(NativeError::Cancelled)
                    } else {
                        Ok(yes)
                    }
                }),
            }
        }

        fn cancel(&self, id: RequestId) {
            if let Ok(mut list) = self.cancelled.lock() {
                list.push(id);
            }
        }

        fn open_url(&self, _url: &ExternalUrl) -> NativeFuture<'_, Result<(), NativeError>> {
            Box::pin(async { Err(NativeError::Permission) })
        }

        fn save_file(
            &self,
            _source: &Path,
            name: &SaveName,
        ) -> Pending<'_, Result<SaveAnswer, NativeError>> {
            let name = name.as_str().to_owned();
            Pending {
                id: RequestId::new(9),
                answer: Box::pin(async move { Ok(SaveAnswer::Saved { name: Some(name) }) }),
            }
        }

        fn leave(&self) {
            *self.left.lock().expect("lock") += 1;
        }

        fn system_bars(&self, page_rgb: u32) {
            self.bars.lock().expect("lock").push(page_rgb);
        }
    }

    fn ready<T>(mut future: NativeFuture<'_, T>) -> T {
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("the fake answers at once"),
        }
    }

    #[test]
    fn the_trait_is_object_safe_and_answers_through_futures() {
        let fake = Fake::default();
        let host: &dyn NativeHost = &fake;
        let paths = ready(host.paths()).expect("paths");
        assert!(paths.support.is_absolute());
        let pick = host.pick_file(&[ContentType::LabelJson, ContentType::Png]);
        assert_eq!(pick.id, RequestId::new(7));
        assert_eq!(ready(pick.answer), Ok(None));
        let request = ConfirmRequest::new("Print", "Print 2 labels?", "Print", "Cancel")
            .expect("within the caps");
        assert_eq!(ready(host.confirm(&request).answer), Ok(true));
        let asked = host.confirm(&request);
        host.cancel(asked.id);
        assert_eq!(ready(asked.answer), Err(NativeError::Cancelled));
        assert_eq!(
            *fake.cancelled.lock().expect("lock"),
            vec![RequestId::new(8)]
        );
        let url = ExternalUrl::parse("https://example.org/").expect("valid");
        assert_eq!(ready(host.open_url(&url)), Err(NativeError::Permission));
        let name = SaveName::new("a.reyin.json").expect("valid");
        let saved = host.save_file(Path::new("/app/tmp/reyin-picks/x"), &name);
        assert_eq!(
            ready(saved.answer),
            Ok(SaveAnswer::Saved {
                name: Some("a.reyin.json".to_owned())
            })
        );
        host.leave();
        assert_eq!(*fake.left.lock().expect("lock"), 1);
        host.system_bars(0x20_24_1F);
        assert_eq!(*fake.bars.lock().expect("lock"), vec![0x20_24_1F]);
    }

    #[test]
    fn save_names_are_checked() {
        for good in ["a.reyin.json", "Étiquette 2.reyin.json", "x"] {
            let name = SaveName::new(good).expect("valid");
            assert_eq!(name.as_str(), good);
        }
        assert!(SaveName::new(&"n".repeat(MAX_SAVE_NAME_BYTES)).is_some());
        let over = "n".repeat(MAX_SAVE_NAME_BYTES + 1);
        // The cap counts bytes, not characters.
        let wide = "é".repeat(MAX_SAVE_NAME_BYTES / 2 + 1);
        for bad in [
            "",
            "a/b.json",
            "/etc/passwd",
            "../x",
            "a\0b",
            "a\nb",
            "a\tb",
            "a\u{202E}b",
            "a\u{2067}b",
            "a\u{85}b",
            "a\u{200F}b",
            "a\u{200E}b",
            "a\u{61C}b",
            "a\u{2028}b",
            "a\u{2029}b",
            ".",
            "..",
            over.as_str(),
            wide.as_str(),
        ] {
            assert!(SaveName::new(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn confirm_requests_refuse_controls_and_bidi_overrides() {
        for bad in [
            "a\0b",
            "\u{202E}x",
            "\x1b[2J",
            "a\u{2066}b",
            "a\u{85}b",
            "tab\there",
        ] {
            assert!(
                ConfirmRequest::new("t", bad, "Yes", "No").is_none(),
                "{bad:?}"
            );
            assert!(
                ConfirmRequest::new(bad, "text", "Yes", "No").is_none(),
                "{bad:?}"
            );
            assert!(
                ConfirmRequest::new("t", "text", bad, "No").is_none(),
                "{bad:?}"
            );
            assert!(
                ConfirmRequest::new("t", "text", "Yes", bad).is_none(),
                "{bad:?}"
            );
        }
        assert!(ConfirmRequest::new("t", "two\nlines", "Yes", "No").is_some());
        assert!(ConfirmRequest::new("a\nb", "text", "Yes", "No").is_none());
        assert!(ConfirmRequest::new("Imprimir", "Étiquette « 2 »", "Sí", "Não").is_some());
    }

    #[test]
    fn external_urls_are_checked() {
        for good in [
            "https://example.org/",
            "http://example.org",
            "https://reyin.net/docs/a-b_c~d?x=1&y=%2F#top",
            "https://[2001:db8::1]:8443/path",
        ] {
            assert_eq!(
                ExternalUrl::parse(good).map(|u| u.as_str().to_owned()),
                Some(good.to_owned())
            );
        }
        let long = format!("https://example.org/{}", "a".repeat(MAX_EXTERNAL_URL_BYTES));
        for bad in [
            "",
            "ftp://example.org/",
            "javascript:alert(1)",
            "HTTPS://example.org/",
            "https://",
            "https:///path",
            "https://user@example.org/",
            "https://example.org@evil.test/",
            "https://exa mple.org/",
            "https://example.org/a b",
            "https://example.org\\@evil.test/",
            "https://example.org/\0",
            "https://example.org/\n",
            "https://exämple.org/",
            "https://example.org/%zz",
            "https://example.org/%2",
            long.as_str(),
        ] {
            assert!(ExternalUrl::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn confirm_requests_are_bounded() {
        let at_cap = "a".repeat(MAX_CONFIRM_TEXT_BYTES);
        assert!(ConfirmRequest::new("t", &at_cap, "Yes", "No").is_some());
        let over = "a".repeat(MAX_CONFIRM_TEXT_BYTES + 1);
        assert!(ConfirmRequest::new("t", &over, "Yes", "No").is_none());
        let word = "w".repeat(MAX_CONFIRM_WORD_BYTES + 1);
        assert!(ConfirmRequest::new(&word, "text", "Yes", "No").is_none());
        assert!(ConfirmRequest::new("t", "text", &word, "No").is_none());
        assert!(ConfirmRequest::new("t", "text", "Yes", &word).is_none());
        assert!(ConfirmRequest::new("t", "text", "", "No").is_none());
        assert!(ConfirmRequest::new("t", "text", "Yes", "").is_none());
        let ok = ConfirmRequest::new("Title", "Body", "Yes", "No").expect("valid");
        assert_eq!(
            (ok.title(), ok.text(), ok.confirm_word(), ok.cancel_word()),
            ("Title", "Body", "Yes", "No")
        );
    }

    #[test]
    fn request_ids_round_trip() {
        assert_eq!(RequestId::new(42).get(), 42);
    }
}
