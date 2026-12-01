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
use std::io::Write;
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
    println!(
        "emulators: {}",
        Emulator::ALL.map(|emulator| emulator.id()).join(", ")
    );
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
    if let Some(directory) = &args.dump {
        std::fs::create_dir_all(directory)?;
    }
    let listen = check_bind_text(&args.listen)?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    println!("listening on {} with {}", args.listen, args.emulator.id());
    let mut dumped = 0usize;
    loop {
        let (stream, peer) = listener.accept().await?;
        println!("client connected: {peer}");
        let device = device.clone();
        let dump = args.dump.clone();
        if let Err(error) = serve(stream, device, dump, &mut dumped).await {
            eprintln!("client error: {error}");
        }
    }
}

async fn serve(
    mut stream: TcpStream,
    device: SimDevice,
    dump: Option<PathBuf>,
    dumped: &mut usize,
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
        if let Some(directory) = &dump {
            dump_new_pages(&device, directory, dumped)?;
        }
    }
}

fn dump_new_pages(
    device: &SimDevice,
    directory: &Path,
    dumped: &mut usize,
) -> Result<(), Box<dyn Error>> {
    const MAX_DUMP_PIXELS: usize = 100_000_000;
    let pages = device.printed();
    let dropped = device.pages_dropped() as usize;
    if *dumped < dropped {
        *dumped = dropped;
    }
    let mut index = dumped.saturating_sub(dropped);
    while index < pages.len() {
        let page = &pages[index];
        let stride = (page.width as usize).div_ceil(8);
        let pixels = (page.width as usize)
            .checked_mul(page.length as usize)
            .ok_or("PNG dimensions overflow")?;
        if page.width == 0
            || page.length == 0
            || pixels > MAX_DUMP_PIXELS
            || page.raster.len() != stride * page.length as usize
        {
            return Err("invalid or oversized page for PNG dump".into());
        }
        let path = directory.join(format!("page-{:06}.png", *dumped));
        let file = std::fs::File::create(path)?;
        let mut encoder = png::Encoder::new(file, page.width, page.length);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer()?;
        for y in 0..page.length as usize {
            let mut row = vec![0u8; page.width as usize];
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = if page.raster[y * stride + x / 8] & (0x80 >> (x % 8)) == 0 {
                    255
                } else {
                    0
                };
            }
            stream.write_all(&row)?;
        }
        stream.finish()?;
        *dumped += 1;
        index += 1;
    }
    Ok(())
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
        let mut dumped = reyin_sim::MAX_KEPT_PAGES;
        dump_new_pages(&device, directory.path(), &mut dumped).expect("dump");

        assert_eq!(dumped, reyin_sim::MAX_KEPT_PAGES + 1);
        assert!(directory.path().join("page-010000.png").is_file());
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
