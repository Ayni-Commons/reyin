//! Network printers in the phone app: a printer typed in by its number address, printed to over
//! raw port 9100.
//!
//! The only way in is the person's own action: nothing here looks for printers or connects at app
//! start. The address is typed and judged by `network_printer` (a number, never a name; this
//! device or the person's own network; printer ports only on this device), the person chooses the
//! model (the app cannot ask a printer what it is), and the choice keeps both. A send judges the
//! kept address again, on the address it will dial, and the transport (`reyin_transport_tcp`)
//! judges every address it connects to once more. It connects, chunks and times out; this module
//! adds the choice and the sentences.
//!
//! One send is one connection and one write: the links are opened with `single_attempt`, so a
//! printer that closes the socket part way ends the send with a sentence instead of the transport
//! writing the rest of the job to a second connection. Nothing here retries, and the result says
//! "sent", never "printed": raw port 9100 has no answer to read.
//!
//! State ownership: the printer choice string (`tcp|<profile>|<host:port>`) is the one place a
//! chosen network printer is kept (the saved printer list files it like any other choice); this
//! module holds no printer state of its own beyond the form's text.

use std::net::SocketAddr;
use std::time::Duration;

use dioxus::prelude::*;
use reyin_model::device::DeviceProfile;
use reyin_model::transport::{
    DeviceAddress, PermissionKind, TransportError, TransportKind, TransportProvider,
};
use reyin_profiles::Catalog;
use reyin_transport_tcp::TcpProvider;

use crate::network_printer::{self, NetworkPrinterForm};
use crate::print::options::Adjust;
use crate::printer_picker::PrinterEntry;

/// How long sending one label may take, connecting included. The transport gives up on a
/// connection after 10 s and on a printer that takes nothing for 60 s; this is the end of both.
const SEND_TIME: Duration = Duration::from_secs(90);

/// The address kept for the printer is not one a label may go to (it was edited, or came from
/// somewhere else), judged again at the send.
pub(crate) const NOT_LOCAL: &str = "Reyin only prints to a printer on this device or your own network, and the address saved for this printer is not one, so this label was not sent. Choose the printer again.";
/// A port of this device that is not a printer port.
pub(crate) const PORT_NOT_ALLOWED: &str = "Reyin does not send to that port on this device, so this label was not sent. Use a printer port, or the address of the printer on your network.";
pub(crate) const NO_CONNECTION: &str = "Reyin could not connect to the printer, so this label was not sent. Check that the printer is on and on the same network as this device, and that its address and port are right.";
pub(crate) const NO_ANSWER: &str =
    "The printer did not answer in time, so this label was not sent.";
pub(crate) const NOT_ALLOWED: &str = "Reyin is not allowed to reach devices on your network, so this label was not sent. Allow it in the Settings app, then try again.";
pub(crate) const LOST: &str = "The connection to the printer was lost while the label was going out. It may have printed some of it, all of it or none. Reyin did not send it again: look at the printer before you try again.";
pub(crate) const STALLED: &str = "The printer stopped accepting the label and did not answer in time. It may have printed some of it. Reyin did not send it again: look at the printer before you try again.";
const NOT_MODEL: &str = "Choose the printer's model first.";

/// What a failure to connect is said as. Nothing had been written yet, so the label was not sent.
fn connect_reason(error: &TransportError) -> String {
    match error {
        TransportError::Permission(PermissionKind::LocalNetwork) => NOT_ALLOWED,
        TransportError::Timeout => NO_ANSWER,
        // The transport refused an address it was asked to dial (it judges what it connects to).
        TransportError::Io(io) if io.kind() == std::io::ErrorKind::InvalidInput => NOT_LOCAL,
        _ => NO_CONNECTION,
    }
    .to_string()
}

/// What a failure while writing is said as. Part of the label may be at the printer.
fn write_reason(error: &TransportError) -> String {
    match error {
        TransportError::Timeout => STALLED,
        _ => LOST,
    }
    .to_string()
}

/// The sentence after a label was written: "sent", never "printed". The printer on raw port 9100
/// does not answer.
fn sent_sentence(len: usize) -> String {
    format!(
        "Sent to the printer over the network ({len} bytes). The app cannot ask the printer whether the label came out: check it."
    )
}

/// The provider a phone sends with: real sockets, and no reconnect inside a write.
fn provider() -> TcpProvider {
    TcpProvider::new().single_attempt()
}

/// Writes `bytes` (one label) to the printer at `place`, over one connection.
async fn send_bytes(
    provider: &TcpProvider,
    place: SocketAddr,
    profile: &DeviceProfile,
    bytes: &[u8],
) -> Result<(), String> {
    // The address dialled is the one judged: the transport is given the text written from it.
    let address = DeviceAddress {
        kind: TransportKind::Tcp,
        address: network_printer::host_port(place),
    };
    let sent = async {
        let link = provider
            .open(&address, &profile.transport)
            .await
            .map_err(|error| connect_reason(&error))?;
        let wrote = link.write_all(bytes).await;
        let _ = link.close().await;
        wrote.map_err(|error| write_reason(&error))
    };
    match tokio::time::timeout(SEND_TIME, sent).await {
        Ok(done) => done,
        Err(_) => Err(STALLED.to_string()),
    }
}

/// Prints one label to the network printer `kept` (the part of its choice after the profile).
pub(crate) async fn print(
    kept: &str,
    profile: &'static DeviceProfile,
    png: &[u8],
    width_um: i32,
    length_um: i32,
    adjust: Adjust,
) -> Result<String, String> {
    // Judged again, on the place that is dialled, before any work is done: a choice that was
    // edited or came from elsewhere never went through the check made when it was typed.
    let place = network_printer::stored_destination(kept).map_err(|why| {
        if why == network_printer::LOOPBACK_PORT {
            PORT_NOT_ALLOWED
        } else {
            NOT_LOCAL
        }
        .to_string()
    })?;
    let bytes = crate::raster_job::encode_label(profile, png, width_um, length_um, adjust)?;
    send_bytes(&provider(), place, profile, &bytes).await?;
    Ok(sent_sentence(bytes.len()))
}

/// The profiles a network printer may be (the ones whose driver runs in the app), by name.
fn models() -> Vec<&'static DeviceProfile> {
    let mut found: Vec<_> = Catalog::builtin()
        .devices()
        .filter(|profile| crate::raster_job::driver_supported(&profile.driver))
        .collect();
    found.sort_by_key(|profile| (profile.vendor.to_lowercase(), profile.model.to_lowercase()));
    found
}

/// The printer choice for the printer at `kept` with the model `profile_id`.
fn choice_for(kept: &str, profile_id: &str) -> Result<String, &'static str> {
    let profile = Catalog::builtin()
        .device(profile_id)
        .filter(|profile| crate::raster_job::driver_supported(&profile.driver))
        .ok_or(NOT_MODEL)?;
    let place = network_printer::stored_destination(kept)?;
    Ok(crate::raster_job::tcp_choice(
        profile,
        &network_printer::host_port(place),
    ))
}

/// The address and model step of a network printer, and the printer already chosen.
#[component]
pub(crate) fn NetworkPrinters(
    mut choice: Signal<String>,
    printing: bool,
    on_choice: Option<EventHandler<String>>,
) -> Element {
    let mut pending = use_signal(|| None::<PrinterEntry>);
    let mut model = use_signal(String::new);
    let mut note = use_signal(String::new);
    let chosen = {
        let current = choice.read();
        crate::raster_job::profile_of_choice(&current)
            .zip(crate::raster_job::tcp_address_of_choice(&current))
            .map(|(profile, kept)| (profile, kept.to_string(), current.clone()))
    };
    rsx! {
        div { class: "printer-network",
            NetworkPrinterForm {
                id_prefix: "phone".to_string(),
                disabled: printing,
                on_add: move |entry: PrinterEntry| {
                    model.set(String::new());
                    note.set(String::new());
                    pending.set(Some(entry));
                },
            }
            if let Some(entry) = pending() {
                div { class: "printer-network-model",
                    p { class: "hint", "Printer at {entry.device.address}. Reyin cannot ask a printer what it is: choose its model, or the label may print wrong." }
                    label { class: "hint", r#for: "phone-network-model", "Printer model" }
                    select {
                        id: "phone-network-model",
                        disabled: printing,
                        onchange: move |e| model.set(e.value()),
                        option { value: "", "Choose the model" }
                        for profile in models() {
                            option { value: "{profile.id}", "{profile.vendor} {profile.model}" }
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: printing || model().is_empty(),
                        onclick: move |_| match choice_for(&entry.device.address, &model.read()) {
                            Ok(made) => {
                                choice.set(made.clone());
                                if let Some(commit) = on_choice { commit.call(made); }
                                pending.set(None);
                                note.set(String::new());
                            }
                            Err(why) => note.set(why.to_string()),
                        },
                        "Use this printer"
                    }
                }
            }
            if let Some((profile, kept, current)) = chosen {
                crate::print::discovery::BrowserUsbRow {
                    key: "{current}",
                    name: format!("{} {}", profile.vendor, profile.model),
                    detail: format!("Network · {kept}"),
                    selected: true,
                    disabled: printing,
                    on_select: move |()| {},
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
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    const PROFILE: &str = "generic-tspl-203-usb-0416-5011";

    fn profile() -> &'static DeviceProfile {
        Catalog::builtin().device(PROFILE).expect("profile")
    }

    /// A provider like the phone's, except that loopback is allowed on any port (the test's
    /// listener has a free one).
    fn local_provider() -> TcpProvider {
        TcpProvider::new_allowing_any_loopback_port().single_attempt()
    }

    #[tokio::test]
    async fn a_label_reaches_the_printer_whole_and_is_said_to_be_sent_not_printed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let place = listener.local_addr().expect("addr");
        let label: Vec<u8> = (0..50_000u32).map(|n| (n % 251) as u8).collect();
        let reader = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.expect("read");
            received
        });
        send_bytes(&local_provider(), place, profile(), &label)
            .await
            .expect("sent");
        assert_eq!(reader.await.expect("reader"), label, "every byte, in order");
        let said = sent_sentence(label.len());
        assert!(said.starts_with("Sent to the printer"), "{said}");
        assert!(!said.to_lowercase().contains("printed"), "{said}");
        assert!(said.contains("check it"), "{said}");
    }

    /// The printer closes the socket part way through a big job. The send ends with a sentence
    /// that says how, and nothing is written to a second connection.
    #[tokio::test]
    async fn a_link_dropped_midway_says_how_it_ended_and_is_not_tried_again() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let place = listener.local_addr().expect("addr");
        let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = accepted.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Takes a little of the job, then closes with the rest unread: a reset.
                let mut some = vec![0u8; 100_000];
                let _ = stream.read_exact(&mut some).await;
                drop(stream);
            }
        });
        let big = vec![0x5a; 16 * 1024 * 1024];
        let why = send_bytes(&local_provider(), place, profile(), &big)
            .await
            .expect_err("the link dropped");
        assert_eq!(why, LOST);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            accepted.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one connection, no second try"
        );
        assert!(!why.contains("Gone") && !why.contains("Io("), "{why}");
    }

    /// A printer that is not there is a plain sentence, and nothing was written.
    #[tokio::test]
    async fn a_printer_that_is_not_listening_is_a_plain_sentence() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let place = listener.local_addr().expect("addr");
        drop(listener);
        let why = send_bytes(&local_provider(), place, profile(), b"label")
            .await
            .expect_err("nobody listens");
        assert_eq!(why, NO_CONNECTION);
        assert!(why.contains("this label was not sent"), "{why}");
    }

    #[test]
    fn each_failure_is_a_sentence_that_says_what_happened_to_the_label() {
        for (error, wanted) in [
            (
                TransportError::Permission(PermissionKind::LocalNetwork),
                NOT_ALLOWED,
            ),
            (TransportError::Timeout, NO_ANSWER),
            (TransportError::Gone, NO_CONNECTION),
            (
                TransportError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "the printer address is not on a local network",
                )),
                NOT_LOCAL,
            ),
        ] {
            assert_eq!(connect_reason(&error), wanted, "{error:?}");
            assert!(wanted.contains("this label was not sent"), "{wanted}");
        }
        assert_eq!(write_reason(&TransportError::Gone), LOST);
        assert_eq!(write_reason(&TransportError::Timeout), STALLED);
        // A write that failed says it may have printed; it never says it was not sent.
        for text in [LOST, STALLED] {
            assert!(text.contains("did not send it again"), "{text}");
            assert!(!text.contains("was not sent"), "{text}");
        }
    }

    /// A choice kept with an address outside the network (edited, or carried over) is refused
    /// at the send, before any connection: the printer port of this device answers a listener
    /// that would show a connection, and none is made.
    #[tokio::test]
    async fn a_kept_address_outside_the_network_is_refused_at_send() {
        for far in [
            "8.8.8.8:9100",
            "169.254.169.254:80",
            "[2606:4700::1]:9100",
            "[::ffff:8.8.8.8]:9100",
            "printer.local:9100",
            "",
        ] {
            let why = print(
                far,
                profile(),
                b"not a picture",
                40_000,
                30_000,
                Adjust::default(),
            )
            .await
            .expect_err(far);
            assert_eq!(why, NOT_LOCAL, "{far}");
        }
        // This device takes printer ports only. The listener is on another port of this device;
        // it is never connected to.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let place = listener.local_addr().expect("addr");
        let why = print(
            &network_printer::host_port(place),
            profile(),
            b"not a picture",
            40_000,
            30_000,
            Adjust::default(),
        )
        .await
        .expect_err("not a printer port");
        assert_eq!(why, PORT_NOT_ALLOWED);
        let waited = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(waited.is_err(), "nothing connected");
    }

    #[test]
    fn the_models_are_the_profiles_the_app_can_drive_and_the_choice_keeps_the_address() {
        let listed = models();
        assert!(listed.iter().any(|profile| profile.id == PROFILE));
        assert!(
            listed
                .iter()
                .all(|profile| crate::raster_job::driver_supported(&profile.driver))
        );
        let made = choice_for("192.168.1.50:9100", PROFILE).expect("choice");
        assert_eq!(made, format!("tcp|{PROFILE}|192.168.1.50:9100"));
        assert_eq!(
            crate::raster_job::profile_of_choice(&made).map(|p| p.id.as_str()),
            Some(PROFILE)
        );
        // A model the app cannot drive, an unknown one, or no model is never chosen; nor is
        // an address that is not the text the app writes.
        let other = Catalog::builtin()
            .devices()
            .find(|profile| !crate::raster_job::driver_supported(&profile.driver))
            .expect("a profile for another language");
        for model in [other.id.as_str(), "nope", ""] {
            assert_eq!(choice_for("192.168.1.50:9100", model), Err(NOT_MODEL));
        }
        assert!(choice_for("8.8.8.8:9100", PROFILE).is_err());
        assert!(choice_for("printer.local:9100", PROFILE).is_err());
    }

    /// Showing the picker only offers the form: nothing is connected to, and a chosen network
    /// printer is shown with its model and address.
    #[test]
    fn the_picker_offers_the_form_and_shows_the_chosen_network_printer() {
        fn empty() -> Element {
            let choice = use_signal(String::new);
            rsx! { NetworkPrinters { choice, printing: false, on_choice: None } }
        }
        let mut dom = VirtualDom::new(empty);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Printer address"), "{html}");
        assert!(!html.contains("Printer model"), "{html}");
        assert!(
            !html.contains("hint\" role"),
            "no note before the person asks: {html}"
        );

        fn chosen() -> Element {
            let choice = use_signal(|| {
                crate::raster_job::tcp_choice(
                    Catalog::builtin().device(PROFILE).expect("profile"),
                    "192.168.1.50:9100",
                )
            });
            rsx! { NetworkPrinters { choice, printing: false, on_choice: None } }
        }
        let mut dom = VirtualDom::new(chosen);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Network · 192.168.1.50:9100"), "{html}");
    }
}
