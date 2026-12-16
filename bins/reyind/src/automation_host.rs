//! What the daemon tells the flow layer about itself: the aliases a flow may use,
//! the print host over the batch service and the stores that hold nothing.
//!
//! * [`HostCfg`] is the host configuration a flow file is checked against: connections,
//!   printer aliases, template aliases and the payload fields that may leave the machine. A
//!   flow file only names these by alias; nothing here creates or edits one (FL-67).
//! * [`FlowBatchHost`] is the [`BatchHost`] over the [`BatchService`]. It starts a batch with
//!   the journal's single create-or-find call under the step key, so a retry returns the first
//!   batch and a crash cannot print twice. Every plan is unattended: this module never holds
//!   a proof that a person started a batch, so a hook or a flow can never take the
//!   local-user path (the source-scan test of the crate keeps it that way). It shows a paused
//!   batch as paused (`progress` keeps the real state; the facade port reports it as running,
//!   which is why nothing in the daemon waits on it: the engine never awaits a batch, a flow
//!   batch is created pending unless the flow is in `auto_start_flows`, and `flow.run_status`
//!   shows the batch's real state to the owner).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use reyin::Manager;
use reyin::automation::{BatchHost, HostProgress, HostStart};
use reyin_batch::{BatchConfig, BatchError, BatchId, BatchPlan, CorePlanHost, PlanHost, StartMode};
use reyin_flow::{
    Alias, BoxFuture, FlowDef, HostAliases, PrintError, PrintPlan, PrintPort, PrintReceipt,
    PrintRequest, PrintStatus, SecretError, SecretRef, SecretStore, SecretValue,
};
use reyin_model::ids::PrinterId;
use reyin_model::label::{Element, LabelDocument, VariableDecl, VariableKind};
use reyin_model::options::PrintOptions;

use crate::batch_service::BatchService;
use crate::config::AutomationSection;

/// The largest template document read from a file.
const MAX_TEMPLATE_BYTES: u64 = 1024 * 1024;

/// Where a template alias gets its document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateSource {
    /// `builtin:<id>`.
    Builtin(String),
    /// `file:<absolute path>`.
    File(PathBuf),
    /// The id of a template stored by the print engine.
    Stored(String),
}

impl TemplateSource {
    /// Parses the configured text.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        if text.starts_with("builtin:") {
            Self::Builtin(text.to_owned())
        } else if let Some(path) = text.strip_prefix("file:") {
            Self::File(PathBuf::from(path))
        } else {
            Self::Stored(text.to_owned())
        }
    }
}

/// The connection kind of a notify-webhook connection.
pub const NOTIFY_KIND: &str = "notify-webhook";

/// What a connection of the configuration is.
#[derive(Clone, Debug)]
pub struct ConnInfo {
    /// The platform preset id, which is also the kind a flow file names.
    pub preset: String,
    /// Payload fields that may leave the machine towards this connection.
    pub export_fields: BTreeSet<String>,
}

/// The host configuration a flow is checked against.
pub struct HostCfg {
    connections: BTreeMap<String, ConnInfo>,
    /// The notify-webhook connections (kind `notify-webhook`) and their exportable fields. They
    /// are not in `connections`: they have no route, secret or poll source.
    notifies: BTreeMap<String, BTreeSet<String>>,
    printers: BTreeMap<String, String>,
    templates: BTreeMap<String, TemplateSource>,
    /// Alias to "this template may not be offered to a flow" (raw element, or an image
    /// that is not an asset hash, or a template that could not be read). Missing = unsafe.
    unsafe_templates: Mutex<HashMap<String, bool>>,
    /// Alias to the variables the template declared when `load_template` last read it.
    /// Missing = the host cannot tell, and the key and kind checks make no finding.
    declarations: Mutex<HashMap<String, Vec<VariableDecl>>>,
    /// (printer alias, template alias) to whether the printer can print that template's
    /// media, as `refresh_media` last found. Missing = the host cannot tell.
    media: Mutex<HashMap<(String, String), bool>>,
}

impl std::fmt::Debug for HostCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostCfg")
            .field("connections", &self.connections.len())
            .field("printers", &self.printers.len())
            .field("templates", &self.templates.len())
            .finish()
    }
}

impl HostCfg {
    /// The host configuration of `[automation]`.
    #[must_use]
    pub fn new(section: &AutomationSection) -> Self {
        Self {
            connections: section
                .connections
                .iter()
                .map(|c| {
                    (
                        c.name.clone(),
                        ConnInfo {
                            preset: c.preset.clone(),
                            export_fields: c.export_fields.iter().cloned().collect(),
                        },
                    )
                })
                .collect(),
            notifies: section
                .notify_webhooks
                .iter()
                .map(|n| (n.name.clone(), n.export_fields.iter().cloned().collect()))
                .collect(),
            printers: section.printers.clone(),
            templates: section
                .templates
                .iter()
                .map(|(k, v)| (k.clone(), TemplateSource::parse(v)))
                .collect(),
            unsafe_templates: Mutex::new(HashMap::new()),
            declarations: Mutex::new(HashMap::new()),
            media: Mutex::new(HashMap::new()),
        }
    }

    /// The connection names, sorted.
    #[must_use]
    pub fn connection_names(&self) -> Vec<String> {
        self.connections.keys().cloned().collect()
    }

    /// One connection.
    #[must_use]
    pub fn connection(&self, name: &str) -> Option<&ConnInfo> {
        self.connections.get(name)
    }

    /// The template aliases, sorted.
    #[must_use]
    pub fn template_aliases(&self) -> Vec<String> {
        self.templates.keys().cloned().collect()
    }

    /// The printer id of an alias.
    #[must_use]
    pub fn printer_id(&self, alias: &str) -> Option<PrinterId> {
        self.printers.get(alias).map(|id| PrinterId(id.clone()))
    }

    /// Reads a template alias and records whether a flow may use it.
    pub async fn load_template(&self, manager: &Manager, alias: &str) -> Option<LabelDocument> {
        let source = self.templates.get(alias)?.clone();
        let doc = load_source(manager, &source).await;
        let bad = doc.as_ref().is_none_or(template_is_unsafe);
        self.unsafe_templates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(alias.to_owned(), bad);
        {
            let mut decls = self
                .declarations
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match &doc {
                Some(d) => decls.insert(alias.to_owned(), d.variables.clone()),
                None => decls.remove(alias),
            };
        }
        doc.filter(|_| !bad)
    }

    /// Asks the print engine, for every print step of `def` that names a printer and a template
    /// by literal alias, whether that printer can print the template's media, and keeps the
    /// answers for [`HostAliases::printer_media_fits`]. Call it just before a bind check: the
    /// printer's row and the template file can change after the daemon starts, so the template
    /// is read again each time.
    ///
    /// The question is [`Manager::media_fits`] with the options the batch plan passes (the
    /// defaults): it reads the printer's stored row and the profile catalog and never connects
    /// to the printer (FF-07). Only `E_UNSUPPORTED_OPTION` is a verdict ("does not fit");
    /// any other error, an unknown printer or a template that cannot be read leaves no entry,
    /// so the host cannot tell and the flow is not refused for it. The plan's preflight stays
    /// the authority at run time.
    pub async fn refresh_media(&self, manager: &Manager, def: &FlowDef) {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for st in &def.steps {
            if !st.action.kind.prints() {
                continue;
            }
            let get = |k: &str| st.action.params.get(k).and_then(serde_json::Value::as_str);
            if let (Some(p), Some(t)) = (get("printer"), get("template")) {
                let pair = (p.to_owned(), t.to_owned());
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
        }
        for (printer, template) in pairs {
            let key = (printer.clone(), template.clone());
            let verdict = self.media_verdict(manager, &printer, &template).await;
            let mut cache = self.media.lock().unwrap_or_else(PoisonError::into_inner);
            match verdict {
                Some(v) => cache.insert(key, v),
                None => cache.remove(&key),
            };
        }
    }

    async fn media_verdict(
        &self,
        manager: &Manager,
        printer: &str,
        template: &str,
    ) -> Option<bool> {
        let id = self.printer_id(printer)?;
        // A fresh read, the way a run loads the template, so a template edited after start
        // (or after an earlier "does not fit") is judged as it is now. A template a flow may not
        // use (unreadable, raw element) gives no answer here; the other checks refuse it.
        let doc = self.load_template(manager, template).await?;
        match manager
            .media_fits(&id, &doc, &PrintOptions::default())
            .await
        {
            Ok(()) => Some(true),
            Err(e) if e.code == reyin_model::ErrorCode::EUnsupportedOption => Some(false),
            Err(_) => None,
        }
    }
}

async fn load_source(manager: &Manager, source: &TemplateSource) -> Option<LabelDocument> {
    match source {
        TemplateSource::Builtin(id) => reyin::templates::builtin::get(id),
        TemplateSource::File(path) => {
            let path = path.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                use std::io::Read as _;
                let f = std::fs::File::open(path).ok()?;
                let mut out = Vec::new();
                f.take(MAX_TEMPLATE_BYTES + 1).read_to_end(&mut out).ok()?;
                (out.len() as u64 <= MAX_TEMPLATE_BYTES).then_some(out)
            })
            .await
            .ok()??;
            LabelDocument::from_json_slice(&bytes).ok()
        }
        TemplateSource::Stored(id) => CorePlanHost::new(manager).template(id).await.ok()?,
    }
}

/// True when a flow may not print this template: a raw printer-command element, or an image
/// whose source is not an asset hash (a local path or a URL would be a read of the machine on
/// behalf of a stranger's flow, FL-69, TPL-6).
#[must_use]
pub fn template_is_unsafe(doc: &LabelDocument) -> bool {
    fn bad(elements: &[Element]) -> bool {
        elements.iter().any(|e| match e {
            Element::RawPassthrough(_) => true,
            Element::Image(i) => !i.source.starts_with("sha256:"),
            Element::Group(g) => bad(&g.children),
            _ => false,
        })
    }
    bad(&doc.elements)
}

impl HostAliases for HostCfg {
    fn has_connection(&self, alias: &str, kind: &str) -> bool {
        if kind == NOTIFY_KIND {
            return self.notifies.contains_key(alias);
        }
        self.connections
            .get(alias)
            .is_some_and(|c| c.preset == kind)
    }

    fn has_printer(&self, alias: &str) -> bool {
        self.printers.contains_key(alias)
    }

    fn has_template(&self, alias: &str) -> bool {
        self.templates.contains_key(alias)
    }

    fn is_field_exportable(&self, connection: &str, field: &str) -> bool {
        self.notifies
            .get(connection)
            .is_some_and(|f| f.contains(field))
            || self
                .connections
                .get(connection)
                .is_some_and(|c| c.export_fields.contains(field))
    }

    fn template_variables(&self, alias: &str) -> Option<Vec<VariableDecl>> {
        self.declarations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(alias)
            .cloned()
    }

    fn value_fits_kind(&self, alias: &str, key: &str, value: &serde_json::Value) -> Option<bool> {
        let decls = self
            .declarations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let decl = decls.get(alias)?.iter().find(|d| d.key == key)?;
        Some(print_path_accepts(decl, value))
    }

    fn printer_media_fits(&self, printer: &str, template: &str) -> Option<bool> {
        self.media
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(printer.to_owned(), template.to_owned()))
            .copied()
    }

    // `may_forward_response` keeps its default: a response never goes to another
    // connection in v1.

    fn template_has_raw_element(&self, alias: &str) -> bool {
        // Fail closed: a template that was never checked, or could not be read, counts as
        // unsafe. `check_templates` fills the map at start.
        self.unsafe_templates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(alias)
            .copied()
            .unwrap_or(true)
    }
}

/// Whether the print path accepts `value` for the variable `decl`: the one cell, with the same
/// text and kind as `records_of` in the facade's batch port builds, goes through the same
/// `reyin_data::map` call with the same untrusted options, so the two verdicts agree today (a
/// test guards drift; only this mapping step is mirrored, not the later plan checks). A secret
/// is refused (the print port refuses it) and so is a kind a text cell cannot feed.
fn print_path_accepts(decl: &VariableDecl, value: &serde_json::Value) -> bool {
    use reyin_data::{
        Cell, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, SourceInfo, SourceKind,
        TableBuilder, ValidateOptions, json_text_cell, map,
    };
    let cell = match value {
        serde_json::Value::String(s) => {
            json_text_cell(s, matches!(decl.kind, VariableKind::Number { .. }))
        }
        serde_json::Value::Bool(b) => Cell::text(b.to_string()),
        // A JSON number is a number cell, the same kind a text decimal gets.
        serde_json::Value::Number(n) => Cell::typed(n.to_string(), SourceKind::Number),
        _ => return false,
    };
    let mut b = TableBuilder::new(SourceInfo::new(Format::Json), Limits::default());
    if b.headers([decl.key.as_str()]).is_err() || b.push_row(2, vec![cell]).is_err() {
        return false;
    }
    let mapping = ColumnMapping::new(vec![ColumnBinding::new(
        decl.key.clone(),
        ColumnRef::ByHeader(decl.key.clone()),
    )]);
    let mut o = ValidateOptions::default();
    o.untrusted = true;
    map(&b.finish(), &mapping, std::slice::from_ref(decl), &o)
        .is_ok_and(|m| m.skipped.is_empty() && m.records.len() == 1 && !m.contains_secrets)
}

/// Checks every configured template once (the answer of `template_has_raw_element`).
pub async fn check_templates(cfg: &HostCfg, manager: &Manager) {
    for alias in cfg.template_aliases() {
        if cfg.load_template(manager, &alias).await.is_none() {
            tracing::warn!(alias = %alias, "a configured template cannot be used by flows");
        }
    }
}

/// The [`BatchHost`] over the batch service.
pub struct FlowBatchHost {
    svc: Arc<BatchService>,
    cfg: Arc<HostCfg>,
}

impl FlowBatchHost {
    /// A host over `svc`.
    #[must_use]
    pub fn new(svc: Arc<BatchService>, cfg: Arc<HostCfg>) -> Self {
        Self { svc, cfg }
    }
}

fn service_to_batch(e: crate::batch_service::ServiceError) -> BatchError {
    match e {
        crate::batch_service::ServiceError::Batch(b) => b,
        // Over the active-batch cap: the port maps `Busy` to a retry under the same key.
        crate::batch_service::ServiceError::TooManyActive => BatchError::Busy,
    }
}

impl BatchHost for FlowBatchHost {
    fn manager(&self) -> &Manager {
        self.svc.manager()
    }

    fn config(&self) -> &BatchConfig {
        self.svc.config()
    }

    fn printer(&self, alias: &Alias) -> Option<PrinterId> {
        self.cfg.printer_id(alias.as_str())
    }

    fn template<'a>(&'a self, alias: &'a Alias) -> BoxFuture<'a, Option<LabelDocument>> {
        Box::pin(async move {
            self.cfg
                .load_template(self.svc.manager(), alias.as_str())
                .await
        })
    }

    fn start_plan<'a>(
        &'a self,
        plan: &'a mut BatchPlan,
        key: &'a str,
        mode: StartMode,
    ) -> BoxFuture<'a, Result<HostStart, BatchError>> {
        Box::pin(async move {
            let (id, started) = self
                .svc
                .start_plan(plan, key, mode)
                .await
                .map_err(service_to_batch)?;
            Ok(HostStart::new(id, started.id_created))
        })
    }

    fn progress<'a>(&'a self, id: &'a BatchId) -> BoxFuture<'a, Result<HostProgress, BatchError>> {
        Box::pin(async move {
            let (state, counts) = self.svc.progress(id).await?;
            Ok(HostProgress::new(state, counts))
        })
    }

    fn release<'a>(&'a self, id: &'a BatchId) -> BoxFuture<'a, Result<HostProgress, BatchError>> {
        Box::pin(async move {
            self.svc.release(id).await?;
            let (state, counts) = self.svc.progress(id).await?;
            Ok(HostProgress::new(state, counts))
        })
    }
}

/// The print port of a daemon without a batch service: every print step fails closed and
/// the error names the setting that turns the service on.
#[derive(Debug, Default)]
pub struct NoPrint;

impl PrintPort for NoPrint {
    fn plan<'a>(&'a self, _req: PrintRequest) -> BoxFuture<'a, Result<PrintPlan, PrintError>> {
        Box::pin(async { Err(PrintError::Disabled) })
    }

    fn start<'a>(
        &'a self,
        _req: PrintRequest,
        _key: &'a reyin_flow::BatchKey,
    ) -> BoxFuture<'a, Result<PrintReceipt, PrintError>> {
        Box::pin(async { Err(PrintError::Disabled) })
    }

    fn status<'a>(
        &'a self,
        _r: &'a PrintReceipt,
    ) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        Box::pin(async { Err(PrintError::Disabled) })
    }
}

/// The flow engine's secret store: it holds none. Connection secrets belong to the hooks
/// catalog and reach only the listener; no flow step can read one (RR-20).
#[derive(Debug, Default)]
pub struct NoSecrets;

impl SecretStore for NoSecrets {
    fn get<'a>(&'a self, _r: &'a SecretRef) -> BoxFuture<'a, Result<SecretValue, SecretError>> {
        Box::pin(async { Err(SecretError::NotFound) })
    }
}
