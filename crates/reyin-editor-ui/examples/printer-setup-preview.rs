//! Fake-only walkthrough of the actual parent picker and setup component.
//! No providers, discovery, permissions or hardware are constructed.
use dioxus::prelude::*;
use reyin_editor_ui::printer_picker::{PrinterEntry, PrinterPickerView, encode_choice_for};
use reyin_model::{
    device::{CandidateEvidence, IdentificationCandidate},
    transport::{DeviceAddress, DeviceIds, TransportKind},
};
fn fake(known: bool) -> PrinterEntry {
    PrinterEntry {
        id: if known { "fake-b" } else { "fake-a" }.into(),
        scan_bluetooth: true,
        name: if known {
            "Recognized fake printer B"
        } else {
            "BlueTooth Printer (fake A)"
        }
        .into(),
        address: if known { "fake-usb-b" } else { "fake-ble-a" }.into(),
        device: DeviceAddress {
            kind: if known {
                TransportKind::Usb
            } else {
                TransportKind::Ble
            },
            address: if known { "fake-usb-b" } else { "fake-ble-a" }.into(),
        },
        needs_setup: !known,
        profile_id: if known { "generic-zpl-203" } else { "unknown" }.into(),
        ids: DeviceIds {
            bt_name: (!known).then(|| "BlueTooth Printer".into()),
            usb_manufacturer: Some("Example brand".into()),
            usb_product: Some("<unverified product>".into()),
            ..Default::default()
        },
        // Mirrors the pure core ranking regression for a hint-only factory name.
        // This web-only fixture constructs no transport provider or core manager.
        candidates: if known {
            vec![IdentificationCandidate {
                profile_id: "generic-zpl-203".into(),
                evidence: vec![CandidateEvidence::Ieee1284Command],
                identity: None,
            }]
        } else {
            std::iter::once(IdentificationCandidate {
                profile_id: "generic-tspl-203-usb-0416-5011".into(),
                evidence: vec![CandidateEvidence::CatalogMatch { score: 20 }],
                identity: None,
            })
            .chain(
                [
                    "generic-cpcl-203",
                    "generic-epl-203",
                    "generic-escpos-58mm",
                    "generic-escpos-80mm",
                    "generic-tspl-203",
                    "generic-zpl-203",
                    "generic-zpl-300",
                ]
                .into_iter()
                .map(|id| IdentificationCandidate {
                    profile_id: id.into(),
                    evidence: vec![CandidateEvidence::GenericFallback],
                    identity: None,
                }),
            )
            .collect()
        },
    }
}
const CSS: &str = concat!(
    include_str!("../src/styles/tokens.css"),
    include_str!("../src/styles/shell.css"),
    include_str!("../src/styles/canvas.css"),
    include_str!("../src/styles/inspector.css"),
    include_str!("../src/styles/library.css"),
    include_str!("../src/styles/print.css"),
);
// Read the actual stylesheet's two palettes, keeping this test override local.
fn palette(dark: bool) -> String {
    let source = CSS
        .lines()
        .nth(usize::from(dark))
        .expect("stylesheet palette line");
    let values = source
        .split(":root {")
        .nth(1)
        .expect("root palette")
        .split('}')
        .next()
        .expect("palette values");
    format!(":root {{{values}}}")
}
#[component]
fn Preview() -> Element {
    let mut entries = use_signal(|| vec![fake(false), fake(true)]);
    let mut selected = use_signal(|| "sim".to_string());
    let mut bluetooth = use_signal(|| true);
    let scanning = use_signal(|| false);
    let mut note = use_signal(|| "Fake scan completed; Bluetooth was included.".to_string());
    let mut dark = use_signal(|| false);
    let mut narrow = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut epoch = use_signal(|| 0usize);
    let width = if narrow() { "360px" } else { "900px" };
    let committed = if selected() == "sim" {
        "Simulator".into()
    } else {
        format!("{:?}", selected())
    };
    rsx! {
        style { "{CSS}" } style { "{palette(dark())}" }
        main { style: "width:{width};max-width:100%;margin:24px auto;padding:16px",
            h1 { "Printer setup preview" }
            p { "Fake devices only. No discovery or hardware access." }
            p { id: "committed", style: "overflow-wrap:anywhere", "Current choice: {committed}" }
            label { input { r#type: "checkbox", checked: dark(), onchange: move |e| dark.set(e.checked()) } " Dark palette (preview only)" }
            label { input { r#type: "checkbox", checked: narrow(), onchange: move |e| narrow.set(e.checked()) } " Narrow container (preview only)" }
            label { input { r#type: "checkbox", checked: busy(), onchange: move |e| busy.set(e.checked()) } " Simulate busy state (preview only)" }
            div { style: "display:flex;flex-wrap:wrap;gap:8px",
                button { onclick: move |_| { entries.set(vec![fake(false), fake(true)]); selected.set("sim".into()); bluetooth.set(true); note.set("Fake scan completed; Bluetooth was included.".into()); epoch += 1; }, "Reset fake devices" }
                button { onclick: move |_| selected.set(encode_choice_for(&fake(true))), "Apply saved setup B" }
                button { onclick: move |_| {
                    let mut named = fake(false);
                    named.name = "TSC TE210 (fake strong candidate)".into();
                    named.ids = DeviceIds { usb_product: Some("Observed product string (fake)".into()), ..Default::default() };
                    named.candidates.insert(0, IdentificationCandidate { profile_id: "tsc-te210-203".into(), evidence: vec![CandidateEvidence::CatalogMatch { score: 90 }], identity: None });
                    entries.set(vec![named, fake(true)]); epoch += 1;
                }, "Show strong named candidate (fake)" }
            }
            PrinterPickerView { key: "{epoch}", choice: selected, entries, bluetooth, scanning, printing: busy(), note,
                on_search: move |_| { entries.set(vec![fake(false), fake(true)]); note.set("Fake scan replaced observations. No hardware accessed.".into()); },
            }
        }
    }
}
fn main() {
    dioxus::launch(Preview);
}
