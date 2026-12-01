//! The Connections area: [`ConnectionsApi`], what crosses it, and its in-memory
//! implementation for [`crate::screens::fakes::FakeAutomationApi`]. The real adapter is in the
//! desktop host (`reyin-editor-ui`, `host/control/connections.rs`); the screen's state is in
//! [`super::connections_model`].
//!
//! **This area has no write call.** Connections are defined in the settings file of the background
//! service and nowhere else in this version (control API 7.4: `connection.put` is deferred), and
//! their secrets are set outside Reyin. The area reads two things: the list (`connection.list`,
//! through [`super::hub::HubApi::list_connections`], which the hub already uses) and one connection
//! in detail (`connection.get`, [`ConnectionsApi::connection_detail`]).
//!
//! **A secret never reaches the editor.** The daemon returns, for each name a connection refers to,
//! whether the secret is there, as a boolean. [`CredentialStatus`] holds that boolean and the name;
//! the one field that mentions a secret is `secret_present: bool`, and a scan test
//! (`no_secret_value_field_in_connection_types`) fails on any other field named like a secret, a
//! token, a password or a key value in this file and in `connections_model.rs`. The adapter reads
//! only booleans: a value of any other type in that place is read as "not present" and dropped
//! (test `secret_present_booleans_only_even_if_a_value_is_sent`).
//!
//! Text from the daemon is a [`DisplayText`]; a connection's name goes back to the daemon unchanged
//! in [`ConnectionName`], which is never shown.

use super::hub::ConnectionName;
use crate::screens::api::{ApiError, ApiErrorKind};
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;
use std::sync::Mutex;

/// The longest name, preset, route or topic kept, in characters.
pub const NAME_CHARS: usize = 80;
/// The longest address kept, in characters.
pub const HOST_CHARS: usize = 120;
/// The most credentials, topics and addresses kept from one `connection.get` reply.
pub const MAX_ITEMS: usize = 100;

/// Whether one secret a connection refers to is there. The name is the reference name of the
/// settings file; the answer is a yes or a no, never the secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialStatus {
    /// The reference name.
    pub label: DisplayText,
    /// Whether the service can read the secret.
    pub secret_present: bool,
}

/// One connection as `connection.get` describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionDetail {
    /// The connection's name as the daemon spells it, for the next call. Never shown.
    pub id: ConnectionName,
    /// The name to show.
    pub name: DisplayText,
    /// The preset: the kind of shop or service.
    pub preset: DisplayText,
    /// How the shop's messages reach this computer (`POST /hooks/{connection}`).
    pub route: DisplayText,
    /// The flows bound to the connection, by id.
    pub topics: Vec<DisplayText>,
    /// Each secret the connection refers to, present or not.
    pub credentials: Vec<CredentialStatus>,
    /// The service said nothing about the secrets (the member is missing or null). An empty
    /// `credentials` is then "not reported", not "refers to no secret".
    pub credentials_unreported: bool,
    /// The addresses the connection may call, as the service reports them (an empty list means the
    /// service did not report any: see [`super::connections_model::HostsLine`]).
    pub egress_hosts: Vec<DisplayText>,
    /// Whether the connection is quarantined (`None`: the service did not say).
    pub quarantined: Option<bool>,
}

/// The raw texts of a `connection.get` reply, before they are cleaned.
#[derive(Clone, Copy, Debug, Default)]
pub struct DetailParts<'a> {
    /// The name.
    pub name: &'a str,
    /// The preset.
    pub preset: &'a str,
    /// The route.
    pub route: &'a str,
    /// The topics.
    pub topics: &'a [&'a str],
    /// Each secret's reference name and whether it is there.
    pub credentials: &'a [(&'a str, bool)],
    /// The service did not say which secrets the connection refers to.
    pub credentials_unreported: bool,
    /// The addresses.
    pub hosts: &'a [&'a str],
    /// Whether the connection is quarantined, if the service said.
    pub quarantined: Option<bool>,
}

impl ConnectionDetail {
    /// Build a detail from the texts of a reply. Every text is cleaned and bounded here, and the
    /// lists are cut to [`MAX_ITEMS`]. The credentials are `(reference name, present)` pairs: the
    /// type admits no value.
    #[must_use]
    pub fn from_parts(id: ConnectionName, parts: &DetailParts<'_>) -> Self {
        Self {
            id,
            name: display_text(parts.name, NAME_CHARS),
            preset: display_text(parts.preset, NAME_CHARS),
            route: display_text(parts.route, NAME_CHARS),
            topics: parts
                .topics
                .iter()
                .take(MAX_ITEMS)
                .map(|t| display_text(t, NAME_CHARS))
                .collect(),
            credentials: parts
                .credentials
                .iter()
                .take(MAX_ITEMS)
                .map(|entry| CredentialStatus {
                    label: display_text(entry.0, NAME_CHARS),
                    secret_present: entry.1,
                })
                .collect(),
            credentials_unreported: parts.credentials_unreported,
            egress_hosts: parts
                .hosts
                .iter()
                .take(MAX_ITEMS)
                .map(|h| display_text(h, HOST_CHARS))
                .collect(),
            quarantined: parts.quarantined,
        }
    }

    /// Whether every secret the connection refers to is there. A connection that refers to none
    /// has none missing.
    #[must_use]
    pub fn secrets_complete(&self) -> bool {
        self.credentials.iter().all(|c| c.secret_present)
    }
}

/// The Connections area's call on the daemon's control API. It is a read.
#[async_trait(?Send)]
pub trait ConnectionsApi {
    /// `connection.get`: one connection in detail. An unknown name is
    /// [`ApiErrorKind::NotFound`]. No secret value is part of the answer (there is none to
    /// read), and the call changes nothing.
    async fn connection_detail(&self, name: &ConnectionName) -> Result<ConnectionDetail, ApiError>;
}

// ---- the in-memory implementation ---------------------------------------------------------------

/// Which call the fake was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionsCall {
    /// `connection_detail`.
    Detail,
}

/// What the fake answers. Set the fields you need; the rest answers like a service with no
/// connection.
#[derive(Clone, Debug, Default)]
pub struct ConnectionsScript {
    /// The connections the fake can describe, found by their name.
    pub details: Vec<ConnectionDetail>,
    /// When set, every `connection_detail` fails with this error.
    pub failing: Option<ApiError>,
    /// How many turns of the executor a call waits before it answers (a service that takes a
    /// moment). The answer is the one the script held when the call came in, not when it ends, so
    /// a test can make a slow answer arrive after a fresher one.
    pub delay_turns: u32,
}

/// The Connections area of [`crate::screens::fakes::FakeAutomationApi`]: scripted replies and a
/// call log.
#[derive(Default)]
pub struct ConnectionsFake {
    script: Mutex<ConnectionsScript>,
    calls: Mutex<Vec<ConnectionsCall>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl ConnectionsFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut ConnectionsScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<ConnectionsCall> {
        lock(&self.calls).clone()
    }

    /// Seed every text field with the corpus string `text` (for hostile-screen tests). The
    /// connection is named `hostile`, like the one the hub's fake seeds.
    pub fn seed_hostile(&self, text: &str) {
        self.script(|s| {
            s.details = vec![ConnectionDetail::from_parts(
                ConnectionName::new("hostile".to_owned()),
                &DetailParts {
                    credentials_unreported: false,
                    name: text,
                    preset: text,
                    route: text,
                    topics: &[text],
                    credentials: &[(text, true), (text, false)],
                    hosts: &[text],
                    quarantined: Some(true),
                },
            )];
        });
    }
}

/// A future that is pending for a number of executor turns and then ready.
struct Turns(u32);

impl std::future::Future for Turns {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 == 0 {
            std::task::Poll::Ready(())
        } else {
            self.0 -= 1;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

#[async_trait(?Send)]
impl ConnectionsApi for super::super::fakes::FakeAutomationApi {
    async fn connection_detail(&self, name: &ConnectionName) -> Result<ConnectionDetail, ApiError> {
        let fake = &self.connections;
        lock(&fake.calls).push(ConnectionsCall::Detail);
        // The answer is fixed when the call comes in; only its arrival is late.
        let (answer, delay) = {
            let script = lock(&fake.script);
            let answer = match &script.failing {
                Some(error) => Err(error.clone()),
                None => script
                    .details
                    .iter()
                    .find(|d| &d.id == name)
                    .cloned()
                    .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound)),
            };
            (answer, script.delay_turns)
        };
        Turns(delay).await;
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::fakes::FakeAutomationApi;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Run a future that is ready at once (the fakes never wait, unless a script says so).
    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    fn name(text: &str) -> ConnectionName {
        ConnectionName::new(text.to_owned())
    }

    fn sample() -> ConnectionDetail {
        ConnectionDetail::from_parts(
            name("harbor-shop"),
            &DetailParts {
                credentials_unreported: false,
                name: "harbor-shop",
                preset: "shopify",
                route: "POST /hooks/harbor-shop",
                topics: &["print-paid-orders"],
                credentials: &[("signing", true), ("api", false)],
                hosts: &["harborpine-shop.example"],
                quarantined: Some(false),
            },
        )
    }

    #[test]
    fn fake_connections_api_records_calls_and_scripts_replies() {
        let api = FakeAutomationApi::new();
        // Nothing scripted: the connection is not found, and the call is logged.
        assert_eq!(
            ready(api.connection_detail(&name("harbor-shop")))
                .expect_err("unknown")
                .kind,
            ApiErrorKind::NotFound
        );
        api.connections().script(|s| s.details = vec![sample()]);
        let got = ready(api.connection_detail(&name("harbor-shop"))).expect("scripted");
        assert_eq!(got, sample());
        // Another name is still not found.
        assert!(ready(api.connection_detail(&name("other"))).is_err());
        // A scripted failure wins for every name.
        api.connections()
            .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            ready(api.connection_detail(&name("harbor-shop")))
                .expect_err("scripted")
                .kind,
            ApiErrorKind::Busy
        );
        assert_eq!(api.connections().calls(), [ConnectionsCall::Detail; 4]);
        // The fake makes no other call: the hub's log is empty.
        assert!(api.hub().calls().is_empty());
    }

    #[test]
    fn a_detail_is_cleaned_and_bounded() {
        let long = "x".repeat(500);
        let many: Vec<&str> = std::iter::repeat_n("a", MAX_ITEMS + 5).collect();
        let pairs: Vec<(&str, bool)> = std::iter::repeat_n(("s", true), MAX_ITEMS + 5).collect();
        let detail = ConnectionDetail::from_parts(
            name("c"),
            &DetailParts {
                credentials_unreported: false,
                name: "<b>bad\u{202E}name</b>\n",
                preset: &long,
                route: &long,
                topics: &many,
                credentials: &pairs,
                hosts: &many,
                quarantined: None,
            },
        );
        assert!(!detail.name.as_str().contains('\u{202E}') && !detail.name.as_str().contains('\n'));
        assert!(detail.preset.chars() <= NAME_CHARS && detail.route.chars() <= NAME_CHARS);
        assert_eq!(detail.topics.len(), MAX_ITEMS);
        assert_eq!(detail.credentials.len(), MAX_ITEMS);
        assert_eq!(detail.egress_hosts.len(), MAX_ITEMS);
        assert!(detail.egress_hosts.iter().all(|h| h.chars() <= HOST_CHARS));
    }

    #[test]
    fn secrets_complete_needs_every_credential() {
        let mut detail = sample();
        assert!(!detail.secrets_complete());
        detail.credentials.retain(|c| c.secret_present);
        assert!(detail.secrets_complete());
        // A connection that refers to no secret has none missing.
        detail.credentials.clear();
        assert!(detail.secrets_complete());
    }

    /// The fields of the `struct` declarations in `code` that are named like a secret, a token, a
    /// password or a key value, other than exactly `secret_present: bool`.
    pub(crate) fn secret_like_fields(code: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut in_struct = false;
        for line in code.lines() {
            let line = line.trim();
            if line.starts_with("//") {
                continue;
            }
            if !in_struct {
                in_struct = line.contains("struct ") && line.ends_with('{');
                continue;
            }
            if line.starts_with('}') {
                in_struct = false;
                continue;
            }
            let field = line
                .trim_start_matches("pub(crate) ")
                .trim_start_matches("pub ");
            let Some((field_name, kind)) = field.split_once(':') else {
                continue;
            };
            let lower = field_name.to_ascii_lowercase();
            let secret_like = ["secret", "token", "password", "key_value"]
                .iter()
                .any(|banned| lower.contains(banned));
            if secret_like && (field_name, kind.trim()) != ("secret_present", "bool,") {
                found.push(line.to_owned());
            }
        }
        found
    }

    #[test]
    fn no_secret_value_field_in_connection_types() {
        for (file, source) in [
            ("connections.rs", include_str!("connections.rs")),
            ("connections_model.rs", include_str!("connections_model.rs")),
        ] {
            let code = source.split("#[cfg(test)]").next().unwrap_or("");
            assert_eq!(secret_like_fields(code), Vec::<String>::new(), "{file}");
        }
        // The one allowed field is seen, and the scan catches the others (the mutant proof).
        let ok = "pub struct A {\n    pub secret_present: bool,\n}";
        assert!(secret_like_fields(ok).is_empty());
        for planted in [
            "pub secret_present: String,",
            "pub secret: String,",
            "pub api_token: DisplayText,",
            "pub password: String,",
            "pub key_value: Vec<u8>,",
            "pub secret_ok: Option<bool>,",
        ] {
            let source = format!("pub struct A {{\n    {planted}\n}}");
            assert_eq!(secret_like_fields(&source).len(), 1, "{planted}");
        }
    }

    #[test]
    fn a_hostile_fake_gives_only_clean_text() {
        for index in 0..crate::screens::corpus::XSS_CORPUS.len() {
            let api = FakeAutomationApi::hostile(index);
            let detail = ready(api.connection_detail(&name("hostile"))).expect("seeded");
            for text in [&detail.name, &detail.preset, &detail.route]
                .into_iter()
                .chain(detail.topics.iter())
                .chain(detail.egress_hosts.iter())
                .chain(detail.credentials.iter().map(|c| &c.label))
            {
                assert!(!text.as_str().chars().any(char::is_control));
                assert!(text.chars() <= HOST_CHARS);
            }
        }
    }
}
