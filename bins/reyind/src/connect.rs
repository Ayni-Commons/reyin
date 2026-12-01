//! reyind connect enrol|run|status.
//!
//! The connector stores its identity keys in the state directory (0600), prints
//! the enrolment proof for the relay-defined enrolment endpoint, and runs the
//! outbound relay session with reconnect backoff. No inbound port is opened and
//! no live relay or TLS deployment is claimed.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use reyin_connect::connector::{Connector, ConnectorConfig, parse_relay_url};
use reyin_connect::enrol::{EnrolProof, EnrolToken};
use reyin_connect::keys::{DeviceKeys, fingerprint, hex, parse_hex_32};
use reyin_connect::policy::{LocalPolicy, QuietHours};
use reyin_connect::state::ConnectorState;

const USAGE: &str = "usage: reyind connect <enrol|run|status> --state-dir DIR [options]

Actions:
  enrol   check the token fingerprint, generate and store connector keys, print
          the enrolment proof JSON for the relay-defined endpoint
  run     load the stored keys and run the connector session with reconnect
          backoff
  status  print the persisted connector state summary

Options:
  --state-dir DIR            connector state directory (required)
  --relay URL                relay WebSocket URL (required for run, optional for enrol)
  --root-key HEX             pinned relay root public key (required for enrol and run)
  --token TOKEN              one-time enrolment token (enrol only)
  --name NAME                connector display name (default: connector)
  --expose ID                locally exposed printer id (repeatable; run only)
  --allow-raw                allow raw jobs (local opt-in, default off)
  --allow-native             allow native jobs (local opt-in, default off)
  --allow-remote-settings    allow remote settings changes (local opt-in, default off)
  --max-payload-mib N        local payload cap in MiB (default 64)
  --quiet-hours START-END    local quiet window in hours, for example 22-6
  --utc-offset-minutes N     offset from UTC used for quiet hours
  --json                     print the full state JSON with status
  --help                     print this help";

/// Parsed command-line options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    /// Action: enrol, run or status.
    pub action: String,
    /// State directory.
    pub state_dir: Option<PathBuf>,
    /// Relay WebSocket URL.
    pub relay: Option<String>,
    /// Pinned relay root key, hex encoded.
    pub root_key: Option<String>,
    /// One-time enrolment token.
    pub token: Option<String>,
    /// Display name stored with the keys.
    pub name: String,
    /// Locally exposed printer ids.
    pub expose: Vec<String>,
    /// Raw jobs allowed locally.
    pub allow_raw: bool,
    /// Native jobs allowed locally.
    pub allow_native: bool,
    /// Remote settings allowed locally.
    pub allow_remote_settings: bool,
    /// Local payload cap in MiB.
    pub max_payload_mib: u32,
    /// Local quiet hours.
    pub quiet_hours: Option<QuietHours>,
    /// Offset from UTC in minutes for quiet hours.
    pub utc_offset_minutes: i32,
    /// Print the raw state JSON with status.
    pub json: bool,
    /// Print help and exit successfully.
    pub help: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            action: String::new(),
            state_dir: None,
            relay: None,
            root_key: None,
            token: None,
            name: "connector".into(),
            expose: Vec::new(),
            allow_raw: false,
            allow_native: false,
            allow_remote_settings: false,
            max_payload_mib: 64,
            quiet_hours: None,
            utc_offset_minutes: 0,
            json: false,
            help: false,
        }
    }
}

/// Run a connect subcommand from raw arguments.
pub fn run(args: &[String]) -> ExitCode {
    match run_inner(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("reyind connect: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_inner(args: &[String]) -> Result<(), String> {
    let args = parse_args(args)?;
    if args.help {
        println!("{USAGE}");
        return Ok(());
    }
    match args.action.as_str() {
        "status" => status(&args),
        "enrol" => enrol(&args),
        "run" => run_connector(&args),
        "" => Err(format!("connect needs an action;\n{USAGE}")),
        other => Err(format!("unknown connect action {other};\n{USAGE}")),
    }
}

/// Parse the connect arguments, accepting flags in any order.
pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut index = 0;
    if let Some(first) = args.first()
        && !first.starts_with('-')
    {
        parsed.action = first.clone();
        index = 1;
    }
    while index < args.len() {
        let flag = args[index].as_str();
        let boolean = matches!(
            flag,
            "--allow-raw" | "--allow-native" | "--allow-remote-settings" | "--json" | "--help"
        );
        if boolean {
            match flag {
                "--allow-raw" => parsed.allow_raw = true,
                "--allow-native" => parsed.allow_native = true,
                "--allow-remote-settings" => parsed.allow_remote_settings = true,
                "--json" => parsed.json = true,
                "--help" => parsed.help = true,
                _ => unreachable!("boolean flags are exhaustive"),
            }
            index += 1;
            continue;
        }
        let value = args
            .get(index + 1)
            .ok_or_else(|| format!("{flag} needs a value;\n{USAGE}"))?;
        match flag {
            "--state-dir" => parsed.state_dir = Some(PathBuf::from(value)),
            "--relay" => parsed.relay = Some(value.clone()),
            "--root-key" => parsed.root_key = Some(value.clone()),
            "--token" => parsed.token = Some(value.clone()),
            "--name" => parsed.name = value.clone(),
            "--expose" => parsed.expose.push(value.clone()),
            "--max-payload-mib" => {
                parsed.max_payload_mib = value
                    .parse()
                    .map_err(|_| "--max-payload-mib must be a non-negative integer".to_string())?;
            }
            "--quiet-hours" => parsed.quiet_hours = Some(parse_quiet_hours(value)?),
            "--utc-offset-minutes" => {
                parsed.utc_offset_minutes = value
                    .parse()
                    .map_err(|_| "--utc-offset-minutes must be an integer".to_string())?;
            }
            other => return Err(format!("unknown option {other};\n{USAGE}")),
        }
        index += 2;
    }
    if parsed.action.is_empty() && !parsed.help {
        return Err(format!("connect needs an action;\n{USAGE}"));
    }
    Ok(parsed)
}

fn parse_quiet_hours(value: &str) -> Result<QuietHours, String> {
    let (start, end) = value
        .split_once('-')
        .ok_or_else(|| "quiet hours must be START-END, for example 22-6".to_string())?;
    let start: u8 = start
        .parse()
        .map_err(|_| "quiet hours start must be 0-23".to_string())?;
    let end: u8 = end
        .parse()
        .map_err(|_| "quiet hours end must be 0-23".to_string())?;
    if start > 23 || end > 23 {
        return Err("quiet hours must be within 0-23".into());
    }
    Ok(QuietHours { start, end })
}

fn state_dir(args: &Args) -> Result<&Path, String> {
    args.state_dir
        .as_deref()
        .ok_or_else(|| format!("--state-dir is required;\n{USAGE}"))
}

fn status(args: &Args) -> Result<(), String> {
    let dir = state_dir(args)?;
    let path = dir.join("state.json");
    let text = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "no connector state at {}: {e}; run reyind connect enrol first",
            path.display()
        )
    })?;
    let state: ConnectorState =
        serde_json::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
    println!("connector state: {}", path.display());
    println!("{}", state_summary(&state));
    if args.json {
        println!("{text}");
    }
    Ok(())
}

fn enrol(args: &Args) -> Result<(), String> {
    let dir = state_dir(args)?;
    let token_text = args
        .token
        .as_deref()
        .ok_or("--token is required for enrol")?;
    let root_text = args
        .root_key
        .as_deref()
        .ok_or("--root-key is required for enrol")?;
    let root = parse_hex_32(root_text)?;
    let verifying =
        ed25519_dalek::VerifyingKey::from_bytes(&root).map_err(|_| "invalid root key")?;
    let token = EnrolToken::parse(token_text).map_err(|e| e.to_string())?;
    token.check_root(&verifying).map_err(|e| e.to_string())?;
    ensure_private_dir(dir)?;
    let keys_path = dir.join("connector.keys.json");
    if keys_path.exists() {
        return Err(format!(
            "connector keys already exist at {}; refusing to overwrite an enrolled connector",
            keys_path.display()
        ));
    }
    let keys = DeviceKeys::random();
    let proof = EnrolProof::create(&token, &keys).map_err(|e| e.to_string())?;
    let text = serde_json::json!({
        "name": args.name,
        "ed25519": hex(&keys.ed25519_secret_bytes()),
        "x25519": hex(&keys.x25519_secret_bytes()),
    });
    write_private(
        &keys_path,
        serde_json::to_string_pretty(&text)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    )?;
    sync_dir(dir)?;
    println!(
        "{}",
        serde_json::json!({
            "name": args.name,
            "relay": args.relay,
            "fingerprint": fingerprint(&keys),
            "token_hash": hex(&proof.token_hash),
            "ed25519": hex(&proof.ed25519),
            "x25519": hex(&proof.x25519),
            "proof_signature": hex(&proof.signature),
        })
    );
    Ok(())
}

fn run_connector(args: &Args) -> Result<(), String> {
    let dir = state_dir(args)?;
    let relay = args.relay.as_deref().ok_or("--relay is required for run")?;
    let root_text = args
        .root_key
        .as_deref()
        .ok_or("--root-key is required for run")?;
    let key_path = dir.join("connector.keys.json");
    let text = std::fs::read_to_string(&key_path).map_err(|e| {
        format!(
            "read {}: {e}; run reyind connect enrol first",
            key_path.display()
        )
    })?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let ed = parse_hex_32(value["ed25519"].as_str().ok_or("bad keys file")?)?;
    let x = parse_hex_32(value["x25519"].as_str().ok_or("bad keys file")?)?;
    let keys = DeviceKeys::from_bytes(ed, x);
    let root = parse_hex_32(root_text)?;
    let root = ed25519_dalek::VerifyingKey::from_bytes(&root).map_err(|_| "invalid root key")?;
    let policy = LocalPolicy {
        exposed: args.expose.clone(),
        allow_raw: args.allow_raw,
        allow_native: args.allow_native,
        allow_remote_settings: args.allow_remote_settings,
        max_payload_mib: args.max_payload_mib,
        quiet_hours: args.quiet_hours,
        utc_offset_minutes: args.utc_offset_minutes,
        ..LocalPolicy::default()
    };
    policy.validate()?;
    if policy.exposed.is_empty() {
        eprintln!("reyind connect: no --expose printer; the relay will see an empty inventory");
    }
    // the endpoint policy runs on the text of the flag before anything is parsed (DMN-9)
    let relay_url = parse_relay_url(relay).map_err(|error| format!("--relay: {error}"))?;
    let config = ConnectorConfig {
        relay_url,
        root_key: root,
        state_dir: dir.to_path_buf(),
        policy,
    };
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let manager = reyin::manager()
            .data_dir(dir.join("manager"))
            .build()
            .await
            .map_err(|e| e.to_string())?;
        let connector = Connector::open(config, keys)
            .await
            .map_err(|e| e.to_string())?;
        connector
            .run(manager, reyin_core_time)
            .await
            .map_err(|e| e.to_string())
    })
}

fn reyin_core_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|e| format!("create {}: {e}", path.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| e.to_string())?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    Ok(())
}

fn sync_dir(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let directory = std::fs::File::open(path).map_err(|e| e.to_string())?;
        directory.sync_all().map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Print state summary for tests and the status command.
pub fn state_summary(state: &ConnectorState) -> String {
    format!(
        "time_floor={} revoked={} sequences={} seen_jobs={} clock_high_water={}",
        state.time_floor,
        state.revoked_key_ids.len(),
        state.sequence.len(),
        state.seen_jobs.len(),
        state.clock_high_water
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use reyin_connect::connector::validate_relay_url;

    #[test]
    fn parse_args_accepts_boolean_and_value_flags_in_any_order() {
        let args: Vec<String> = [
            "run",
            "--state-dir",
            "/tmp/state",
            "--allow-raw",
            "--expose",
            "printer-a",
            "--expose",
            "printer-b",
            "--quiet-hours",
            "22-6",
            "--utc-offset-minutes",
            "-180",
            "--relay",
            "wss://relay.example/connect",
            "--max-payload-mib",
            "8",
        ]
        .iter()
        .map(|value| (*value).to_string())
        .collect();
        let parsed = parse_args(&args).unwrap();
        assert_eq!(parsed.action, "run");
        assert_eq!(parsed.state_dir, Some(PathBuf::from("/tmp/state")));
        assert!(parsed.allow_raw);
        assert!(!parsed.allow_native);
        assert_eq!(parsed.expose, vec!["printer-a", "printer-b"]);
        assert_eq!(parsed.quiet_hours, Some(QuietHours { start: 22, end: 6 }));
        assert_eq!(parsed.utc_offset_minutes, -180);
        assert_eq!(parsed.max_payload_mib, 8);
    }

    #[test]
    fn parse_args_rejects_unknown_and_incomplete_options() {
        let unknown: Vec<String> = ["status", "--bogus", "1"]
            .iter()
            .map(|value| (*value).to_string())
            .collect();
        assert!(parse_args(&unknown).is_err());
        let missing: Vec<String> = ["run", "--state-dir"]
            .iter()
            .map(|value| (*value).to_string())
            .collect();
        assert!(parse_args(&missing).is_err());
        let no_action: Vec<String> = Vec::new();
        assert!(parse_args(&no_action).is_err());
        assert_eq!(
            parse_quiet_hours("24-6").unwrap_err(),
            "quiet hours must be within 0-23"
        );
        assert!(parse_quiet_hours("22").is_err());
        assert!(parse_quiet_hours("9-17").is_ok());
    }

    #[test]
    fn relay_urls_must_use_tls_except_for_loopback() {
        assert!(
            validate_relay_url(&url::Url::parse("wss://relay.example/connect").unwrap()).is_ok()
        );
        assert!(validate_relay_url(&url::Url::parse("ws://127.0.0.1:9000").unwrap()).is_ok());
        // the name localhost is never accepted: only a literal loopback address (DMN-9)
        assert!(validate_relay_url(&url::Url::parse("ws://localhost:9000").unwrap()).is_err());
        assert!(parse_relay_url("ws://localhost:9000").is_err());
        assert!(parse_relay_url("ws://127.1:9000").is_err());
        assert!(parse_relay_url("wss://user@relay.example/connect").is_err());
        assert!(parse_relay_url("ws://127.0.0.1:9000").is_ok());
        assert!(
            validate_relay_url(&url::Url::parse("ws://relay.example/connect").unwrap()).is_err()
        );
        assert!(
            validate_relay_url(&url::Url::parse("https://relay.example/connect").unwrap()).is_err()
        );
    }

    #[test]
    fn summary_reports_the_durable_state() {
        let mut state = ConnectorState {
            time_floor: 1_700_000_000,
            ..ConnectorState::default()
        };
        state.revoked_key_ids.insert("sha256:key".into());
        let summary = state_summary(&state);
        assert!(summary.contains("time_floor=1700000000"));
        assert!(summary.contains("revoked=1"));
        assert!(summary.contains("sequences=0"));
    }
}
