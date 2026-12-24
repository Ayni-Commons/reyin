//! Daemon configuration: file loading, environment overrides and redaction.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Configuration errors.
#[derive(Debug)]
pub enum ConfigError {
    /// A file could not be read.
    Io(std::io::Error),
    /// TOML or a value was invalid.
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "config io: {e}"),
            ConfigError::Invalid(m) => write!(f, "invalid config: {m}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<std::io::Error> for ConfigError {
    fn from(value: std::io::Error) -> Self {
        ConfigError::Io(value)
    }
}

/// The complete daemon configuration.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Journal, spool and certificate directory.
    pub data_dir: PathBuf,
    /// IPP server section.
    #[serde(default)]
    pub ipp: IppSection,
    /// Sync client section.
    #[serde(default)]
    pub sync: SyncSection,
    /// Hub section.
    #[serde(default)]
    pub hub: HubSection,
    /// Local control socket section.
    #[serde(default)]
    pub control: ControlSection,
    /// Logging section.
    #[serde(default)]
    pub log: LogSection,
    /// PDF renderer section.
    #[serde(default)]
    pub pdf: PdfSection,
    /// Automation section: the new control API namespaces and their inputs.
    #[serde(default)]
    pub automation: AutomationSection,
    /// The batch control methods and service.
    #[serde(default)]
    pub batch: BatchSection,
    /// The file this configuration was read from (it may hold the hub root key inline,
    /// so input directories must not reach it). Not a configuration key.
    #[serde(skip)]
    pub source: Option<PathBuf>,
    /// The owner and mode of the configuration file as read from the open descriptor of
    /// the bytes that were parsed (service mode checks the policy file, CA-30). Not a
    /// configuration key.
    #[serde(skip)]
    pub source_file: Option<SourceFile>,
}

/// What `fstat` said about the configuration file that was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceFile {
    /// The owner's user id.
    pub uid: u32,
    /// The file mode bits.
    pub mode: u32,
    /// True for a regular file.
    pub regular: bool,
    /// The device of the file that was read.
    pub dev: u64,
    /// The inode of the file that was read.
    pub ino: u64,
}

/// The automation configuration (control API namespaces).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct AutomationSection {
    /// Serve the `batch.*`, `flow.*`, `hooks.*` and `connection.*` namespaces. Off by
    /// default: those methods then answer `-32013`.
    pub enabled: bool,
    /// Directories whose files a path reference may name (CA-08). Empty by default:
    /// path references are refused. Each entry must be an existing directory written as
    /// its canonical absolute path (on macOS `/private/tmp`, not `/tmp`; no symlink in
    /// it), must not overlap another entry, and must not contain or lie inside any of:
    /// the data directory (secrets, `automation.db`, token), the control socket
    /// directory, the TLS certificate and key, the hub database, the hub admin socket
    /// directory, or this configuration file. The comparison is by file
    /// identity, so a firmlink, bind mount or hard link does not get around it.
    pub input_dirs: Vec<PathBuf>,
    /// Printer aliases a flow may name, each mapped to a printer id of this daemon
    /// (`label-printer = "<printer id>"`). A flow file never carries a printer id (FF-17):
    /// an alias missing here keeps an imported flow inert (FL-67).
    pub printers: std::collections::BTreeMap<String, String>,
    /// Template aliases a flow may name, each mapped to a template: `builtin:<id>`,
    /// `file:<absolute path of a label document>` or the id of a stored template. A template
    /// with a raw printer-command element, or an image that is not an asset hash, is never
    /// offered to a flow (FL-69).
    pub templates: std::collections::BTreeMap<String, String>,
    /// Flows whose print batches start by themselves when every cap allows it (FL-51). Every
    /// other flow creates its batches pending and a person releases them.
    pub auto_start_flows: Vec<String>,
    /// The connections (`[[automation.connections]]`): config-file only in v1 (CA, F5).
    pub connections: Vec<ConnectionSection>,
    /// The notify-webhook connections (`[[automation.notify_webhooks]]`): where a `notify` step
    /// may POST a short message. Config-file only, like `connections`.
    pub notify_webhooks: Vec<NotifyWebhookSection>,
    /// The inbound webhook listener.
    pub hooks: HooksSection,
    /// The outbound client the pollers use (`[automation.egress]`).
    pub egress: EgressSection,
}

/// One notify-webhook connection of `[[automation.notify_webhooks]]`. The kind a
/// flow file declares for it is `notify-webhook`.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyWebhookSection {
    /// The connection name: the alias flow files use (`[a-z0-9][a-z0-9-]{0,31}`); it must not
    /// be the name of a `[[automation.connections]]` entry, and it is not `local`.
    pub name: String,
    /// The one `https` URL a `notify` step posts to: a lowercase DNS name (never an address),
    /// an optional port, a path of plain segments, no query, no fragment, no credentials. It
    /// is usually a credential in itself (a chat webhook carries its token in the path): it is
    /// never shown in a status, an answer, a log or a `Debug`.
    pub url: String,
    /// Payload fields that may leave the machine in a message to this connection (FL-66),
    /// written as `trigger.payload.<field>`. Empty by default.
    #[serde(default)]
    pub export_fields: Vec<String>,
}

impl std::fmt::Debug for NotifyWebhookSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyWebhookSection")
            .field("name", &self.name)
            .field("url", &"[url]")
            .field("export_fields", &self.export_fields.len())
            .finish()
    }
}

/// One connection of `[[automation.connections]]`.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSection {
    /// The connection name: the alias flow files use and the path of its route,
    /// `POST /hooks/<name>` (`[a-z0-9][a-z0-9-]{0,31}`).
    pub name: String,
    /// The platform preset (`shopify`, `woocommerce`, ...).
    pub preset: String,
    /// Where the signing secret lives: `file:<name>` (owner-only file in the secrets
    /// directory, preferred) or `env:<NAME>` (variable `REYIN_SECRET_<NAME>`, read once at
    /// start and removed from the environment). The value is never in this file.
    pub secret: String,
    /// Payload fields that may leave the machine towards this connection (FL-66), written as
    /// `trigger.payload.<field>`. Empty by default: nothing personal is exportable.
    #[serde(default)]
    pub export_fields: Vec<String>,
    /// Polling: the shop name of a preset whose host is a pattern (Shopify:
    /// `{shop}.myshopify.com`), one lowercase DNS label. A connection with neither `shop` nor
    /// `host` never polls (it only receives webhooks). The host a connection may reach is
    /// this one and nothing else: no response, redirect or `Link` header can name another.
    #[serde(default)]
    pub shop: Option<String>,
    /// Polling: the host name of a preset that has no host pattern (WooCommerce: the store's
    /// own domain), a lowercase DNS name, never an address.
    #[serde(default)]
    pub host: Option<String>,
    /// Polling: the platform API version when the preset's list path has one
    /// (`2024-10`), `[A-Za-z0-9._-]{1,32}`.
    #[serde(default)]
    pub api_version: Option<String>,
    /// Polling: the user name of a preset whose credential is HTTP Basic (the consumer key
    /// of WooCommerce); the connection's secret is the password. Not a secret value, but
    /// kept out of `Debug` and the status.
    #[serde(default)]
    pub api_user: Option<String>,
    /// Polling: where the platform API credential lives, `file:<name>` or `env:<NAME>` like
    /// `secret`. On Shopify and WooCommerce the webhook signing secret and the API credential
    /// (Admin API access token, REST consumer secret) are two different values, so set this to
    /// the API credential. Without it the connection's `secret` is sent as the credential
    /// (`hooks.status` shows `credential: shared`), which works only for a platform whose two
    /// values are the same. Never logged, never in a status.
    #[serde(default)]
    pub poll_secret: Option<String>,
}

impl std::fmt::Debug for ConnectionSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The locator names where a secret lives, not the secret; it is still left out.
        f.debug_struct("ConnectionSection")
            .field("name", &self.name)
            .field("preset", &self.preset)
            .field("secret", &"[locator]")
            .field("export_fields", &self.export_fields.len())
            .field("polls", &(self.shop.is_some() || self.host.is_some()))
            .field(
                "poll_secret",
                &self.poll_secret.as_ref().map(|_| "[locator]"),
            )
            .finish()
    }
}

/// The outbound client of the pollers (`[automation.egress]`). Every value is bounded; there
/// is no proxy, no root and no host here (a connection's host comes from its own section).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct EgressSection {
    /// TCP connect and TLS handshake, seconds (1 to 60).
    pub connect_timeout_secs: u64,
    /// The whole call, seconds (1 to 120).
    pub total_timeout_secs: u64,
    /// Waiting for the next bytes, seconds (1 to 60).
    pub idle_timeout_secs: u64,
    /// The largest response body, KiB (1 to 16,384).
    pub response_cap_kib: usize,
    /// Requests per second per host (0.1 to 100). The default (5) is the client's generic
    /// bucket, not the preset's own rate (Shopify 2): `fetch_per_minute` keeps the real rate of
    /// a poller far below both.
    pub host_rate: f64,
    /// Burst per host (1 to 100).
    pub host_burst: u32,
    /// Calls in flight at once (1 to 64).
    pub max_inflight: usize,
    /// Page fetches per minute per connection (1 to 120, HK-E20).
    pub fetch_per_minute: u32,
    /// The shortest wait between two `hooks.poll_now` runs of one connection, seconds
    /// (5 to 3600). A request inside the wait is refused, one while a run is waiting joins it.
    pub poll_now_min_interval_secs: u64,
}

impl Default for EgressSection {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 5,
            total_timeout_secs: 30,
            idle_timeout_secs: 15,
            response_cap_kib: 1024,
            host_rate: 5.0,
            host_burst: 10,
            max_inflight: 16,
            fetch_per_minute: 30,
            poll_now_min_interval_secs: 30,
        }
    }
}

/// The inbound webhook listener (`[automation.hooks]`).
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct HooksSection {
    /// Where to listen: a literal address, loopback by default. A non-loopback address is
    /// refused unless `exposure = "direct"`, `allow_non_loopback = true`, `allowed_hosts` and
    /// `[automation.hooks.tls]` are all set (HK-I2, HK-I14); the daemon then serves TLS 1.3
    /// only. A tunnel or reverse proxy on loopback needs none of them.
    pub listen: String,
    /// Hours a delivery body is kept while it is pending, 1 to 24 (MD-21 B).
    pub body_retention_hours: u64,
    /// Seconds between two sweeps of expired delivery bodies, 1 to 3600. The sweep runs
    /// whenever the module runs, with or without a connection or a listener.
    pub sweep_interval_secs: u64,
    /// How the listener is reached: `local` (only loopback clients; no per-sender limit,
    /// because every peer is loopback), `tunnel` (a tunnel or reverse proxy on loopback
    /// forwards internet clients: the per-sender limits and the penalty then key on the
    /// forwarded address) or `direct` (clients connect to a non-loopback address; needs
    /// `allow_non_loopback` and TLS). Behind a tunnel set `tunnel`, `trusted_proxies` and
    /// `source_ip_header`, otherwise one internet sender can use up the whole listener.
    pub exposure: String,
    /// The second key of a non-loopback bind (HK-I2): without it a non-loopback `listen` is
    /// refused at the configuration check and again at the bind. Off by default.
    pub allow_non_loopback: bool,
    /// The TLS 1.3 identity of the listener (`[automation.hooks.tls]`): a certificate chain
    /// and a private key, both PEM files at absolute paths. Required for a non-loopback
    /// address, allowed on loopback. There is no self-signed mode and no reload: the files
    /// are read once at start, and a file that cannot be used stops the start.
    pub tls: Option<HooksTlsSection>,
    /// Addresses or networks of the tunnel or proxy whose forwarded header is believed
    /// (for example `["127.0.0.1/32"]`). Required for `tunnel` and must include the
    /// loopback peer of the listener; refused for `local`.
    pub trusted_proxies: Vec<String>,
    /// The header that carries the client address (for example `x-forwarded-for`).
    /// Required for `tunnel`.
    pub source_ip_header: Option<String>,
    /// The `Host` values accepted, such as the public name of the tunnel. Empty means the
    /// loopback names.
    pub allowed_hosts: Vec<String>,
    /// Most `pending` deliveries one connection may hold while the engine is paused, 1 to
    /// 1024 (the shared set holds 1,024): one connection cannot fill the set for the others.
    pub max_pending_per_connection: u64,
}

impl Default for HooksSection {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8633".to_owned(),
            body_retention_hours: 24,
            sweep_interval_secs: 600,
            exposure: "local".to_owned(),
            allow_non_loopback: false,
            tls: None,
            trusted_proxies: Vec::new(),
            source_ip_header: None,
            allowed_hosts: Vec::new(),
            max_pending_per_connection: 256,
        }
    }
}

/// The TLS identity of the webhook listener (`[automation.hooks.tls]`, HK-I14).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HooksTlsSection {
    /// The certificate chain (PEM file, absolute path).
    pub cert: PathBuf,
    /// The private key (PEM file, absolute path): a regular file owned by the daemon's user
    /// and not readable by anyone else, checked on the open handle before the socket is bound.
    pub key: PathBuf,
}

impl fmt::Debug for HooksTlsSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HooksTlsSection")
            .field("cert", &self.cert)
            .field("key", &"[redacted]")
            .finish()
    }
}

/// The batch configuration (`[batch]`).
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct BatchSection {
    /// Serve the `batch.*` methods and run the batch service. Off by default (and the
    /// methods need `[automation] enabled = true`); `batch.*` then answers as an unknown
    /// method.
    pub enabled: bool,
    /// Resume batches that were running at a restart without a person. Off by default:
    /// a restart never starts printing again by itself.
    pub auto_resume: bool,
    /// Batches that are not finished at once, 1 to 255.
    pub max_active_batches: u8,
    /// Days a finished batch is kept, 1 to 3650.
    pub retention_days: u16,
}

impl Default for BatchSection {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_resume: false,
            max_active_batches: 8,
            retention_days: 7,
        }
    }
}

/// The IPP server configuration.
#[derive(Clone, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct IppSection {
    /// Serve IPP queues.
    pub enabled: bool,
    /// Listen addresses.
    pub bind: Vec<SocketAddr>,
    /// Advertise new printers.
    pub share_new_printers: bool,
    /// TLS mode: disabled, self-signed or provided.
    pub tls: TlsSection,
}

/// The TLS configuration subset the daemon understands.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsSection {
    /// Mode name.
    pub mode: String,
    /// Certificate chain path for provided mode.
    pub cert: Option<PathBuf>,
    /// Private key path for provided mode.
    pub key: Option<PathBuf>,
}

/// The sync client configuration.
#[derive(Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct SyncSection {
    /// Hub URL, if the daemon publishes its printers.
    pub hub_url: Option<String>,
}

/// The hub configuration.
#[derive(Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct HubSection {
    /// Serve a hub.
    pub enabled: bool,
    /// Hub bind address.
    pub bind: Option<SocketAddr>,
    /// SQLite database path.
    pub database: Option<PathBuf>,
    /// 64-hex Ed25519 workspace root key.
    pub root_key: Option<String>,
    /// Workspace id (26-character ULID); random when absent.
    pub workspace_id: Option<String>,
    /// Operator admin socket path (Unix, 0600, in a 0700 parent under the data
    /// dir; accepted connections must come from the same effective user).
    pub admin_socket: Option<PathBuf>,
    /// Removed: this hub does not verify access tickets. Kept only so that
    /// [`reject_removed_hub_options`] can refuse an old configuration with a clear
    /// message instead of starting an open hub.
    pub auth_jwks: Option<String>,
}

/// The local control socket configuration.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ControlSection {
    /// `"user"` (the default: today's behaviour) or `"service"` (the Linux service-user
    /// mode of T142, CA-30). File only, never the environment.
    pub mode: ControlMode,
    /// Unix socket path; derived from data_dir when absent (service mode: `/run/reyin`).
    pub socket: Option<PathBuf>,
    /// Service mode only: the token path, inside the control directory.
    pub token: Option<PathBuf>,
    /// Service mode only: the control group name, resolved once at start to a group id.
    pub group: Option<String>,
    /// Service mode only: the names of the people who may connect, resolved once at
    /// start to user ids. Names come from the local `passwd` file (no directory service).
    pub allowed_users: Option<Vec<String>>,
    /// Require the control token (default true). Only this file can turn it off,
    /// never an environment variable (CA-26); the daemon warns at start and
    /// `status` reports `token_required: false`.
    pub require_token: bool,
    /// Where the default mode keeps the token (T142). Absent from the file, [`load`]
    /// picks the platform's choice ([`TokenStore::platform_default`]); a configuration
    /// built in code without it (an embedded daemon, the tests) uses the file.
    pub token_store: Option<TokenStore>,
}

impl ControlSection {
    /// The token store this configuration uses.
    #[must_use]
    pub fn token_store(&self) -> TokenStore {
        self.token_store.unwrap_or(TokenStore::File)
    }
}

/// Where the default-mode daemon keeps the control token.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TokenStore {
    /// The owner-only file `<data_dir>/control.token`.
    File,
    /// The person's login keychain (macOS only), with no token file.
    Keychain,
}

impl TokenStore {
    /// The keychain on macOS, the file elsewhere (the service mode uses the file always).
    #[must_use]
    pub fn platform_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::Keychain
        } else {
            Self::File
        }
    }
}

/// The control channel mode (CA-30).
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ControlMode {
    /// The daemon runs as the person; socket 0600 in a 0700 directory (CH-8).
    #[default]
    User,
    /// The daemon runs as a service account; group-reachable socket (T142).
    Service,
}

/// The logging configuration.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogSection {
    /// Level filter.
    pub level: String,
    /// Format: json or text.
    pub format: String,
}

/// The PDF renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfEngine {
    /// hayro: Rust, the default (some of its dependencies use `unsafe` code).
    #[default]
    Hayro,
    /// PDFium: the C++ fallback for documents hayro cannot render (opt-in).
    Pdfium,
}

impl PdfEngine {
    /// Parse an engine name (config value or `REYIN_PDF_ENGINE`).
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        match text {
            "hayro" => Ok(Self::Hayro),
            "pdfium" => Ok(Self::Pdfium),
            other => Err(ConfigError::Invalid(format!(
                "pdf.engine must be hayro or pdfium, got {other:?}"
            ))),
        }
    }

    /// Whether this build contains the engine. PDFium is compiled in only with
    /// the developer feature `pdfium`; shipped builds refuse it (AR-1).
    ///
    /// # Errors
    /// [`ConfigError::Invalid`] when the engine is `pdfium` and the build has no PDFium.
    pub fn ensure_available(self) -> Result<(), ConfigError> {
        if self == Self::Pdfium && !cfg!(feature = "pdfium") {
            return Err(ConfigError::Invalid(
                "pdf.engine = pdfium is not available: this build does not contain PDFium \
                 (developer builds only: cargo build -p reyind --features pdfium)"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// The PDF renderer configuration.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct PdfSection {
    /// PDF input (default off, SE-AR1): whether IPP and control jobs may be PDF.
    /// PDF is parsed in a worker process with no sandbox (AR-1), so it is on only
    /// when the person sets `input = true` or `REYIN_PDF_INPUT=1`.
    pub input: bool,
    /// Engine when input is on: `hayro` (default; Rust, but its image and
    /// colour dependencies use `unsafe` code) or `pdfium` (developer builds only).
    pub engine: PdfEngine,
}

impl Default for IppSection {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 8631))],
            share_new_printers: false,
            tls: TlsSection {
                mode: "self-signed".to_string(),
                cert: None,
                key: None,
            },
        }
    }
}

impl Default for ControlSection {
    fn default() -> Self {
        Self {
            mode: ControlMode::User,
            socket: None,
            token: None,
            group: None,
            allowed_users: None,
            require_token: true,
            token_store: None,
        }
    }
}

impl Default for LogSection {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            format: "text".to_string(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            ipp: IppSection::default(),
            sync: SyncSection::default(),
            hub: HubSection::default(),
            control: ControlSection::default(),
            log: LogSection::default(),
            pdf: PdfSection::default(),
            automation: AutomationSection::default(),
            batch: BatchSection::default(),
            source: None,
            source_file: None,
        }
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the hub root key or provided TLS key path.
        f.debug_struct("Config")
            .field("data_dir", &self.data_dir)
            .field("pdf", &self.pdf)
            .field("automation", &self.automation)
            .field("batch", &self.batch)
            .field("ipp", &self.ipp)
            .field("sync", &self.sync)
            .field("hub", &self.hub.redacted())
            .field("control", &self.control)
            .field("log", &self.log)
            .finish()
    }
}

impl fmt::Debug for IppSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IppSection")
            .field("enabled", &self.enabled)
            .field("bind", &self.bind)
            .field("share_new_printers", &self.share_new_printers)
            .field("tls", &self.tls)
            .finish()
    }
}

impl fmt::Debug for TlsSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsSection")
            .field("mode", &self.mode)
            .field("cert", &self.cert)
            .field("key", &self.key.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl fmt::Debug for SyncSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncSection")
            .field("hub_url", &self.hub_url.as_ref().map(|_| "[url]"))
            .finish()
    }
}

impl HubSection {
    fn redacted(&self) -> RedactedHub<'_> {
        RedactedHub(self)
    }
}

struct RedactedHub<'a>(&'a HubSection);

impl fmt::Debug for RedactedHub<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubSection")
            .field("enabled", &self.0.enabled)
            .field("bind", &self.0.bind)
            .field("database", &self.0.database)
            .field("root_key", &self.0.root_key.as_ref().map(|_| "[redacted]"))
            .field("workspace_id", &self.0.workspace_id)
            .finish()
    }
}

impl fmt::Debug for ControlSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlSection")
            .field("mode", &self.mode)
            .field("socket", &self.socket)
            .field("token", &self.token)
            .field("group", &self.group)
            .field("allowed_users", &self.allowed_users)
            .field("require_token", &self.require_token)
            .field("token_store", &self.token_store)
            .finish()
    }
}

impl fmt::Debug for LogSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogSection")
            .field("level", &self.level)
            .field("format", &self.format)
            .finish()
    }
}

/// Command-line overrides applied after the file and environment.
#[derive(Default)]
pub struct Overrides {
    /// Data directory override.
    pub data_dir: Option<PathBuf>,
    /// IPP bind override.
    pub ipp_bind: Option<Vec<SocketAddr>>,
    /// Hub enable override.
    pub hub: Option<bool>,
    /// Hub bind override.
    pub hub_bind: Option<SocketAddr>,
    /// Log level override.
    pub log_level: Option<String>,
    /// Control socket override.
    pub control_socket: Option<PathBuf>,
    /// Hub admin socket override.
    pub hub_admin_socket: Option<PathBuf>,
    /// The removed `--hub-auth-jwks` flag. Kept only so that
    /// [`reject_removed_hub_options`] can refuse it.
    pub hub_auth_jwks: Option<String>,
}

/// The platform default data directory.
///
/// The same answer as `reyin_core::paths::default_root(Program::Service)` on Linux and macOS (a
/// test pins it); the command line and the editor ask that rule, so the three programs share one
/// folder. This copy goes when the service calls the rule itself.
pub fn default_data_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Library/Application Support/Reyin")
    } else if cfg!(windows) {
        std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:/ProgramData"))
            .join("Reyin")
    } else {
        PathBuf::from("/var/lib/reyin")
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The platform default config path.
pub fn default_config_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Library/Application Support/Reyin/reyind.toml")
    } else if cfg!(windows) {
        default_data_dir().join("reyind.toml")
    } else {
        PathBuf::from("/etc/reyin/reyind.toml")
    }
}

/// Load configuration from the given path (or the platform default), then
/// apply REYIN_* environment overrides and the explicit CLI overrides.
pub fn load(path: Option<&Path>, overrides: &Overrides) -> Result<Config, ConfigError> {
    load_with_env(path, overrides, &|name| std::env::var(name).ok())
}

/// The environment variable that used to switch the control token off. It is
/// ignored (CA-26): the token can only be turned off in the configuration file.
pub const IGNORED_TOKEN_SWITCH: &str = "REYIN_CONTROL_REQUIRE_TOKEN";

/// Names of environment switches that are set but have no effect, for the start
/// log. Currently only [`IGNORED_TOKEN_SWITCH`].
pub fn ignored_environment_switches(env: &dyn Fn(&str) -> Option<String>) -> Vec<&'static str> {
    [IGNORED_TOKEN_SWITCH]
        .into_iter()
        .filter(|name| env(name).is_some())
        .collect()
}

/// [`load`] with the environment given as a lookup, so tests need no process-wide
/// environment changes.
pub fn load_with_env(
    path: Option<&Path>,
    overrides: &Overrides,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Config, ConfigError> {
    let mut config = match path {
        Some(path) if path.exists() => {
            let (text, file) = read_config_text(path)?;
            let mut loaded: Config = toml::from_str(&text).map_err(parse_error)?;
            loaded.source = Some(path.to_path_buf());
            loaded.source_file = Some(file);
            loaded
        }
        Some(path) => {
            return Err(ConfigError::Invalid(format!(
                "config file does not exist: {}",
                path.display()
            )));
        }
        None => {
            let default = default_config_path();
            if default.exists() {
                let (text, file) = read_config_text(&default)?;
                let mut loaded: Config = toml::from_str(&text).map_err(parse_error)?;
                loaded.source = Some(default.clone());
                loaded.source_file = Some(file);
                loaded
            } else {
                Config::default()
            }
        }
    };

    // Service mode (CA-30): the policy keys come from the configuration file only, never
    // from the environment or a flag, so a start script cannot move the socket out of the
    // control directory. The environment has no key for the mode, group, list or token.
    if config.control.mode == ControlMode::Service
        && (env("REYIN_CONTROL_SOCKET").is_some() || overrides.control_socket.is_some())
    {
        return Err(ConfigError::Invalid(
            "service mode: the control socket path is read from the configuration file only".into(),
        ));
    }
    if config.control.mode == ControlMode::User
        && (config.control.token.is_some()
            || config.control.group.is_some()
            || config.control.allowed_users.is_some())
    {
        return Err(ConfigError::Invalid(
            "[control] token, group and allowed_users need mode = \"service\"".into(),
        ));
    }
    // The token store (T142) is read from the file only, like `require_token`.
    match (config.control.mode, config.control.token_store) {
        (ControlMode::Service, Some(TokenStore::Keychain)) => {
            return Err(ConfigError::Invalid(
                "service mode keeps the token in a file: token_store = \"keychain\" is refused"
                    .into(),
            ));
        }
        (_, Some(TokenStore::Keychain)) if !cfg!(target_os = "macos") => {
            return Err(ConfigError::Invalid(
                "token_store = \"keychain\" is available on macOS only".into(),
            ));
        }
        (ControlMode::User, None) => {
            config.control.token_store = Some(TokenStore::platform_default());
        }
        _ => {}
    }
    if config.control.mode == ControlMode::Service
        && (env("REYIN_DATA_DIR").is_some() || overrides.data_dir.is_some())
    {
        return Err(ConfigError::Invalid(
            "service mode: the data directory is read from the configuration file only".into(),
        ));
    }
    if let Some(dir) = env("REYIN_DATA_DIR") {
        config.data_dir = PathBuf::from(dir);
    }
    if let Some(bind) = env("REYIN_IPP_BIND") {
        config.ipp.bind = parse_addrs(&bind)?;
    }
    if let Some(enabled) = env("REYIN_IPP_ENABLED") {
        config.ipp.enabled = parse_bool(&enabled)?;
    }
    if let Some(bind) = env("REYIN_HUB_BIND") {
        config.hub.bind = Some(parse_addr(&bind)?);
    }
    if let Some(enabled) = env("REYIN_HUB_ENABLED") {
        config.hub.enabled = parse_bool(&enabled)?;
    }
    if let Some(root) = env("REYIN_HUB_ROOT_KEY") {
        config.hub.root_key = Some(root);
    }
    if let Some(level) = env("REYIN_LOG_LEVEL") {
        config.log.level = level;
    }
    if let Some(socket) = env("REYIN_CONTROL_SOCKET") {
        config.control.socket = Some(PathBuf::from(socket));
    }
    // REYIN_CONTROL_REQUIRE_TOKEN is deliberately not read (CA-26).
    if let Some(value) = env("REYIN_IPP_SHARE_NEW_PRINTERS") {
        config.ipp.share_new_printers = parse_bool(&value)?;
    }
    if let Some(value) = env("REYIN_SYNC_HUB_URL") {
        config.sync.hub_url = Some(value);
    }
    if let Some(value) = env("REYIN_HUB_DATABASE") {
        config.hub.database = Some(PathBuf::from(value));
    }
    if let Some(value) = env("REYIN_HUB_WORKSPACE_ID") {
        config.hub.workspace_id = Some(value);
    }
    if let Some(value) = env("REYIN_LOG_FORMAT") {
        config.log.format = value;
    }
    if let Some(value) = env("REYIN_IPP_TLS_MODE") {
        config.ipp.tls.mode = value;
    }
    if let Some(value) = env("REYIN_IPP_TLS_CERT") {
        config.ipp.tls.cert = Some(PathBuf::from(value));
    }
    if let Some(value) = env("REYIN_IPP_TLS_KEY") {
        config.ipp.tls.key = Some(PathBuf::from(value));
    }
    if let Some(value) = env("REYIN_PDF_INPUT") {
        config.pdf.input = parse_bool(&value)?;
    }
    if let Some(value) = env("REYIN_PDF_ENGINE") {
        config.pdf.engine = PdfEngine::parse(&value)?;
    }

    if let Some(dir) = &overrides.data_dir {
        config.data_dir = dir.clone();
    }
    if let Some(bind) = &overrides.ipp_bind {
        config.ipp.bind = bind.clone();
    }
    if let Some(hub) = overrides.hub {
        config.hub.enabled = hub;
    }
    if let Some(bind) = overrides.hub_bind {
        config.hub.bind = Some(bind);
    }
    if let Some(level) = &overrides.log_level {
        config.log.level = level.clone();
    }
    if let Some(socket) = &overrides.control_socket {
        config.control.socket = Some(socket.clone());
    }
    if let Some(socket) = &overrides.hub_admin_socket {
        config.hub.admin_socket = Some(socket.clone());
    }
    if let Some(jwks) = &overrides.hub_auth_jwks {
        config.hub.auth_jwks = Some(jwks.clone());
    }
    // After every source (file, environment, flag) is applied, so both the key and the
    // flag are seen.
    reject_removed_hub_options(&config)?;

    if config.ipp.bind.len() > 8 {
        return Err(ConfigError::Invalid(
            "more than 8 IPP bind addresses".into(),
        ));
    }
    if !matches!(config.log.format.as_str(), "text" | "json") {
        return Err(ConfigError::Invalid(
            "log.format must be text or json".into(),
        ));
    }
    if !matches!(
        config.ipp.tls.mode.as_str(),
        "disabled" | "self-signed" | "provided"
    ) {
        return Err(ConfigError::Invalid(
            "ipp.tls.mode must be disabled, self-signed or provided".into(),
        ));
    }
    if config.ipp.tls.mode == "provided"
        && (config.ipp.tls.cert.is_none() || config.ipp.tls.key.is_none())
    {
        return Err(ConfigError::Invalid(
            "provided TLS needs cert and key paths".into(),
        ));
    }
    // The listener gate (DMN-8): the final addresses, whichever source set them
    // (file, environment or flag), are checked once here and again at start.
    crate::gate::check_listeners(
        crate::gate::Surface::Ipp,
        &config.ipp.bind,
        config.ipp.tls.mode != "disabled",
    )
    .map_err(ConfigError::Invalid)?;
    if let Some(bind) = config.hub.bind {
        crate::gate::check_listeners(crate::gate::Surface::Hub, &[bind], false)
            .map_err(ConfigError::Invalid)?;
    }
    input_dirs(&config).map_err(|e| ConfigError::Invalid(e.to_string()))?;
    if config.batch.max_active_batches == 0 || !(1..=3650).contains(&config.batch.retention_days) {
        return Err(ConfigError::Invalid(
            "[batch] max_active_batches must be 1 to 255 and retention_days 1 to 3650".into(),
        ));
    }
    if config.automation.enabled {
        crate::automation::validate_config(&config.automation).map_err(ConfigError::Invalid)?;
    }
    if config.batch.enabled && !config.automation.enabled {
        return Err(ConfigError::Invalid(
            "[batch] enabled needs [automation] enabled = true".into(),
        ));
    }
    if config.sync.hub_url.is_some() {
        return Err(ConfigError::Invalid(
            "sync client publishing is not implemented yet; remove [sync] hub_url".into(),
        ));
    }
    config.pdf.engine.ensure_available()?;
    Ok(config)
}

/// The message for a configuration that still names the removed JWKS source.
pub const REMOVED_AUTH_JWKS_MESSAGE: &str = "`[hub] auth_jwks` (or `--hub-auth-jwks`) is no \
longer supported: this hub does not verify access tickets. Remove the setting to run an open hub.";

/// The message for a hub database given as a PostgreSQL URL. It never contains the URL,
/// which can carry a password.
pub const POSTGRES_HUB_DATABASE_MESSAGE: &str = "hub.database is a URL (such as a PostgreSQL \
URL); reyind has no PostgreSQL hub store (set hub.database to a SQLite file path)";

/// Refuse hub options that were removed, so that a daemon configured for them never
/// comes up as something else. This is the one place the refusal runs: [`load_with_env`]
/// calls it after every override is applied, and the daemon start calls it again for a
/// configuration built in code.
///
/// - `[hub] auth_jwks` (or `--hub-auth-jwks`), with any value, even empty, whether or
///   not `[hub] enabled` is set: a daemon that was configured to require access
///   tickets must never start as an open hub that admits any paired device.
/// - A hub database given as a URL (any value containing `://`, such as `postgres://`):
///   there is no PostgreSQL or other network hub store.
///
/// # Errors
/// [`ConfigError::Invalid`] with a message that never echoes the configured value.
pub fn reject_removed_hub_options(config: &Config) -> Result<(), ConfigError> {
    if config.hub.auth_jwks.is_some() {
        return Err(ConfigError::Invalid(REMOVED_AUTH_JWKS_MESSAGE.into()));
    }
    // Any URL is refused, not only `postgres://`: a hub database is a local SQLite
    // file. Case and surrounding spaces do not get a URL past the check.
    let is_url = config
        .hub
        .database
        .as_deref()
        .is_some_and(|path| path.to_string_lossy().trim().contains("://"));
    if is_url {
        return Err(ConfigError::Invalid(POSTGRES_HUB_DATABASE_MESSAGE.into()));
    }
    Ok(())
}

/// Every directory and file an input directory must never reach: the data directory
/// (the secrets, `automation.db` and the token live under it), the control socket and
/// token, the TLS certificate and private key, the hub database, its sidecars and its lock file, the
/// hub admin socket directory, and the configuration file itself (it can hold the hub
/// root key). They are compared by file identity, not by name.
#[must_use]
pub fn protected_paths(config: &Config) -> Vec<PathBuf> {
    let data = &config.data_dir;
    let mut out = vec![
        data.clone(),
        data.join("secrets"),
        data.join(reyin::automation::store::FILE_NAME),
        control_token(config),
    ];
    let socket = control_socket(config);
    out.extend(socket.parent().map(Path::to_path_buf));
    out.push(socket);
    if let Some(parent) = control_token(config).parent() {
        out.push(parent.to_path_buf());
    }
    out.extend(config.ipp.tls.cert.clone());
    out.extend(config.ipp.tls.key.clone());
    if let Some(tls) = &config.automation.hooks.tls {
        out.push(tls.cert.clone());
        out.push(tls.key.clone());
    }
    if let Some(db) = &config.hub.database {
        for suffix in ["", "-wal", "-shm", "-journal", ".lock"] {
            let mut name = db.clone().into_os_string();
            name.push(suffix);
            out.push(PathBuf::from(name));
        }
    }
    if let Some(admin) = &config.hub.admin_socket {
        out.extend(admin.parent().map(Path::to_path_buf));
        out.push(admin.clone());
    }
    out.extend(config.source.clone());
    out
}

/// The validated input directories of the configuration (CA-08).
///
/// # Errors
/// The [`crate::api::InputDirsError`] of the first bad entry.
pub fn input_dirs(config: &Config) -> Result<crate::api::InputDirs, crate::api::InputDirsError> {
    crate::api::InputDirs::new(&config.automation.input_dirs, &protected_paths(config))
}

/// The control socket path: configured, or derived from the data directory.
pub fn control_socket(config: &Config) -> PathBuf {
    config.control.socket.clone().unwrap_or_else(|| {
        if config.control.mode == ControlMode::Service {
            PathBuf::from(SERVICE_CONTROL_DIR).join("reyind.sock")
        } else {
            config.data_dir.join("reyind.sock")
        }
    })
}

/// The token path: in the data directory, or in service mode the configured path (default
/// inside the control directory).
pub fn control_token(config: &Config) -> PathBuf {
    if config.control.mode == ControlMode::Service {
        return config
            .control
            .token
            .clone()
            .unwrap_or_else(|| PathBuf::from(SERVICE_CONTROL_DIR).join("control.token"));
    }
    config.data_dir.join("control.token")
}

/// The control directory of the service mode.
pub const SERVICE_CONTROL_DIR: &str = "/run/reyin";

/// A refusal to start in service mode (CA-30). The message names the check that failed
/// and never carries a token, a secret or a configuration value other than names and paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceError {
    /// The short name of the failed check.
    pub check: &'static str,
    /// What was wrong, in words.
    pub detail: String,
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "service mode refused ({}): {}", self.check, self.detail)
    }
}

impl std::error::Error for ServiceError {}

fn refuse<T>(check: &'static str, detail: impl Into<String>) -> Result<T, ServiceError> {
    Err(ServiceError {
        check,
        detail: detail.into(),
    })
}

/// The facts about the running process and the system that the service-mode checks read.
/// Production uses [`ServiceEnv::system`]; tests inject every field (the pattern of
/// `bind_control_socket(.., euid)`).
#[derive(Clone, Debug)]
pub struct ServiceEnv {
    /// The effective user id.
    pub euid: u32,
    /// The effective group id.
    pub egid: u32,
    /// The supplementary group ids of the process.
    pub groups: Vec<u32>,
    /// The user id that counts as root for ownership checks (0).
    pub root_uid: u32,
    /// The topmost directory of every ancestor walk, inclusive (`/`).
    pub chain_floor: PathBuf,
    /// The user database (`/etc/passwd`).
    pub passwd: PathBuf,
    /// The group database (`/etc/group`).
    pub group_file: PathBuf,
}

impl ServiceEnv {
    /// The running process and the local user and group files. Accounts of a directory
    /// service (LDAP and the like) are not consulted: the account `reyin` and the people
    /// on the list must be local, and the daemon refuses to start otherwise.
    #[must_use]
    pub fn system() -> Self {
        let groups = rustix::process::getgroups()
            .map(|list| list.into_iter().map(|gid| gid.as_raw()).collect())
            .unwrap_or_default();
        Self {
            euid: rustix::process::geteuid().as_raw(),
            egid: rustix::process::getegid().as_raw(),
            groups,
            root_uid: 0,
            chain_floor: PathBuf::from("/"),
            passwd: PathBuf::from("/etc/passwd"),
            group_file: PathBuf::from("/etc/group"),
        }
    }
}

/// What a successful service-mode validation resolved (CA-30).
#[derive(Clone, Debug)]
pub struct ServicePlan {
    /// The channel parameters for the socket, the token and the peer check.
    pub channel: crate::channel::ServiceChannel,
    /// The control directory (the parent of the socket and the token).
    pub control_dir: PathBuf,
    /// The socket path.
    pub socket: PathBuf,
    /// The token path.
    pub token: PathBuf,
}

/// Look `name` up in a `passwd` or `group` style file and return the numeric id (the third
/// field). A missing name is `Ok(None)`.
fn lookup_id(file: &Path, name: &str, what: &'static str) -> Result<Option<u32>, ServiceError> {
    use std::io::Read;
    const LIMIT: u64 = 4 * 1024 * 1024;
    let database = |detail: String| ServiceError {
        check: "name_database",
        detail,
    };
    if name.is_empty() || name.contains([':', '\n', '\0']) {
        return refuse(what, "an empty or malformed name");
    }
    let mut text = String::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(LIMIT + 1).read_to_string(&mut text))
        .map_err(|e| database(format!("cannot read {}: {e}", file.display())))?;
    if text.len() as u64 > LIMIT {
        return Err(database(format!("{} is larger than 4 MiB", file.display())));
    }
    for line in text.lines() {
        let mut fields = line.split(':');
        if fields.next() != Some(name) {
            continue;
        }
        // The line of the name must carry a plain decimal id; anything else refuses
        // rather than letting a later duplicate win. 0xFFFFFFFF means "unchanged" to chown.
        let id = fields
            .nth(1)
            .filter(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|f| f.parse::<u32>().ok())
            .filter(|id| *id != u32::MAX);
        return match id {
            Some(id) => Ok(Some(id)),
            None => Err(database(format!(
                "the entry for {name:?} in {} has no valid id",
                file.display()
            ))),
        };
    }
    Ok(None)
}

fn lstat(path: &Path, check: &'static str) -> Result<std::fs::Metadata, ServiceError> {
    std::fs::symlink_metadata(path).map_err(|e| ServiceError {
        check,
        detail: format!("cannot inspect {}: {e}", path.display()),
    })
}

/// The configuration file is policy (CA-30): a regular file that is not a link, owned by
/// root, with no group or other write bit, in a chain of real directories owned by root
/// with no group or other write bit. Owner and mode come from the open descriptor of the
/// bytes that were parsed, so a file swapped after the read changes nothing.
fn check_config_file(config: &Config, env: &ServiceEnv) -> Result<(), ServiceError> {
    use std::os::unix::fs::MetadataExt;
    let Some(source) = config.source.as_deref() else {
        return refuse(
            "config_source",
            "service mode needs a configuration file that sets mode = \"service\"",
        );
    };
    let path = std::path::absolute(source).map_err(|e| ServiceError {
        check: "config_source",
        detail: e.to_string(),
    })?;
    let on_disk = lstat(&path, "config_link")?;
    if on_disk.file_type().is_symlink() {
        return refuse(
            "config_link",
            format!("{} is a symbolic link", path.display()),
        );
    }
    let Some(file) = config.source_file else {
        return refuse("config_source", "the configuration file was not inspected");
    };
    if (on_disk.dev(), on_disk.ino()) != (file.dev, file.ino) {
        return refuse(
            "config_replaced",
            format!("{} is not the file that was read", path.display()),
        );
    }
    if !file.regular {
        return refuse(
            "config_not_regular",
            format!("{} is not a regular file", path.display()),
        );
    }
    if file.uid != env.root_uid {
        return refuse(
            "config_owner",
            format!("{} is not owned by root", path.display()),
        );
    }
    if file.mode & 0o022 != 0 {
        return refuse(
            "config_writable",
            format!("{} is writable by group or others", path.display()),
        );
    }
    for ancestor in path.ancestors().skip(1) {
        if !ancestor.starts_with(&env.chain_floor) {
            break;
        }
        let metadata = lstat(ancestor, "config_dir")?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return refuse(
                "config_dir_link",
                format!("{} is not a real directory", ancestor.display()),
            );
        }
        if metadata.uid() != env.root_uid {
            return refuse(
                "config_dir_owner",
                format!("{} is not owned by root", ancestor.display()),
            );
        }
        if metadata.mode() & 0o022 != 0 {
            return refuse(
                "config_dir_writable",
                format!("{} is writable by group or others", ancestor.display()),
            );
        }
    }
    Ok(())
}

/// Validate the service mode and resolve its names (CA-30). Everything here happens before
/// the daemon creates or opens anything; any failure refuses to start.
///
/// # Errors
/// A [`ServiceError`] naming the failed check.
pub fn service_plan(config: &Config, env: &ServiceEnv) -> Result<ServicePlan, ServiceError> {
    use std::os::unix::fs::MetadataExt;
    if env.euid == 0 {
        return refuse(
            "euid_zero",
            "the daemon does not run as root in service mode",
        );
    }
    if !config.control.require_token {
        return refuse(
            "token_off",
            "require_token = false is refused in service mode",
        );
    }
    let Some(group) = config.control.group.as_deref() else {
        return refuse("missing_key", "[control] group is not set");
    };
    let Some(users) = config.control.allowed_users.as_deref() else {
        return refuse("missing_key", "[control] allowed_users is not set");
    };
    if users.is_empty() {
        return refuse("empty_list", "[control] allowed_users is empty");
    }
    let gid = lookup_id(&env.group_file, group, "unknown_group")?.ok_or_else(|| ServiceError {
        check: "unknown_group",
        detail: format!("the control group {group:?} does not exist"),
    })?;
    if gid == 0 {
        return refuse("gid_zero", "the control group must not be group 0");
    }
    let mut allowed_uids = Vec::new();
    for user in users {
        let uid = lookup_id(&env.passwd, user, "unknown_user")?.ok_or_else(|| ServiceError {
            check: "unknown_user",
            detail: format!("the allowed user {user:?} does not exist"),
        })?;
        if uid == 0 {
            return refuse("uid_zero", "root cannot be an allowed user");
        }
        if !allowed_uids.contains(&uid) {
            allowed_uids.push(uid);
        }
    }
    if env.egid != gid && !env.groups.contains(&gid) {
        return refuse(
            "not_in_control_group",
            format!("the daemon user is not a member of the control group {group:?}"),
        );
    }

    check_config_file(config, env)?;

    let data = std::path::absolute(&config.data_dir).map_err(|e| ServiceError {
        check: "data_dir",
        detail: e.to_string(),
    })?;
    let metadata = lstat(&data, "data_dir")?;
    if metadata.file_type().is_symlink() {
        return refuse("data_dir_link", "the data directory is a symbolic link");
    }
    if !metadata.is_dir() {
        return refuse("data_dir", "the data directory is not a directory");
    }
    if metadata.uid() != env.euid || metadata.mode() & 0o7777 != 0o700 {
        return refuse(
            "data_dir_mode",
            "the data directory is not mode 0700 and owned by the daemon user",
        );
    }

    let socket = control_socket(config);
    let token = control_token(config);
    if !socket.is_absolute() || !token.is_absolute() {
        return refuse(
            "control_path",
            "the socket and token paths must be absolute",
        );
    }
    if [&socket, &token].iter().any(|path| {
        path.components().any(|c| {
            matches!(
                c,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    }) {
        return refuse(
            "control_path",
            "the socket and token paths must not contain . or .. components",
        );
    }
    let (Some(control_dir), Some(token_dir)) = (socket.parent(), token.parent()) else {
        return refuse("control_path", "the socket and token need a directory");
    };
    if control_dir != token_dir {
        return refuse(
            "socket_outside_control_dir",
            "the socket and the token must lie directly in the same control directory",
        );
    }
    if control_dir.starts_with(&data) || data.starts_with(control_dir) {
        return refuse(
            "control_dir_in_data_dir",
            "the control directory must not overlap the data directory",
        );
    }

    let channel = crate::channel::ServiceChannel {
        euid: env.euid,
        gid,
        allowed_uids,
        root_uid: env.root_uid,
        chain_floor: env.chain_floor.clone(),
    };
    crate::channel::check_service_directory(control_dir, &channel).map_err(|e| ServiceError {
        check: "control_dir",
        detail: e.to_string(),
    })?;

    let inbox = config.automation.input_dirs.len();
    if inbox > 1 || (inbox == 0 && config.automation.enabled) {
        return refuse(
            "input_dirs",
            "service mode takes exactly one input directory, the inbox",
        );
    }
    // CA-33: the inbox is a real directory of the daemon user and the control group,
    // exactly 2770, so no other account can plant input or read order data.
    if let Some(dir) = config.automation.input_dirs.first() {
        let metadata = lstat(dir, "inbox")?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return refuse("inbox", "the inbox is not a real directory");
        }
        if metadata.uid() != env.euid || metadata.gid() != gid || metadata.mode() & 0o7777 != 0o2770
        {
            return refuse(
                "inbox",
                "the inbox is not mode 2770, owned by the daemon user with the control group",
            );
        }
        crate::channel::check_service_ancestors(dir, &channel).map_err(|e| ServiceError {
            check: "inbox",
            detail: e.to_string(),
        })?;
    }
    Ok(ServicePlan {
        control_dir: control_dir.to_path_buf(),
        socket,
        token,
        channel,
    })
}

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

fn read_config_text(path: &Path) -> Result<(String, SourceFile), ConfigError> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    #[cfg(unix)]
    let source_file = SourceFile {
        uid: metadata.uid(),
        mode: metadata.mode() & 0o7777,
        regular: metadata.is_file(),
        dev: metadata.dev(),
        ino: metadata.ino(),
    };
    #[cfg(not(unix))]
    let source_file = SourceFile {
        uid: 0,
        mode: 0,
        regular: metadata.is_file(),
        dev: 0,
        ino: 0,
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ConfigError::Io)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigError::Invalid(
            "config file is larger than 1 MiB".into(),
        ));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| ConfigError::Invalid("config is not UTF-8".into()))?;
    Ok((text, source_file))
}

fn parse_error(error: toml::de::Error) -> ConfigError {
    let text = error.to_string();
    if text.contains("expected `hayro` or `pdfium`") {
        return ConfigError::Invalid("pdf.engine must be hayro or pdfium".into());
    }
    // Never echo the source line: it can contain key material.
    let offset = error.span().map(|span| span.start).unwrap_or(0);
    ConfigError::Invalid(format!("TOML parse error at byte offset {offset}"))
}

fn parse_bool(text: &str) -> Result<bool, ConfigError> {
    match text {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::Invalid(format!("not a boolean: {text}"))),
    }
}

fn parse_addr(text: &str) -> Result<SocketAddr, ConfigError> {
    text.parse()
        .map_err(|_| ConfigError::Invalid(format!("not a socket address: {text}")))
}

fn parse_addrs(text: &str) -> Result<Vec<SocketAddr>, ConfigError> {
    text.split(',')
        .map(|part| parse_addr(part.trim()))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Until the service asks the shared rule itself, its Unix default must still be the rule's
    /// answer for a service: the editor's engine and the command line read that rule, and a
    /// difference would put two programs in two folders. (Windows differs until the service
    /// compiles there.)
    #[cfg(unix)]
    #[test]
    fn the_default_data_dir_is_the_shared_rules_service_answer() {
        use reyin_core::paths::{Program, default_root};
        assert_eq!(
            Some(default_data_dir()),
            default_root(Program::Service).ok()
        );
    }

    #[test]
    fn debug_redacts_the_hub_root_key_and_tls_key() {
        let mut config = Config::default();
        config.hub.root_key = Some("ab".repeat(32));
        config.ipp.tls.mode = "provided".into();
        config.ipp.tls.key = Some(PathBuf::from("/secret/key.pem"));
        let text = format!("{config:?}");
        assert!(!text.contains("abababab"));
        assert!(!text.contains("key.pem"));
        assert!(text.contains("[redacted]"));
    }

    #[test]
    fn pdf_engine_defaults_to_hayro() {
        // A maintainer decision of 2026-11-07: no engine defined means hayro.
        assert_eq!(Config::default().pdf.engine, PdfEngine::Hayro);
    }

    #[test]
    fn pdf_engine_parses_and_rejects_unknown() {
        assert_eq!(PdfEngine::parse("hayro").unwrap(), PdfEngine::Hayro);
        assert_eq!(PdfEngine::parse("pdfium").unwrap(), PdfEngine::Pdfium);
        assert!(PdfEngine::parse("bogus").is_err());
    }

    #[test]
    fn pdf_input_is_off_by_default_and_turns_on_explicitly() {
        assert!(!Config::default().pdf.input);
        let config: Config =
            toml::from_str("data_dir = \"/tmp/reyin\"\n[pdf]\ninput = true\n").unwrap();
        assert!(config.pdf.input);
    }

    #[test]
    fn config_without_pdf_section_defaults_to_hayro() {
        let config: Config = toml::from_str("data_dir = \"/tmp/reyin\"\n").expect("minimal config");
        assert_eq!(config.pdf.engine, PdfEngine::Hayro);
    }

    #[test]
    fn a_build_without_the_pdfium_feature_refuses_the_engine() {
        assert!(PdfEngine::Hayro.ensure_available().is_ok());
        assert_eq!(
            PdfEngine::Pdfium.ensure_available().is_ok(),
            cfg!(feature = "pdfium")
        );
    }

    #[test]
    fn pdfium_engine_parses_from_config() {
        let config: Config =
            toml::from_str("data_dir = \"/tmp/reyin\"\n[pdf]\nengine = \"pdfium\"\n")
                .expect("pdfium config");
        assert_eq!(config.pdf.engine, PdfEngine::Pdfium);
    }

    #[test]
    fn parses_environment_addresses() {
        assert_eq!(parse_addrs("127.0.0.1:1, [::1]:2").expect("addrs").len(), 2);
        assert!(parse_addrs("nonsense").is_err());
    }

    #[test]
    fn parse_bool_accepts_common_forms_and_rejects_others() {
        for text in ["1", "true", "yes", "on"] {
            assert!(parse_bool(text).unwrap(), "{text}");
        }
        for text in ["0", "false", "no", "off"] {
            assert!(!parse_bool(text).unwrap(), "{text}");
        }
        assert!(parse_bool("maybe").is_err());
    }
}

#[cfg(test)]
mod default_path_tests {
    use super::*;

    #[test]
    fn missing_default_path_falls_back_to_defaults() {
        // The platform default path is not expected to exist in the test
        // environment; the important property is that load(None) succeeds
        // rather than probing an arbitrary cwd file.
        let config = load(None, &Overrides::default()).expect("defaults");
        assert_eq!(config.log.level, "info");
    }
}
