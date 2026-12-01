//! The capability summary of a flow (what an import review shows).
//!
//! It is computed from the parsed definition only: triggers, printers, templates,
//! destinations, the payload fields that leave the machine, the copies each print step asks
//! for and the text of every `notify`. The `meta` block, the flow and step names and the
//! description are not shown, so a file cannot describe itself. The same definition always
//! gives the same summary and hash. The **hash covers the whole canonical definition** (the
//! one that is stored: after the host names replaced the aliases) as well as the summary, so
//! any change of any step, literal, name or limit changes it (`meta` is not part of the canonical form: it is neither stored nor run). Approval is tied
//! to this hash: the person approves exactly the document that will run.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::canonical::{definition_hash, hex, write_value};
use crate::host::egress;
use crate::model::{ActionKind, FlowDef, TriggerSpec};
use crate::trace::Origin;

/// The notice an import summary and the first-run guide carry for a flow that prints: a
/// documented residual risk, not a mitigation (FL-71). The marker is the one the batch
/// guide uses, so one search finds every place the notice appears.
pub const QR_CONTENT_NOTICE: &str = "QR-CONTENT-BUYER-CHOSEN: the content of QR codes and barcodes is chosen by whoever supplied the data; Reyin prints it as given and never follows a link.";

/// What starts the flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TriggerSummary {
    /// `manual`, `webhook`, `poll` or `schedule`.
    pub kind: String,
    /// Connection alias that feeds the flow, if any.
    pub connection: Option<String>,
    /// Topic or resource, if any.
    pub topic: Option<String>,
    /// Interval in seconds, if any.
    pub every_secs: Option<u32>,
    /// Reconcile interval in seconds, if any.
    pub reconcile_secs: Option<u32>,
}

/// A connection the flow sends to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DestinationSummary {
    /// Alias.
    pub alias: String,
    /// Kind declared in `requires`.
    pub kind: Option<String>,
    /// What the flow does there: `METHOD path` or `notify`.
    pub requests: Vec<String>,
}

/// A payload field that leaves the machine, traced to its source: a field copied
/// through a variable or a step output is listed under its original path; a response
/// forwarded from another connection is `response:<alias>`; a value that cannot be
/// traced is `untraceable`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[non_exhaustive]
pub struct OutboundField {
    /// Destination alias.
    pub destination: String,
    /// The path read, such as `trigger.payload.name`.
    pub path: String,
}

/// One print step and the copies it asks for (a `run_batch` step prints one row per record,
/// so its count of labels is not known here).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PrintStepSummary {
    /// Step id.
    pub step: String,
    /// `print_label` or `run_batch`.
    pub kind: String,
    /// Copies of each label: `copies` of a `print_label` (1 when not written), 1 for a batch.
    pub copies: u32,
}

/// The fixed text a `notify` step shows or sends, before the `{{ }}` parts are filled in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct NotifySummary {
    /// Step id.
    pub step: String,
    /// The connection it goes to (`local` for the screen).
    pub connection: String,
    /// The message text as written (at most `MAX_NOTIFY_CHARS` bytes; the validator refuses
    /// control characters, so it is safe to print after quoting).
    pub message: String,
}

/// A connection alias of the file that the importer bound to a host connection of another
/// name. The stored flow already uses the host name; this record is what the person is shown
/// and what the summary hash covers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[non_exhaustive]
pub struct RenamedConnection {
    /// The alias the file used.
    pub alias: String,
    /// The host connection it is bound to; the name the stored flow uses.
    pub host: String,
}

/// The plain capability summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CapabilitySummary {
    /// What starts the flow.
    pub trigger: TriggerSummary,
    /// Printer aliases the steps use.
    pub printers: Vec<String>,
    /// Template aliases the steps use.
    pub templates: Vec<String>,
    /// Destinations the flow sends to.
    pub destinations: Vec<DestinationSummary>,
    /// Fields that leave the machine.
    pub outbound_fields: Vec<OutboundField>,
    /// Number of steps per kind.
    pub step_kinds: BTreeMap<String, u32>,
    /// Whether any step prints.
    pub prints: bool,
    /// The flow's own lower cap per run, if any.
    pub max_prints_per_run: Option<u32>,
    /// Copies asked for by each print step, in step order (left out when no step prints).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub print_steps: Vec<PrintStepSummary>,
    /// Sum of `copies` over the print steps, saturating; with `run_batch` rows it is a
    /// multiplier, not a total.
    pub copies_total: u32,
    /// The text of every `notify` step (left out when there is none).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notifications: Vec<NotifySummary>,
    /// Connection aliases bound to a host connection of another name at import (empty, and
    /// left out of the summary and its hash, when every alias is bound to its own text).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub renamed_connections: Vec<RenamedConnection>,
    #[serde(skip)]
    hash: [u8; 32],
}

impl CapabilitySummary {
    /// Computes the summary of a definition.
    #[must_use]
    pub fn of(def: &FlowDef) -> Self {
        Self::with_renames(def, &[])
    }

    /// The summary of `def`, which already uses host names, together with the
    /// `(alias, host name)` pairs the importer renamed. The pairs are part of the hash, so
    /// approval is bound to the mapping the person saw.
    #[must_use]
    pub fn with_renames(def: &FlowDef, renames: &[(String, String)]) -> Self {
        let trigger = match &def.trigger {
            TriggerSpec::Manual { .. } => summary_trigger("manual", None, None, None, None),
            TriggerSpec::Webhook {
                connection,
                topic,
                reconcile_secs,
                ..
            } => summary_trigger(
                "webhook",
                Some(connection.as_str()),
                Some(topic),
                None,
                *reconcile_secs,
            ),
            TriggerSpec::Poll {
                connection,
                resource,
                every_secs,
                ..
            } => summary_trigger(
                "poll",
                Some(connection.as_str()),
                Some(resource),
                Some(*every_secs),
                None,
            ),
            TriggerSpec::Schedule { every_secs } => {
                summary_trigger("schedule", None, None, Some(*every_secs), None)
            }
        };
        let mut printers = BTreeSet::new();
        let mut templates = BTreeSet::new();
        let mut dests: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut fields = BTreeSet::new();
        let mut kinds: BTreeMap<String, u32> = BTreeMap::new();
        let mut prints = false;
        let mut print_steps = Vec::new();
        let mut notifications = Vec::new();
        for st in &def.steps {
            let p = &st.action.params;
            let text = |k: &str| p.get(k).and_then(serde_json::Value::as_str);
            *kinds.entry(st.action.kind.as_str().to_owned()).or_default() += 1;
            match st.action.kind {
                ActionKind::PrintLabel | ActionKind::RunBatch => {
                    prints = true;
                    let copies = p
                        .get("copies")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(1);
                    print_steps.push(PrintStepSummary {
                        step: st.id.as_str().to_owned(),
                        kind: st.action.kind.as_str().to_owned(),
                        copies,
                    });
                    printers.extend(text("printer").map(str::to_owned));
                    templates.extend(text("template").map(str::to_owned));
                }
                ActionKind::HttpRequest => {
                    if let Some(c) = text("connection") {
                        dests.entry(c.to_owned()).or_default().insert(format!(
                            "{} {}",
                            text("method").unwrap_or(""),
                            text("path").unwrap_or("")
                        ));
                    }
                }
                ActionKind::Notify => {
                    notifications.push(NotifySummary {
                        step: st.id.as_str().to_owned(),
                        connection: text("connection").unwrap_or("").to_owned(),
                        message: text("message").unwrap_or("").to_owned(),
                    });
                    if let Some(c) = text("connection").filter(|c| *c != "local") {
                        dests
                            .entry(c.to_owned())
                            .or_default()
                            .insert("notify".to_owned());
                    }
                }
                ActionKind::SetVariable => {}
            }
        }
        for e in egress(def) {
            let path = match e.origin {
                Origin::Payload(p) => p,
                Origin::Response(a) => format!("response:{a}"),
                Origin::Untraceable => "untraceable".to_owned(),
                Origin::Literal => continue,
            };
            fields.insert(OutboundField {
                destination: e.dest,
                path,
            });
        }
        let kind_of = |alias: &str| {
            def.requires
                .iter()
                .flat_map(|r| r.connections.iter().flatten())
                .find(|c| c.alias.as_str() == alias)
                .map(|c| c.kind.as_str().to_owned())
        };
        let mut s = Self {
            trigger,
            printers: printers.into_iter().collect(),
            templates: templates.into_iter().collect(),
            destinations: dests
                .into_iter()
                .map(|(alias, reqs)| DestinationSummary {
                    kind: kind_of(&alias),
                    alias,
                    requests: reqs.into_iter().collect(),
                })
                .collect(),
            outbound_fields: fields.into_iter().collect(),
            step_kinds: kinds,
            prints,
            max_prints_per_run: def.limits.as_ref().and_then(|l| l.max_prints_per_run),
            copies_total: print_steps
                .iter()
                .fold(0_u32, |n, p| n.saturating_add(p.copies)),
            print_steps,
            notifications,
            renamed_connections: {
                let mut r: Vec<_> = renames
                    .iter()
                    .map(|(alias, host)| RenamedConnection {
                        alias: alias.clone(),
                        host: host.clone(),
                    })
                    .collect();
                r.sort();
                r
            },
            hash: [0; 32],
        };
        s.hash = s.compute_hash(&definition_hash(def));
        s
    }

    /// The summary in canonical form, a separator and the hash of the whole canonical
    /// definition: a change that the summary does not show still changes the result.
    fn compute_hash(&self, definition: &[u8; 32]) -> [u8; 32] {
        let mut bytes = b"reyin-flow-summary-v2\n".to_vec();
        if let Ok(v) = serde_json::to_value(self) {
            write_value(&v, &mut bytes);
        }
        bytes.extend_from_slice(b"\ndefinition:");
        bytes.extend_from_slice(definition);
        Sha256::digest(&bytes).into()
    }

    /// The stable hash of the summary and of the whole canonical definition it was computed
    /// from. Approval is bound to it.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        self.hash
    }

    /// Notices the import review must show next to the summary: the QR content notice when
    /// the flow prints. They are not part of the summary hash (they follow from `prints`).
    #[must_use]
    pub fn notices(&self) -> Vec<&'static str> {
        if self.prints {
            vec![QR_CONTENT_NOTICE]
        } else {
            Vec::new()
        }
    }

    /// The hash as lowercase hex.
    #[must_use]
    pub fn hash_hex(&self) -> String {
        hex(&self.hash)
    }
}

fn summary_trigger(
    kind: &str,
    connection: Option<&str>,
    topic: Option<&str>,
    every_secs: Option<u32>,
    reconcile_secs: Option<u32>,
) -> TriggerSummary {
    TriggerSummary {
        kind: kind.to_owned(),
        connection: connection.map(str::to_owned),
        topic: topic.map(str::to_owned),
        every_secs,
        reconcile_secs,
    }
}
