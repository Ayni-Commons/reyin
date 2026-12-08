//! Service commands: the foreground IPP/hub server, the daemon control client
//! and the standalone TCP simulator.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::ArgMatches;
use reyin_channel::EndpointPolicy;
use serde_json::json;

use crate::Global;
use crate::device;
use crate::fsutil::{create_private_dir, restrict_permissions};
use crate::output;
use crate::parse::{self, internal, transport, usage};

// ---------------------------------------------------------------------------
// serve
// ---------------------------------------------------------------------------

struct HubHandle {
    task: tokio::task::JoinHandle<()>,
    addrs: Vec<SocketAddr>,
    workspace: reyin::sync::ids::WorkspaceId,
}

/// `reyin serve [--hub]`.
pub(crate) async fn serve(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let manager = device::manager(global, None).await?;
    manager.discover(Duration::from_secs(5)).await?;
    let bind_text = sub
        .get_one::<String>("bind")
        .map_or("127.0.0.1:8631", String::as_str);
    let bind: SocketAddr = bind_text
        .parse()
        .map_err(|_| usage("invalid --bind address"))?;
    // The IPP server's admin policy is loopback-only for now, so a
    // non-loopback bind is a usage error, not an internal failure. The check is
    // the shared listener check (CH-11): no TLS is offered here.
    if EndpointPolicy::check_bind(bind, false).is_err() {
        return Ok(output::usage(
            global.json,
            "E_INSECURE_CHANNEL: serve binds loopback only; the IPP admin policy is local-only for now",
        ));
    }
    if manager.printers().await.is_empty() {
        return Ok(output::not_found(global.json));
    }
    let config = reyin::ipp::IppConfig {
        bind: vec![bind],
        ..reyin::ipp::IppConfig::default()
    };
    // Bind/socket failures are transport errors (exit 5), not internal ones.
    let server = reyin::ipp::serve(manager, config)
        .await
        .map_err(|error| transport(format!("cannot start the IPP server: {error}")))?;
    let ipp_addrs = server.addrs();
    let hub = if sub.get_flag("hub") {
        Some(start_hub(global, sub).await?)
    } else {
        None
    };
    let hub_addrs = hub
        .as_ref()
        .map(|hub| hub.addrs.clone())
        .unwrap_or_default();
    let workspace = hub.as_ref().map(|hub| hub.workspace.to_string());
    if global.json {
        output::json_document(&json!({
            "ipp_addrs": ipp_addrs.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "hub_addrs": hub_addrs.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "workspace_id": workspace,
        }));
    } else {
        println!("serving IPP on {:?}", ipp_addrs);
        if !hub_addrs.is_empty() {
            println!("serving the sync hub on {:?}", hub_addrs);
        }
        if let Some(workspace) = &workspace {
            println!("workspace {workspace}");
        }
        println!("press Ctrl-C to stop");
    }
    let _ = tokio::signal::ctrl_c().await;
    let _ = server.stop().await;
    if let Some(hub) = hub {
        hub.task.abort();
        let _ = hub.task.await;
    }
    Ok(ExitCode::SUCCESS)
}

/// Start the sync hub for `serve --hub`.
async fn start_hub(global: &Global, sub: &ArgMatches) -> Result<HubHandle, reyin::Error> {
    use reyin::sync::hub::{Hub, HubConfig};

    let bind_text = sub
        .get_one::<String>("hub-bind")
        .map_or("127.0.0.1:8640", String::as_str);
    let bind: SocketAddr = bind_text
        .parse()
        .map_err(|_| usage("invalid --hub-bind address"))?;
    // the shared listener check (CH-11): the foreground hub offers no TLS
    if EndpointPolicy::check_bind(bind, false).is_err() {
        return Err(usage(
            "E_INSECURE_CHANNEL: the foreground hub binds loopback only; a non-loopback hub needs TLS and ticket auth",
        ));
    }
    let key_text = sub
        .get_one::<String>("hub-root-key")
        .cloned()
        .or_else(|| std::env::var("REYIN_HUB_ROOT_KEY").ok())
        .ok_or_else(|| {
            usage(
                "serve --hub needs --hub-root-key HEX (64 hex chars) or REYIN_HUB_ROOT_KEY: the workspace Ed25519 root public key",
            )
        })?;
    let root = parse::parse_hex_key(&key_text, "--hub-root-key")?;
    let database = sub
        .get_one::<PathBuf>("hub-database")
        .cloned()
        .unwrap_or_else(|| global.data_dir.join("hub.sqlite"));
    // Refuse before any file is touched. The URL can carry a password: never echo it.
    if database
        .to_str()
        .is_some_and(|s| s.starts_with("postgres://") || s.starts_with("postgresql://"))
    {
        return Err(usage(
            "--hub-database is a PostgreSQL URL; reyin has no PostgreSQL hub store \
             (use a SQLite file path)",
        ));
    }
    // The hub store holds workspace data: the directory is owner-only and the
    // SQLite database (plus its WAL/SHM side files) is 0600 on Unix.
    create_private_dir(&global.data_dir)?;
    if let Some(parent) = database.parent()
        && !parent.as_os_str().is_empty()
    {
        create_private_dir(parent)?;
    }
    restrict_permissions(&global.data_dir, 0o700)?;
    // Pre-create the database owner-only so the first SQLite connection does
    // not create it with the process umask.
    if !database.exists() {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&database)
            .map_err(|error| {
                internal(format!(
                    "cannot create the hub database {}: {error}",
                    database.display()
                ))
            })?;
    }
    restrict_permissions(&database, 0o600)?;
    let workspace = workspace_id(global).await?;
    let store = reyin::sync::store::Store::open_hub(&database)
        .map_err(|error| internal(format!("cannot open the hub database: {error}")))?;
    restrict_permissions(&database, 0o600)?;
    // SQLite creates -wal/-shm on open; restrict them too (a NotFound race is
    // tolerated because SQLite may remove them between the check and the chmod).
    for suffix in ["-wal", "-shm"] {
        let side = PathBuf::from(format!("{}{suffix}", database.display()));
        restrict_permissions(&side, 0o600)?;
    }
    let hub = Hub::open(
        store,
        HubConfig {
            workspace_id: workspace,
            root_ed25519: root,
            counter_block_max: 1024,
            lease_seconds: 300,
        },
    )
    .map_err(|error| internal(format!("cannot open the hub: {error}")))?;
    let listener = reyin::sync::transport::bind_hub(&bind.to_string())
        .await
        .map_err(|error| transport(format!("cannot bind the sync hub on {bind}: {error}")))?;
    let addrs = listener
        .local_addr()
        .map(|address| vec![address])
        .map_err(|error| transport(format!("cannot read the hub address: {error}")))?;
    let hub = Arc::new(hub);
    let task = tokio::spawn(async move {
        if let Err(error) = reyin::sync::transport::serve_hub(listener, hub).await {
            tracing::error!(%error, "sync hub server failed");
        }
    });
    Ok(HubHandle {
        task,
        addrs,
        workspace,
    })
}

/// Read or create the persisted workspace id for the foreground hub.
async fn workspace_id(global: &Global) -> Result<reyin::sync::ids::WorkspaceId, reyin::Error> {
    let path = global.data_dir.join("hub.workspace-id");
    match tokio::fs::read_to_string(&path).await {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|_| internal(format!("{} is corrupt", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let workspace = reyin::sync::ids::WorkspaceId::random();
            tokio::fs::create_dir_all(&global.data_dir)
                .await
                .map_err(|error| internal(format!("cannot create the data directory: {error}")))?;
            tokio::fs::write(&path, workspace.to_string())
                .await
                .map_err(|error| internal(format!("cannot write {}: {error}", path.display())))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                    .await
                    .map_err(|error| {
                        internal(format!(
                            "cannot restrict permissions on {}: {error}",
                            path.display()
                        ))
                    })?;
            }
            Ok(workspace)
        }
        Err(error) => Err(internal(format!("cannot read {}: {error}", path.display()))),
    }
}

// ---------------------------------------------------------------------------
// daemon
// ---------------------------------------------------------------------------

/// `reyin daemon status|printers|share|pair`.
pub(crate) async fn daemon(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    #[cfg(unix)]
    {
        daemon_unix(global, sub).await
    }
    #[cfg(not(unix))]
    {
        let _ = (global, sub);
        Err(usage(
            "daemon commands need a Unix control socket; Windows named pipes are not implemented",
        ))
    }
}

#[cfg(unix)]
async fn daemon_unix(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    use super::control::Client;

    let Some((action, args)) = sub.subcommand() else {
        return Ok(output::usage(global.json, "daemon needs an action"));
    };
    let mut client = Client::connect(global).await?;
    let (method, params) = match action {
        "status" => ("status", json!({})),
        "printers" => ("printers", json!({})),
        "add" => (
            "add_manual",
            json!({
                "transport": args.get_one::<String>("transport").map(String::as_str),
                "address": args.get_one::<String>("address").map(String::as_str),
                "profile": args.get_one::<String>("profile").map(String::as_str),
            }),
        ),
        "forget" => (
            "forget",
            json!({"id": args.get_one::<String>("printer").map(String::as_str)}),
        ),
        "share" => {
            let printer = args
                .get_one::<String>("printer")
                .map(String::as_str)
                .ok_or_else(|| usage("daemon share needs a printer"))?;
            let state = args
                .get_one::<String>("state")
                .map(String::as_str)
                .ok_or_else(|| usage("daemon share needs on or off"))?;
            let shared = match state {
                "on" => true,
                "off" => false,
                _ => return Err(usage("daemon share state must be on or off")),
            };
            ("share", json!({"printer": printer, "shared": shared}))
        }
        "pair" => ("pair", json!({})),
        other => return Err(usage(format!("unknown daemon action {other:?}"))),
    };
    let result = client.call(method, params).await?;
    if global.json {
        output::json_document(&result);
    } else {
        match action {
            "status" => {
                println!("version\t{}", result["version"].as_str().unwrap_or(""));
                println!("mode\t{}", result["mode"].as_str().unwrap_or(""));
                println!("data-dir\t{}", result["data_dir"].as_str().unwrap_or(""));
                println!("printers\t{}", result["printers"].as_u64().unwrap_or(0));
                for addr in result["ipp_addrs"].as_array().into_iter().flatten() {
                    println!("ipp\t{}", addr.as_str().unwrap_or(""));
                }
                for addr in result["hub_addrs"].as_array().into_iter().flatten() {
                    println!("hub\t{}", addr.as_str().unwrap_or(""));
                }
            }
            "add" => {
                println!("added {}", result["printer"]["id"].as_str().unwrap_or(""));
            }
            "forget" => {
                println!("forgot {}", result["forgotten"].as_str().unwrap_or(""));
            }
            "printers" => {
                for printer in result.as_array().into_iter().flatten() {
                    println!(
                        "{}\t{}\t{}",
                        printer["id"].as_str().unwrap_or(""),
                        printer["name"].as_str().unwrap_or(""),
                        printer["state"].as_str().unwrap_or("")
                    );
                }
            }
            "share" => {
                println!(
                    "{} {}",
                    if result["shared"].as_bool().unwrap_or(false) {
                        "shared"
                    } else {
                        "unshared"
                    },
                    result["printer"].as_str().unwrap_or("")
                );
            }
            _ => println!("{}", serde_json::to_string(&result).unwrap_or_default()),
        }
    }
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// sim
// ---------------------------------------------------------------------------

/// `reyin sim --emulator KIND --listen ADDR`.
pub(crate) async fn sim(global: &Global, sub: &ArgMatches) -> Result<ExitCode, reyin::Error> {
    let emulator_text = sub
        .get_one::<String>("emulator")
        .map(String::as_str)
        .ok_or_else(|| usage("sim needs --emulator"))?;
    let emulator = parse::parse_emulator(emulator_text)?;
    let listen_text = sub
        .get_one::<String>("listen")
        .map(String::as_str)
        .ok_or_else(|| usage("sim needs --listen"))?;
    // the shared listener check (CH-11, SRV-1): the fake printer is plaintext, so only
    // a literal loopback address passes; a name is never resolved to decide
    let listen: SocketAddr = EndpointPolicy::check_bind_text(listen_text, false)
        .map_err(|error| usage(format!("{}: --listen: {error}", error.code())))?;
    let device = reyin::sim::SimDevice::new(emulator, "simulator", "standalone");
    let provider = reyin::sim::SimProvider::new();
    provider.add(device.clone());
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|error| transport(format!("cannot listen on {listen}: {error}")))?;
    let address = listener
        .local_addr()
        .map_err(|error| transport(format!("cannot read the listen address: {error}")))?;
    if global.json {
        output::json_document(&json!({
            "listening": address.to_string(),
            "emulator": emulator.id(),
        }));
    } else {
        println!("listening on {address} with {}", emulator.id());
    }
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted
                    .map_err(|error| transport(format!("cannot accept a client: {error}")))?;
                serve_sim_client(stream, device.clone()).await?;
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Serve one simulator client, mirroring the `reyin-sim` standalone loop.
async fn serve_sim_client(
    mut stream: tokio::net::TcpStream,
    device: reyin::sim::SimDevice,
) -> Result<(), reyin::Error> {
    use reyin::TransportProvider as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let provider = reyin::sim::SimProvider::new();
    provider.add(device.clone());
    let link = provider
        .open(&device.discovered().address, &Default::default())
        .await
        .map_err(|error| transport(format!("cannot open the simulator link: {error}")))?;
    let mut input = vec![0u8; 16 * 1024];
    loop {
        let count = stream
            .read(&mut input)
            .await
            .map_err(|error| transport(format!("simulator client read: {error}")))?;
        if count == 0 {
            return Ok(());
        }
        link.write_all(&input[..count])
            .await
            .map_err(|error| transport(format!("simulator write: {error}")))?;
        loop {
            let mut reply = [0u8; 4096];
            let count = link
                .read(&mut reply, Duration::from_millis(1))
                .await
                .map_err(|error| transport(format!("simulator read: {error}")))?;
            if count == 0 {
                break;
            }
            stream
                .write_all(&reply[..count])
                .await
                .map_err(|error| transport(format!("simulator client write: {error}")))?;
        }
    }
}
