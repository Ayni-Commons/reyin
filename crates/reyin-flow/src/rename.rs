// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Binding a flow's connection alias to a host connection of another name (D2).
//!
//! A flow file names connections by alias. At import a person may bind an alias to a host
//! connection whose name is different text. The stored flow is then **rewritten** so that
//! it uses the host names everywhere: one name for one connection, no side table, so the
//! engine, the summary and the host checks all see the same identity.
//!
//! Only connection aliases are renamed. Printer and template aliases are never touched
//! (their binding stays the same text), so a rewrite can never change which template a step
//! prints or which printer it prints on.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::ids::Alias;
use crate::model::{ActionKind, ConnectionRef, FlowDef, Requires, TriggerSpec};

/// Why a set of renames was refused. Never carries a name: errors are built from constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RenameError {
    /// The new name is not a valid connection name (`[a-z0-9][a-z0-9-]{0,39}`, not `local`).
    InvalidTarget,
    /// The flow has no connection with the alias that is to be renamed.
    UnknownAlias,
    /// A new name equals another connection alias of the flow, or two aliases would take
    /// the same new name.
    Collision,
}

/// Rewrites the connection aliases of `def` by `map` (alias to host name; entries whose two
/// sides are the same text are ignored) and returns the rewritten definition together with
/// the renames that took effect, sorted by alias.
///
/// The rewrite is applied once to every occurrence of an alias that is a key of `map`: in
/// `requires.connections`, in the trigger of a webhook or poll flow, and in the `connection`
/// parameter of `http_request` and `notify` steps (`local` is not a connection). Printer and
/// template aliases, step ids and every other member are left exactly as they are.
///
/// # Errors
///
/// [`RenameError::UnknownAlias`] for a key the flow does not declare,
/// [`RenameError::InvalidTarget`] for a new name that is not an alias, and
/// [`RenameError::Collision`] when a new name is the name of another alias of the flow or two
/// aliases are bound to one name (a swap is refused too: the stored text must not mean
/// something else than the file said).
pub fn rename_connections(
    def: &FlowDef,
    map: &BTreeMap<String, String>,
) -> Result<(FlowDef, Vec<(String, String)>), RenameError> {
    let declared: BTreeSet<&str> = def
        .requires
        .iter()
        .flat_map(|r| r.connections.iter().flatten())
        .map(|c| c.alias.as_str())
        .collect();
    let mut effective: BTreeMap<&str, Alias> = BTreeMap::new();
    for (from, to) in map {
        if from == to {
            continue;
        }
        if !declared.contains(from.as_str()) {
            return Err(RenameError::UnknownAlias);
        }
        effective.insert(from, Alias::parse(to).ok_or(RenameError::InvalidTarget)?);
    }
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    for to in effective.values() {
        if declared.contains(to.as_str()) || !taken.insert(to.as_str()) {
            return Err(RenameError::Collision);
        }
    }
    let swap = |a: &Alias| -> Alias {
        effective
            .get(a.as_str())
            .cloned()
            .unwrap_or_else(|| a.clone())
    };
    let mut out = def.clone();
    if let Some(Requires {
        connections: Some(cs),
        ..
    }) = &mut out.requires
    {
        for c in cs.iter_mut() {
            *c = ConnectionRef {
                alias: swap(&c.alias),
                kind: c.kind.clone(),
            };
        }
    }
    match &mut out.trigger {
        TriggerSpec::Webhook { connection, .. } | TriggerSpec::Poll { connection, .. } => {
            *connection = swap(connection);
        }
        TriggerSpec::Manual { .. } | TriggerSpec::Schedule { .. } => {}
    }
    for step in &mut out.steps {
        if !matches!(
            step.action.kind,
            ActionKind::HttpRequest | ActionKind::Notify
        ) {
            continue;
        }
        if let Value::Object(params) = &mut step.action.params
            && let Some(Value::String(name)) = params.get_mut("connection")
            && let Some(to) = effective.get(name.as_str())
        {
            *name = to.as_str().to_owned();
        }
    }
    let renames = effective
        .iter()
        .map(|(from, to)| ((*from).to_owned(), to.as_str().to_owned()))
        .collect();
    Ok((out, renames))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::parse_flow;
    use serde_json::json;

    const EXAMPLE: &str = include_str!("../flows/examples/shopify-paid-label.reyinflow.json");

    fn parsed(v: &Value) -> FlowDef {
        match parse_flow(v.to_string().as_bytes()) {
            Ok(d) => d,
            Err(e) => panic!("{e:?}"),
        }
    }

    fn def() -> FlowDef {
        parsed(&serde_json::from_str(EXAMPLE).unwrap())
    }

    /// The example plus a second connection used by a notify step.
    fn two() -> FlowDef {
        let mut v: Value = serde_json::from_str(EXAMPLE).unwrap();
        v["requires"]["connections"]
            .as_array_mut()
            .unwrap()
            .push(json!({"alias": "chat", "kind": "notify-webhook"}));
        v["steps"].as_array_mut().unwrap().push(json!({
            "id": "tell", "kind": "notify",
            "params": {"connection": "chat", "message": "done"}
        }));
        parsed(&v)
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn rewrites_requires_and_trigger_and_leaves_printer_and_template() {
        let d = def();
        let (n, r) = rename_connections(&d, &map(&[("shop", "shop-two")])).unwrap();
        assert_eq!(r, vec![("shop".to_owned(), "shop-two".to_owned())]);
        let c = &n.requires.as_ref().unwrap().connections.as_ref().unwrap()[0];
        assert_eq!(c.alias.as_str(), "shop-two");
        assert_eq!(c.kind.as_str(), "shopify");
        assert!(
            matches!(&n.trigger, TriggerSpec::Webhook { connection, .. } if connection.as_str() == "shop-two")
        );
        assert_eq!(n.steps, d.steps);
        let (nr, dr) = (n.requires.as_ref().unwrap(), d.requires.as_ref().unwrap());
        assert_eq!(nr.printers, dr.printers);
        assert_eq!(nr.templates, dr.templates);
        // The result is still a valid flow.
        assert!(parse_flow(&crate::canonical_bytes(&n)).is_ok());
    }

    #[test]
    fn rewrites_the_connection_of_a_step() {
        let (n, _) = rename_connections(&two(), &map(&[("chat", "ops-chat")])).unwrap();
        assert_eq!(n.steps[1].action.params["connection"], "ops-chat");
        assert_eq!(n.steps[0], two().steps[0]);
        assert!(parse_flow(&crate::canonical_bytes(&n)).is_ok());
    }

    #[test]
    fn same_text_is_not_a_rename() {
        let d = def();
        let (n, r) = rename_connections(&d, &map(&[("shop", "shop")])).unwrap();
        assert!(r.is_empty());
        assert_eq!(n, d);
    }

    #[test]
    fn refuses_unknown_invalid_and_colliding_names() {
        let d = def();
        assert_eq!(
            rename_connections(&d, &map(&[("nope", "x")])).unwrap_err(),
            RenameError::UnknownAlias
        );
        for bad in ["Shop", "local", "", "a b", &"a".repeat(41)] {
            assert_eq!(
                rename_connections(&d, &map(&[("shop", bad)])).unwrap_err(),
                RenameError::InvalidTarget,
                "{bad}"
            );
        }
        let t = two();
        // The name of another alias of the flow, two aliases to one name, and a swap.
        for pairs in [
            &[("shop", "chat")][..],
            &[("shop", "x"), ("chat", "x")][..],
            &[("shop", "chat"), ("chat", "shop")][..],
        ] {
            assert_eq!(
                rename_connections(&t, &map(pairs)).unwrap_err(),
                RenameError::Collision,
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn the_summary_hash_covers_the_mapping() {
        use crate::CapabilitySummary;
        let (n, r) = rename_connections(&def(), &map(&[("shop", "shop-two")])).unwrap();
        let with = CapabilitySummary::with_renames(&n, &r);
        let without = CapabilitySummary::of(&n);
        assert_ne!(with.hash(), without.hash());
        assert_eq!(with.renamed_connections.len(), 1);
        // Another alias bound to the same host name is another mapping.
        let other = CapabilitySummary::with_renames(&n, &[("store".into(), "shop-two".into())]);
        assert_ne!(with.hash(), other.hash());
        // No renames: the summary and its hash are those of a plain import.
        assert_eq!(without.hash(), CapabilitySummary::of(&n).hash());
        assert!(!serde_json::to_string(&without).unwrap().contains("renamed"));
    }
}
