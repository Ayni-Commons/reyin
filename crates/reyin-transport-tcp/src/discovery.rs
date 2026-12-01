//! mDNS/DNS-SD browsing for raw printer services (RFC 6762/6763).
//!
//! Browses `_pdl-datastream._tcp` and `_printer._tcp` via the pure-Rust `mdns-sd`
//! crate (RFC 6762/6763; see `docs/standards/dns-sd-mdns.md`). TXT
//! records follow the Bonjour Printing Specification: `ty` (or `product`, in
//! parentheses) carries the make and model, and the IEEE-1284-like `usb_MFG` /
//! `usb_MDL` keys carry the manufacturer and model strings.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use mdns_sd::{Receiver, ResolvedService, ServiceDaemon, ServiceEvent};
use reyin_model::transport::{
    DeviceAddress, DeviceEvent, DeviceIds, DiscoveredDevice, TransportError, TransportKind,
};

use crate::address::format_address;

/// DNS-SD service type for raw printer-language streams (PWG 5100.14).
pub(crate) const SERVICE_PDL_DATASTREAM: &str = "_pdl-datastream._tcp.local.";
/// DNS-SD service type advertised by many AppSocket/JetDirect printers.
pub(crate) const SERVICE_PRINTER: &str = "_printer._tcp.local.";

/// How often the browse receivers are polled while awaiting events.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Browse both service types once, until `timeout` expires, and return what resolved.
pub(crate) async fn discover(timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return Ok(Vec::new());
    };
    let (daemon, receivers) = browse_both()?;
    let mut found: HashMap<String, DiscoveredDevice> = HashMap::new();
    loop {
        for receiver in &receivers {
            while let Ok(event) = receiver.try_recv() {
                if let ServiceEvent::ServiceResolved(info) = event {
                    let resolved = info.as_resolved_service();
                    let device = device_from_resolved(&resolved);
                    // The same printer often advertises both service types; keep one
                    // entry per address.
                    found
                        .entry(device.address.address.clone())
                        .or_insert(device);
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        tokio::time::sleep(POLL_INTERVAL.min(remaining)).await;
    }
    let _ = daemon.shutdown();
    Ok(found.into_values().collect())
}

/// A stream of printer arrivals and removals for as long as it is polled.
///
/// Dropping the stream shuts the browse daemon down (see [`DaemonGuard`]).
pub(crate) fn watch() -> futures_core::stream::BoxStream<'static, DeviceEvent> {
    let Ok((daemon, receivers)) = browse_both() else {
        tracing::warn!("mDNS browse failed to start; watch() will never emit events");
        return futures_util::stream::pending().boxed();
    };
    futures_util::stream::unfold(
        (DaemonGuard(daemon), receivers, Known::default(), None),
        |(daemon, receivers, mut known, mut pending)| async move {
            loop {
                if let Some(added) = pending.take() {
                    return Some((
                        DeviceEvent::Added(added),
                        (daemon, receivers, known, pending),
                    ));
                }
                for receiver in &receivers {
                    let Ok(event) = receiver.try_recv() else {
                        continue;
                    };
                    match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let resolved = info.as_resolved_service();
                            let device = device_from_resolved(&resolved);
                            let resolution = known.on_resolved(&resolved.fullname, device);
                            if let Some(removed) = resolution.removed {
                                // A move is announced as `Removed(old)` first, with the
                                // matching `Added(new)` queued for the next poll.
                                pending = resolution.added;
                                return Some((
                                    DeviceEvent::Removed(removed),
                                    (daemon, receivers, known, pending),
                                ));
                            }
                            if let Some(added) = resolution.added {
                                return Some((
                                    DeviceEvent::Added(added),
                                    (daemon, receivers, known, pending),
                                ));
                            }
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => {
                            if let Some(address) = known.on_removed(&fullname) {
                                return Some((
                                    DeviceEvent::Removed(address),
                                    (daemon, receivers, known, pending),
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        },
    )
    .boxed()
}

/// Shuts the browse daemon down when the watch stream is dropped. `mdns-sd` keeps
/// its listener thread, sockets, and browse registrations alive until
/// `ServiceDaemon::shutdown` is called, and the daemon has no `Drop` impl.
struct DaemonGuard(ServiceDaemon);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

/// Deduplication state for [`watch`]: one entry per socket address, not per
/// service fullname, so a printer advertising both `_pdl-datastream._tcp` and
/// `_printer._tcp` produces a single `Added` event. Addresses are reference
/// counted across the fullnames that point at them; a `Removed` event is held
/// back until the last fullname for the address is gone. When a fullname
/// re-resolves to a new address, the vacated old address is announced as
/// `Removed` before the new one is announced as `Added`.
#[derive(Default)]
struct Known {
    /// Service fullname → socket address it resolved to, to translate
    /// `ServiceRemoved` into an address.
    by_fullname: HashMap<String, String>,
    /// Socket address → number of live fullnames pointing at it.
    refcounts: HashMap<String, usize>,
}

/// The events a resolution maps onto: the address vacated when a fullname
/// moved away from it (once its last fullname is gone), and the freshly
/// resolved device to announce (once its address' first fullname arrives).
#[derive(Default)]
struct Resolution {
    removed: Option<DeviceAddress>,
    added: Option<DiscoveredDevice>,
}

impl Known {
    /// Record a resolved service. Re-resolves and extra fullnames for a known
    /// address are folded into the existing entry; a fullname that moved to a
    /// new address releases the old one, announcing its removal when this was
    /// the last fullname pointing at it.
    fn on_resolved(&mut self, fullname: &str, device: DiscoveredDevice) -> Resolution {
        let mut removed = None;
        if let Some(previous) = self.by_fullname.get(fullname) {
            if previous == &device.address.address {
                // A refresh of a service we already announced; nothing changes.
                return Resolution {
                    removed,
                    added: None,
                };
            }
            // The service moved to a new address (its host record changed):
            // release the old address before claiming the new one.
            let previous = previous.clone();
            self.release(&previous);
            if !self.refcounts.contains_key(&previous) {
                removed = Some(DeviceAddress {
                    kind: TransportKind::Tcp,
                    address: previous,
                });
            }
        }
        self.by_fullname
            .insert(fullname.to_string(), device.address.address.clone());
        let count = self
            .refcounts
            .entry(device.address.address.clone())
            .or_default();
        *count += 1;
        Resolution {
            removed,
            added: (*count == 1).then_some(device),
        }
    }

    /// Record a removed service. Returns the address to report when this was
    /// its last remaining fullname.
    fn on_removed(&mut self, fullname: &str) -> Option<DeviceAddress> {
        let address = self.by_fullname.remove(fullname)?;
        self.release(&address);
        (!self.refcounts.contains_key(&address)).then_some(DeviceAddress {
            kind: TransportKind::Tcp,
            address,
        })
    }

    fn release(&mut self, address: &str) {
        if let Some(count) = self.refcounts.get_mut(address) {
            *count -= 1;
            if *count == 0 {
                self.refcounts.remove(address);
            }
        }
    }
}

fn browse_both() -> Result<(ServiceDaemon, Vec<Receiver<ServiceEvent>>), TransportError> {
    let daemon = ServiceDaemon::new().map_err(mdns_error)?;
    let mut receivers = Vec::new();
    for service in [SERVICE_PDL_DATASTREAM, SERVICE_PRINTER] {
        match daemon.browse(service) {
            Ok(receiver) => receivers.push(receiver),
            Err(error) => {
                // A failed browse must not leak the daemon thread and sockets.
                let _ = daemon.shutdown();
                return Err(mdns_error(error));
            }
        }
    }
    Ok((daemon, receivers))
}

fn mdns_error(error: mdns_sd::Error) -> TransportError {
    TransportError::Io(std::io::Error::other(error.to_string()))
}

fn device_from_resolved(resolved: &ResolvedService) -> DiscoveredDevice {
    let host = normalize_host(resolved);
    let address = DeviceAddress {
        kind: TransportKind::Tcp,
        address: format_address(&host, resolved.port),
    };
    let ids = ids_from_txt(
        resolved
            .txt_properties
            .iter()
            .map(|property| (property.key(), property.val_str())),
    );
    DiscoveredDevice {
        address,
        ids,
        rssi: None,
    }
}

/// mDNS host names arrive fully qualified with a trailing dot; strip it. If the
/// record carries no host name at all, fall back to the lowest resolved address so
/// the device remains openable.
fn normalize_host(resolved: &ResolvedService) -> String {
    let host = resolved.host.trim_end_matches('.');
    if !host.is_empty() {
        return host.to_string();
    }
    resolved
        .addresses
        .iter()
        .min()
        .map(std::net::IpAddr::to_string)
        .unwrap_or_default()
}

/// Map Bonjour-printing TXT keys onto [`DeviceIds`].
///
/// `ty` wins over `product` for the model name (`product` is the same value wrapped
/// in parentheses); `usb_MFG`/`usb_MDL` become an IEEE-1284-style id string.
fn ids_from_txt<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> DeviceIds {
    let mut ty = None;
    let mut product = None;
    let mut mfg = None;
    let mut mdl = None;
    for (key, value) in pairs {
        match key {
            "ty" => ty = Some(value),
            "product" => product = Some(value),
            "usb_MFG" => mfg = Some(value),
            "usb_MDL" => mdl = Some(value),
            _ => {}
        }
    }
    let model = ty.or_else(|| {
        product.map(|value| {
            value
                .strip_prefix('(')
                .and_then(|inner| inner.strip_suffix(')'))
                .unwrap_or(value)
        })
    });
    let ieee1284 = match (mfg, mdl) {
        (Some(mfg), Some(mdl)) => Some(format!("MFG:{mfg};MDL:{mdl};")),
        (Some(mfg), None) => Some(format!("MFG:{mfg};")),
        (None, Some(mdl)) => Some(format!("MDL:{mdl};")),
        (None, None) => None,
    };
    DeviceIds {
        bt_name: model.map(str::to_string),
        ieee1284,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn device(port: u16) -> DiscoveredDevice {
        DiscoveredDevice {
            address: DeviceAddress {
                kind: TransportKind::Tcp,
                address: format!("printer.local:{port}"),
            },
            ids: DeviceIds::default(),
            rssi: None,
        }
    }

    #[test]
    fn two_service_types_for_one_address_announce_once() {
        let mut known = Known::default();
        // A printer advertising both service types appears once…
        assert!(
            known
                .on_resolved("pdl._pdl-datastream._tcp.local.", device(9100))
                .added
                .is_some()
        );
        assert!(
            known
                .on_resolved("pdl._printer._tcp.local.", device(9100))
                .added
                .is_none()
        );
        // …and survives the removal of one service type.
        assert!(
            known
                .on_removed("pdl._pdl-datastream._tcp.local.")
                .is_none()
        );
        assert!(known.by_fullname.contains_key("pdl._printer._tcp.local."));
        assert!(known.refcounts.contains_key("printer.local:9100"));
        // The second removal takes the address down.
        let removed = known.on_removed("pdl._printer._tcp.local.");
        assert_eq!(removed.unwrap().address, "printer.local:9100");
        assert!(known.refcounts.is_empty());
        // Re-announce after full removal is announced again.
        assert!(
            known
                .on_resolved("pdl._printer._tcp.local.", device(9100))
                .added
                .is_some()
        );
    }

    #[test]
    fn re_resolve_of_a_known_service_is_silent() {
        let mut known = Known::default();
        assert!(
            known
                .on_resolved("pdl._pdl-datastream._tcp.local.", device(9100))
                .added
                .is_some()
        );
        let refresh = known.on_resolved("pdl._pdl-datastream._tcp.local.", device(9100));
        assert!(refresh.added.is_none());
        assert!(refresh.removed.is_none());
        assert_eq!(known.refcounts["printer.local:9100"], 1);
    }

    #[test]
    fn a_service_moving_address_emits_removed_then_added() {
        let mut known = Known::default();
        let first = known.on_resolved("pdl._pdl-datastream._tcp.local.", device(9100));
        assert_eq!(first.added.unwrap().address.address, "printer.local:9100");
        assert!(first.removed.is_none());
        // Same fullname resolves to a new address: its departure vacated the
        // old address, so the move announces Removed(old) alongside Added(new).
        let moved = known.on_resolved("pdl._pdl-datastream._tcp.local.", device(9101));
        assert_eq!(moved.removed.unwrap().address, "printer.local:9100");
        assert_eq!(moved.added.unwrap().address.address, "printer.local:9101");
        assert!(!known.refcounts.contains_key("printer.local:9100"));
        assert_eq!(known.refcounts["printer.local:9101"], 1);
    }

    #[test]
    fn a_move_keeps_the_old_address_while_other_fullnames_remain() {
        let mut known = Known::default();
        known.on_resolved("pdl._pdl-datastream._tcp.local.", device(9100));
        known.on_resolved("pdl._printer._tcp.local.", device(9100));
        // One fullname moves away, but the old address still has a live
        // fullname: no removal, only the addition of the new address.
        let moved = known.on_resolved("pdl._pdl-datastream._tcp.local.", device(9101));
        assert!(moved.removed.is_none());
        assert_eq!(moved.added.unwrap().address.address, "printer.local:9101");
        assert_eq!(known.refcounts["printer.local:9100"], 1);
        assert_eq!(known.refcounts["printer.local:9101"], 1);
    }

    #[test]
    fn a_move_onto_a_known_address_announces_no_addition() {
        let mut known = Known::default();
        known.on_resolved("a._pdl-datastream._tcp.local.", device(9100));
        known.on_resolved("b._printer._tcp.local.", device(9101));
        // `a` moves onto 9101, which is already announced, so only the
        // vacated 9100 is removed.
        let moved = known.on_resolved("a._pdl-datastream._tcp.local.", device(9101));
        assert_eq!(moved.removed.unwrap().address, "printer.local:9100");
        assert!(moved.added.is_none());
        assert!(!known.refcounts.contains_key("printer.local:9100"));
        assert_eq!(known.refcounts["printer.local:9101"], 2);
    }

    #[test]
    fn removal_of_an_unknown_fullname_is_ignored() {
        let mut known = Known::default();
        assert!(known.on_removed("ghost._printer._tcp.local.").is_none());
    }

    fn txt(pairs: &[(&str, &str)]) -> DeviceIds {
        ids_from_txt(pairs.iter().copied())
    }

    #[test]
    fn ty_fills_the_model_and_usb_keys_fill_ieee1284() {
        let ids = txt(&[
            ("txtvers", "1"),
            ("ty", "Zebra Technologies ZT411"),
            ("usb_MFG", "Zebra Technologies"),
            ("usb_MDL", "ZT411"),
            ("adminurl", "http://zebra.local/"),
        ]);
        assert_eq!(ids.bt_name.as_deref(), Some("Zebra Technologies ZT411"));
        assert_eq!(
            ids.ieee1284.as_deref(),
            Some("MFG:Zebra Technologies;MDL:ZT411;")
        );
        assert_eq!(ids.serial, None);
        assert_eq!(ids.usb_vid, None);
    }

    #[test]
    fn product_in_parentheses_is_a_fallback_model() {
        let ids = txt(&[("product", "(Brother QL-820NWB)")]);
        assert_eq!(ids.bt_name.as_deref(), Some("Brother QL-820NWB"));
        let ids = txt(&[("product", "Brother QL-820NWB")]);
        assert_eq!(ids.bt_name.as_deref(), Some("Brother QL-820NWB"));
    }

    #[test]
    fn ty_wins_over_product() {
        let ids = txt(&[("ty", "Printer A"), ("product", "(Printer B)")]);
        assert_eq!(ids.bt_name.as_deref(), Some("Printer A"));
    }

    #[test]
    fn missing_optional_keys_leave_fields_empty() {
        let ids = txt(&[("note", "warehouse")]);
        assert_eq!(ids.bt_name, None);
        assert_eq!(ids.ieee1284, None);
    }

    #[test]
    fn partial_usb_keys_still_produce_an_ieee1284_id() {
        let ids = txt(&[("usb_MDL", "ZT411")]);
        assert_eq!(ids.ieee1284.as_deref(), Some("MDL:ZT411;"));
    }
}
