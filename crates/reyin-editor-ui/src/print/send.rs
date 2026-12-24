//! The one send path: a rendered label to the chosen target. The Print screen
//! and the print queue both call [`send`], so a queued job leaves the app
//! exactly as a single print does (same picture, same size, same adjustments).
//!
//! A job with several copies is the same single-label job sent again, one after
//! another: the bytes of each copy are those of a one-copy print.
//!
//! On the desktop every send first waits for running printer searches to end
//! and then holds the transports until it returns (`print::wire`).

use crate::print::options::{Adjust, PrintTransport};
use crate::print::status::{SendOrigin, SendOutcome, SendResult};

/// The Simulator's choice value.
pub(crate) const SIM: &str = "sim";

/// Where the chosen target sends the job, for real headings.
pub(crate) fn origin_of(choice: &str) -> SendOrigin {
    #[cfg(feature = "desktop")]
    {
        if choice == SIM {
            SendOrigin::Simulator
        } else {
            SendOrigin::Printer
        }
    }
    #[cfg(not(feature = "desktop"))]
    {
        if crate::raster_job::profile_of_choice(choice).is_some() {
            SendOrigin::Printer
        } else {
            SendOrigin::Server
        }
    }
}

/// How the chosen target receives the job, for the options support rules.
pub(crate) fn transport_of(choice: &str) -> PrintTransport {
    #[cfg(feature = "desktop")]
    {
        let _ = choice;
        PrintTransport::Desktop
    }
    #[cfg(not(feature = "desktop"))]
    {
        if crate::raster_job::profile_of_choice(choice).is_none() {
            PrintTransport::WebServer
        } else if crate::raster_job::ble_id_of_choice(choice).is_some() {
            PrintTransport::WebBluetooth
        } else if crate::raster_job::tcp_address_of_choice(choice).is_some() {
            PrintTransport::WebNetwork
        } else {
            PrintTransport::WebUsb
        }
    }
}

/// Whether the choice is a web print server (the browser build only).
pub(crate) fn is_server(choice: &str) -> bool {
    !cfg!(feature = "desktop") && origin_of(choice) == SendOrigin::Server
}

/// Whether the app has no way to ask the chosen target if it is ready: a web print server, or a
/// network printer reached by its address (the app never searches for one). Its state is "Not
/// checked", not "Ready".
pub(crate) fn cannot_be_asked(choice: &str) -> bool {
    is_server(choice) || is_network_printer(choice)
}

/// A printer reached by its address (the app on a phone and in a browser; the desktop app has no
/// such choice).
#[cfg(not(feature = "desktop"))]
fn is_network_printer(choice: &str) -> bool {
    crate::raster_job::tcp_address_of_choice(choice).is_some()
}

#[cfg(feature = "desktop")]
fn is_network_printer(_choice: &str) -> bool {
    false
}

// ---- Desktop: real printers + the simulator -------------------------------------------------

/// Send one rendered label to `target`. `calibrate`: the printer offers "Calibrate for this
/// roll" for the label's stock, which the stop advice then names.
#[cfg(feature = "desktop")]
pub(crate) async fn send(
    target: String,
    png: std::sync::Arc<[u8]>,
    w: i32,
    l: i32,
    adjust: Adjust,
    calibrate: bool,
) -> Result<SendResult, String> {
    // Every copy of every job comes through here: wait until no printer search
    // is using the transports, then own them until this copy returns.
    if !crate::print::wire::wait_for_searches().await {
        return Err(crate::print::wire::SEARCH_DID_NOT_END.to_string());
    }
    let sending = crate::print::wire::SendInFlight::start();
    tokio::task::spawn_blocking(move || {
        let _sending = sending;
        if target == SIM {
            if !cfg!(debug_assertions) {
                return Err("The simulator is only available in development builds.".into());
            }
            reyin_fake::print_to_fake(&png).map_err(|e| e.to_string())?;
            Ok(SendResult {
                origin: SendOrigin::Simulator,
                outcome: SendOutcome::Sent {
                    detail: "Sent to the simulator. No real printer was used.".to_string(),
                },
            })
        } else {
            let outcome = crate::real_print::print(&target, &png, w, l, adjust)?;
            Ok(crate::print::status::from_outcome(&outcome, calibrate))
        }
    })
    .await
    .map_err(|e| format!("print task failed: {e}"))?
}

// ---- Web: WebUSB or a print server ----------------------------------------------------------

/// Send one rendered label to `target`.
#[cfg(not(feature = "desktop"))]
pub(crate) async fn send(
    target: String,
    png: std::sync::Arc<[u8]>,
    w: i32,
    l: i32,
    adjust: Adjust,
    usb: Option<&crate::web_print::UsbSelection>,
) -> Result<SendResult, String> {
    #[cfg(kind_mobile)]
    if let (Some(profile), Some(id)) = (
        crate::raster_job::profile_of_choice(&target),
        crate::raster_job::ble_id_of_choice(&target),
    ) {
        let detail = crate::mobile_ble::print(id, profile, &png, w, l, adjust).await?;
        return Ok(SendResult {
            origin: SendOrigin::Printer,
            outcome: SendOutcome::Sent { detail },
        });
    }
    // A network printer, reached by its address: the phone app only. The address is judged again
    // inside `print`, on the place it dials.
    if let (Some(profile), Some(address)) = (
        crate::raster_job::profile_of_choice(&target),
        crate::raster_job::tcp_address_of_choice(&target),
    ) {
        #[cfg(kind_mobile)]
        {
            let detail = crate::mobile_tcp::print(address, profile, &png, w, l, adjust).await?;
            return Ok(SendResult {
                origin: SendOrigin::Printer,
                outcome: SendOutcome::Sent { detail },
            });
        }
        #[cfg(not(kind_mobile))]
        {
            let _ = (profile, address);
            return Err("This page cannot print to a network printer by its address.".to_string());
        }
    }
    if let Some(profile) = crate::raster_job::profile_of_choice(&target) {
        let detail = crate::web_print::print_usb(usb, profile, &png, w, l, adjust).await?;
        return Ok(SendResult {
            origin: SendOrigin::Printer,
            outcome: SendOutcome::Sent { detail },
        });
    }
    let endpoint = crate::web_print::print_endpoint(&target).ok_or_else(|| {
        "Press Choose a printer, or enter a print server address under Advanced.".to_string()
    })?;
    let state = crate::web_print::post_png(&endpoint, &png).await?;
    Ok(SendResult {
        origin: SendOrigin::Server,
        outcome: SendOutcome::Reported {
            detail: if state.is_empty() {
                "The print server accepted the label.".to_string()
            } else {
                format!("The print server reported: {state}.")
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "desktop")]
    #[test]
    fn a_simulator_target_has_a_simulator_origin() {
        assert_eq!(origin_of("sim"), SendOrigin::Simulator);
        assert_eq!(origin_of("n|usb:1"), SendOrigin::Printer);
        assert!(!is_server("n|usb:1"));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn the_send_waits_for_searches_before_it_touches_the_transports() {
        let source = include_str!("send.rs");
        let start = source.find("pub(crate) async fn send(").expect("send");
        let body = &source[start..];
        let wait = body.find("wait_for_searches().await").expect("wait");
        let own = body.find("SendInFlight::start()").expect("own");
        let blocking = body.find("spawn_blocking").expect("blocking");
        assert!(wait < own && own < blocking);
        // Nothing awaits between "the searches ended" and "this send owns them".
        assert!(!body[wait + 25..own].contains(".await"));
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_server_target_has_a_server_origin() {
        assert_eq!(origin_of("http://127.0.0.1:8632"), SendOrigin::Server);
        assert!(is_server("http://127.0.0.1:8632"));
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_network_choice_has_its_own_transport_and_is_a_printer() {
        let choice = "tcp|generic-tspl-203-usb-0416-5011|192.168.1.50:9100";
        assert_eq!(transport_of(choice), PrintTransport::WebNetwork);
        assert_eq!(origin_of(choice), SendOrigin::Printer);
        assert!(!is_server(choice));
    }

    /// Nothing asks a print server or a network printer whether it is ready (a network printer
    /// is never searched for), so neither is ever called "Ready".
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_server_and_a_network_printer_cannot_be_asked_but_a_usb_one_can() {
        assert!(cannot_be_asked("http://127.0.0.1:8632"));
        assert!(cannot_be_asked(
            "tcp|generic-tspl-203-usb-0416-5011|192.168.1.50:9100"
        ));
        assert!(!cannot_be_asked("usb|generic-tspl-203"));
    }

    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_bluetooth_choice_has_its_own_transport() {
        assert_eq!(transport_of("usb|generic-tspl-203"), PrintTransport::WebUsb);
        assert_eq!(
            transport_of("ble|generic-tspl-203|A1B2"),
            PrintTransport::WebBluetooth
        );
        assert_eq!(
            transport_of("http://127.0.0.1:8632"),
            PrintTransport::WebServer
        );
    }
}
