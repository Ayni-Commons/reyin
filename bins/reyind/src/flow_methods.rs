//! The `flow.*`, `automation.*` and `connection.*` control methods (F5 section 7.3
//! and 7.4, CA-19 to CA-24).
//!
//! Registered into the dispatcher's [`Registry`] by [`register`] when `[automation]` is on.
//!
//! | method | effect |
//! |---|---|
//! | `flow.list`, `flow.get`, `flow.validate`, `flow.export` | read (`flow.get` of a held revision takes optional `bindings` and shows what approval would store) |
//! | `flow.put` | a continuation of the stored revision is stored (an enabled flow stays enabled); everything else is **held** as `imported_inactive` (CA-20, CA-21) |
//! | `flow.import` | bindings checked against the host, then the flow is **held** as `imported_inactive` like any outside content; nothing is stored, summary and hash returned (CA-19, CA-24) |
//! | `flow.approve_import` | the only way a held revision enters the store: disabled, with the approval marker, bound to the hash of the whole bound definition the person saw; needs `confirm: true` (CA-24, CA-29) |
//! | `flow.set_enabled`, `flow.delete` | state changes; enabling a revision without the approval marker is refused (`approval_required`, CA-29) |
//! | `flow.discard_held` | removes only the held revision named (`revision` and `summary_hash` must equal the held ones); the stored revision, its enabled state, its approval marker and its runs are never touched; no `confirm`, it only reduces what the daemon holds (CA-34) |
//! | `flow.run`, `flow.run_status`, `flow.confirm_run`, `flow.cancel_run`, `flow.resolve_run`, `flow.history` | runs |
//! | `automation.pause`, `automation.resume` | the kill switch (CA-22) |
//! | `automation.status` | read: `{paused, quarantined}`, no parameters |
//! | `connection.list`, `connection.get`, `connection.quarantine`, `connection.release` | connections of the configuration (CA-22) |
//!
//! Rules each handler keeps, with a test:
//!
//! * **Nothing from outside is active.** No method takes `enabled`, a binding applied to a
//!   running flow or a caller-declared source; `flow.put` cannot activate anything new (a client
//!   that mislabels content gains nothing), `flow.import` holds, only `flow.approve_import`
//!   stores (disabled, with the approval marker) and only `flow.set_enabled` enables, after the
//!   marker and the host check pass again.
//! * **Bindings only name what the host has.** A flow names connections, printers and templates
//!   by alias; the binding of an alias is the host's own name for it, and an alias the host
//!   does not define is refused with `-32054` and the flow stays inert (FL-67). A connection
//!   alias may be bound to a host connection of another name: the stored flow is rewritten to
//!   the host's names, the summary shows the mapping and its hash covers it. A
//!   printer or template binding must be the same name.
//! * **Every mutation dedupes on the forwarded idempotency key** through the fsynced effect
//!   ledger ([`crate::effects`]): a crash after the effect, then a retry, runs it once.
//! * **Pause and quarantine are never opened by a flow or a delivery.** Resume and release
//!   need `confirm: true` set by the interactive client, and the engine refuses its own actor.
//!   `flow.approve_import` and `flow.confirm_run` need it too. It is the client's assertion, not
//!   a proof: a holder of the control token can send `true`.
//! * **Errors and audit rows are built from constants and identifiers.** No flow document, payload
//!   value, path token or secret is ever put in an error, an audit row or the ledger.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use reyin_flow::{
    Actor, CapabilitySummary, FlowDef, FlowError, FlowId, Label, ParsedFlow, RenameError,
    RunFilter, RunId, RunMode, StoreError, canonical_bytes, parse_flow_checked, rename_connections,
    validate_against_host,
};
use serde_json::{Map, Value, json};

use crate::api::{
    ApiError, BoxFuture, Call, ConflictKind, Field, Handler, HandlerError, Idem, InputRef, Issue,
    Kind, MethodSpec, Registry, RegistryError, Reply,
};
use crate::automation::{Automation, Held};
use crate::effects::{Failure, run_once};

/// The flow document limit (F3 section 5, equal to the inline input limit).
const FLOW_MAX_BYTES: u64 = 32 * 1024;
/// The manual trigger payload limit.
const TRIGGER_MAX_BYTES: usize = 16 * 1024;
/// Rows of one list page.
const PAGE: usize = 50;

fn actor() -> Actor {
    match Label::parse("control") {
        Some(token_name) => Actor::Api { token_name },
        None => Actor::System,
    }
}

fn snake(debug: &str) -> String {
    let mut out = String::new();
    for (i, c) in debug.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn store_error(e: &StoreError) -> ApiError {
    match e {
        StoreError::NotFound => ApiError::not_found(),
        StoreError::Conflict => {
            ApiError::assigned(-32011, "the revision or state does not allow this")
        }
        StoreError::Invalid { .. } => ApiError::assigned(-32050, "the flow is not valid"),
        _ => ApiError::unavailable(),
    }
}

fn flow_error(e: &FlowError) -> ApiError {
    match e {
        FlowError::UnknownFlow | FlowError::UnknownRun | FlowError::UnknownRevision => {
            ApiError::not_found()
        }
        FlowError::Disabled => ApiError::assigned(-32052, "the flow is disabled"),
        FlowError::NotAwaitingConfirmation => {
            ApiError::assigned(-32053, "the run is not waiting for a confirmation")
        }
        FlowError::Busy { .. } | FlowError::Draining => {
            ApiError::assigned(-32051, "the engine cannot take the run now")
                .with_retry_after_ms(1000)
        }
        FlowError::NotInterrupted => ApiError::conflict_with(
            ConflictKind::RunNotInterrupted,
            "the run is not waiting for a decision",
        ),
        FlowError::NotResumable => ApiError::conflict_with(
            ConflictKind::RunNotResumable,
            "the run cannot be continued; abandon it with flow.cancel_run",
        ),
        FlowError::Paused => ApiError::conflict_with(ConflictKind::Paused, "printing is paused"),
        FlowError::Quarantined => {
            ApiError::conflict_with(ConflictKind::Quarantined, "the connection is quarantined")
        }
        FlowError::Forbidden => {
            ApiError::assigned(-32011, "only the interactive client may do this")
        }
        FlowError::Unsupported { .. } => {
            ApiError::assigned(-32011, "the flow cannot be started this way")
        }
        FlowError::Definition(_) => ApiError::assigned(-32050, "the flow is not valid"),
        FlowError::Store(s) => store_error(s),
        _ => ApiError::unavailable(),
    }
}

fn issue_json(i: &reyin_flow::FlowIssue) -> Value {
    json!({
        "path": i.pointer,
        "code": i.code.as_str(),
        "message": i.code.message(),
        "severity": if i.is_error() { "error" } else { "warning" },
    })
}

fn invalid(issues: &[reyin_flow::FlowIssue]) -> ApiError {
    ApiError::assigned(-32050, "the flow is not valid").with_issues(
        issues
            .iter()
            .map(|i| Issue {
                path: i.pointer.chars().take(128).collect(),
                code: i.code.as_str(),
                message: i.code.message(),
            })
            .collect(),
    )
}

async fn flow_input(call: &Call, name: &str) -> Result<Vec<u8>, ApiError> {
    let v = call
        .params
        .get(name)
        .ok_or_else(|| ApiError::param(name, "missing", "required member is missing"))?;
    let data = call
        .ctx
        .read_input(InputRef::parse(v)?, FLOW_MAX_BYTES)
        .await?;
    Ok(data.bytes)
}

fn parse(bytes: &[u8]) -> Result<ParsedFlow, ApiError> {
    parse_flow_checked(bytes).map_err(|issues| invalid(&issues))
}

fn str_param<'a>(call: &'a Call, name: &str) -> Option<&'a str> {
    call.params.get(name).and_then(Value::as_str)
}

fn flow_id_param(call: &Call) -> Result<FlowId, ApiError> {
    str_param(call, "flow_id")
        .and_then(FlowId::parse)
        .ok_or_else(|| ApiError::param("flow_id", "invalid", "not a flow id"))
}

fn run_id_param(call: &Call) -> Result<RunId, ApiError> {
    str_param(call, "run_id")
        .and_then(RunId::parse)
        .ok_or_else(|| ApiError::param("run_id", "invalid", "not a run id"))
}

fn doc_json(def: &FlowDef) -> Result<Value, ApiError> {
    serde_json::from_slice(&canonical_bytes(def)).map_err(|_| ApiError::internal())
}

fn summary_json(def: &FlowDef) -> Value {
    let s = CapabilitySummary::of(def);
    let mut v = serde_json::to_value(&s).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert("hash".into(), Value::String(s.hash_hex()));
        o.insert("notices".into(), json!(s.notices()));
    }
    v
}

fn requirements(def: &FlowDef) -> Value {
    let r = def.requires.clone().unwrap_or_default();
    json!({
        "connections": r.connections.iter().flatten()
            .map(|c| json!({"alias": c.alias.as_str(), "kind": c.kind.as_str()})).collect::<Vec<_>>(),
        "printers": r.printers.iter().flatten().map(|a| a.as_str()).collect::<Vec<_>>(),
        "templates": r.templates.iter().flatten().map(|a| a.as_str()).collect::<Vec<_>>(),
    })
}

/// Asks the print engine again whether each print step's printer can print its template's media
/// (the media can change after start), just before the host is asked. Without a batch service
/// there is no engine to ask: the host cannot tell and reports nothing. Reads stored data only;
/// no printer is contacted.
async fn refresh_media(a: &Automation, def: &FlowDef) {
    if let Some(b) = &a.batches {
        a.host.refresh_media(b.manager(), def).await;
    }
}

fn bind_issues(a: &Automation, def: &FlowDef) -> Vec<reyin_flow::FlowIssue> {
    validate_against_host(def, &*a.host)
}

/// A flow bound to the host: the definition that is stored (it uses the host's names for
/// connections) and the connection aliases that were renamed to get there.
struct Bound {
    def: FlowDef,
    renames: Vec<(String, String)>,
}

impl Bound {
    fn summary(&self) -> CapabilitySummary {
        CapabilitySummary::with_renames(&self.def, &self.renames)
    }
}

/// Adds `renamed_connections` (alias and host name, identifiers only) to a reply when a
/// connection was renamed; the audit target of the call carries the same pairs.
fn add_renames(reply: &mut Value, renames: &[(String, String)]) {
    if renames.is_empty() {
        return;
    }
    if let Some(o) = reply.as_object_mut() {
        o.insert(
            "renamed_connections".into(),
            renames
                .iter()
                .map(|(alias, host)| json!({"alias": alias, "host": host}))
                .collect(),
        );
    }
}

/// The summary of a bound flow as JSON (with the mapping and the hash the person approves).
fn bound_summary_json(b: &Bound) -> Value {
    let s = b.summary();
    let mut v = serde_json::to_value(&s).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert("hash".into(), Value::String(s.hash_hex()));
        o.insert("notices".into(), json!(s.notices()));
    }
    v
}

/// Checks the `bindings` object of an import against the definition and applies it.
///
/// Every required alias is bound; nothing else is bound. A connection alias may be bound to a
/// host connection of another name (D2): the definition is then rewritten to the
/// host's names, so the stored flow has one name for one connection. Printers and templates
/// are bound to the host name that is the same text, so a rewrite never changes which
/// template a step prints or which printer it uses. The host must define each bound name with
/// the kind the flow declares (FL-67), checked on the rewritten definition by
/// [`host_issues`]. This step is pure: it asks the host nothing, so the summary hash can be
/// compared before any host name or kind is probed. Returns the bound flow, or the findings;
/// refusing means nothing is stored.
fn plan_bindings(def: &FlowDef, bindings: Option<&Value>) -> Result<Bound, Vec<Issue>> {
    let mut out = Vec::new();
    let mut renames = BTreeMap::new();
    let empty = Map::new();
    let obj = bindings.and_then(Value::as_object).unwrap_or(&empty);
    let req = def.requires.clone().unwrap_or_default();
    let names = |v: &Option<Vec<reyin_flow::Alias>>| -> Vec<String> {
        v.iter().flatten().map(|x| x.as_str().to_owned()).collect()
    };
    let groups: [(&str, Vec<String>); 3] = [
        (
            "connections",
            req.connections
                .iter()
                .flatten()
                .map(|c| c.alias.as_str().to_owned())
                .collect(),
        ),
        ("printers", names(&req.printers)),
        ("templates", names(&req.templates)),
    ];
    for (group, aliases) in &groups {
        let map = obj.get(*group).and_then(Value::as_object).unwrap_or(&empty);
        for alias in aliases {
            let path = format!("bindings.{group}");
            match map.get(alias).and_then(Value::as_str) {
                None => out.push(Issue {
                    path,
                    code: "binding_missing",
                    message: "an alias the flow requires has no binding",
                }),
                Some(name) if name != alias && *group == "connections" => {
                    renames.insert(alias.clone(), name.to_owned());
                }
                Some(name) if name != alias => out.push(Issue {
                    path,
                    code: "binding_rename_unsupported",
                    message: "bind a printer or template to the host name that is the same text",
                }),
                Some(_) => {}
            }
        }
        if map.keys().any(|k| !aliases.contains(k)) {
            out.push(Issue {
                path: format!("bindings.{group}"),
                code: "binding_unused",
                message: "a binding names an alias the flow does not require",
            });
        }
    }
    if obj
        .keys()
        .any(|k| !["connections", "printers", "templates"].contains(&k.as_str()))
    {
        out.push(Issue {
            path: "bindings".into(),
            code: "unknown_member",
            message: "bindings holds connections, printers and templates",
        });
    }
    let mut bound = Bound {
        def: def.clone(),
        renames: Vec::new(),
    };
    if !renames.is_empty() {
        match rename_connections(def, &renames) {
            Ok((d, r)) => {
                bound = Bound { def: d, renames: r };
            }
            Err(e) => {
                out.push(match e {
                    RenameError::InvalidTarget => Issue {
                        path: "bindings.connections".into(),
                        code: "binding_target_invalid",
                        message: "a connection name must be lowercase letters, digits and hyphens, at most 40, and not local",
                    },
                    RenameError::Collision => Issue {
                        path: "bindings.connections".into(),
                        code: "binding_rename_collision",
                        message: "a bound name is another connection of the flow, or two aliases take one name",
                    },
                    _ => Issue {
                        path: "bindings.connections".into(),
                        code: "binding_unused",
                        message: "a binding names an alias the flow does not require",
                    },
                });
            }
        }
    }
    if out.is_empty() { Ok(bound) } else { Err(out) }
}

/// The host's findings on a bound flow (it is the rewritten definition that is asked).
fn host_issues(a: &Automation, bound: &Bound) -> Vec<Issue> {
    bind_issues(a, &bound.def)
        .iter()
        .map(|i| Issue {
            path: i.pointer.chars().take(128).collect(),
            code: i.code.as_str(),
            message: i.code.message(),
        })
        .collect()
}

/// [`plan_bindings`], then [`host_issues`].
fn binding_issues(
    a: &Automation,
    def: &FlowDef,
    bindings: Option<&Value>,
) -> Result<Bound, Vec<Issue>> {
    let bound = plan_bindings(def, bindings)?;
    let host = host_issues(a, &bound);
    if host.is_empty() {
        Ok(bound)
    } else {
        Err(host)
    }
}

fn binding_error(issues: Vec<Issue>) -> ApiError {
    ApiError::assigned(-32054, "the flow needs bindings the host does not have").with_issues(issues)
}

/// A put is a continuation (CA-20, CA-21) only when it names the stored flow at the stored
/// revision, is the next revision, and adds nothing: the trigger is the same, and every
/// connection, printer, template, destination request and outbound field is one the stored
/// revision already had.
fn adds_nothing(old: &FlowDef, new: &FlowDef) -> bool {
    let (o, n) = (CapabilitySummary::of(old), CapabilitySummary::of(new));
    let sub = |a: &[String], b: &[String]| a.iter().all(|x| b.contains(x));
    let (or, nr) = (
        old.requires.clone().unwrap_or_default(),
        new.requires.clone().unwrap_or_default(),
    );
    let conns = |r: &reyin_flow::Requires| -> Vec<(String, String)> {
        r.connections
            .iter()
            .flatten()
            .map(|c| (c.alias.as_str().to_owned(), c.kind.as_str().to_owned()))
            .collect()
    };
    let (oc, nc) = (conns(&or), conns(&nr));
    n.trigger == o.trigger
        && steps_unchanged(old, new)
        && caps_not_raised(old, new)
        && nc.iter().all(|c| oc.contains(c))
        && sub(&n.printers, &o.printers)
        && sub(&n.templates, &o.templates)
        && n.destinations.iter().all(|d| {
            o.destinations.iter().any(|od| {
                od.alias == d.alias
                    && od.kind == d.kind
                    && d.requests.iter().all(|r| od.requests.contains(r))
            })
        })
        && n.outbound_fields
            .iter()
            .all(|f| o.outbound_fields.contains(f))
}

/// Per step: every step of the new revision that prints names the template and printer the
/// step of the same id named before (CA-21: "changes the template of a print step"). Comparing
/// the sets of aliases would let a put swap which step prints which template.
fn steps_unchanged(old: &FlowDef, new: &FlowDef) -> bool {
    let print_of = |d: &FlowDef, id: &str| -> Option<(Option<String>, Option<String>)> {
        d.steps.iter().find(|s| s.id.as_str() == id).map(|s| {
            let p = |k: &str| {
                s.action
                    .params
                    .get(k)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            (p("template"), p("printer"))
        })
    };
    new.steps.iter().all(|s| {
        if !s.action.kind.prints() {
            return true;
        }
        let p = |k: &str| {
            s.action
                .params
                .get(k)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        print_of(old, s.id.as_str()) == Some((p("template"), p("printer")))
    })
}

/// The flow's own caps may be lowered or kept by a continuation, never raised or removed
/// (the host caps bind either way, but a raised file cap is a change of what the flow may do).
fn caps_not_raised(old: &FlowDef, new: &FlowDef) -> bool {
    let cap =
        |d: &FlowDef, f: fn(&reyin_flow::FlowLimits) -> Option<u32>| d.limits.as_ref().and_then(f);
    let ok = |o: Option<u32>, n: Option<u32>| match (o, n) {
        (None, _) => true,
        (Some(o), Some(n)) => n <= o,
        (Some(_), None) => false,
    };
    ok(
        cap(old, |l| l.max_prints_per_run),
        cap(new, |l| l.max_prints_per_run),
    ) && ok(
        cap(old, |l| l.max_prints_per_day),
        cap(new, |l| l.max_prints_per_day),
    )
}

/// Step kinds the daemon has an executor for (`ActionRegistry::with_builtins` and the
/// `http_request` executor). A flow with any other step would print and then fail late with
/// `internal`, so it is refused (S-M1).
const SUPPORTED_STEPS: &[reyin_flow::ActionKind] = &[
    reyin_flow::ActionKind::SetVariable,
    reyin_flow::ActionKind::PrintLabel,
    reyin_flow::ActionKind::RunBatch,
    reyin_flow::ActionKind::HttpRequest,
    reyin_flow::ActionKind::Notify,
];

/// The fixed sentence of a `param_*` finding of the `http_request` executor.
fn param_message(code: &str) -> &'static str {
    match code {
        "param_connection_not_bound" => {
            "the step's connection has no outbound destination here (http_request: set shop or host in its [[automation.connections]] section; notify: use local or a [[automation.notify_webhooks]] name)"
        }
        "param_header_not_allowed" => "this header name is not allowed on a step",
        "param_credential_name" => {
            "this query parameter is the one the connection's credential fills"
        }
        "param_body_on_get" => "a GET request has no body",
        "param_body_template_unsafe" => {
            "a body text with a placeholder must be text/plain: use an object or an array body for JSON, or no placeholder in a form or XML text"
        }
        "param_duplicate_header" => "two headers have the same name (names differ only by case)",
        "param_auth_header" => "this header is the one the connection's credential fills",
        "param_header_value" => "a header value must be plain visible ASCII text",
        "param_path_invalid" => {
            "the path must start with /, have no empty segment, no trailing slash and no scheme"
        }
        "param_unknown_member" => "this member is not a parameter of this step",
        "param_missing" => "a required parameter is missing",
        "param_bad_value" => "this parameter has a value the step cannot use",
        _ => "this parameter has the wrong type",
    }
}

/// Findings for steps the daemon cannot execute. An `http_request` step is runnable only when
/// its connection is one the daemon has an outbound host for (`bound`: the definition names the
/// host's connections, so that is asked; before an import binds the names, the alias is the
/// file's own and only the rest of the step is checked).
fn step_issues(a: &Automation, def: &FlowDef, bound: bool) -> Vec<Issue> {
    let mut out = Vec::new();
    for (i, s) in def.steps.iter().enumerate() {
        if !SUPPORTED_STEPS.contains(&s.action.kind) {
            out.push(Issue {
                path: format!("/steps/{i}/kind"),
                code: "step_kind_not_supported",
                message: "this daemon has no executor for the step kind",
            });
        } else if matches!(
            s.action.kind,
            reyin_flow::ActionKind::HttpRequest | reyin_flow::ActionKind::Notify
        ) {
            use reyin_flow::ActionExecutor as _;
            let found = if s.action.kind == reyin_flow::ActionKind::Notify {
                a.notify.validate(&s.action.params)
            } else {
                a.http.validate(&s.action.params)
            };
            for p in found {
                if p.code == "param_connection_not_bound" && !bound {
                    continue;
                }
                out.push(Issue {
                    path: format!("/steps/{i}/params{}", p.pointer)
                        .chars()
                        .take(128)
                        .collect(),
                    code: p.code,
                    message: param_message(p.code),
                });
            }
        }
    }
    out
}

/// A trigger the daemon cannot start. A `poll` flow needs a connection with a poll source
/// (host, preset poll section, credential slot: `[[automation.connections]]`) and the one
/// resource the pollers list; a `schedule` flow always has a runner. Every other kind has its
/// own source already (manual, webhook).
fn trigger_issue(a: &Automation, def: &FlowDef) -> Option<Issue> {
    let reyin_flow::TriggerSpec::Poll {
        connection,
        resource,
        ..
    } = &def.trigger
    else {
        return None;
    };
    if resource != crate::pollers::RESOURCE {
        return Some(Issue {
            path: "/trigger/resource".to_owned(),
            code: "poll_resource_not_supported",
            message: "the pollers list orders only: the resource must be orders",
        });
    }
    (!a.pollers.can_poll(connection.as_str())).then(|| Issue {
        path: "/trigger/connection".to_owned(),
        code: "poll_source_not_configured",
        message: "this connection has no poll source: set shop or host (and api_version, api_user) in its [[automation.connections]] section",
    })
}

fn not_supported(issues: Vec<Issue>) -> ApiError {
    ApiError::assigned(
        -32050,
        "the flow uses a step or trigger this daemon cannot run",
    )
    .with_issues(issues)
}

fn issue_value(i: &Issue) -> Value {
    json!({"path": i.path, "code": i.code, "message": i.message, "severity": "error"})
}

// ---- registration ----------------------------------------------------------------------------

const NONE: &[Field] = &[];
const LIST: &[Field] = &[
    Field::optional("cursor", Kind::Str(16)),
    Field::optional("limit", Kind::Int(1, 100)),
];
const FLOW_ID: &[Field] = &[Field::required("flow_id", Kind::Str(64))];
const GET: &[Field] = &[
    Field::required("flow_id", Kind::Str(64)),
    Field::optional("bindings", Kind::Object),
];
const VALIDATE: &[Field] = &[Field::required("flow", Kind::InputRef)];
const PUT: &[Field] = &[
    Field::required("flow", Kind::InputRef),
    Field::optional("expected_revision", Kind::Int(0, 4_294_967_295)),
];
const SET_ENABLED: &[Field] = &[
    Field::required("flow_id", Kind::Str(64)),
    Field::required("enabled", Kind::Bool),
];
const APPROVE: &[Field] = &[
    Field::required("flow_id", Kind::Str(64)),
    Field::required("revision", Kind::Int(0, 4_294_967_295)),
    Field::required("bindings", Kind::Object),
    Field::required("summary_hash", Kind::Str(64)),
    Field::required("confirm", Kind::Bool),
];
const DISCARD_HELD: &[Field] = &[
    Field::required("flow_id", Kind::Str(64)),
    Field::required("revision", Kind::Int(0, 4_294_967_295)),
    Field::required("summary_hash", Kind::Str(64)),
    Field::optional("bindings", Kind::Object),
];
const IMPORT: &[Field] = &[
    Field::required("flow", Kind::InputRef),
    Field::required("bindings", Kind::Object),
];
const RUN: &[Field] = &[
    Field::required("flow_id", Kind::Str(64)),
    Field::optional("mode", Kind::Str(8)),
    Field::optional("trigger", Kind::Object),
];
const RUN_STATUS: &[Field] = &[
    Field::required("run_id", Kind::Str(64)),
    Field::optional("since_seq", Kind::Int(0, i64::MAX)),
];
const RUN_ID: &[Field] = &[Field::required("run_id", Kind::Str(64))];
const CONFIRM_RUN: &[Field] = &[
    Field::required("run_id", Kind::Str(64)),
    Field::required("confirm", Kind::Bool),
];
const RESOLVE: &[Field] = &[
    Field::required("run_id", Kind::Str(64)),
    Field::required("action", Kind::Str(8)),
    Field::required("confirm", Kind::Bool),
];
const HISTORY: &[Field] = &[
    Field::required("flow_id", Kind::Str(64)),
    Field::optional("states", Kind::Array(8)),
    Field::optional("cursor", Kind::Str(16)),
    Field::optional("limit", Kind::Int(1, 100)),
];
const RESUME: &[Field] = &[Field::required("confirm", Kind::Bool)];
const CONNECTION: &[Field] = &[Field::required("connection", Kind::Str(64))];
const RELEASE: &[Field] = &[
    Field::required("connection", Kind::Str(64)),
    Field::required("confirm", Kind::Bool),
];

macro_rules! handler {
    ($a:expr, $f:path) => {{
        let a = Arc::clone($a);
        let h: Handler = Arc::new(
            move |call: Call| -> BoxFuture<Result<Reply, HandlerError>> {
                let a = Arc::clone(&a);
                Box::pin(async move { $f(a, call).await })
            },
        );
        h
    }};
}

/// Registers the methods of this module.
///
/// # Errors
/// A [`RegistryError`] when a name is taken.
pub fn register(registry: &mut Registry, a: &Arc<Automation>) -> Result<(), RegistryError> {
    let m = |name, mutating, idem, fields| MethodSpec {
        name,
        mutating,
        idem,
        fields,
    };
    registry.register(m("flow.list", false, Idem::None, LIST), handler!(a, list))?;
    registry.register(m("flow.get", false, Idem::None, GET), handler!(a, get))?;
    registry.register(
        m("flow.validate", false, Idem::None, VALIDATE),
        handler!(a, validate),
    )?;
    registry.register(m("flow.put", true, Idem::Required, PUT), handler!(a, put))?;
    registry.register(
        m("flow.delete", true, Idem::Required, FLOW_ID),
        handler!(a, delete),
    )?;
    registry.register(
        m("flow.set_enabled", true, Idem::Required, SET_ENABLED),
        handler!(a, set_enabled),
    )?;
    registry.register(
        m("flow.export", false, Idem::None, FLOW_ID),
        handler!(a, export),
    )?;
    registry.register(
        m("flow.approve_import", true, Idem::Required, APPROVE),
        handler!(a, approve_import),
    )?;
    registry.register(
        m("flow.discard_held", true, Idem::Required, DISCARD_HELD),
        handler!(a, discard_held),
    )?;
    registry.register(
        m("flow.import", true, Idem::Required, IMPORT),
        handler!(a, import),
    )?;
    registry.register(m("flow.run", true, Idem::Required, RUN), handler!(a, run))?;
    registry.register(
        m("flow.run_status", false, Idem::None, RUN_STATUS),
        handler!(a, run_status),
    )?;
    registry.register(
        m("flow.confirm_run", true, Idem::Required, CONFIRM_RUN),
        handler!(a, confirm_run),
    )?;
    registry.register(
        m("flow.cancel_run", true, Idem::Accepts, RUN_ID),
        handler!(a, cancel_run),
    )?;
    registry.register(
        m("flow.resolve_run", true, Idem::Required, RESOLVE),
        handler!(a, resolve_run),
    )?;
    registry.register(
        m("flow.history", false, Idem::None, HISTORY),
        handler!(a, history),
    )?;
    registry.register(
        m("automation.pause", true, Idem::Accepts, NONE),
        handler!(a, pause),
    )?;
    registry.register(
        m("automation.resume", true, Idem::Accepts, RESUME),
        handler!(a, resume),
    )?;
    registry.register(
        m("automation.status", false, Idem::None, NONE),
        handler!(a, automation_status),
    )?;
    registry.register(
        m("connection.list", false, Idem::None, LIST),
        handler!(a, conn_list),
    )?;
    registry.register(
        m("connection.get", false, Idem::None, CONNECTION),
        handler!(a, conn_get),
    )?;
    registry.register(
        m("connection.quarantine", true, Idem::Accepts, CONNECTION),
        handler!(a, conn_quarantine),
    )?;
    registry.register(
        m("connection.release", true, Idem::Accepts, RELEASE),
        handler!(a, conn_release),
    )?;
    Ok(())
}

// ---- reads -----------------------------------------------------------------------------------

fn page_of(call: &Call) -> Result<(usize, usize), ApiError> {
    let start = match str_param(call, "cursor") {
        None => 0,
        Some(c) => c.parse::<usize>().map_err(|_| ApiError::not_found())?,
    };
    let limit = call
        .params
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(PAGE)
        .min(100);
    Ok((start, limit))
}

fn paged(items: Vec<Value>, start: usize, limit: usize) -> (Vec<Value>, Option<String>) {
    let total = items.len();
    let rows: Vec<Value> = items.into_iter().skip(start).take(limit).collect();
    let next = (start + limit < total).then(|| (start + limit).to_string());
    (rows, next)
}

async fn all_flows(a: &Automation) -> Result<Vec<reyin_flow::StoredFlow>, ApiError> {
    use reyin_flow::FlowStore as _;
    let mut v = a.flows.list().await.map_err(|e| store_error(&e))?;
    v.sort_by(|x, y| x.def.id.as_str().cmp(y.def.id.as_str()));
    Ok(v)
}

async fn list(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let (start, limit) = page_of(&call)?;
    let flows = a
        .flows
        .list_with_updated_at()
        .map_err(|e| store_error(&e))?;
    let mut rows: Vec<(String, Value)> = flows
        .iter()
        .map(|(f, updated_at, approved)| {
            let s = CapabilitySummary::of(&f.def);
            (
                f.def.id.as_str().to_owned(),
                json!({
                    "flow_id": f.def.id.as_str(),
                    "name": f.def.name,
                    "revision": f.def.revision,
                    "enabled": f.enabled,
                    // Unix seconds of the last revision or enable change; 0 for a flow stored
                    // before the store kept it.
                    "updated_at": updated_at,
                    "triggers": [serde_json::to_value(&s.trigger).unwrap_or(Value::Null)],
                    "held": a.held.get(f.def.id.as_str()).is_some(),
                    "approved": approved,
                    "state": "active_revision",
                }),
            )
        })
        .collect();
    // A flow that exists only as a held import is listed too (it would look lost otherwise):
    // disabled, not approved, with the time it was held.
    for (id, h) in a.held.all() {
        if rows.iter().any(|(r, _)| *r == id) {
            continue;
        }
        let Ok(parsed) = parse_flow_checked(h.definition.as_bytes()) else {
            continue;
        };
        let s = CapabilitySummary::of(&parsed.def);
        rows.push((
            id.clone(),
            json!({
                "flow_id": id,
                "name": parsed.def.name,
                "revision": h.revision,
                "enabled": false,
                "updated_at": h.held_at,
                "triggers": [serde_json::to_value(&s.trigger).unwrap_or(Value::Null)],
                "held": true,
                "approved": false,
                "state": "imported_inactive",
            }),
        ));
    }
    rows.sort_by(|x, y| x.0.cmp(&y.0));
    let (flows, next) = paged(rows.into_iter().map(|(_, v)| v).collect(), start, limit);
    Ok(Reply::new(json!({"flows": flows, "next_cursor": next})))
}

async fn get(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    use reyin_flow::FlowStore as _;
    let id = flow_id_param(&call)?;
    let stored = a.flows.get(&id, None).await.map_err(|e| store_error(&e))?;
    let held = a.held.get(id.as_str());
    let held_json = match &held {
        Some(h) => {
            let def = parse(h.definition.as_bytes())?.def;
            // With `bindings` the held revision is shown as `flow.approve_import` would store
            // it: renamed connections, the mapping in the summary and its hash.
            Some(match call.params.get("bindings") {
                Some(b) => {
                    refresh_media(&a, &def).await;
                    let bound = binding_issues(&a, &def, Some(b)).map_err(binding_error)?;
                    json!({
                        "state": "imported_inactive",
                        "revision": h.revision,
                        "flow": doc_json(&bound.def)?,
                        "summary": bound_summary_json(&bound),
                        "summary_hash": bound.summary().hash_hex(),
                    })
                }
                None => json!({
                    "state": "imported_inactive",
                    "revision": h.revision,
                    "flow": doc_json(&def)?,
                    "summary": summary_json(&def),
                    "summary_hash": CapabilitySummary::of(&def).hash_hex(),
                }),
            })
        }
        None => None,
    };
    if call.params.contains_key("bindings") && held_json.is_none() {
        return Err(if stored.is_none() {
            ApiError::not_found()
        } else {
            ApiError::param("bindings", "invalid", "no held revision")
        }
        .into());
    }
    let (approved, approval_hash) = a
        .flows
        .approval(&id)
        .map_err(|e| store_error(&e))?
        .unwrap_or((false, None));
    let Some(f) = stored else {
        // Only a held revision exists: it is shown (CA-24) and nothing else is claimed.
        return match held_json {
            Some(h) => Ok(Reply::new(json!({
                "flow": h["flow"], "revision": h["revision"], "enabled": false,
                "approved": false, "approval_hash": null,
                "state": "imported_inactive", "summary": h["summary"], "summary_hash": h["summary_hash"],
            }))
            .target(id.as_str())),
            None => Err(ApiError::not_found().into()),
        };
    };
    Ok(Reply::new(json!({
        "flow": doc_json(&f.def)?,
        "revision": f.def.revision,
        "enabled": f.enabled,
        "state": "active_revision",
        "approved": approved,
        // What was approved (the hash of the whole bound definition with the mapping the
        // person saw), or null. `summary_hash` below is the hash of the stored document's own
        // summary: informational, it can differ (the mapping is not part of a stored flow).
        "approval_hash": approval_hash,
        "summary": summary_json(&f.def),
        "summary_hash": CapabilitySummary::of(&f.def).hash_hex(),
        "held": held_json,
    }))
    .target(id.as_str()))
}

async fn validate(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let bytes = flow_input(&call, "flow").await?;
    match parse_flow_checked(&bytes) {
        Err(issues) => Ok(Reply::new(json!({
            "valid": false,
            "issues": issues.iter().take(100).map(issue_json).collect::<Vec<_>>(),
            "required_connections": [],
            "required_hosts": [],
        }))),
        Ok(p) => {
            refresh_media(&a, &p.def).await;
            let mut issues: Vec<Value> = p.warnings.iter().take(50).map(issue_json).collect();
            let host: Vec<_> = bind_issues(&a, &p.def);
            issues.extend(host.iter().take(50).map(issue_json));
            let mut unsupported = step_issues(&a, &p.def, true);
            unsupported.extend(trigger_issue(&a, &p.def));
            issues.extend(unsupported.iter().map(issue_value));
            let req = requirements(&p.def);
            Ok(Reply::new(json!({
                "valid": true,
                "bound": host.is_empty(),
                "runnable": unsupported.is_empty(),
                "issues": issues,
                "required_connections": req["connections"],
                // Flow files hold no host name: the hosts a connection reaches are the
                // host configuration's, so none is listed here.
                "required_hosts": [],
            })))
        }
    }
}

async fn export(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    use reyin_flow::FlowStore as _;
    let id = flow_id_param(&call)?;
    let f = a
        .flows
        .get(&id, None)
        .await
        .map_err(|e| store_error(&e))?
        .ok_or_else(ApiError::not_found)?;
    // The exporter runs the validator again and refuses rather than write a leak.
    let doc = canonical_bytes(&f.def);
    if parse_flow_checked(&doc).is_err() || doc.len() as u64 > FLOW_MAX_BYTES {
        return Err(ApiError::assigned(-32050, "the stored flow no longer validates").into());
    }
    Ok(
        Reply::new(json!({"flow": doc_json(&f.def)?, "requirements": requirements(&f.def)}))
            .target(id.as_str()),
    )
}

// ---- mutations -------------------------------------------------------------------------------

fn effect_error(e: ApiError) -> Failure {
    Failure::NoEffect(e)
}

/// Holds `def` (the unbound definition, canonical) as `imported_inactive`, replacing an earlier
/// held revision of the same flow. `summary_hash` is informational: approval computes the hash
/// again from the held document.
fn hold(a: &Automation, def: &FlowDef, summary_hash: &str) -> Result<(), Failure> {
    let canonical = String::from_utf8(canonical_bytes(def)).map_err(|_| Failure::Unknown)?;
    a.held
        .put(
            def.id.as_str(),
            Held {
                revision: def.revision,
                definition: canonical,
                summary_hash: summary_hash.to_owned(),
                held_at: crate::automation::now_secs(),
            },
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::StorageFull {
                effect_error(ApiError::limit(
                    "too many held imports; approve or delete some",
                ))
            } else {
                effect_error(ApiError::unavailable())
            }
        })
}

async fn put(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let bytes = flow_input(&call, "flow").await?;
    let expected = call.params.get("expected_revision").and_then(Value::as_u64);
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.put", key, async move {
        use reyin_flow::FlowStore as _;
        let a = a2;
        let parsed = parse(&bytes).map_err(effect_error)?;
        let def = parsed.def;
        // A put has no bindings: its connection names are the host's, so an `http_request`
        // step must name a connection that has an outbound host (a flow with other names comes
        // in through `flow.import`, which binds them).
        let unsupported = step_issues(&a, &def, true);
        if !unsupported.is_empty() {
            return Err(effect_error(not_supported(unsupported)));
        }
        refresh_media(&a, &def).await;
        let _w = a.flow_lock.write().await;
        let stored = a
            .flows
            .get(&def.id, None)
            .await
            .map_err(|e| effect_error(store_error(&e)))?;
        let bound_ok = bind_issues(&a, &def).is_empty() && step_issues(&a, &def, true).is_empty();
        // A continuation is the next revision of an approved flow whose content is the content
        // that was approved: it differs in the revision number and in `meta` and in nothing else
        // (review M1). Anything else is held, so the approved revision keeps running
        // (if it runs) until a person approves the new one.
        let approved = a
            .flows
            .is_approved(&def.id)
            .map_err(|e| effect_error(store_error(&e)))?
            == Some(true);
        let continuation = stored.as_ref().is_some_and(|s| {
            approved
                && expected == Some(u64::from(s.def.revision))
                && def.revision == s.def.revision.saturating_add(1)
                && reyin_flow::content_hash(&def) == reyin_flow::content_hash(&s.def)
                && adds_nothing(&s.def, &def)
        }) && bound_ok;
        if continuation {
            let was_enabled = stored.as_ref().is_some_and(|s| s.enabled);
            a.flows
                .put_revision(def.clone(), &actor())
                .await
                .map_err(|e| effect_error(store_error(&e)))?;
            let mut enabled = was_enabled;
            // The flow is enabled again only if the stored row is approved (the store copied
            // the marker for this content): the same check as `flow.set_enabled`.
            let still_approved = a
                .flows
                .is_approved(&def.id)
                .map_err(|e| effect_error(store_error(&e)))?
                == Some(true);
            if was_enabled {
                // The store leaves a new revision disabled; the lock above keeps the hand-off
                // from offering a delivery in the gap. A failed write is tried again, and
                // if it keeps failing the flow stays disabled (fail closed) and the answer
                // says so: the revision is stored and the person enables the flow again.
                enabled = false;
                for pause_ms in [0_u64, 100, 300] {
                    if !still_approved {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                    if a.flows.set_enabled(&def.id, true, &actor()).await.is_ok() {
                        enabled = true;
                        break;
                    }
                }
                if !enabled {
                    a.reenable_failed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(def.id.as_str().to_owned());
                    tracing::warn!(
                        "a flow stayed disabled: its new revision was stored but the flow could not be enabled again"
                    );
                }
            }
            let mut reply = json!({
                "flow_id": def.id.as_str(),
                "revision": def.revision,
                "state": "active_revision",
            });
            if was_enabled && !enabled {
                // Reported, never silent: the flow is disabled until `flow.set_enabled`.
                reply["enabled"] = json!(false);
                reply["reenable_failed"] = json!(true);
            }
            return Ok(reply);
        }
        // Outside content: held, never active, never replaces what runs.
        let summary = CapabilitySummary::of(&def);
        hold(&a, &def, &summary.hash_hex())?;
        Ok(json!({
            "flow_id": def.id.as_str(),
            "revision": def.revision,
            "state": "imported_inactive",
            "running_revision": running_revision(stored.as_ref()),
            "running_enabled": stored.as_ref().is_some_and(|s| s.enabled),
            "report": {
                "summary": summary_json(&def),
                "summary_hash": summary.hash_hex(),
                "issues": bind_issues(&a, &def).iter().take(50).map(issue_json).collect::<Vec<_>>(),
            },
        }))
    })
    .await
}

async fn import(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let bytes = flow_input(&call, "flow").await?;
    let bindings = call.params.get("bindings").cloned();
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.import", key, async move {
        use reyin_flow::FlowStore as _;
        let a = a2;
        let def = parse(&bytes).map_err(effect_error)?.def;
        let unsupported = step_issues(&a, &def, false);
        if !unsupported.is_empty() {
            return Err(effect_error(not_supported(unsupported)));
        }
        refresh_media(&a, &def).await;
        let bound = binding_issues(&a, &def, bindings.as_ref())
            .map_err(|issues| effect_error(binding_error(issues)))?;
        // The stored flow names the host's connections: each `http_request` step must name one
        // that has an outbound host.
        let unsupported = step_issues(&a, &bound.def, true);
        if !unsupported.is_empty() {
            return Err(effect_error(not_supported(unsupported)));
        }
        // Held, never stored: an import is outside content like a `flow.put` that is not a
        // continuation. Only `flow.approve_import` stores it. The held definition is the
        // unbound one (approval binds it again, with the mapping the person then gives); the
        // reply shows the bound summary, the one the approval will compare.
        let bound_def = &bound.def;
        let _w = a.flow_lock.write().await;
        let stored = a
            .flows
            .get(&bound_def.id, None)
            .await
            .map_err(|e| effect_error(store_error(&e)))?;
        if let Some(s) = &stored
            && bound_def.revision != s.def.revision.saturating_add(1)
        {
            return Err(effect_error(ApiError::assigned(
                -32011,
                "a flow with this id exists: the revision must be the next one, or use a new id",
            )));
        }
        let summary_hash = bound.summary().hash_hex();
        hold(&a, &def, &summary_hash)?;
        let mut reply = json!({
            "flow_id": def.id.as_str(),
            "revision": def.revision,
            "state": "imported_inactive",
            "enabled": false,
            "running_revision": running_revision(stored.as_ref()),
            "running_enabled": stored.as_ref().is_some_and(|s| s.enabled),
            "summary": bound_summary_json(&bound),
            "summary_hash": summary_hash,
        });
        add_renames(&mut reply, &bound.renames);
        Ok(reply)
    })
    .await
}

async fn approve_import(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    need_confirm(&call)?;
    let id = flow_id_param(&call)?;
    let revision = call
        .params
        .get("revision")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| ApiError::param("revision", "invalid", "not a revision"))?;
    let given = str_param(&call, "summary_hash").unwrap_or("").to_owned();
    let bindings = call.params.get("bindings").cloned();
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(
        &a.ledger,
        &a.effects,
        "flow.approve_import",
        key,
        async move {
            use reyin_flow::FlowStore as _;
            let a = a2;
            // The media answers are read before the lock is taken (a journal read per pair);
            // the bind below runs under the lock on the refreshed cache.
            if let Some(h) = a.held.get(id.as_str())
                && let Ok(p) = parse(h.definition.as_bytes())
            {
                refresh_media(&a, &p.def).await;
            }
            let _w = a.flow_lock.write().await;
            let held = a
                .held
                .get(id.as_str())
                .ok_or_else(|| effect_error(ApiError::not_found()))?;
            if held.revision != revision {
                return Err(effect_error(ApiError::assigned(
                    -32011,
                    "the held revision is not that revision",
                )));
            }
            // The hash is computed again from the stored document, never taken from the file.
            let def = parse(held.definition.as_bytes()).map_err(effect_error)?.def;
            let unsupported = step_issues(&a, &def, false);
            if !unsupported.is_empty() {
                return Err(effect_error(not_supported(unsupported)));
            }
            // The hash covers the flow as it will be stored and the names the person bound,
            // so it is taken after the rename and before the host is asked anything: a call
            // that does not know the hash learns nothing about the host's names or kinds.
            let bound = plan_bindings(&def, bindings.as_ref())
                .map_err(|issues| effect_error(binding_error(issues)))?;
            let current = bound.summary().hash_hex();
            if !constant_time_eq(given.as_bytes(), current.as_bytes()) {
                return Err(effect_error(ApiError::assigned(
                    -32011,
                    "summary_changed: the summary differs from the one that was shown",
                )));
            }
            let host = host_issues(&a, &bound);
            if !host.is_empty() {
                return Err(effect_error(binding_error(host)));
            }
            let unsupported = step_issues(&a, &bound.def, true);
            if !unsupported.is_empty() {
                return Err(effect_error(not_supported(unsupported)));
            }
            let (def, bound_renames) = (bound.def, bound.renames);
            // As in `flow.import`: a flow that exists takes the next revision only.
            if let Some(stored) = a
                .flows
                .get(&id, None)
                .await
                .map_err(|e| effect_error(store_error(&e)))?
                && def.revision != stored.def.revision.saturating_add(1)
            {
                return Err(effect_error(ApiError::assigned(
                    -32011,
                    "a flow with this id exists: the revision must be the next one",
                )));
            }
            // The revision and its approval marker (the hash the person saw) are written in
            // one transaction; the held entry is removed after. A crash between the two leaves
            // a stored revision and a held entry of the same number: a retry with the same key
            // gets the stored reply, a new key is refused by the next-revision rule above.
            a.flows
                .put_approved_revision(&def, &current, &actor())
                .map_err(|e| effect_error(store_error(&e)))?;
            a.held.remove(id.as_str()).map_err(|_| Failure::Unknown)?;
            let mut reply = json!({
                "flow_id": id.as_str(),
                "revision": def.revision,
                "state": "inactive",
                "enabled": false,
                "approved": true,
                "summary_hash": current,
            });
            add_renames(&mut reply, &bound_renames);
            Ok(reply)
        },
    )
    .await
}

/// The revision that runs while another is held: the stored one, if there is one.
fn running_revision(stored: Option<&reyin_flow::StoredFlow>) -> Value {
    stored.map_or(Value::Null, |s| json!(s.def.revision))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0_u8, |d, (x, y)| d | (x ^ y)) == 0
}

async fn set_enabled(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = flow_id_param(&call)?;
    let enabled = call
        .params
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.set_enabled", key, async move {
        use reyin_flow::FlowStore as _;
        let a = a2;
        // As in `approve_import`: ask the print engine before the lock, bind under it.
        if enabled && let Ok(Some(f)) = a.flows.get(&id, None).await {
            refresh_media(&a, &f.def).await;
        }
        let _w = a.flow_lock.write().await;
        let Some(f) = a
            .flows
            .get(&id, None)
            .await
            .map_err(|e| effect_error(store_error(&e)))?
        else {
            // A flow that exists only as a held import cannot be enabled: say what to do.
            return Err(effect_error(match a.held.get(id.as_str()) {
                Some(_) if enabled => ApiError::assigned(
                    -32011,
                    "approval_required: this revision is held until it is approved",
                ),
                _ => ApiError::not_found(),
            }));
        };
        if enabled {
            // Enabling needs an approved revision (CA-29): the marker is written only by
            // `flow.approve_import` (and copied to a continuation). A row without it (stored
            // before schema version 4, or by no approval) is never run.
            let approved = a
                .flows
                .is_approved(&id)
                .map_err(|e| effect_error(store_error(&e)))?;
            if approved != Some(true) {
                // A newer revision that waits for approval is the way on; otherwise the
                // stored one was never approved.
                return Err(effect_error(ApiError::assigned(
                    -32011,
                    if a.held.get(id.as_str()).is_some() {
                        "approval_required: a newer revision is held until it is approved"
                    } else {
                        "approval_required: this revision was never approved"
                    },
                )));
            }
            // Enabling asks the daemon again what it can run (S-M1): a step without an
            // executor or a trigger without a poller would fail late, after a label printed.
            let mut unsupported = step_issues(&a, &f.def, true);
            unsupported.extend(trigger_issue(&a, &f.def));
            if !unsupported.is_empty() {
                return Err(effect_error(not_supported(unsupported)));
            }
            // And it asks the host again: an alias it no longer has, or a printer that can no
            // longer print the template's media, keeps the flow off.
            let issues: Vec<Issue> = bind_issues(&a, &f.def)
                .iter()
                .map(|i| Issue {
                    path: i.pointer.chars().take(128).collect(),
                    code: i.code.as_str(),
                    message: i.code.message(),
                })
                .collect();
            if !issues.is_empty() {
                return Err(effect_error(binding_error(issues)));
            }
        }
        a.flows
            .set_enabled(&id, enabled, &actor())
            .await
            .map_err(|e| effect_error(store_error(&e)))?;
        if enabled {
            a.reenable_failed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(id.as_str());
        }
        Ok(json!({"flow_id": id.as_str(), "enabled": enabled, "revision": f.def.revision}))
    })
    .await
}

/// Removes the held revision of a flow and nothing else (CA-34).
///
/// The held entry is outside content that was never approved, so removing it only lowers what
/// the daemon holds; it needs no `confirm`. The handler never writes the flow store, the
/// enabled state, the approval marker, `reenable_failed` or a run. `revision` and `summary_hash` must equal the
/// held ones under the flow lock, so a stale call cannot discard a newer file. It is the lock
/// `flow.approve_import` takes, so an approval and a discard of the same entry run one after
/// the other and the second finds the first's result (`-32010`, or `-32011` when a newer
/// revision or other content was held meanwhile).
async fn discard_held(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = flow_id_param(&call)?;
    let revision = call
        .params
        .get("revision")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| ApiError::param("revision", "invalid", "not a revision"))?;
    let given = str_param(&call, "summary_hash").unwrap_or("").to_owned();
    let bindings = call.params.get("bindings").cloned();
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(
        &a.ledger,
        &a.effects,
        "flow.discard_held",
        key,
        async move {
            use reyin_flow::FlowStore as _;
            let a = a2;
            // As in `flow.approve_import`: the media answers are read before the lock is taken.
            if bindings.is_some()
                && let Some(h) = a.held.get(id.as_str())
                && let Ok(p) = parse(h.definition.as_bytes())
            {
                refresh_media(&a, &p.def).await;
            }
            let _w = a.flow_lock.write().await;
            let held = a
                .held
                .get(id.as_str())
                .ok_or_else(|| effect_error(ApiError::not_found()))?;
            // Both the revision and the summary hash the person reviewed must match: a held
            // draft replaced by different content under the same revision number is not the one
            // the person chose to discard.
            if held.revision != revision || !shows_hash(&a, &held, bindings.as_ref(), &given)? {
                return Err(effect_error(ApiError::assigned(
                    -32011,
                    "the held revision is not the one reviewed",
                )));
            }
            // The stored revision is read, never written, only to say which one keeps running. A
            // store that cannot be read does not stop the discard: the reply then leaves those two
            // members out rather than inventing them.
            let stored = a.flows.get(&id, None).await.ok().flatten();
            // As in `flow.delete`: a write error may or may not have changed the file, so the key
            // stays blocked (the outcome is unknown).
            a.held.remove(id.as_str()).map_err(|_| Failure::Unknown)?;
            let mut reply = json!({
                "flow_id": id.as_str(),
                "revision": revision,
                "discarded": true,
            });
            if let (Some(s), Some(o)) = (stored.as_ref(), reply.as_object_mut()) {
                o.insert("running_revision".into(), json!(s.def.revision));
                o.insert("running_enabled".into(), json!(s.enabled));
            }
            Ok(reply)
        },
    )
    .await
}

/// Whether `given` is the summary hash `flow.get` shows for this held entry now: the hash of
/// the held document's own summary, or, when `bindings` are given, the hash of the bound
/// definition (what a review with those bindings showed). Any other content under the same
/// revision number has another hash, so a review of replaced content cannot discard it.
/// Bindings that no longer apply are answered as `flow.get` answers them (`-32050`, `-32054`);
/// a held document that no longer parses is an internal error, never "not the one reviewed".
/// The media cache is refreshed by the caller before the lock is taken, as in
/// `flow.approve_import`.
fn shows_hash(
    a: &Automation,
    held: &Held,
    bindings: Option<&Value>,
    given: &str,
) -> Result<bool, Failure> {
    let def = parse(held.definition.as_bytes())
        .map_err(|_| effect_error(ApiError::internal()))?
        .def;
    if CapabilitySummary::of(&def).hash_hex() == given {
        return Ok(true);
    }
    let Some(b) = bindings else {
        return Ok(false);
    };
    let bound = binding_issues(a, &def, Some(b)).map_err(|e| effect_error(binding_error(e)))?;
    Ok(bound.summary().hash_hex() == given)
}

async fn delete(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = flow_id_param(&call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.delete", key, async move {
        use reyin_flow::FlowStore as _;
        let a = a2;
        let _w = a.flow_lock.write().await;
        let held = a.held.get(id.as_str()).is_some();
        match a.flows.delete(&id, &actor()).await {
            Ok(()) => {}
            Err(StoreError::NotFound) if held => {}
            Err(e) => return Err(effect_error(store_error(&e))),
        }
        a.held.remove(id.as_str()).map_err(|_| Failure::Unknown)?;
        a.reenable_failed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id.as_str());
        Ok(json!({"flow_id": id.as_str(), "deleted": true}))
    })
    .await
}

// ---- runs ------------------------------------------------------------------------------------

async fn run(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = flow_id_param(&call)?;
    let mode = match str_param(&call, "mode") {
        None | Some("live") => RunMode::Live,
        Some("dry") => RunMode::Dry,
        Some(_) => {
            return Err(ApiError::param("mode", "invalid", "mode is live or dry").into());
        }
    };
    let inputs = call
        .params
        .get("trigger")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if serde_json::to_vec(&inputs).map_or(true, |b| b.len() > TRIGGER_MAX_BYTES) {
        return Err(ApiError::limit("the trigger payload is over 16 KiB").into());
    }
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.run", key, async move {
        use reyin_flow::FlowStore as _;
        // `flow.run` on a disabled flow is refused, a dry run included (F5 section 6).
        match a2.flows.get(&id, None).await {
            Ok(Some(f)) if !f.enabled => {
                return Err(effect_error(flow_error(&FlowError::Disabled)));
            }
            Ok(Some(_)) => {}
            Ok(None) => return Err(effect_error(ApiError::not_found())),
            Err(e) => return Err(effect_error(store_error(&e))),
        }
        let h = a2
            .engine
            .run_manual(&id, inputs, mode, actor())
            .await
            .map_err(|e| effect_error(flow_error(&e)))?;
        Ok(json!({"run_id": h.id().as_str(), "state": "queued", "seq": 0}))
    })
    .await
}

fn seq_of(info: &reyin_flow::RunInfo) -> i64 {
    info.state_at.as_millis()
}

async fn batch_views(a: &Automation, info: &reyin_flow::RunInfo) -> Vec<Value> {
    let mut out = Vec::new();
    for b in &info.batches {
        let state = match (&a.batches, b.batch.parse::<reyin_batch::BatchId>()) {
            (Some(svc), Ok(id)) => match svc.record(&id).await {
                // A paused or canceling batch is shown as such, never as `running`: the print port's
                // status folds them, so this is where the owner sees a pause.
                Ok((rec, _)) => rec.state.as_str().to_owned(),
                Err(_) => "unknown".to_owned(),
            },
            _ => "unknown".to_owned(),
        };
        let wire = b
            .batch
            .parse::<reyin_batch::BatchId>()
            .map_or_else(|_| String::new(), |id| crate::batch_methods::wire_id(&id));
        out.push(json!({"batch_id": wire, "state": state}));
    }
    out
}

async fn run_status(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    use reyin_flow::RunStore as _;
    let id = run_id_param(&call)?;
    let info = a
        .runs
        .get_run(&id)
        .await
        .map_err(|e| store_error(&e))?
        .ok_or_else(ApiError::not_found)?;
    let seq = seq_of(&info);
    if call.params.get("since_seq").and_then(Value::as_i64) == Some(seq) {
        return Ok(Reply::new(json!({"changed": false, "seq": seq})));
    }
    let steps: Vec<Value> = info
        .steps
        .iter()
        .map(|s| {
            json!({
                "step": s.id.as_str(),
                "state": snake(&format!("{:?}", s.state)),
                "attempts": s.attempts.len(),
                "error_code": s.attempts.iter().rev().find_map(|x| x.error_code)
                    .map(|c| snake(&format!("{c:?}"))),
            })
        })
        .collect();
    let mut reply = json!({
        "state": snake(&format!("{:?}", info.state)),
        "steps": steps,
        "batches": batch_views(&a, &info).await,
        "seq": seq,
    });
    // A fixed sentence per failure code, never a value (`FailureCode::message`).
    if let Some(f) = &info.failure {
        reply["failure"] =
            json!({"code": snake(&format!("{:?}", f.code)), "message": f.code.message()});
    }
    // What a confirmation would release: only identifiers and a count, read from the
    // engine's memory; absent unless the run waits and the engine holds it.
    if info.state == reyin_flow::RunState::AwaitingConfirmation
        && let Some(w) = a.engine.awaiting(&id)
    {
        reply["awaiting"] = json!({
            "hold": match w.hold {
                reyin_flow::AwaitHold::Cap => "cap",
                reyin_flow::AwaitHold::Paused => "paused",
                reyin_flow::AwaitHold::Quarantined => "quarantined",
            },
            "step": w.step.as_ref().map(reyin_flow::StepId::as_str),
            "labels": w.labels,
        });
    }
    Ok(Reply::new(reply).target(id.as_str()))
}

async fn state_after(a: &Automation, id: &RunId) -> Value {
    use reyin_flow::RunStore as _;
    match a.runs.get_run(id).await {
        Ok(Some(i)) => json!({
            "run_id": id.as_str(),
            "state": snake(&format!("{:?}", i.state)),
            "seq": seq_of(&i),
        }),
        _ => json!({"run_id": id.as_str(), "state": "unknown", "seq": 0}),
    }
}

async fn confirm_run(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    need_confirm(&call)?;
    let id = run_id_param(&call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.confirm_run", key, async move {
        a2.engine
            .confirm_run(&id, actor())
            .await
            .map_err(|e| effect_error(flow_error(&e)))?;
        Ok(state_after(&a2, &id).await)
    })
    .await
}

/// Cancels a run the engine holds, or abandons an `Interrupted` run nobody can resume (the
/// way a person ends a run that needs a decision).
async fn cancel_run(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = run_id_param(&call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.cancel_run", key, async move {
        match a2.engine.cancel(&id, actor()).await {
            Ok(()) => {}
            Err(FlowError::UnknownRun) => {
                // Not held by the engine: an `Interrupted` run nobody can resume. The engine
                // ends it under the same hold as `resolve_run`, so a decision and an abandon
                // never act on one run at once.
                a2.engine
                    .abandon_run(&id, actor())
                    .await
                    .map_err(|e| match e {
                        FlowError::NotInterrupted => effect_error(ApiError::assigned(
                            -32011,
                            "the run is not running and not waiting for a decision",
                        )),
                        FlowError::Store(_) => Failure::Unknown,
                        e => effect_error(flow_error(&e)),
                    })?;
            }
            Err(e) => return Err(effect_error(flow_error(&e))),
        }
        let mut out = state_after(&a2, &id).await;
        if let Some(o) = out.as_object_mut() {
            // Ending a run does not touch the batches it made: a batch that is pending or
            // running still needs a decision (`batch.release`, `batch.cancel`).
            o.insert("batches_untouched".into(), Value::Bool(true));
        }
        Ok(out)
    })
    .await
}

/// How a failed decision is told to the ledger. Only the checks that run before any write leave
/// the key free; a store error may come after the audit row or the skipped step row, so the
/// key stays blocked and a repeat with it answers "outcome unknown" (a second call with the same
/// key must never skip the next step as well).
fn resolve_failure(e: &FlowError) -> Failure {
    match e {
        FlowError::Store(_) => Failure::Unknown,
        _ => effect_error(flow_error(e)),
    }
}

/// A person's decision for an `Interrupted` run: `retry` (same keys) or `skip` the step.
/// Needs `confirm: true` (the interactive client sets it): a retry of a step whose outcome is
/// unknown may do the step twice unless the step carries its own key.
async fn resolve_run(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = run_id_param(&call)?;
    let decision = match str_param(&call, "action") {
        Some("retry") => reyin_flow::engine::Decision::Retry,
        Some("skip") => reyin_flow::engine::Decision::Skip,
        _ => {
            return Err(ApiError::param("action", "invalid", "action is retry or skip").into());
        }
    };
    need_confirm(&call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "flow.resolve_run", key, async move {
        a2.engine
            .resolve_run(&id, decision, actor())
            .await
            .map_err(|e| resolve_failure(&e))?;
        let mut out = state_after(&a2, &id).await;
        if decision == reyin_flow::engine::Decision::Skip
            && let Some(o) = out.as_object_mut()
        {
            // A skipped print step may already have made its batch: it is not touched.
            o.insert("batches_untouched".into(), Value::Bool(true));
        }
        Ok(out)
    })
    .await
}

async fn history(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let id = flow_id_param(&call)?;
    let (start, limit) = page_of(&call)?;
    let states: Vec<String> = call
        .params
        .get("states")
        .and_then(Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    // The newest 200 runs of the flow **in the states asked for**: a state
    // filter is applied by the store before the cut, one read per state, so an old run that waits
    // for a person is found behind any number of newer runs of other states.
    let runs = if states.is_empty() {
        let mut filter = RunFilter::new().flow(id.clone());
        filter.limit = 200;
        a.engine
            .history(&filter)
            .await
            .map_err(|e| flow_error(&e))?
    } else {
        let mut all = Vec::new();
        // Every state the engine knows (`RunState::ALL`), so a new state is found by a state filter.
        for state in reyin_flow::RunState::ALL {
            if !states.contains(&snake(&format!("{state:?}"))) {
                continue;
            }
            let mut filter = RunFilter::new().flow(id.clone()).state(state);
            filter.limit = 200;
            all.extend(
                a.engine
                    .history(&filter)
                    .await
                    .map_err(|e| flow_error(&e))?,
            );
        }
        // Newest first, as the store lists them; at most 200 in all.
        all.sort_by(|x, y| (y.created_at, &y.id).cmp(&(x.created_at, &x.id)));
        all.truncate(200);
        all
    };
    let rows: Vec<Value> = runs
        .iter()
        .map(|r| {
            json!({
                "run_id": r.id.as_str(),
                "state": snake(&format!("{:?}", r.state)),
                "trigger_kind": if matches!(r.actor, Actor::System) { "event" } else { "manual" },
                // A dry run is told from a live one (nothing printed or sent).
                // `RunMode` is non-exhaustive: a mode this daemon does not name is "unknown", never
                // "live" (a client treats it as not reported).
                "mode": match r.mode {
                    reyin_flow::RunMode::Dry => "dry",
                    reyin_flow::RunMode::Live => "live",
                    _ => "unknown",
                },
                "started_at": r.started_at.map(|t| t.as_millis() / 1000),
                "ended_at": r.ended_at.map(|t| t.as_millis() / 1000),
                "error_code": r.failure.as_ref().map(|f| snake(&format!("{:?}", f.code))),
                "excerpt": r.payload_excerpt,
            })
        })
        .collect();
    let (runs, next) = paged(rows, start, limit);
    Ok(Reply::new(json!({"runs": runs, "next_cursor": next})).target(id.as_str()))
}

// ---- the kill switch and the connections -----------------------------------------------------

async fn pause(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(&a.ledger, &a.effects, "automation.pause", key, async move {
        a2.pause(actor()).await.map_err(|_| Failure::Unknown)?;
        Ok(json!({"paused": true}))
    })
    .await
}

/// `automation.status`: whether the kill switch is on and which of the host's own
/// connections are quarantined (a read: nothing is changed or audited).
async fn automation_status(a: Arc<Automation>, _call: Call) -> Result<Reply, HandlerError> {
    let quarantined: Vec<String> = a
        .engine
        .quarantined()
        .into_iter()
        .filter(|n| a.host.connection(n).is_some())
        .collect();
    Ok(Reply::new(
        json!({"paused": a.engine.is_paused(), "quarantined": quarantined}),
    ))
}

fn need_confirm(call: &Call) -> Result<(), ApiError> {
    if call.params.get("confirm").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(ApiError::param(
            "confirm",
            "confirmation_required",
            "the interactive client sets confirm to true",
        ))
    }
}

async fn resume(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    need_confirm(&call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(
        &a.ledger,
        &a.effects,
        "automation.resume",
        key,
        async move {
            a2.resume(actor()).await.map_err(|e| match e {
                FlowError::Forbidden => effect_error(flow_error(&e)),
                _ => Failure::Unknown,
            })?;
            Ok(json!({"paused": false}))
        },
    )
    .await
}

fn connection_param(a: &Automation, call: &Call) -> Result<String, ApiError> {
    let name = str_param(call, "connection").unwrap_or("");
    a.host
        .connection(name)
        .map(|_| name.to_owned())
        .ok_or_else(ApiError::not_found)
}

async fn flow_counts(
    a: &Automation,
) -> Result<std::collections::BTreeMap<String, Vec<String>>, ApiError> {
    let mut by: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
    for f in all_flows(a).await? {
        let s = CapabilitySummary::of(&f.def);
        if let Some(c) = s.trigger.connection {
            by.entry(c).or_default().push(f.def.id.as_str().to_owned());
        }
    }
    Ok(by)
}

async fn conn_list(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let (start, limit) = page_of(&call)?;
    let by = flow_counts(&a).await?;
    let mut rows = Vec::new();
    for name in a.host.connection_names() {
        let info = a
            .host
            .connection(&name)
            .map(|c| c.preset.clone())
            .unwrap_or_default();
        rows.push(json!({
            "connection": name,
            "preset": info,
            "secret_present": a.secret_present(&name).await,
            "flows": by.get(&name).map_or(0, Vec::len),
        }));
    }
    let (connections, next) = paged(rows, start, limit);
    Ok(Reply::new(
        json!({"connections": connections, "next_cursor": next}),
    ))
}

async fn conn_get(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let name = connection_param(&a, &call)?;
    let by = flow_counts(&a).await?;
    let preset = a
        .host
        .connection(&name)
        .map(|c| c.preset.clone())
        .unwrap_or_default();
    Ok(Reply::new(json!({
        "connection": name,
        "preset": preset,
        "route": "POST /hooks/{connection}",
        "topics": by.get(&name).cloned().unwrap_or_default(),
        "secret_present": {crate::automation::secret_name(&name): a.secret_present(&name).await},
        "egress_hosts": [],
        "quarantined": a.engine.quarantined().contains(&name),
    }))
    .target(name))
}

async fn conn_quarantine(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    let name = connection_param(&a, &call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(
        &a.ledger,
        &a.effects,
        "connection.quarantine",
        key,
        async move {
            a2.quarantine(&name, actor())
                .await
                .map_err(|_| Failure::Unknown)?;
            Ok(json!({"connection": name, "quarantined": true}))
        },
    )
    .await
}

async fn conn_release(a: Arc<Automation>, call: Call) -> Result<Reply, HandlerError> {
    need_confirm(&call)?;
    let name = connection_param(&a, &call)?;
    let key = call.ctx.idem_key();
    let a2 = Arc::clone(&a);
    run_once(
        &a.ledger,
        &a.effects,
        "connection.release",
        key,
        async move {
            a2.release(&name, actor()).await.map_err(|e| match e {
                FlowError::Forbidden => effect_error(flow_error(&e)),
                _ => Failure::Unknown,
            })?;
            Ok(json!({"connection": name, "quarantined": false}))
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::resolve_failure;
    use crate::effects::Failure;
    use reyin_flow::{FlowError, StoreError};

    /// Mutant: answer every failure as "no effect" (the key would be free after a store error
    /// that came after the first write).
    #[test]
    fn a_store_error_keeps_the_key_blocked_and_a_check_frees_it() {
        assert!(matches!(
            resolve_failure(&FlowError::Store(StoreError::Unavailable)),
            Failure::Unknown
        ));
        for e in [
            FlowError::NotInterrupted,
            FlowError::NotResumable,
            FlowError::Paused,
            FlowError::Quarantined,
            FlowError::UnknownRun,
            FlowError::Forbidden,
        ] {
            assert!(matches!(resolve_failure(&e), Failure::NoEffect(_)), "{e:?}");
        }
    }
}
