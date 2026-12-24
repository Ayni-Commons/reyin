//! Bluetooth printers in the phone app: looking for them and printing to one.
//!
//! The only way in is the person's own action: nothing here runs at app start, and the first
//! request to the native host is what makes the phone (iOS or Android) ask for the Bluetooth
//! permission. A refusal, or
//! Bluetooth being off, ends in one plain sentence ([`reason`]); the print server of the same
//! picker is untouched. The transport core (`reyin_transport_ble`) chunks and paces the writes;
//! this module adds only the choice and the sentences.
//!
//! State ownership: the printer choice string (`ble|<profile>|<Bluetooth id>`) is the one place
//! a chosen Bluetooth printer is kept; the Bluetooth host is installed once by `main`
//! (`mobile_native::install_ble`) and owns the radio sessions.

use std::sync::Arc;
use std::time::Duration;

use dioxus::prelude::*;
use reyin_model::device::DeviceProfile;
use reyin_model::transport::{
    DeviceAddress, PermissionKind, TransportError, TransportKind, TransportProvider,
};
use reyin_transport_ble::{BleProvider, HostBackend, HostBle};

use crate::print::options::Adjust;

use crate::print::bluetooth_look::{self, LOOKING, NO_ANSWER, NO_ANSWER_NEXT};

/// How long sending one label may take, connecting included (a printer that is not heard at
/// once is looked for before the one retry).
const SEND_TIME: Duration = Duration::from_secs(90);

const NOT_HERE: &str = "Bluetooth is not available in this app.";
const NONE_FOUND: &str =
    "No Bluetooth printer found. Switch the printer on, keep it close, and look again.";

/// A Bluetooth printer the app can print to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Found {
    pub(crate) name: String,
    /// The printer choice that selects it.
    pub(crate) choice: String,
}

fn provider(host: Arc<dyn HostBle>) -> BleProvider {
    BleProvider::with_backend(Arc::new(HostBackend::new(host)))
}

/// The sentence for a Bluetooth failure. `looking` is a search; otherwise a print.
fn reason(error: &TransportError, looking: bool) -> String {
    if !looking
        && matches!(
            error,
            TransportError::Gone | TransportError::Timeout | TransportError::Pipe(_)
        )
    {
        return format!("{NO_ANSWER} {NO_ANSWER_NEXT}");
    }
    match error {
        TransportError::Permission(PermissionKind::Bluetooth) => not_allowed(cfg!(target_os = "android")),
        TransportError::Gone if looking => "Bluetooth is off. Turn it on, then look again.",
        TransportError::Timeout => "Bluetooth did not answer in time. Try again.",
        TransportError::Unsupported => "This Bluetooth device does not offer the printer service its profile expects. Check that you chose the right printer.",
        TransportError::Busy(_) => "Bluetooth is busy. Try again in a moment.",
        _ => "Bluetooth could not be used this time. Try again.",
    }
    .to_string()
}

/// The sentence for a refused Bluetooth permission. Android's Settings app lists that permission
/// as "Nearby devices"; iOS calls it Bluetooth.
fn not_allowed(android: bool) -> &'static str {
    if android {
        "Reyin is not allowed to use Bluetooth. Allow Nearby devices for Reyin in the Settings app, then look again."
    } else {
        "Reyin is not allowed to use Bluetooth. Allow it for Reyin in the Settings app, then look again."
    }
}

/// The printers one round of `listen` finds that this app can drive, or why the round failed.
async fn look_round(provider: &BleProvider, listen: Duration) -> Result<Vec<Found>, String> {
    let devices = provider
        .discover(listen)
        .await
        .map_err(|error| reason(&error, true))?;
    Ok(devices
        .into_iter()
        .filter_map(|device| {
            let profile = crate::raster_job::sure_profile(&device.ids)?;
            let id = device.address.address.strip_prefix("ble:")?;
            Some(Found {
                name: device.ids.bt_name.unwrap_or_else(|| profile.id.clone()),
                choice: crate::raster_job::ble_choice(profile, id),
            })
        })
        .collect())
}

/// The printers `provider` finds over one look (see [`bluetooth_look`]), or the reason it could
/// not look. `on_round` gets the list after each round, so printers are listed as they appear.
async fn look(
    provider: &BleProvider,
    on_round: impl FnMut(&[Found]),
) -> Result<Vec<Found>, String> {
    bluetooth_look::look_in_rounds(
        |listen| look_round(provider, listen),
        |a: &Found, b: &Found| a.choice == b.choice,
        on_round,
    )
    .await
}

/// Sends the bytes of one label to the Bluetooth printer `id`.
async fn send_bytes(
    provider: &BleProvider,
    id: &str,
    profile: &DeviceProfile,
    bytes: &[u8],
) -> Result<(), String> {
    let address = DeviceAddress {
        kind: TransportKind::Ble,
        address: format!("ble:{id}"),
    };
    let sent = async {
        let link = provider.open(&address, &profile.transport).await?;
        let wrote = link.write_all(bytes).await;
        let _ = link.close().await;
        wrote
    };
    match tokio::time::timeout(SEND_TIME, sent).await {
        Ok(done) => done.map_err(|error| reason(&error, false)),
        Err(_) => Err(reason(&TransportError::Timeout, false)),
    }
}

/// Prints one label to the Bluetooth printer `id` (the part of its choice after the profile).
pub(crate) async fn print(
    id: &str,
    profile: &'static DeviceProfile,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
) -> Result<String, String> {
    let host = crate::mobile_native::ble().ok_or(NOT_HERE)?;
    let bytes = crate::raster_job::encode_label(profile, png, width_um, length_um, adjust)?;
    send_bytes(&provider(host), id, profile, &bytes).await?;
    Ok(format!(
        "Sent to the printer over Bluetooth ({} bytes). The app cannot ask the printer whether the label came out: check it.",
        bytes.len()
    ))
}

/// The "Look for Bluetooth printers" action and what it found.
#[component]
pub(crate) fn BluetoothPrinters(
    mut choice: Signal<String>,
    printing: bool,
    on_choice: Option<EventHandler<String>>,
) -> Element {
    let mut looking = use_signal(|| false);
    let mut found = use_signal(Vec::<Found>::new);
    let mut note = use_signal(String::new);
    let look_now = move |_| {
        looking.set(true);
        note.set(LOOKING.into());
        spawn(async move {
            let outcome = match crate::mobile_native::ble() {
                Some(host) => look(&provider(host), |so_far| found.set(so_far.to_vec())).await,
                None => Err(NOT_HERE.to_string()),
            };
            match outcome {
                Ok(list) => {
                    note.set(if list.is_empty() {
                        NONE_FOUND.into()
                    } else {
                        String::new()
                    });
                    found.set(list);
                }
                Err(why) => {
                    note.set(why);
                    found.set(Vec::new());
                }
            }
            looking.set(false);
        });
    };
    rsx! {
        div { class: "printer-bluetooth",
            button { disabled: printing || looking(), onclick: look_now, "Look for Bluetooth printers" }
            for printer in found.read().iter().cloned() {
                crate::print::discovery::BrowserUsbRow {
                    key: "{printer.choice}",
                    name: printer.name.clone(),
                    detail: "Bluetooth",
                    selected: *choice.read() == printer.choice,
                    disabled: printing,
                    on_select: move |()| {
                        choice.set(printer.choice.clone());
                        if let Some(commit) = on_choice { commit.call(printer.choice.clone()); }
                    },
                }
            }
            if !note.read().is_empty() {
                p { class: "hint", role: "status", "{note}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use reyin_transport_ble::{
        DiscoveredPeripheral, GattCharacteristic, GattProperties, GattService, HostConnection,
        MockBackend, MockDeviceSpec,
    };
    use uuid::Uuid;

    const NORDIC: Uuid = Uuid::from_u128(0x6e400001b5a3f393e0a9e50e24dcca9e);

    fn characteristic(id: u128, properties: GattProperties) -> GattCharacteristic {
        GattCharacteristic {
            uuid: Uuid::from_u128(id),
            properties,
        }
    }

    /// A printer that advertises a name the catalogue knows (TSC TE210, a TSPL printer).
    fn scripted() -> MockBackend {
        scripted_every(None)
    }

    /// [`scripted`] with the printer advertising once every `every` (`None`: all the time).
    fn scripted_every(every: Option<Duration>) -> MockBackend {
        let write = GattProperties {
            write: true,
            ..GattProperties::default()
        };
        let notify = GattProperties {
            notify: true,
            ..GattProperties::default()
        };
        let gatt = vec![GattService {
            uuid: NORDIC,
            characteristics: vec![
                characteristic(0x6e400002b5a3f393e0a9e50e24dcca9e, write),
                characteristic(0x6e400003b5a3f393e0a9e50e24dcca9e, notify),
            ],
        }];
        let mut printer = MockDeviceSpec::new("printer-1", gatt);
        printer.name = Some("TE210-4F2A".into());
        printer.advertised_services = vec![NORDIC];
        printer.advertise_every = every;
        let mut bulb = MockDeviceSpec::new("bulb-1", Vec::new());
        bulb.name = Some("Smart Bulb".into());
        MockBackend::new(vec![printer, bulb])
    }

    /// A native host that answers every request with one error.
    struct Refuses(fn() -> TransportError);

    #[async_trait]
    impl HostBle for Refuses {
        async fn scan(
            &self,
            _: &[Uuid],
            _: Duration,
        ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
            Err((self.0)())
        }
        async fn connect(&self, _: &str) -> Result<Arc<dyn HostConnection>, TransportError> {
            Err((self.0)())
        }
    }

    #[tokio::test]
    async fn a_printer_is_found_chosen_and_sent_in_chunks() {
        let backend = scripted();
        let provider = BleProvider::with_backend(Arc::new(backend.clone()));
        let found = look(&provider, |_| {}).await.expect("found");
        // The bulb is not a printer the app knows; the printer carries its own choice.
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "TE210-4F2A");
        let choice = found[0].choice.clone();
        let profile = crate::raster_job::profile_of_choice(&choice).expect("profile");
        assert_eq!(
            crate::raster_job::ble_id_of_choice(&choice),
            Some("printer-1")
        );

        let job = vec![0x5a; 1000];
        send_bytes(&provider, "printer-1", profile, &job)
            .await
            .expect("sent");
        let writes = backend.recorded_writes("printer-1");
        let sent: Vec<u8> = writes.iter().flat_map(|w| w.data.clone()).collect();
        assert_eq!(sent, job, "every byte arrives, in order");
        assert!(writes.len() > 1, "more than one write");
        assert!(
            writes.iter().all(|w| w.data.len() <= 182),
            "none past the payload size"
        );
        assert!(
            !backend.is_connected("printer-1"),
            "the link is closed after the label"
        );
    }

    /// A printer chosen while Bluetooth was allowed, printed to after the permission was refused
    /// (in the Settings app, or by a "Don't allow" when the question shows again): the print ends
    /// in the permission sentence, never in a printer fault or an error code.
    #[tokio::test]
    async fn printing_to_a_chosen_printer_after_a_refusal_names_the_permission() {
        let found = look(&BleProvider::with_backend(Arc::new(scripted())), |_| {})
            .await
            .expect("found while allowed");
        let choice = found[0].choice.clone();
        let profile = crate::raster_job::profile_of_choice(&choice).expect("profile");
        let id = crate::raster_job::ble_id_of_choice(&choice).expect("a Bluetooth choice");

        let refused = provider(Arc::new(Refuses(|| {
            TransportError::Permission(PermissionKind::Bluetooth)
        })));
        let why = send_bytes(&refused, id, profile, b"label")
            .await
            .expect_err("nothing is printed");
        assert_eq!(why, not_allowed(cfg!(target_os = "android")));
    }

    /// A printer that advertises every 3 s (and every 10 s) is listed by one look, then printed
    /// to twice. Each print starts after the phone has forgotten it (a later scan, an app
    /// restart): the transport looks for it and connects on its next advertisement.
    #[tokio::test(start_paused = true)]
    async fn a_slow_printer_is_found_then_printed_to_twice() {
        for every in [Duration::from_secs(3), Duration::from_secs(10)] {
            let backend = scripted_every(Some(every));
            let provider = BleProvider::with_backend(Arc::new(backend.clone()));
            let mut rounds = Vec::new();
            let found = look(&provider, |so_far| rounds.push(so_far.len()))
                .await
                .expect("found");
            assert_eq!(found.len(), 1, "every {every:?}");
            assert_eq!(
                rounds.len(),
                bluetooth_look::ROUNDS,
                "the list is shown after each round"
            );
            let profile = crate::raster_job::profile_of_choice(&found[0].choice).expect("profile");
            for print in 1..=2 {
                backend.forget_seen();
                send_bytes(&provider, "printer-1", profile, b"label")
                    .await
                    .unwrap_or_else(|why| panic!("print {print} every {every:?}: {why}"));
            }
        }
    }

    /// A printer that is switched off is told in plain words, never as an error code.
    #[tokio::test(start_paused = true)]
    async fn a_printer_that_does_not_answer_is_a_plain_reason() {
        let backend = scripted_every(Some(Duration::from_secs(3)));
        let provider = BleProvider::with_backend(Arc::new(backend));
        let profile =
            crate::raster_job::profile_of_choice("usb|generic-tspl-203").expect("profile");
        let why = send_bytes(&provider, "switched-off", profile, b"x")
            .await
            .expect_err("no print");
        assert_eq!(
            why,
            "The printer did not answer over Bluetooth. Make sure it is on and nearby, then try again."
        );
    }

    #[test]
    fn the_permission_sentence_names_the_setting_of_each_phone() {
        assert_eq!(
            not_allowed(false),
            "Reyin is not allowed to use Bluetooth. Allow it for Reyin in the Settings app, then look again."
        );
        assert_eq!(
            not_allowed(true),
            "Reyin is not allowed to use Bluetooth. Allow Nearby devices for Reyin in the Settings app, then look again."
        );
    }

    #[tokio::test]
    async fn a_refusal_or_bluetooth_off_is_a_plain_reason() {
        for (error, wanted) in [
            (
                (|| TransportError::Permission(PermissionKind::Bluetooth))
                    as fn() -> TransportError,
                "not allowed to use Bluetooth",
            ),
            (|| TransportError::Gone, "Bluetooth is off"),
            (|| TransportError::Timeout, "did not answer"),
        ] {
            let provider = provider(Arc::new(Refuses(error)));
            let why = look(&provider, |_| {}).await.expect_err("no list");
            assert!(why.contains(wanted), "{why}");
            assert!(
                !why.contains("Permission(") && !why.contains("Gone"),
                "{why}"
            );
            let profile =
                crate::raster_job::profile_of_choice("usb|generic-tspl-203").expect("profile");
            let why = send_bytes(&provider, "printer-1", profile, b"x")
                .await
                .expect_err("no print");
            assert!(!why.is_empty() && !why.contains("Permission("), "{why}");
        }
    }

    #[test]
    fn a_bluetooth_choice_names_its_profile_and_its_printer() {
        let profile =
            crate::raster_job::profile_of_choice("usb|generic-tspl-203").expect("profile");
        let choice = crate::raster_job::ble_choice(profile, "A1B2-C3");
        assert_eq!(
            crate::raster_job::profile_of_choice(&choice).map(|p| &p.id),
            Some(&profile.id)
        );
        assert_eq!(
            crate::raster_job::ble_id_of_choice(&choice),
            Some("A1B2-C3")
        );
        assert_eq!(
            crate::raster_job::ble_id_of_choice("usb|generic-tspl-203"),
            None
        );
    }

    /// Showing the picker only offers the action: nothing is asked of Bluetooth until it is used.
    #[test]
    fn the_picker_offers_the_action_and_asks_nothing_when_it_opens() {
        fn picker() -> Element {
            let choice = use_signal(String::new);
            rsx! { BluetoothPrinters { choice, printing: false, on_choice: None } }
        }
        let mut dom = VirtualDom::new(picker);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Look for Bluetooth printers"), "{html}");
        assert!(
            !html.contains("hint"),
            "no note before the person asks: {html}"
        );
        assert!(
            crate::mobile_native::ble().is_none(),
            "no host was needed to show it"
        );
    }
}
