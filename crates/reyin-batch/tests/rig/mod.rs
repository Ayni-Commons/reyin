//! Shared rig of the pack run and queue tests: a core `Manager` over the simulator with two
//! printers, templates of two media sizes, and small packs. No hardware.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use reyin_batch::pack::{MemberSpec, PackPlan, PackSpec, PromptValue, plan_pack};
use reyin_batch::{BatchConfig, BatchError, CorePlanHost, EditorTypedProof, PlanOrigin};
use reyin_core::Manager;
use reyin_data::pack::{BuiltinPacks, LabelPack, SecretText};
use reyin_data::{Budget, Format, Limits, SourceInfo, Table, TableBuilder};
use reyin_model::driver::Driver;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use reyin_templates::Engine;
use serde_json::{Value, json};

pub const PROFILE: &str = "zebra-zd421-203";
pub const CANARY: &str = "CANARY-7f3a91c04b2e58d6-not-a-real-key";

pub struct Rig {
    pub manager: Manager,
    pub dev1: SimDevice,
    pub dev2: SimDevice,
    pub p1: PrinterId,
    pub p2: PrinterId,
}

pub async fn open(dir: &Path) -> Rig {
    open_with(dir, Arc::new(reyin_driver_zpl::ZplDriver), Vec::new()).await
}

/// A rig whose printer one has scripted faults (for example paper out after a label).
pub async fn open_faulty(dir: &Path, faults: Vec<reyin_sim::Fault>) -> Rig {
    open_with(dir, Arc::new(reyin_driver_zpl::ZplDriver), faults).await
}

pub async fn open_with(
    dir: &Path,
    driver: Arc<dyn reyin_model::driver::Driver>,
    faults_one: Vec<reyin_sim::Fault>,
) -> Rig {
    let provider = SimProvider::new();
    let mut ids = Vec::new();
    let mut devs = Vec::new();
    for serial in ["rig-one", "rig-two"] {
        let mut d = SimDevice::new(Emulator::Zpl, PROFILE, serial);
        if serial == "rig-one" && !faults_one.is_empty() {
            d = d.with_faults(faults_one.clone());
        }
        provider.add(d.clone());
        ids.push(reyin_model::transport::DeviceAddress {
            kind: reyin_model::transport::TransportKind::Sim,
            address: d.address(),
        });
        devs.push(d);
    }
    let manager = Manager::builder()
        .data_dir(dir)
        .driver(driver)
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let p1 = manager
        .add_manual(ids[0].clone(), PROFILE)
        .await
        .unwrap()
        .id;
    let p2 = manager
        .add_manual(ids[1].clone(), PROFILE)
        .await
        .unwrap()
        .id;
    let dev2 = devs.pop().unwrap();
    let dev1 = devs.pop().unwrap();
    Rig {
        manager,
        dev1,
        dev2,
        p1,
        p2,
    }
}

fn frame(w: i64, h: i64) -> Value {
    json!({"x": 0, "y": 0, "w": w, "h": h})
}

pub fn text_el(id: &str, text: &str, w: i64, h: i64) -> Value {
    json!({"type": "text", "id": id, "frame": frame(w, h), "text": text, "sizePt": 9, "weight": 400})
}

pub fn qr_el_for(key: &str, w: i64) -> Value {
    json!({"type": "qr", "id": "qr", "frame": frame(w, w),
           "payload": {"format": "text", "text": format!("{{{{{key}}}}}")}, "ecc": "L", "minModuleUm": 400})
}

pub fn qr_el(w: i64) -> Value {
    json!({"type": "qr", "id": "qr", "frame": frame(w, w),
           "payload": {"format": "text", "text": "{{key_text}}"}, "ecc": "L", "minModuleUm": 400})
}

/// A template of `width` x `length` micrometres.
pub fn template(variables: Value, elements: Vec<Value>, width: i64, length: i64) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../../reyin-templates/templates/samples/hello.json"
    ))
    .unwrap();
    base["variables"] = variables;
    base["elements"] = Value::Array(elements);
    base["media"]["size"]["width"] = width.into();
    base["media"]["size"]["length"] = length.into();
    serde_json::from_value(base).unwrap()
}

pub fn tvar(key: &str, required: bool) -> Value {
    json!({"key": key, "kind": {"type": "text", "maxLen": 40}, "label": key, "required": required})
}

pub fn table(headers: &[&str], rows: &[Vec<String>]) -> Table {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(headers.iter().copied()).unwrap();
    for (i, r) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, r.iter().cloned()).unwrap();
    }
    b.finish()
}

/// `n` rows of `name`.
pub fn names(n: usize) -> Table {
    let rows: Vec<Vec<String>> = (1..=n).map(|i| vec![format!("item-{i}")]).collect();
    table(&["name"], &rows)
}

/// A list pack: member `big` (role `a`, 2 copies) and member `small` (role `b`, 1 copy) per
/// row; the two roles need different media.
pub fn list_pack() -> LabelPack {
    let json = r#"{
  "format": "reyin-label-pack", "version": 1, "id": "twin", "name": "Twin",
  "created": "2026-11-17T09:00:00Z", "updated": "2026-11-17T09:00:00Z",
  "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
  "data": { "shape": "rows", "order": "member", "onInvalid": "skipEntry" },
  "members": [
    { "id": "big", "title": "Big", "required": true, "template": { "id": "tpl-big" },
      "printerRole": "a", "repeat": "perRow", "copies": { "const": 2 },
      "columns": [ { "key": "name", "column": { "by-header": "name" } } ] },
    { "id": "small", "title": "Small", "required": true, "template": { "id": "tpl-small" },
      "printerRole": "b", "repeat": "perRow", "copies": { "const": 1 },
      "columns": [ { "key": "name", "column": { "by-header": "name" } } ] }
  ]
}"#;
    LabelPack::parse(json.as_bytes()).unwrap()
}

pub fn list_members() -> Vec<MemberSpec> {
    vec![
        MemberSpec::new(
            "big",
            template(
                json!([tvar("name", true)]),
                vec![text_el("t", "{{name}}", 40000, 20000)],
                50000,
                30000,
            ),
        ),
        MemberSpec::new(
            "small",
            template(
                json!([tvar("name", true)]),
                vec![text_el("t", "{{name}}", 30000, 15000)],
                40000,
                20000,
            ),
        ),
    ]
}

pub fn person() -> PlanOrigin {
    PlanOrigin::editor_typed(EditorTypedProof::for_tests())
}

pub async fn plan_list(
    rig: &Rig,
    n: usize,
    a: &PrinterId,
    b: &PrinterId,
    key: Option<&str>,
) -> PackPlan {
    let mut printers = std::collections::BTreeMap::new();
    printers.insert("a".to_owned(), a.clone());
    printers.insert("b".to_owned(), b.clone());
    let mut spec = PackSpec::new(list_pack(), list_members(), printers, names(n));
    spec.title = "twin".into();
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    spec.idempotency_key = key.map(str::to_owned);
    // Unattended: the simulator's ZPL driver is automation safe.
    plan_pack(
        &CorePlanHost::new(&rig.manager),
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    )
    .await
    .unwrap()
}

// ---- key packs ----

pub fn key_members() -> Vec<MemberSpec> {
    let name = tvar("key_name", true);
    let ty = tvar("key_type", false);
    let fp = tvar("fingerprint", false);
    let secret = json!({"key": "key_text", "kind": {"type": "secret", "multiline": false},
                        "label": "key", "required": true});
    let plain = json!({"key": "key_text", "kind": {"type": "text", "maxLen": 200}, "label": "k", "required": true});
    vec![
        MemberSpec::new(
            "private",
            template(
                json!([name, ty, fp, secret]),
                vec![text_el("name", "{{key_name}}", 40000, 8000), qr_el(30000)],
                50000,
                40000,
            ),
        ),
        MemberSpec::new(
            "public",
            template(
                json!([name, ty, fp, plain]),
                vec![
                    text_el("name", "{{key_name}}", 40000, 8000),
                    text_el("body", "{{key_text}}", 40000, 20000),
                ],
                50000,
                40000,
            ),
        ),
        MemberSpec::new(
            "fingerprint",
            template(
                json!([name, tvar("fingerprint", true)]),
                vec![
                    text_el("name", "{{key_name}}", 30000, 8000),
                    text_el("fp", "{{fingerprint}}", 30000, 8000),
                ],
                // The same label size as the others: a key set needs no roll change.
                50000,
                40000,
            ),
        ),
    ]
}

pub fn entered(name: &str) -> Table {
    entered_with(name, "SHA256:abc")
}

pub fn entered_with(name: &str, fingerprint: &str) -> Table {
    Table::from_entered(
        ["key_name", "key_type", "public_key", "fingerprint"],
        [[
            name,
            "Ed25519",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example",
            fingerprint,
        ]],
    )
    .unwrap()
}

/// The origin of a person's start from a local file: the one origin the queue holds.
pub fn file_origin() -> PlanOrigin {
    PlanOrigin::local_file(reyin_batch::LocalFileProof::for_tests())
}

/// [`entered_with`] as if read from a file (it has provenance, as a local-file plan needs).
pub fn filed_with(name: &str, fingerprint: &str) -> Table {
    let mut t = table(
        &["key_name", "key_type", "public_key", "fingerprint"],
        &[vec![
            name.to_owned(),
            "Ed25519".to_owned(),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEONLY ci@example".to_owned(),
            fingerprint.to_owned(),
        ]],
    );
    t.source.byte_len = 10;
    t.source.sha256 = "ab".repeat(32);
    t
}

pub fn filed(name: &str) -> Table {
    filed_with(name, "SHA256:abc")
}

/// The key backup set as a local-file plan, the kind a queue may hold.
pub async fn plan_keys_filed(
    rig: &Rig,
    title: &str,
    key: Option<&str>,
    secret: Option<&str>,
) -> Result<PackPlan, BatchError> {
    plan_keys_on(
        rig,
        (&rig.p1, &rig.p2),
        file_origin(),
        title,
        key,
        secret,
        filed("ci-signing"),
    )
    .await
}

/// A pack whose one member has two prompts (`k1` and `k2`), on printer role `p`.
pub fn two_prompt_pack() -> LabelPack {
    let json = r#"{
  "format": "reyin-label-pack", "version": 1, "id": "two", "name": "Two",
  "created": "2026-11-17T09:00:00Z", "updated": "2026-11-17T09:00:00Z",
  "source": { "format": "any", "header": "present", "skipRows": 0, "ragged": "error", "hiddenRows": "keep" },
  "data": { "shape": "rows", "order": "member", "onInvalid": "skipEntry" },
  "members": [
    { "id": "m", "title": "Two", "required": true, "template": { "id": "tpl-two" },
      "printerRole": "p", "repeat": "perRow", "copies": { "const": 1 },
      "columns": [ { "key": "name", "column": { "by-header": "name" } } ],
      "prompts": [ { "key": "k1", "label": "First" }, { "key": "k2", "label": "Second" } ] }
  ]
}"#;
    LabelPack::parse(json.as_bytes()).unwrap()
}

pub async fn plan_two_prompts(rig: &Rig) -> PackPlan {
    let sec = |k: &str| json!({"key": k, "kind": {"type": "secret", "multiline": false}, "label": k, "required": true});
    let members = vec![MemberSpec::new(
        "m",
        template(
            json!([tvar("name", true), sec("k1"), sec("k2")]),
            vec![
                text_el("n", "{{name}}", 40000, 8000),
                text_el("a", "{{k1}}", 40000, 8000),
                text_el("b", "{{k2}}", 40000, 8000),
            ],
            50000,
            30000,
        ),
    )];
    let mut printers = std::collections::BTreeMap::new();
    printers.insert("p".to_owned(), rig.p1.clone());
    let mut t = names(1);
    t.source.byte_len = 10;
    t.source.sha256 = "ab".repeat(32);
    let mut spec = PackSpec::new(two_prompt_pack(), members, printers, t);
    spec.untrusted_values = false;
    spec.title = "two".into();
    plan_pack(
        &CorePlanHost::new(&rig.manager),
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        file_origin(),
        &Budget::default(),
    )
    .await
    .unwrap()
}

pub async fn plan_keys(
    rig: &Rig,
    origin: PlanOrigin,
    title: &str,
    key: Option<&str>,
    secret: Option<&str>,
) -> Result<PackPlan, BatchError> {
    plan_keys_on(
        rig,
        (&rig.p1, &rig.p2),
        origin,
        title,
        key,
        secret,
        entered("ci-signing"),
    )
    .await
}

/// The key backup set with its `card` and `small` roles on the given printers.
pub async fn plan_keys_on(
    rig: &Rig,
    on: (&PrinterId, &PrinterId),
    origin: PlanOrigin,
    title: &str,
    key: Option<&str>,
    secret: Option<&str>,
    table: Table,
) -> Result<PackPlan, BatchError> {
    let pack = BuiltinPacks::get("builtin-key-backup-set").unwrap().clone();
    let mut printers = std::collections::BTreeMap::new();
    printers.insert("card".to_owned(), on.0.clone());
    printers.insert("small".to_owned(), on.1.clone());
    let mut spec = PackSpec::new(pack, key_members(), printers, table);
    spec.untrusted_values = false;
    spec.title = title.into();
    spec.idempotency_key = key.map(str::to_owned);
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    if let Some(s) = secret {
        spec.secrets.push(PromptValue::new(
            "private",
            "key_text",
            SecretText::from_prompt(s, false).unwrap(),
        ));
    }
    plan_pack(
        &CorePlanHost::new(&rig.manager),
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        origin,
        &Budget::default(),
    )
    .await
}

/// A driver that has not passed the hostile-value test set: `automation_safe` is false.
pub struct UnvouchedZpl(reyin_driver_zpl::ZplDriver);

impl UnvouchedZpl {
    pub fn new() -> Self {
        Self(reyin_driver_zpl::ZplDriver)
    }
}

impl Driver for UnvouchedZpl {
    fn raw_filter(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        self.0.raw_filter(profile)
    }
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.0.language()
    }
    fn capabilities(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn automation_safe(&self) -> bool {
        false
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.0.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(reply)
    }
    fn confirmation(&self) -> reyin_model::driver::Confirmation {
        self.0.confirmation()
    }
    fn cancel_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.cancel_commands(out)
    }
    fn feed_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.feed_commands(out)
    }
    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        self.0.validate_options(options)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

/// How a [`MiscountZpl`] reports the physical label count of a job.
#[derive(Clone, Copy, Debug)]
pub enum Miscount {
    /// One more label than the pages ask for.
    OneExtra,
    /// One fewer label than the pages ask for.
    OneFewer,
    /// No count at all.
    Unknown,
    /// The real ZPL count.
    Exact,
}

/// A ZPL driver whose encoders report the count of [`Miscount`], to test the count recheck.
pub struct MiscountZpl(reyin_driver_zpl::ZplDriver, Miscount);

impl MiscountZpl {
    pub fn new(mode: Miscount) -> Self {
        Self(reyin_driver_zpl::ZplDriver, mode)
    }
}

struct MiscountEncoder(Box<dyn reyin_model::driver::JobEncoder>, Miscount);

impl reyin_model::driver::JobEncoder for MiscountEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.0.physical_labels()
    }
    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        use reyin_model::driver::PhysicalLabels::{Known, Unknown};
        match (self.1, self.0.physical_labels_for(pages)) {
            (Miscount::Exact, c) => c,
            (Miscount::Unknown, _) | (_, Unknown) => Unknown,
            (Miscount::OneExtra, Known(n)) => Known(n + 1),
            (Miscount::OneFewer, Known(n)) => Known(n.saturating_sub(1)),
        }
    }
    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), reyin_model::Error> {
        self.0.begin_job(out)
    }
    fn begin_page(
        &mut self,
        page: &reyin_model::raster::PageSetup,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.begin_page(page, out)
    }
    fn band(
        &mut self,
        band: &reyin_model::raster::RasterBand<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.band(band, out)
    }
    fn end_page(
        &mut self,
        page: &reyin_model::raster::PageSetup,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.end_page(page, out)
    }
    fn end_job(&mut self, out: &mut Vec<u8>) -> Result<(), reyin_model::Error> {
        self.0.end_job(out)
    }
    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), reyin_model::Error> {
        self.0.raw(data, out)
    }
}

impl Driver for MiscountZpl {
    fn raw_filter(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        self.0.raw_filter(profile)
    }
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.0.language()
    }
    fn capabilities(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn automation_safe(&self) -> bool {
        self.0.automation_safe()
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        Ok(Box::new(MiscountEncoder(
            self.0.new_job(profile, setup)?,
            self.1,
        )))
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(reply)
    }
    fn confirmation(&self) -> reyin_model::driver::Confirmation {
        self.0.confirmation()
    }
    fn cancel_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.cancel_commands(out)
    }
    fn feed_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.feed_commands(out)
    }
    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        self.0.validate_options(options)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}
