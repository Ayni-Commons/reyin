//! Standalone TCP printer simulator.
//!
//! The simulator is a plaintext fake printer with no TLS and no authentication,
//! so it listens only on a literal loopback address (CH-11, SRV-1):
//! any other address, a name, or text that is not `ip:port` is refused at
//! startup with the registry code `E_INSECURE_CHANNEL`, before a socket is bound.
//! The check is local to this binary so that the simulator library does not take
//! the TLS stack as a dependency; a test compares it with the shared
//! `reyin_channel::EndpointPolicy::check_bind` over a table of address forms.

use std::error::Error;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use reyin_model::transport::TransportProvider;
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FaultScript {
    #[serde(default)]
    faults: Vec<FaultConfig>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum FaultConfig {
    PaperOutAfterLabels {
        after_labels: u32,
    },
    CoverOpenAt {
        after_bytes: u64,
        duration_ms: u64,
    },
    RibbonOutAfterLabels {
        after_labels: u32,
    },
    UnplugAt {
        after_bytes: u64,
        replug_after_ms: Option<u64>,
        #[serde(default)]
        new_port: bool,
    },
    PowerCycleAt {
        after_bytes: u64,
        off_for_ms: u64,
    },
    StallAt {
        after_bytes: u64,
    },
    SlowLink {
        bytes_per_sec: u32,
    },
    DropReplies {
        probability: f32,
    },
    BleDisconnectAt {
        after_bytes: u64,
    },
}

impl From<FaultConfig> for Fault {
    fn from(config: FaultConfig) -> Self {
        match config {
            FaultConfig::PaperOutAfterLabels { after_labels } => {
                Self::PaperOutAfterLabels(after_labels)
            }
            FaultConfig::CoverOpenAt {
                after_bytes,
                duration_ms,
            } => Self::CoverOpenAt {
                after_bytes,
                duration: Duration::from_millis(duration_ms),
            },
            FaultConfig::RibbonOutAfterLabels { after_labels } => {
                Self::RibbonOutAfterLabels(after_labels)
            }
            FaultConfig::UnplugAt {
                after_bytes,
                replug_after_ms,
                new_port,
            } => Self::UnplugAt {
                after_bytes,
                replug_after: replug_after_ms.map(Duration::from_millis),
                new_port,
            },
            FaultConfig::PowerCycleAt {
                after_bytes,
                off_for_ms,
            } => Self::PowerCycleAt {
                after_bytes,
                off_for: Duration::from_millis(off_for_ms),
            },
            FaultConfig::StallAt { after_bytes } => Self::StallAt { after_bytes },
            FaultConfig::SlowLink { bytes_per_sec } => Self::SlowLink { bytes_per_sec },
            FaultConfig::DropReplies { probability } => Self::DropReplies { probability },
            FaultConfig::BleDisconnectAt { after_bytes } => Self::BleDisconnectAt { after_bytes },
        }
    }
}

struct Args {
    emulator: Emulator,
    listen: String,
    dump: Option<PathBuf>,
    faults: Option<PathBuf>,
}

fn usage() {
    println!(
        "reyin-sim --emulator zpl --listen 127.0.0.1:9100 [--dump ./out] [--faults script.toml]"
    );
    println!("reyin-sim --compare PAGE.png REFERENCE.png [--threshold 0-255]");
    println!(
        "emulators: {}",
        Emulator::ALL.map(|emulator| emulator.id()).join(", ")
    );
}

/// `--compare PAGE REFERENCE [--threshold N]`: the harness check. Both pictures are reduced to
/// black and white and compared dot by dot; the outcome is one line of JSON on stdout.
fn parse_compare(args: &[String]) -> Result<(PathBuf, PathBuf, u8), Box<dyn Error>> {
    match args {
        [page, reference] => Ok((page.into(), reference.into(), 128)),
        [page, reference, flag, value] if flag == "--threshold" => Ok((
            page.into(),
            reference.into(),
            value
                .parse::<u8>()
                .map_err(|_| "--threshold needs a number from 0 to 255")?,
        )),
        _ => Err("usage: reyin-sim --compare PAGE.png REFERENCE.png [--threshold 0-255]".into()),
    }
}

/// The one JSON line `--compare` prints. `differing` is counted only when `same_size` is true.
fn comparison_json(result: &reyin_sim::dump::Comparison) -> String {
    format!(
        "{{\"equal\":{},\"same_size\":{},\"page\":[{},{}],\"reference\":[{},{}],\"differing\":{},\"black_page\":{},\"black_reference\":{}}}",
        result.equal(),
        result.same_size(),
        result.size_a.0,
        result.size_a.1,
        result.size_b.0,
        result.size_b.1,
        result.differing,
        result.black_a,
        result.black_b
    )
}

/// Run the comparison; `Ok(true)` when the pictures are equal, `Err` when they could not be
/// compared (exit status 2, not the 1 of "not equal").
fn compare(args: &[String]) -> Result<bool, Box<dyn Error>> {
    let (page, reference, threshold) = parse_compare(args)?;
    let read = |path: &Path| -> Result<Vec<u8>, Box<dyn Error>> {
        let file = std::fs::File::open(path)?;
        let mut bytes = Vec::new();
        file.take(reyin_sim::dump::MAX_COMPARE_PNG_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let result = reyin_sim::dump::compare_png(&read(&page)?, &read(&reference)?, threshold)?;
    println!("{}", comparison_json(&result));
    Ok(result.equal())
}

fn parse_args() -> Result<Option<Args>, Box<dyn Error>> {
    let mut emulator = None;
    let mut listen = None;
    let mut dump = None;
    let mut faults = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            usage();
            return Ok(None);
        }
        let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--emulator" => emulator = Some(Emulator::from_str(&value)?),
            "--listen" => listen = Some(value),
            "--dump" => dump = Some(PathBuf::from(value)),
            "--faults" => faults = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    Ok(Some(Args {
        emulator: emulator.ok_or("--emulator is required")?,
        listen: listen.ok_or("--listen is required")?,
        dump,
        faults,
    }))
}

/// The listener check of this binary (the name matches `EndpointPolicy::check_bind_text`,
/// which `scripts/check-channels` looks for): parse `--listen` as a literal `ip:port` that is
/// a loopback address. IPv4-mapped
/// IPv6 forms count by what they unmap to; a name is never resolved to decide.
fn check_bind_text(text: &str) -> Result<SocketAddr, String> {
    let address: SocketAddr = text.parse().map_err(|_| {
        "E_INSECURE_CHANNEL: --listen needs a literal ip:port address (a name is not resolved)"
            .to_string()
    })?;
    if address.ip().to_canonical().is_loopback() {
        Ok(address)
    } else {
        Err(
            "E_INSECURE_CHANNEL: the simulator is plaintext and listens only on a loopback address"
                .to_string(),
        )
    }
}

fn load_faults(path: &Path) -> Result<Vec<Fault>, Box<dyn Error>> {
    let text = std::fs::read_to_string(path)?;
    let script = toml::from_str::<FaultScript>(&text)?;
    let faults = script
        .faults
        .into_iter()
        .map(Fault::from)
        .collect::<Vec<_>>();
    for fault in &faults {
        let valid = match fault {
            Fault::SlowLink { bytes_per_sec } => *bytes_per_sec > 0,
            Fault::DropReplies { probability } => {
                probability.is_finite() && (0.0..=1.0).contains(probability)
            }
            _ => true,
        };
        if !valid {
            return Err("invalid fault rate or probability".into());
        }
    }
    Ok(faults)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().is_some_and(|arg| arg == "--compare") {
        // 0 equal, 1 not equal, 2 could not compare.
        match compare(&raw[1..]) {
            Ok(true) => return Ok(()),
            Ok(false) => std::process::exit(1),
            Err(error) => {
                eprintln!("reyin-sim: --compare: {error}");
                std::process::exit(2);
            }
        }
    }
    let Some(args) = parse_args()? else {
        return Ok(());
    };
    let faults = args
        .faults
        .as_deref()
        .map(load_faults)
        .transpose()?
        .unwrap_or_default();
    let device = SimDevice::new(args.emulator, "simulator", "standalone").with_faults(faults);
    let mut dump = match &args.dump {
        Some(directory) => {
            reyin_sim::dump::prepare_directory(directory, "page")?;
            Some(Dump::new(directory.clone()))
        }
        None => None,
    };
    let listen = check_bind_text(&args.listen)?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    println!("listening on {} with {}", args.listen, args.emulator.id());
    loop {
        let (stream, peer) = listener.accept().await?;
        println!("client connected: {peer}");
        if let Err(error) = serve(stream, device.clone(), dump.as_mut()).await {
            eprintln!("client error: {error}");
        }
    }
}

/// Where the standalone simulator writes what it printed, and how far it got.
struct Dump {
    directory: PathBuf,
    /// Pages handled so far over the device's life (see `write_new_pages`).
    dumped: usize,
    budget: reyin_sim::dump::DumpBudget,
}

impl Dump {
    fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            dumped: 0,
            budget: reyin_sim::dump::DumpBudget::default(),
        }
    }

    /// After a read: write the pages printed since the last call and, only when there were
    /// any, the timeline (a client that streams data without printing causes no rewrite).
    /// Returns whether the timeline was written. A failure is reported on the console, never
    /// to the client: the print itself is not affected.
    fn after_read(&mut self, device: &SimDevice) -> bool {
        let before = self.dumped;
        match reyin_sim::dump::write_new_pages(
            device,
            &self.directory,
            &mut self.dumped,
            &self.budget,
        ) {
            Ok(_) | Err(reyin_sim::dump::DumpError::LimitReached { first: false }) => {}
            Err(error) => eprintln!("reyin-sim: dump: {error}"),
        }
        self.dumped != before && self.write_timeline(device)
    }

    /// Replace the timeline file; `false` (reported on the console) when it failed.
    fn write_timeline(&self, device: &SimDevice) -> bool {
        match reyin_sim::dump::write_timeline(device, &self.directory) {
            Ok(_) => true,
            Err(error) => {
                eprintln!("reyin-sim: dump timeline: {error}");
                false
            }
        }
    }
}

/// Serve one client; with a dump, the timeline is written once more when the client leaves.
async fn serve(
    stream: TcpStream,
    device: SimDevice,
    mut dump: Option<&mut Dump>,
) -> Result<(), Box<dyn Error>> {
    let result = relay(stream, &device, dump.as_deref_mut()).await;
    if let Some(dump) = dump {
        dump.after_read(&device);
        dump.write_timeline(&device);
    }
    result
}

async fn relay(
    mut stream: TcpStream,
    device: &SimDevice,
    mut dump: Option<&mut Dump>,
) -> Result<(), Box<dyn Error>> {
    let provider = SimProvider::new();
    provider.add(device.clone());
    let link = provider
        .open(&device.discovered().address, &Default::default())
        .await?;
    let mut input = [0u8; 16 * 1024];
    loop {
        let count = stream.read(&mut input).await?;
        if count == 0 {
            return Ok(());
        }
        link.write_all(&input[..count]).await?;
        loop {
            let mut reply = [0u8; 4096];
            let count = link.read(&mut reply, Duration::from_millis(1)).await?;
            if count == 0 {
                break;
            }
            stream.write_all(&reply[..count]).await?;
        }
        if let Some(dump) = dump.as_deref_mut() {
            dump.after_read(device);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fault_scripts_reject_invalid_values_and_unknown_fields() {
        let directory = tempfile::tempdir().expect("tempdir");
        for (name, script) in [
            (
                "zero-rate",
                "[[faults]]\ntype = \"slow-link\"\nbytes_per_sec = 0\n",
            ),
            (
                "probability",
                "[[faults]]\ntype = \"drop-replies\"\nprobability = 1.1\n",
            ),
            (
                "unknown-field",
                "[[faults]]\ntype = \"stall-at\"\nafter_bytes = 1\nunexpected = true\n",
            ),
        ] {
            let path = directory.path().join(format!("{name}.toml"));
            std::fs::write(&path, script).expect("write fault script");
            assert!(load_faults(&path).is_err(), "{name} must be rejected");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dump_cursor_accounts_for_pages_dropped_before_dumping() {
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "DUMP");
        provider.add(device.clone());
        let link = provider
            .open(&device.discovered().address, &Default::default())
            .await
            .expect("open");
        for _ in 0..=reyin_sim::MAX_KEPT_PAGES {
            link.write_all(b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,80^FS^XZ")
                .await
                .expect("write");
        }
        assert_eq!(device.pages_dropped(), 1);

        let directory = tempfile::tempdir().expect("tempdir");
        let mut dump = Dump::new(directory.path().to_path_buf());
        dump.dumped = reyin_sim::MAX_KEPT_PAGES;
        assert!(
            dump.after_read(&device),
            "a page was written, so the timeline too"
        );

        assert_eq!(dump.dumped, reyin_sim::MAX_KEPT_PAGES + 1);
        assert!(directory.path().join("page-010000.png").is_file());
    }

    /// Reads that print nothing never rewrite the timeline; a read that prints writes it once.
    #[tokio::test(start_paused = true)]
    async fn the_timeline_is_written_only_when_pages_were() {
        let provider = SimProvider::new();
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "TIMELINE");
        provider.add(device.clone());
        let link = provider
            .open(&device.discovered().address, &Default::default())
            .await
            .expect("open");
        let directory = tempfile::tempdir().expect("tempdir");
        let timeline = directory.path().join(reyin_sim::dump::TIMELINE_FILE);
        let mut dump = Dump::new(directory.path().to_path_buf());
        for _ in 0..50 {
            link.write_all(b"~HS").await.expect("write");
            assert!(!dump.after_read(&device));
        }
        assert!(!timeline.exists(), "no page, no timeline write");
        link.write_all(b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,80^FS^XZ")
            .await
            .expect("write");
        assert!(dump.after_read(&device));
        assert!(timeline.is_file());
        assert!(!dump.after_read(&device), "nothing new, no rewrite");
    }

    #[test]
    fn compare_reads_files_and_tells_not_equal_from_an_error() {
        use reyin_sim::dump::{compare_png, page_png};
        let directory = tempfile::tempdir().expect("tempdir");
        let page = |raster: u8| reyin_sim::SimPage {
            width: 8,
            length: 1,
            dpi: 203,
            raster: std::sync::Arc::new(vec![raster]),
            options_seen: std::sync::Arc::default(),
        };
        let write = |name: &str, raster: u8| {
            let path = directory.path().join(name);
            std::fs::write(&path, page_png(&page(raster)).expect("png")).expect("write");
            path.to_string_lossy().into_owned()
        };
        let (a, b, c) = (
            write("a.png", 0x80),
            write("b.png", 0x80),
            write("c.png", 0xC0),
        );
        assert!(compare(&[a.clone(), b]).expect("equal"));
        assert!(!compare(&[a.clone(), c.clone()]).expect("not equal"));
        assert!(compare(&[a.clone(), c, "--threshold".into(), "0".into()]).is_ok());
        let missing = directory
            .path()
            .join("missing.png")
            .to_string_lossy()
            .into_owned();
        assert!(compare(&[a, missing]).is_err());

        // The JSON line says when the sizes differ.
        let wide = page_png(&reyin_sim::SimPage {
            width: 16,
            raster: std::sync::Arc::new(vec![0x80, 0]),
            ..page(0x80)
        })
        .expect("wide");
        let narrow = page_png(&page(0x80)).expect("narrow");
        let json = comparison_json(&compare_png(&narrow, &wide, 128).expect("compare"));
        assert!(
            json.contains("\"equal\":false,\"same_size\":false"),
            "{json}"
        );
    }

    #[test]
    fn compare_arguments_are_strict() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (page, reference, threshold) = parse_compare(&args(&["a.png", "b.png"])).expect("ok");
        assert_eq!(
            (page.as_path(), reference.as_path(), threshold),
            (Path::new("a.png"), Path::new("b.png"), 128)
        );
        assert_eq!(
            parse_compare(&args(&["a", "b", "--threshold", "200"]))
                .expect("ok")
                .2,
            200
        );
        for bad in [
            args(&[]),
            args(&["a"]),
            args(&["a", "b", "--threshold"]),
            args(&["a", "b", "--threshold", "256"]),
            args(&["a", "b", "--other", "1"]),
        ] {
            assert!(parse_compare(&bad).is_err(), "{bad:?}");
        }
    }

    /// The local check agrees with the shared listener check on every form.
    #[test]
    fn listen_check_equals_the_shared_policy() {
        for text in [
            "127.0.0.1:9100",
            "127.0.0.2:9100",
            "127.255.255.254:1",
            "[::1]:9100",
            "[::ffff:127.0.0.1]:9100",
            "0.0.0.0:9100",
            "[::]:9100",
            "10.0.0.1:9100",
            "192.0.2.1:9100",
            "[::ffff:10.0.0.1]:9100",
            "[::ffff:0.0.0.0]:9100",
            "[fe80::1]:9100",
            "[2001:db8::1]:9100",
            "255.255.255.255:9100",
        ] {
            let shared = reyin_channel::EndpointPolicy::check_bind_text(text, false).is_ok();
            assert_eq!(check_bind_text(text).is_ok(), shared, "{text}");
        }
        for text in [
            "localhost:9100",
            "example.com:9100",
            "127.0.0.1",
            ":9100",
            "",
            "1:2:3",
        ] {
            assert!(check_bind_text(text).is_err(), "{text}");
            assert!(
                reyin_channel::EndpointPolicy::check_bind_text(text, false).is_err(),
                "{text}"
            );
        }
        let message = check_bind_text("0.0.0.0:1").expect_err("wildcard refused");
        assert!(message.contains("E_INSECURE_CHANNEL"), "{message}");
    }
}
