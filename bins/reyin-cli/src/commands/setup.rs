//! `reyin setup`: inspect, list and apply printer setup without printing.

use std::process::ExitCode;
use std::time::Duration;

use clap::ArgMatches;
use serde_json::{Value, json};

use crate::Global;
use crate::commands::printers::printer_json;
use crate::device;
use crate::output;
use crate::parse;

/// `reyin setup <inspect|list|apply>`.
pub(crate) async fn run(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let Some((name, args)) = sub.subcommand() else {
        return Ok(output::usage(global.json, "a setup subcommand is required"));
    };
    match name {
        "inspect" => inspect(global, args).await,
        "list" => list(global).await,
        "apply" => apply(global, args).await,
        other => Ok(output::usage(
            global.json,
            &format!("unknown setup subcommand {other:?}"),
        )),
    }
}

/// The setup documents add the transport and the exact address the transports
/// use; `discover` keeps its existing printer shape.
pub(crate) fn setup_printer_json(printer: &reyin::PrinterInfo) -> Value {
    let mut value = printer_json(printer);
    value["transport"] = serde_json::to_value(printer.address.kind).unwrap_or(Value::Null);
    value["address"] = json!(printer.address.address);
    value
}

/// One discovery pass with ranked candidates. It registers nothing by hand and
/// prints nothing; discovery records devices in the journal, like `discover`.
async fn inspect(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let transport = sub.get_one::<String>("transport").map(String::as_str);
    let manager = device::manager(global, transport).await?;
    let timeout = match sub.get_one::<String>("timeout") {
        Some(text) => parse::parse_seconds(text, "--timeout")?,
        None => 5,
    };
    let results = manager
        .discover_with_candidates(Duration::from_secs(timeout))
        .await?;
    if global.json {
        let printers = results
            .iter()
            .map(|result| {
                let mut printer = setup_printer_json(&result.printer);
                printer["candidates"] = Value::Array(
                    result
                        .candidates
                        .iter()
                        .map(candidate_json)
                        .collect::<Vec<_>>(),
                );
                printer
            })
            .collect::<Vec<_>>();
        output::json_document(&json!({ "printers": printers }));
    } else if results.is_empty() {
        println!("no printers found");
    } else {
        for result in &results {
            println!(
                "{}\t{}\t{}",
                result.printer.id.0,
                printable(&result.printer.name),
                transport_address(&result.printer.address)
            );
            for candidate in &result.candidates {
                println!("  {}", candidate_human(candidate));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Registered printers from the journal. The manager has no transport providers,
/// so this cannot discover or probe; core startup recovery still runs.
async fn list(global: &Global) -> Result<ExitCode, reyin::Error> {
    let manager = device::journal_manager(global).await?;
    let printers = manager.printers().await;
    if global.json {
        output::json_document(&json!({
            "printers": printers.iter().map(setup_printer_json).collect::<Vec<_>>()
        }));
    } else if printers.is_empty() {
        println!("no printers registered");
    } else {
        for printer in &printers {
            println!(
                "{}\t{}\t{}\t{}\t{:?}",
                printer.id.0,
                printable(&printer.name),
                printable(&printer.profile_id),
                transport_address(&printer.address),
                printer.state
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Register a printer by explicit address and profile. Nothing is printed,
/// probed or calibrated; only the journal row is written, and an existing row at
/// the same address is updated.
async fn apply(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let profile = sub.get_one::<String>("profile").expect("required");
    let address = sub.get_one::<String>("address").expect("required").trim();
    let transport = sub.get_one::<String>("transport").expect("required");
    if profile.trim().is_empty() {
        return Err(parse::usage("--profile must not be empty"));
    }
    if address.is_empty() {
        return Err(parse::usage("--address must not be empty"));
    }
    let Some(kinds) = parse::parse_transport(transport)? else {
        return Err(parse::usage(
            "--transport must name one transport kind, not all",
        ));
    };
    let Some(kind) = kinds.first().cloned() else {
        return Err(parse::usage("--transport must name one transport kind"));
    };
    // USB, Bluetooth Classic and BLE store their address with the transport
    // prefix, and the simulator does too; a bare serial/MAC would register a row
    // that can never connect. TCP accepts a bare host:port.
    let prefix = match kind {
        reyin::TransportKind::Usb => Some("usb:"),
        reyin::TransportKind::Sim => Some("sim:"),
        reyin::TransportKind::BtClassic => Some("bt:"),
        reyin::TransportKind::Ble => Some("ble:"),
        reyin::TransportKind::Tcp => None,
    };
    if let Some(prefix) = prefix
        && !address.starts_with(prefix)
    {
        let label = transport_label(kind);
        return Err(parse::usage(format!(
            "--address for {label} must be the exact address printed by `reyin setup inspect` (it starts with \"{prefix}\")"
        )));
    }
    // Validate the profile before any mutation, so an unknown profile leaves the
    // journal untouched.
    if device::catalog(global).0.device(profile).is_none() {
        return Err(parse::usage(format!("no such profile: {profile}")));
    }
    let manager = device::journal_manager(global).await?;
    let info = manager
        .add_manual(
            reyin::DeviceAddress {
                kind,
                address: address.to_string(),
            },
            profile,
        )
        .await?;
    if global.json {
        output::json_document(&json!({ "applied": true, "printer": setup_printer_json(&info) }));
    } else {
        println!(
            "registered {}\t{}\t{}",
            info.id.0,
            printable(&info.profile_id),
            transport_address(&info.address)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn candidate_json(candidate: &reyin::IdentificationCandidate) -> Value {
    let mut value = json!({
        "profile": candidate.profile_id,
        "evidence": candidate.evidence.iter().map(evidence_json).collect::<Vec<_>>(),
    });
    if let Some(identity) = &candidate.identity {
        value["identity"] = serde_json::to_value(identity).unwrap_or(Value::Null);
    }
    value
}

fn evidence_json(evidence: &reyin::CandidateEvidence) -> Value {
    match evidence {
        reyin::CandidateEvidence::CatalogMatch { score } => {
            json!({ "kind": "catalog_match", "score": score })
        }
        reyin::CandidateEvidence::Ieee1284Command => json!({ "kind": "ieee_1284_command" }),
        reyin::CandidateEvidence::SharedUsbFamily => json!({ "kind": "shared_usb_family" }),
        reyin::CandidateEvidence::GenericFallback => json!({ "kind": "generic_fallback" }),
        _ => json!({ "kind": "other" }),
    }
}

/// One human-readable candidate line: identity, profile and evidence, with the
/// score framed as rule strength rather than a probability.
fn candidate_human(candidate: &reyin::IdentificationCandidate) -> String {
    let mut parts = vec![format!("profile {}", printable(&candidate.profile_id))];
    if let Some(identity) = &candidate.identity {
        let mut name = identity.vendor.clone().unwrap_or_default();
        if let Some(model) = &identity.model {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(model);
        }
        if !name.is_empty() {
            parts.push(format!("identity {}", printable(&name)));
        }
        if let Some(model_id) = &identity.model_id {
            parts.push(format!("model {}", printable(model_id)));
        }
    }
    let evidence = candidate
        .evidence
        .iter()
        .map(evidence_label)
        .collect::<Vec<_>>()
        .join(", ");
    if !evidence.is_empty() {
        parts.push(evidence);
    }
    parts.join(" - ")
}

fn evidence_label(evidence: &reyin::CandidateEvidence) -> String {
    match evidence {
        reyin::CandidateEvidence::CatalogMatch { score } => {
            format!("catalog match {score}/100 (rule strength, not a probability)")
        }
        reyin::CandidateEvidence::Ieee1284Command => "IEEE-1284 command".to_string(),
        reyin::CandidateEvidence::SharedUsbFamily => "shared USB family".to_string(),
        reyin::CandidateEvidence::GenericFallback => "generic fallback".to_string(),
        _ => "other evidence".to_string(),
    }
}

fn transport_label(kind: reyin::TransportKind) -> &'static str {
    match kind {
        reyin::TransportKind::Usb => "usb",
        reyin::TransportKind::BtClassic => "bt-classic",
        reyin::TransportKind::Ble => "ble",
        reyin::TransportKind::Tcp => "tcp",
        reyin::TransportKind::Sim => "sim",
    }
}

fn transport_address(address: &reyin::DeviceAddress) -> String {
    let text = printable(&address.address);
    let label = transport_label(address.kind);
    // USB, Bluetooth and the simulator store their own prefix; TCP does not.
    if text.starts_with(&format!("{label}:")) {
        text
    } else {
        format!("{label}:{text}")
    }
}

/// Human output only: strip terminal control characters from device-supplied or
/// operator-supplied strings. JSON is escaped by serde and unaffected.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_labels_frame_the_score_as_strength() {
        let label = evidence_label(&reyin::CandidateEvidence::CatalogMatch { score: 90 });
        assert!(label.contains("90/100"));
        assert!(label.contains("not a probability"));
        assert_eq!(
            evidence_label(&reyin::CandidateEvidence::GenericFallback),
            "generic fallback"
        );
    }

    #[test]
    fn human_strings_drop_control_characters() {
        assert_eq!(printable("ok\u{1b}[31mred"), "ok[31mred");
        assert_eq!(printable("print\u{7}er"), "printer");
    }

    #[test]
    fn a_candidate_line_includes_the_identity_and_evidence() {
        let candidate = reyin::IdentificationCandidate {
            profile_id: "zebra-zd421-203".to_string(),
            evidence: vec![reyin::CandidateEvidence::CatalogMatch { score: 90 }],
            identity: Some(reyin::device::CandidateIdentity {
                model_id: Some("zebra-zd421".to_string()),
                vendor: Some("Zebra".to_string()),
                model: Some("ZD421".to_string()),
                ..Default::default()
            }),
        };
        let line = candidate_human(&candidate);
        assert!(line.contains("profile zebra-zd421-203"));
        assert!(line.contains("identity Zebra ZD421"));
        assert!(line.contains("model zebra-zd421"));
        assert!(line.contains("catalog match 90/100"));
    }
}
