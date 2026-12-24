//! Device identification during discovery: catalog matching, read-only
//! driver probes over the transport, language guessing from the IEEE 1284
//! `CMD` field, and the stable [`PrinterId`] derivation.

use std::sync::Arc;
use std::time::Duration;

use reyin_model::device::TransportTuning;
use reyin_model::driver::{Driver, Identity};
use reyin_model::ids::PrinterId;
use reyin_model::transport::{DeviceAddress, DiscoveredDevice, TransportProvider};

use reyin_profiles::{Catalog, Match, MatchedRule, guess_language};

// Used by this module's tests only.
#[cfg(test)]
use reyin_model::device::CandidateEvidence;
#[cfg(test)]
use reyin_model::document::Language;

/// The pure identification policy, re-exported from `reyin-profiles`.
///
/// Core keeps probe eligibility, readiness and the transport work; the
/// algorithm and its full contract live in
/// [`reyin_profiles::identification_candidates`].
pub use reyin_profiles::identification_candidates;

/// How long one driver's probe may take (read-only, per the spec).
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// Cap on the total probing budget per device.
const PROBE_BUDGET: Duration = Duration::from_millis(5000);

/// The result of identifying one device.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Identification {
    /// Display name.
    pub name: String,
    /// The profile to use (`None` → `needs_setup`).
    pub profile_id: Option<String>,
    /// Serial number, when known.
    pub serial: Option<String>,
    /// Identification failed; the user must pick a profile.
    pub needs_setup: bool,
}

/// Identify `device`: catalog match (score ≥ 60 wins), else compatible probes,
/// else the generic profile for the `CMD`-guessed language, else
/// `needs_setup`.
pub(crate) async fn identify(
    device: &DiscoveredDevice,
    providers: &[Arc<dyn TransportProvider>],
    drivers: &[Arc<dyn Driver>],
    catalog: &Catalog,
) -> Identification {
    let matches = catalog.match_device(&device.ids);
    if let Some(m) = matches.iter().find(|m| m.score >= 60) {
        return Identification {
            name: format!("{} {}", m.profile.vendor, m.profile.model),
            profile_id: Some(m.profile.id.clone()),
            serial: device.ids.serial.clone(),
            needs_setup: false,
        };
    }

    let candidates = compatible_drivers(device, &matches, drivers);
    let probed = probe(device, providers, &candidates).await;
    if let Some((driver, identity)) = probed {
        let profile_id = catalog.generic(driver.language()).map(|p| p.id.clone());
        let needs_setup = profile_id.is_none();
        return Identification {
            name: identity.model.clone().unwrap_or_else(|| {
                device
                    .ids
                    .bt_name
                    .clone()
                    .unwrap_or_else(|| driver.id().into())
            }),
            profile_id,
            serial: identity.serial.or_else(|| device.ids.serial.clone()),
            needs_setup,
        };
    }

    if let Some(language) = guess_language(device.ids.ieee1284.as_deref())
        && let Some(profile) = catalog.generic(language)
    {
        return Identification {
            name: format!("{} {}", profile.vendor, profile.model),
            profile_id: Some(profile.id.clone()),
            serial: device.ids.serial.clone(),
            needs_setup: false,
        };
    }

    Identification {
        name: device
            .ids
            .bt_name
            .clone()
            .unwrap_or_else(|| device.address.address.clone()),
        profile_id: None,
        serial: device.ids.serial.clone(),
        needs_setup: true,
    }
}

/// Select only drivers supported by identification evidence, never a blind sweep.
fn compatible_drivers(
    device: &DiscoveredDevice,
    matches: &[Match<'_>],
    drivers: &[Arc<dyn Driver>],
) -> Vec<Arc<dyn Driver>> {
    let hinted_language = guess_language(device.ids.ieee1284.as_deref());
    let mut candidate_ids = if let Some(language) = hinted_language.as_ref() {
        let mut ids = drivers
            .iter()
            .filter(|driver| &driver.language() == language)
            .map(|driver| driver.id())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    } else {
        let mut ids = matches
            .iter()
            .filter(|matched| matched.rule != MatchedRule::BtNameHint)
            .map(|matched| matched.profile.driver.as_str())
            .collect::<Vec<_>>();
        // This shared OEM id spans receipt and label families. It permits only
        // these two existing read-only probe languages, not model selection.
        // Source: docs/guides/supported-printers.md, family table (2026-11-09;
        // unverified family leads, chip revision unknown).
        if device.ids.usb_vid == Some(0x0416) && device.ids.usb_pid == Some(0x5011) {
            ids.extend(["tspl", "escpos"]);
        }
        ids
    };
    let mut candidates: Vec<Arc<dyn Driver>> = Vec::new();
    for id in candidate_ids.drain(..) {
        if candidates.iter().any(|driver| driver.id() == id) {
            continue;
        }
        if let Some(driver) = drivers.iter().find(|driver| driver.id() == id)
            && hinted_language
                .as_ref()
                .is_none_or(|language| &driver.language() == language)
            && driver.probe().is_some()
        {
            candidates.push(Arc::clone(driver));
        }
    }
    candidates
}

/// Run each candidate driver's read-only probe; the first [`Identity`] wins.
async fn probe(
    device: &DiscoveredDevice,
    providers: &[Arc<dyn TransportProvider>],
    candidates: &[Arc<dyn Driver>],
) -> Option<(Arc<dyn Driver>, Identity)> {
    if candidates.is_empty() {
        return None;
    }
    let provider = providers.iter().find(|p| p.kind() == device.address.kind)?;
    let transport = provider
        .open(&device.address, &TransportTuning::default())
        .await
        .ok()?;
    let deadline = tokio::time::Instant::now() + PROBE_BUDGET;
    for driver in candidates {
        let Some(query) = driver.probe() else {
            continue;
        };
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        if transport.write_all(query.request).await.is_err() {
            continue;
        }
        let mut buf: Vec<u8> = Vec::new();
        let mut scratch = [0u8; 4096];
        let reply = loop {
            let timeout = PROBE_TIMEOUT.min(
                deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .max(Duration::from_millis(1)),
            );
            match transport.read(&mut scratch, timeout).await {
                Ok(0) => break None, // timeout with no (complete) reply
                Ok(n) => {
                    buf.extend_from_slice(&scratch[..n]);
                    match query.reply.complete_len(&buf) {
                        Ok(Some(_)) => break Some(buf.clone()),
                        Ok(None) => continue,
                        Err(_) => break None,
                    }
                }
                Err(_) => break None,
            }
        };
        if let Some(reply) = reply
            && let Some(identity) = driver.parse_probe(&reply)
        {
            let _ = transport.close().await;
            return Some((Arc::clone(driver), identity));
        }
    }
    let _ = transport.close().await;
    None
}

/// The stable printer key: `"{vendor}-{model}-{serial}"` slugged when a
/// serial is known, else `"{transport}:{address}"`. Built from `char`s so
/// non-ASCII names can never split a UTF-8 boundary.
pub(crate) fn stable_printer_id(
    serial: Option<&str>,
    fallback_vendor: &str,
    fallback_model: &str,
    address: &DeviceAddress,
) -> PrinterId {
    if let Some(serial) = serial.filter(|s| !s.is_empty()) {
        let slug = format!(
            "{}-{}-{}",
            slug(fallback_vendor),
            slug(fallback_model),
            slug(serial)
        );
        if slug.chars().any(|c| c.is_ascii_alphanumeric()) {
            return PrinterId(slug);
        }
    }
    let kind = serde_json::to_string(&address.kind)
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_else(|_| "unknown".into());
    PrinterId(format!("{kind}:{}", address.address))
}

/// Lowercase kebab slug; non-ASCII characters become separators.
fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            pending_dash = false;
        } else {
            pending_dash = !out.is_empty();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_is_char_safe() {
        assert_eq!(slug("Zebra Technologies"), "zebra-technologies");
        assert_eq!(slug("ZD421-203dpi"), "zd421-203dpi");
        assert_eq!(slug("Sér1al"), "s-r1al");
        assert_eq!(slug("---"), "");
    }

    #[test]
    fn stable_id_prefers_serial() {
        let pid = stable_printer_id(
            Some("D2J1234"),
            "Zebra",
            "ZD421-203dpi",
            &DeviceAddress {
                kind: reyin_model::transport::TransportKind::Usb,
                address: "usb:0a5f:0181:D2J1234".into(),
            },
        );
        assert_eq!(pid.0, "zebra-zd421-203dpi-d2j1234");
    }

    #[test]
    fn stable_id_falls_back_to_address() {
        let pid = stable_printer_id(
            None,
            "?",
            "?",
            &DeviceAddress {
                kind: reyin_model::transport::TransportKind::Sim,
                address: "SN1:1".into(),
            },
        );
        assert_eq!(pid.0, "sim:SN1:1");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod discovery_paths {
    use super::*;
    use reyin_model::transport::{DeviceIds, TransportKind};

    fn unknown(ids: DeviceIds) -> DiscoveredDevice {
        DiscoveredDevice {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "unmatched".into(),
            },
            ids,
            rssi: None,
        }
    }

    #[tokio::test]
    async fn the_shared_usb_id_without_a_label_product_string_is_not_chosen() {
        let catalog = Catalog::builtin();
        // A label printer on the shared id: the product string decides it.
        let label = unknown(DeviceIds {
            usb_vid: Some(0x0416),
            usb_pid: Some(0x5011),
            usb_product: Some("POS Label Printer".into()),
            ..Default::default()
        });
        let found = identify(&label, &[], &[], catalog).await;
        assert_eq!(
            found.profile_id.as_deref(),
            Some("generic-tspl-203-usb-0416-5011")
        );
        assert!(!found.needs_setup);
        // Same ids, another (or no) product string: only a weak candidate, so nothing
        // is chosen without probing or the user (receipt printers share this id).
        for product in [None, Some("POS Printer".to_string())] {
            let device = unknown(DeviceIds {
                usb_vid: Some(0x0416),
                usb_pid: Some(0x5011),
                usb_product: product.clone(),
                bt_name: Some("Shared id printer".into()),
                ..Default::default()
            });
            let found = identify(&device, &[], &[], catalog).await;
            assert!(found.needs_setup, "{product:?}");
            assert!(found.profile_id.is_none(), "{product:?}");
        }
    }

    #[tokio::test]
    async fn language_hint_and_unidentified_device_take_distinct_paths() {
        let catalog = Catalog::builtin();
        let device = unknown(DeviceIds {
            ieee1284: Some("MFG:Unknown;CMD:PCL, zpl ii;".into()),
            serial: Some("fallback-serial".into()),
            ..Default::default()
        });
        let found = identify(&device, &[], &[], catalog).await;
        assert_eq!(
            found.profile_id.as_deref(),
            catalog.generic(Language::Zpl).map(|p| p.id.as_str())
        );
        assert_eq!(found.serial.as_deref(), Some("fallback-serial"));
        assert!(!found.needs_setup);
        let device = unknown(DeviceIds {
            bt_name: Some("Unidentified printer".into()),
            ..Default::default()
        });
        let found = identify(&device, &[], &[], catalog).await;
        assert!(found.needs_setup);
        assert!(found.profile_id.is_none());
        assert_eq!(found.name, "Unidentified printer");
        let found = identify(&unknown(Default::default()), &[], &[], catalog).await;
        assert_eq!(found.name, "unmatched");
    }

    #[tokio::test(start_paused = true)]
    async fn compatible_identity_is_probed_over_the_simulated_transport() {
        use reyin_sim::{Emulator, SimDevice, SimProvider};
        let provider = SimProvider::new();
        provider.add(SimDevice::new(
            Emulator::Zpl,
            "zebra-zd421-203",
            "probe-serial",
        ));
        let mut device = provider
            .discover(Duration::from_millis(1))
            .await
            .unwrap()
            .remove(0);
        // ZPL ~HI does not supply a serial; discovery identifiers survive probing.
        // Discovery advertises a language, so only its compatible driver may run.
        device.ids = DeviceIds {
            ieee1284: Some("CMD:ZPL;".into()),
            serial: Some("probe-serial".into()),
            ..Default::default()
        };
        let catalog = Catalog::builtin();
        let providers: Vec<Arc<dyn TransportProvider>> = vec![Arc::new(provider)];
        let drivers: Vec<Arc<dyn Driver>> = vec![Arc::new(reyin_driver_zpl::ZplDriver)];
        let found = identify(&device, &providers, &drivers, catalog).await;
        assert!(!found.needs_setup);
        assert_eq!(
            found.profile_id.as_deref(),
            catalog.generic(Language::Zpl).map(|p| p.id.as_str())
        );
        assert_eq!(found.serial.as_deref(), Some("probe-serial"));
        // Distinguish a real probe reply from the CMD generic fallback.
        assert_eq!(found.name, "ZD421-203dpi");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod compatible_probe_tests {
    use super::*;
    use reyin_model::{
        capabilities::Capabilities,
        device::DeviceProfile,
        driver::{JobEncoder, ProbeQuery, ReplyFraming, StatusParse, StatusQuery},
        error::Error,
        options::ResolvedOptions,
        raster::JobSetup,
        testing::NullDriver,
        transport::{
            DeviceEvent, DeviceIds, LinkState, Transport, TransportError, TransportInfo,
            TransportKind,
        },
    };
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct FakeDriver {
        id: &'static str,
        language: Language,
        request: Option<&'static [u8]>,
    }
    impl Driver for FakeDriver {
        fn id(&self) -> &'static str {
            self.id
        }
        fn language(&self) -> Language {
            self.language.clone()
        }
        fn capabilities(&self, p: &DeviceProfile) -> Capabilities {
            NullDriver.capabilities(p)
        }
        fn new_job(&self, p: &DeviceProfile, s: &JobSetup) -> Result<Box<dyn JobEncoder>, Error> {
            NullDriver.new_job(p, s)
        }
        fn settings_commands(
            &self,
            p: &DeviceProfile,
            o: &ResolvedOptions,
            out: &mut Vec<u8>,
        ) -> Result<(), Error> {
            NullDriver.settings_commands(p, o, out)
        }
        fn status_query(&self) -> Option<StatusQuery> {
            None
        }
        fn parse_status(&self, b: &[u8]) -> Result<StatusParse, Error> {
            NullDriver.parse_status(b)
        }
        fn probe(&self) -> Option<ProbeQuery> {
            self.request.map(|request| ProbeQuery {
                request,
                reply: ReplyFraming::Terminator(b"\n"),
                timeout_ms: 1,
            })
        }
        fn parse_probe(&self, _: &[u8]) -> Option<Identity> {
            None
        }
        fn calibrate_commands(&self, _: &mut Vec<u8>) -> Option<()> {
            None
        }
        fn identify_commands(&self, _: &mut Vec<u8>) -> Option<()> {
            None
        }
    }
    fn driver(
        id: &'static str,
        language: Language,
        request: Option<&'static [u8]>,
    ) -> Arc<dyn Driver> {
        Arc::new(FakeDriver {
            id,
            language,
            request,
        })
    }
    #[derive(Default)]
    struct Trace {
        opens: AtomicUsize,
        closes: AtomicUsize,
        writes: Mutex<Vec<Vec<u8>>>,
    }
    struct FakeProvider(Arc<Trace>);
    struct FakeTransport {
        trace: Arc<Trace>,
        info: TransportInfo,
    }
    #[async_trait::async_trait]
    impl TransportProvider for FakeProvider {
        fn kind(&self) -> TransportKind {
            TransportKind::Sim
        }
        async fn discover(&self, _: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
            Ok(Vec::new())
        }
        fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
            Box::pin(futures_util::stream::empty())
        }
        async fn open(
            &self,
            addr: &DeviceAddress,
            _: &TransportTuning,
        ) -> Result<Box<dyn Transport>, TransportError> {
            self.0.opens.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeTransport {
                trace: Arc::clone(&self.0),
                info: TransportInfo {
                    address: addr.clone(),
                    mtu: None,
                    bidirectional: true,
                },
            }))
        }
    }
    #[async_trait::async_trait]
    impl Transport for FakeTransport {
        fn info(&self) -> &TransportInfo {
            &self.info
        }
        async fn write_all(&self, b: &[u8]) -> Result<(), TransportError> {
            self.trace.writes.lock().unwrap().push(b.to_vec());
            Ok(())
        }
        async fn read(&self, _: &mut [u8], _: Duration) -> Result<usize, TransportError> {
            Ok(0)
        }
        async fn soft_reset(&self) -> Result<(), TransportError> {
            Ok(())
        }
        fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
            tokio::sync::watch::channel(LinkState::Up).1
        }
        async fn close(&self) -> Result<(), TransportError> {
            self.trace.closes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    fn device(ids: DeviceIds) -> DiscoveredDevice {
        DiscoveredDevice {
            ids,
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "test-only".into(),
            },
            rssi: None,
        }
    }
    async fn run(ids: DeviceIds, drivers: &[Arc<dyn Driver>]) -> (Identification, Arc<Trace>) {
        let trace = Arc::new(Trace::default());
        let providers: Vec<Arc<dyn TransportProvider>> =
            vec![Arc::new(FakeProvider(Arc::clone(&trace)))];
        (
            identify(&device(ids), &providers, drivers, Catalog::builtin()).await,
            trace,
        )
    }
    #[tokio::test]
    async fn factory_name_alone_or_with_unrelated_services_never_opens_or_probes() {
        for services in [
            vec![],
            vec!["6e400001-b5a3-f393-e0a9-e50e24dcca9e".parse().unwrap()],
        ] {
            let (found, trace) = run(
                DeviceIds {
                    bt_name: Some("BlueTooth Printer".into()),
                    ble_services: services,
                    ..Default::default()
                },
                &[
                    driver("tspl", Language::Tspl, Some(b"label")),
                    driver("escpos", Language::EscPos, Some(b"receipt")),
                ],
            )
            .await;
            assert!(found.needs_setup);
            assert!(found.profile_id.is_none());
            assert_eq!(found.name, "BlueTooth Printer");
            assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
            assert!(trace.writes.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn hint_candidates_keep_paced_lead_and_generic_receipt_alternatives() {
        let ids = DeviceIds {
            bt_name: Some("BlueTooth Printer".into()),
            ..Default::default()
        };
        let choices = identification_candidates(&ids, Catalog::builtin());
        assert_eq!(
            choices
                .iter()
                .map(|c| c.profile_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "generic-tspl-203-usb-0416-5011",
                // The catalogue now scores the receipt-printer name hint (30), so the
                // 58 mm profile ranks right after the paced lead, still a suggestion
                // that also carries the generic-fallback evidence.
                "generic-escpos-58mm",
                "generic-cpcl-203",
                "generic-epl-203",
                "generic-escpos-80mm",
                "generic-tspl-203",
                "generic-zpl-203",
                "generic-zpl-300",
            ]
        );
        assert_eq!(
            choices[0].evidence,
            vec![CandidateEvidence::CatalogMatch { score: 20 }]
        );
        assert_eq!(
            choices[1].evidence,
            vec![
                CandidateEvidence::CatalogMatch { score: 30 },
                CandidateEvidence::GenericFallback
            ]
        );
        assert!(
            choices[2..]
                .iter()
                .all(|c| c.evidence == vec![CandidateEvidence::GenericFallback])
        );
    }

    #[tokio::test]
    async fn independent_cmd_and_usb_evidence_survive_the_factory_name_hint() {
        let mut ids = shared();
        ids.bt_name = Some("BlueTooth Printer".into());
        ids.ieee1284 = Some("CMD:ZPL;".into());
        let (found, trace) = run(
            ids.clone(),
            &[
                driver("tspl", Language::Tspl, Some(b"wrong")),
                driver("zpl", Language::Zpl, Some(b"right")),
            ],
        )
        .await;
        assert_eq!(*trace.writes.lock().unwrap(), vec![b"right".to_vec()]);
        assert_eq!(found.profile_id.as_deref(), Some("generic-zpl-203"));
        let choices = identification_candidates(&ids, Catalog::builtin());
        // The paced lead, the two catalogue-scored suggestions (generic TSPL 25, receipt
        // 58 mm 30) and the independent CMD:ZPL candidate; no generic fallbacks.
        assert_eq!(choices.len(), 4);
        assert_eq!(
            choices.last().map(|c| c.profile_id.as_str()),
            Some("generic-zpl-203")
        );
        assert_eq!(
            choices.last().unwrap().evidence,
            vec![CandidateEvidence::Ieee1284Command]
        );
        assert!(
            choices
                .iter()
                .all(|c| !c.evidence.contains(&CandidateEvidence::GenericFallback))
        );
        ids.ieee1284 = None;
        let choices = identification_candidates(&ids, Catalog::builtin());
        // Shared USB family: the paced lead, the catalogue-scored generic TSPL, and both receipt widths.
        assert_eq!(choices.len(), 4);
        assert_eq!(
            choices[0].evidence,
            vec![
                CandidateEvidence::CatalogMatch { score: 50 },
                CandidateEvidence::SharedUsbFamily
            ]
        );
        let (_, trace) = run(
            ids.clone(),
            &[
                driver("tspl", Language::Tspl, Some(b"label")),
                driver("escpos", Language::EscPos, Some(b"receipt")),
            ],
        )
        .await;
        assert_eq!(
            *trace.writes.lock().unwrap(),
            vec![b"label".to_vec(), b"receipt".to_vec()]
        );
        ids.usb_product = Some("POS Label Printer".into());
        let (found, trace) = run(
            ids,
            &[driver("tspl", Language::Tspl, Some(b"must not probe"))],
        )
        .await;
        assert_eq!(
            found.profile_id.as_deref(),
            Some("generic-tspl-203-usb-0416-5011")
        );
        assert!(!found.needs_setup);
        assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
    }

    fn shared() -> DeviceIds {
        DeviceIds {
            usb_vid: Some(0x0416),
            usb_pid: Some(0x5011),
            ..Default::default()
        }
    }
    #[tokio::test]
    async fn cmd_language_excludes_conflicting_weak_signals_and_sorts_deduplicated_ids() {
        let mut ids = shared();
        ids.ieee1284 = Some("CMD:ZPL;".into());
        let (found, trace) = run(
            ids,
            &[
                driver("tspl", Language::Tspl, Some(b"tspl")),
                driver("zpl-b", Language::Zpl, Some(b"b")),
                driver("zpl-a", Language::Zpl, Some(b"a")),
                driver("zpl-a", Language::Zpl, Some(b"duplicate")),
            ],
        )
        .await;
        assert_eq!(
            *trace.writes.lock().unwrap(),
            vec![b"a".to_vec(), b"b".to_vec()]
        );
        assert_eq!(trace.opens.load(Ordering::SeqCst), 1);
        assert_eq!(trace.closes.load(Ordering::SeqCst), 1);
        assert_eq!(found.profile_id.as_deref(), Some("generic-zpl-203"));
    }
    #[tokio::test]
    async fn shared_id_probes_only_its_two_languages_once_without_widening_on_failure() {
        let (found, trace) = run(
            shared(),
            &[
                driver("zpl", Language::Zpl, Some(b"unrelated")),
                driver("escpos", Language::EscPos, Some(b"receipt")),
                driver("tspl", Language::Tspl, Some(b"label")),
                driver("tspl", Language::Tspl, Some(b"duplicate")),
            ],
        )
        .await;
        assert_eq!(
            *trace.writes.lock().unwrap(),
            vec![b"label".to_vec(), b"receipt".to_vec()]
        );
        assert!(found.needs_setup);
        assert!(found.profile_id.is_none());
    }
    #[test]
    fn other_weak_catalog_matches_only_nominate_their_registered_drivers() {
        let d = device(DeviceIds {
            ble_services: vec!["0000ae30-0000-1000-8000-00805f9b34fb".parse().unwrap()],
            ..Default::default()
        });
        let catalog = Catalog::builtin();
        let mut p = catalog.device("generic-tspl-203").unwrap().clone();
        p.driver = "tspl".into();
        let matches = vec![Match {
            profile: &p,
            score: 40,
            rule: reyin_profiles::MatchedRule::BleService,
        }];
        let drivers = vec![
            driver("zpl", Language::Zpl, Some(b"wrong")),
            driver("tspl", Language::Tspl, Some(b"right")),
        ];
        let chosen = compatible_drivers(&d, &matches, &drivers);
        assert_eq!(
            chosen.iter().map(|d| d.id()).collect::<Vec<_>>(),
            vec!["tspl"]
        );
    }
    #[tokio::test]
    async fn duplicate_id_with_conflicting_language_cannot_bypass_cmd_restriction() {
        let (found, trace) = run(
            DeviceIds {
                ieee1284: Some("CMD:ZPL;".into()),
                ..Default::default()
            },
            &[
                driver("duplicate", Language::Tspl, Some(b"wrong-language")),
                driver("duplicate", Language::Zpl, Some(b"second-registration")),
            ],
        )
        .await;
        assert_eq!(found.profile_id.as_deref(), Some("generic-zpl-203"));
        assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn strong_match_and_cmd_without_registered_driver_never_open_transport() {
        let mut ids = shared();
        ids.usb_product = Some("POS Label Printer".into());
        let (found, trace) = run(ids, &[driver("tspl", Language::Tspl, Some(b"not-needed"))]).await;
        assert_eq!(
            found.profile_id.as_deref(),
            Some("generic-tspl-203-usb-0416-5011")
        );
        assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
        let (found, trace) = run(
            DeviceIds {
                ieee1284: Some("CMD:ZPL;".into()),
                ..Default::default()
            },
            &[],
        )
        .await;
        assert_eq!(found.profile_id.as_deref(), Some("generic-zpl-203"));
        assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn no_compatible_probe_means_zero_transport_opens() {
        for ids in [
            DeviceIds::default(),
            DeviceIds {
                ieee1284: Some("CMD:PCL;".into()),
                ..Default::default()
            },
            shared(),
        ] {
            let (found, trace) = run(
                ids,
                &[
                    driver("zpl", Language::Zpl, Some(b"unrelated")),
                    driver("tspl", Language::Tspl, None),
                    driver("tspl", Language::Tspl, Some(b"ignored-second-registration")),
                ],
            )
            .await;
            assert!(found.needs_setup);
            assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
            assert!(trace.writes.lock().unwrap().is_empty());
        }
        let (_, trace) = run(shared(), &[]).await;
        assert_eq!(trace.opens.load(Ordering::SeqCst), 0);
    }
}
