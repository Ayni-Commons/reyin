//! Ranking is pure; discovery tests use only a recording provider.
#![allow(clippy::unwrap_used)]
use reyin_core::{CandidateEvidence as Evidence, Manager, identification_candidates};
use reyin_model::device::TransportTuning;
use reyin_model::transport::{
    DeviceAddress, DeviceEvent, DeviceIds, DiscoveredDevice, Transport, TransportError,
    TransportKind, TransportProvider,
};
use reyin_profiles::Catalog;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

fn shared_ids() -> DeviceIds {
    DeviceIds {
        usb_vid: Some(0x0416),
        usb_pid: Some(0x5011),
        ..Default::default()
    }
}
#[test]
fn unknowns_offer_all_generic_variants_in_id_order_without_shared_variant() {
    let candidates = identification_candidates(&DeviceIds::default(), Catalog::builtin());
    assert_eq!(
        candidates
            .iter()
            .map(|c| c.profile_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "generic-cpcl-203",
            "generic-epl-203",
            "generic-escpos-58mm",
            "generic-escpos-80mm",
            "generic-tspl-203",
            "generic-zpl-203",
            "generic-zpl-300"
        ]
    );
    assert!(
        candidates
            .iter()
            .all(|c| c.evidence == vec![Evidence::GenericFallback])
    );
    assert!(identification_candidates(&shared_ids(), &Catalog::default()).is_empty());
}
#[test]
fn shared_id_preserves_weak_rank_and_merges_family_evidence() {
    let candidates = identification_candidates(&shared_ids(), Catalog::builtin());
    assert_eq!(
        candidates
            .iter()
            .map(|c| c.profile_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "generic-tspl-203-usb-0416-5011",
            "generic-tspl-203",
            "generic-escpos-58mm",
            "generic-escpos-80mm"
        ]
    );
    assert_eq!(
        candidates[0].evidence,
        vec![
            Evidence::CatalogMatch { score: 50 },
            Evidence::SharedUsbFamily
        ]
    );
    // The marketplace lead now scores the generic TSPL profile as a suggestion (25).
    assert!(
        candidates[1]
            .evidence
            .contains(&Evidence::CatalogMatch { score: 25 })
    );
    assert_eq!(candidates[2].evidence, vec![Evidence::SharedUsbFamily]);
    assert_eq!(candidates[3].evidence, vec![Evidence::SharedUsbFamily]);
}
#[test]
fn cmd_takes_priority_over_shared_family_without_discarding_ranked_catalog_matches() {
    let mut ids = shared_ids();
    ids.ieee1284 = Some("CMD:PCL, ZPL II, TSPL;".into());
    let candidates = identification_candidates(&ids, Catalog::builtin());
    assert_eq!(
        candidates
            .iter()
            .map(|c| c.profile_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "generic-tspl-203-usb-0416-5011",
            "generic-tspl-203",
            "generic-zpl-203"
        ]
    );
    assert_eq!(candidates[2].evidence, vec![Evidence::Ieee1284Command]);
    assert!(
        !candidates
            .iter()
            .any(|c| c.evidence.contains(&Evidence::SharedUsbFamily))
    );
}
#[test]
fn active_overrides_are_ranked_and_duplicate_ids_merge_command_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let original =
        include_str!("../../reyin-profiles/profiles/devices/generic/generic-tspl-203.toml");
    std::fs::write(
        dir.path().join("custom.toml"),
        original.replace("[match]", "[match]\nbt_name = [\"^Custom$\"]"),
    )
    .unwrap();
    let (catalog, issues) = Catalog::with_overrides(dir.path());
    assert!(issues.is_empty(), "{issues:?}");
    let ids = DeviceIds {
        bt_name: Some("Custom".into()),
        ieee1284: Some("CMD:TSPL;".into()),
        ..Default::default()
    };
    let candidates = identification_candidates(&ids, &catalog);
    drop(catalog); // snapshots are owned; no retained profile borrows.
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].profile_id, "generic-tspl-203");
    assert_eq!(
        candidates[0].evidence,
        vec![
            Evidence::CatalogMatch { score: 60 },
            Evidence::Ieee1284Command
        ]
    );
}
struct RecordingProvider {
    scans: Arc<AtomicUsize>,
    opens: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl TransportProvider for RecordingProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Sim
    }
    async fn discover(&self, _: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
        self.scans.fetch_add(1, Ordering::SeqCst);
        Ok(vec![DiscoveredDevice {
            ids: shared_ids(),
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: "candidate-test".into(),
            },
            rssi: None,
        }])
    }
    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
        Box::pin(futures_util::stream::pending())
    }
    async fn open(
        &self,
        _: &DeviceAddress,
        _: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        Err(TransportError::Unsupported)
    }
}
#[tokio::test]
async fn snapshots_and_legacy_discovery_share_one_scan_and_do_not_promote_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let scans = Arc::new(AtomicUsize::new(0));
    let opens = Arc::new(AtomicUsize::new(0));
    let manager = Manager::builder()
        .data_dir(dir.path())
        .transport(Arc::new(RecordingProvider {
            scans: scans.clone(),
            opens: opens.clone(),
        }))
        .build()
        .await
        .unwrap();
    let result = manager
        .discover_with_candidates(Duration::from_millis(1))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    assert_eq!(opens.load(Ordering::SeqCst), 0); // no registered probes, ranking needs none.
    assert_eq!(result.ids, shared_ids());
    assert!(result.printer.needs_setup);
    assert_eq!(result.printer.profile_id, "unknown");
    assert_eq!(
        result.candidates,
        identification_candidates(&shared_ids(), Catalog::builtin())
    );
    let legacy = manager
        .discover(Duration::from_millis(1))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(scans.load(Ordering::SeqCst), 2); // exactly one more scan, not a second ranking scan.
    assert_eq!(legacy.id, result.printer.id);
    assert_eq!(legacy.profile_id, result.printer.profile_id);
    assert_eq!(legacy.needs_setup, result.printer.needs_setup);
    assert_eq!(manager.printers().await.len(), 1);
    manager.shutdown().await.unwrap();
    let reopened = Manager::builder()
        .data_dir(dir.path())
        .build()
        .await
        .unwrap();
    assert_eq!(reopened.printers().await[0].profile_id, "unknown");
    reopened.shutdown().await.unwrap();
}
