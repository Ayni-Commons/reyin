//! The public IPP server: configuration, queues and lifecycle.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use reyin_channel::{ChannelError, EndpointPolicy};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::auth::AuthPolicy;
use crate::dnssd::{self, ServiceDescription, ServiceRecord};
use crate::http::{self, ServeConfig};
use crate::jobs::JobSink;
use crate::service::{IppHandler, ServiceState};
use crate::tls;
use crate::upload::{UploadLimits, UploadTable};

/// TLS mode for the listeners.
#[derive(Clone, Debug)]
pub enum TlsMode {
    /// A persisted self-signed identity in this directory.
    SelfSigned {
        /// Data directory holding the certificate and key.
        dir: PathBuf,
    },
    /// A user-provided certificate and key (PEM).
    Provided {
        /// Certificate chain path.
        cert: PathBuf,
        /// Private key path.
        key: PathBuf,
    },
    /// Plain HTTP only (loopback or a trusted LAN).
    Disabled,
}

/// DNS-SD advertisement mode.
#[derive(Clone)]
pub enum DnsSdMode {
    /// Advertise through a host-provided registrar (Apple dns_sd, Android NSD).
    /// Used only when a listener is reachable from another host: a server whose
    /// every listener is on loopback advertises nothing.
    Host(Arc<dyn DnsSdRegistrar>),
    /// No advertisement.
    Off,
}

impl std::fmt::Debug for DnsSdMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(_) => formatter.write_str("Host(..)"),
            Self::Off => formatter.write_str("Off"),
        }
    }
}

/// How administrative operations authenticate.
#[derive(Clone, Debug)]
pub enum AdminAuth {
    /// Only clients on the loopback interface may use the service.
    LocalOnly,
    /// HTTP Basic over TLS with the given user/password pairs.
    Basic {
        /// Accepted credentials.
        users: Vec<(String, String)>,
    },
}

/// The description of one queue to serve.
#[derive(Clone, Debug)]
pub struct QueueSpec {
    /// Stable queue id (the printer id string).
    pub id: String,
    /// URL path segment, e.g. lab-printer.
    pub slug: String,
    /// Human printer name.
    pub name: String,
    /// Make and model.
    pub model: String,
    /// Supported document formats for the PDL TXT value.
    pub formats: Vec<String>,
    /// Printer UUID for the UUID TXT value.
    pub uuid: String,
    /// URF capability string.
    pub urf: String,
    /// Printer description facts for Get-Printer-Attributes.
    pub facts: crate::attributes::PrinterFacts,
}

/// A public queue description returned by IppServer::queues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueInfo {
    /// Stable queue id.
    pub id: String,
    /// Human name.
    pub name: String,
    /// Resource path segment.
    pub slug: String,
    /// ipp and ipps URIs.
    pub uris: Vec<String>,
}

/// The source of queues and their job sinks (the facade wires core here).
pub trait QueueSet: Send + Sync {
    /// The queues to serve.
    fn specs(&self) -> Vec<QueueSpec>;
    /// The job sink for a queue slug.
    fn sink(&self, slug: &str) -> Option<Arc<dyn JobSink>>;
}

/// Server configuration.
#[derive(Clone, Debug)]
pub struct IppConfig {
    /// Listen addresses.
    pub bind: Vec<SocketAddr>,
    /// TLS mode.
    pub tls: TlsMode,
    /// DNS-SD mode.
    pub dns_sd: DnsSdMode,
    /// Instance name template (host is substituted for {host}).
    pub name_template: String,
    /// Administrative authentication.
    pub admin_auth: AdminAuth,
    /// Maximum document bytes.
    pub max_document_bytes: u64,
    /// Retained jobs per queue (informational for now).
    pub max_jobs_per_queue: u32,
    /// Serve the human status page.
    pub web_ui: bool,
    /// Source-code link shown in the web UI.
    pub source_url: Option<String>,
    /// Optional 48/128/512 px icons.
    pub icon_png: Option<[Vec<u8>; 3]>,
    /// Host name used for instance labels and SANs.
    pub hostname: String,
    /// Serve only TLS, even on a loopback listener. Off by default: a loopback
    /// listener also answers plaintext HTTP (the one-port mode that operating-system
    /// print dialogs need). A listener on any other address is always TLS-only
    /// (IPP-1). With this set, a configuration without TLS is refused.
    pub require_tls: bool,
}
impl Default for IppConfig {
    fn default() -> Self {
        Self {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 8631))],
            tls: TlsMode::Disabled,
            dns_sd: DnsSdMode::Off,
            name_template: "{model} @ {host}".to_string(),
            admin_auth: AdminAuth::LocalOnly,
            max_document_bytes: 64 * 1024 * 1024,
            max_jobs_per_queue: 100,
            web_ui: true,
            source_url: None,
            icon_png: None,
            hostname: "localhost".to_string(),
            require_tls: false,
        }
    }
}

/// A host DNS-SD registrar (Apple dns_sd, Android NSD, system mDNS).
#[async_trait]
pub trait DnsSdRegistrar: Send + Sync {
    /// Register a service instance.
    async fn register(&self, record: ServiceRecord) -> Result<RegistrationId, IppServerError>;
    /// Update the TXT record of a registration.
    async fn update_txt(
        &self,
        id: RegistrationId,
        txt: Vec<(String, String)>,
    ) -> Result<(), IppServerError>;
    /// Remove a registration.
    async fn unregister(&self, id: RegistrationId) -> Result<(), IppServerError>;
}

/// Opaque registration handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegistrationId(pub u64);

/// Server start failure.
#[derive(Debug, thiserror::Error)]
pub enum IppServerError {
    /// No queues were provided.
    #[error("no queues to serve")]
    NoQueues,
    /// A listen address could not be bound.
    #[error("ipp bind failed: {0}")]
    Bind(#[from] std::io::Error),
    /// TLS setup failed.
    #[error("ipp tls setup failed: {0}")]
    Tls(#[from] tls::TlsError),
    /// Basic authentication requires TLS.
    #[error("basic authentication requires TLS")]
    BasicWithoutTls,
    /// DNS-SD registration failed.
    #[error("ipp dns-sd registration failed")]
    DnsSd,
    /// The built-in mDNS responder is wired by the daemon, not this crate.
    #[error("built-in mDNS is not available in this crate")]
    BuiltinDnsSdUnavailable,
    /// The core backend failed (discovery or printer lookup).
    #[error("ipp core backend failed")]
    Core,
    /// LocalOnly administration requires loopback bind addresses.
    #[error("local-only administration requires loopback bind addresses")]
    LocalOnlyNonLoopback,
    /// The listener gate refused a bind address (E_INSECURE_CHANNEL): a listener
    /// that is not on a loopback address needs TLS 1.3 (CH-11).
    #[error("E_INSECURE_CHANNEL: {0}")]
    Channel(#[from] ChannelError),
    /// TLS was required (`IppConfig::require_tls`) but is disabled.
    #[error("TLS is required but the TLS mode is disabled")]
    TlsRequired,
}

/// A running IPP server.
pub struct IppServer {
    queues: Vec<QueueInfo>,
    addrs: Vec<SocketAddr>,
    tasks: Vec<JoinHandle<()>>,
    registrar: Option<Arc<dyn DnsSdRegistrar>>,
    registrations: Mutex<BTreeMap<String, Vec<RegistrationId>>>,
    records: BTreeMap<String, Vec<ServiceRecord>>,
    shared: Mutex<Vec<String>>,
}

impl IppServer {
    /// Start serving the given queues on the configured addresses.
    pub async fn start(
        queues: Arc<dyn QueueSet>,
        config: IppConfig,
    ) -> Result<Self, IppServerError> {
        let specs = queues.specs();
        if specs.is_empty() {
            return Err(IppServerError::NoQueues);
        }
        let tls_enabled = !matches!(config.tls, TlsMode::Disabled);
        // the listener gate (CH-11, DMN-8) comes first, before any other check, any
        // file read or socket opened: a non-loopback address needs TLS
        for bind in &config.bind {
            EndpointPolicy::check_bind(*bind, tls_enabled)?;
        }
        if matches!(config.admin_auth, AdminAuth::Basic { .. }) && !tls_enabled {
            return Err(IppServerError::BasicWithoutTls);
        }
        if config.require_tls && !tls_enabled {
            return Err(IppServerError::TlsRequired);
        }
        let any_remote = config
            .bind
            .iter()
            .any(|bind| EndpointPolicy::check_bind(*bind, false).is_err());
        if matches!(config.admin_auth, AdminAuth::LocalOnly) && any_remote {
            return Err(IppServerError::LocalOnlyNonLoopback);
        }
        // Plaintext is served only when every listener is on loopback and TLS is not
        // required (the same rule as `http::serve`). Otherwise the server announces and
        // lists TLS only (IPP-1).
        let plaintext = !config.require_tls && !any_remote;
        let scheme = if plaintext { "http" } else { "https" };
        let tls_config = build_tls(&config, any_remote)?;
        let policy = policy_for(&config.admin_auth);
        let mut listeners = Vec::new();
        for bind in &config.bind {
            listeners.push(TcpListener::bind(bind).await?);
        }
        let mut addrs = Vec::new();
        for listener in &listeners {
            addrs.push(listener.local_addr()?);
        }
        let port = addrs.first().map(|addr| addr.port()).unwrap_or(0);
        let mut handlers = BTreeMap::new();
        let mut default = None;
        let mut states = Vec::new();
        for spec in &specs {
            let Some(sink) = queues.sink(&spec.slug) else {
                continue;
            };
            let mut state =
                ServiceState::with_policy_and_web_ui(sink, policy.clone(), config.web_ui);
            let queue = queue_info(spec, &config.hostname, port, tls_enabled, plaintext);
            state.printer_uri = queue.uris.first().cloned().unwrap_or_default();
            state.uploads = Mutex::new(UploadTable::new(UploadLimits {
                max_upload_bytes: usize::try_from(config.max_document_bytes)
                    .unwrap_or(usize::MAX)
                    .min(64 * 1024 * 1024),
                ..UploadLimits::default()
            }));
            state.printer = spec.facts.clone();
            state.printer.uris = queue.uris.clone();
            // parallel to the URI list: `ipp` (plaintext) first when it is served, then `ipps`
            let mut security = Vec::new();
            let mut authentication = Vec::new();
            if plaintext {
                security.push("none".to_string());
                authentication.push("none".to_string());
            }
            if tls_enabled {
                security.push("tls".to_string());
                authentication.push(match &config.admin_auth {
                    AdminAuth::Basic { .. } => "basic".to_string(),
                    AdminAuth::LocalOnly => "none".to_string(),
                });
            }
            state.printer.security = security;
            state.printer.authentication = authentication;
            state.printer.icons_base = Some(format!(
                "{scheme}://{}:{}/ipp/print/{}",
                config.hostname, port, spec.slug
            ));
            state.printer.more_info = if config.web_ui {
                Some(format!("{scheme}://{}:{}/", config.hostname, port))
            } else {
                None
            };
            state.printer.icons = state.printer.icons && config.icon_png.is_some();
            let state = Arc::new(state);
            let handler = Arc::new(IppHandler::from_state(Arc::clone(&state)));
            handlers.insert(spec.slug.clone(), handler);
            if default.is_none() {
                default = Some(Arc::clone(handlers.get(&spec.slug).expect("inserted")));
            }
            states.push((spec.clone(), state));
        }
        let Some(default) = default else {
            return Err(IppServerError::NoQueues);
        };
        let multi = Arc::new(MultiQueueHandler {
            handlers,
            default,
            icons: config.icon_png.clone(),
        });
        let serve_config = ServeConfig {
            body_limit: usize::try_from(config.max_document_bytes).unwrap_or(usize::MAX),
            require_tls: config.require_tls,
            ..ServeConfig::default()
        };
        // One guard for every listener: the `Host` allow list comes from this
        // configuration and the connection budget is server-wide.
        let guard = http::ServerGuard::new(&config.hostname, http::MAX_CONNECTIONS);
        let mut tasks = Vec::new();
        for listener in listeners {
            let tls = tls_config.clone();
            let handler = Arc::clone(&multi);
            let config = serve_config;
            let guard = guard.clone();
            tasks.push(tokio::spawn(async move {
                let _ = http::serve_guarded(listener, tls, config, guard, handler).await;
            }));
        }
        let admin_url = if config.web_ui {
            Some(format!("{scheme}://{}:{}/", config.hostname, port))
        } else {
            None
        };
        let mut records = BTreeMap::new();
        for (spec, _) in &states {
            let path = format!("ipp/print/{}", spec.slug);
            let description = ServiceDescription {
                instance: &spec.name,
                model: &spec.model,
                port,
                tls: tls_enabled,
                plaintext,
                path: &path,
                formats: &spec.formats,
                admin_url: admin_url.as_deref(),
                note: None,
                uuid: &spec.uuid,
                urf: &spec.urf,
            };
            records.insert(spec.slug.clone(), dnssd::records(&description));
        }
        // DNS-SD never advertises a listener that only this device can reach: with
        // every bind on loopback, sharing registers nothing.
        let registrar = match &config.dns_sd {
            DnsSdMode::Host(registrar) if any_remote => Some(Arc::clone(registrar)),
            DnsSdMode::Host(_) | DnsSdMode::Off => None,
        };
        let queues_info = specs
            .iter()
            .map(|spec| queue_info(spec, &config.hostname, port, tls_enabled, plaintext))
            .collect();
        Ok(Self {
            queues: queues_info,
            addrs,
            tasks,
            registrar,
            registrations: Mutex::new(BTreeMap::new()),
            records,
            shared: Mutex::new(Vec::new()),
        })
    }

    /// The public queue descriptions.
    pub fn queues(&self) -> Vec<QueueInfo> {
        self.queues.clone()
    }

    /// The bound listen addresses.
    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.addrs.clone()
    }

    /// Enable or disable sharing (DNS-SD advertisement) for one queue id. On a
    /// server whose every listener is on loopback this registers nothing: no
    /// other device could reach the service it would announce.
    pub async fn set_shared(&self, queue_id: &str, shared: bool) -> Result<(), IppServerError> {
        let Some(slug) = self
            .queues
            .iter()
            .find(|queue| queue.id == queue_id)
            .map(|queue| queue.slug.clone())
        else {
            return Err(IppServerError::DnsSd);
        };
        let Some(registrar) = &self.registrar else {
            return Ok(());
        };
        if shared {
            if self.shared.lock().expect("shared lock").contains(&slug) {
                return Ok(());
            }
            let Some(records) = self.records.get(&slug).cloned() else {
                return Err(IppServerError::DnsSd);
            };
            let mut registrations = Vec::new();
            for record in records {
                registrations.push(registrar.register(record).await?);
            }
            self.registrations
                .lock()
                .expect("registration lock")
                .insert(slug.clone(), registrations);
            self.shared.lock().expect("shared lock").push(slug);
            Ok(())
        } else {
            let removed = self
                .shared
                .lock()
                .expect("shared lock")
                .iter()
                .position(|known| known == &slug);
            if let Some(position) = removed {
                self.shared.lock().expect("shared lock").remove(position);
            }
            let registrations = self
                .registrations
                .lock()
                .expect("registration lock")
                .remove(&slug)
                .unwrap_or_default();
            for id in registrations {
                registrar.unregister(id).await?;
            }
            Ok(())
        }
    }

    /// Stop serving and unregister from DNS-SD.
    pub async fn stop(self) -> Result<(), IppServerError> {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(registrar) = &self.registrar {
            let all: BTreeMap<String, Vec<RegistrationId>> = {
                let mut registrations = self.registrations.lock().expect("registration lock");
                std::mem::take(&mut *registrations)
            };
            for (_, registrations) in all {
                for id in registrations {
                    let _ = registrar.unregister(id).await;
                }
            }
        }
        Ok(())
    }
}

fn policy_for(admin_auth: &AdminAuth) -> AuthPolicy {
    match admin_auth {
        AdminAuth::LocalOnly => AuthPolicy {
            require_tls: false,
            allow_anonymous: true,
            allow_raw_jobs: false,
            users: Vec::new(),
        },
        AdminAuth::Basic { users } => AuthPolicy {
            require_tls: true,
            allow_anonymous: false,
            allow_raw_jobs: false,
            users: users.clone(),
        },
    }
}

fn build_tls(
    config: &IppConfig,
    any_remote: bool,
) -> Result<Option<Arc<rustls::ServerConfig>>, IppServerError> {
    match &config.tls {
        TlsMode::Disabled => Ok(None),
        TlsMode::SelfSigned { dir } => {
            let mut ips = vec![
                IpAddr::from([127, 0, 0, 1]),
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            ];
            for bind in &config.bind {
                ips.push(bind.ip());
            }
            ips.sort();
            ips.dedup();
            let mut identity = tls::load_or_generate(dir, &config.hostname, &ips)?;
            if any_remote {
                // the key that is served is the text read through the checked handle
                identity.key_pem = tls::read_private_key_file(&dir.join(tls::KEY_FILE))?;
            }
            Ok(Some(tls::server_config(&identity)?))
        }
        TlsMode::Provided { cert, key } => {
            // a listener reachable from another host loads only a user-only key that
            // the process owns, read through the handle that was checked (CH-11)
            let key_pem = if any_remote {
                tls::read_private_key_file(key)?
            } else {
                std::fs::read_to_string(key)?
            };
            let identity = tls::Identity {
                cert_pem: std::fs::read_to_string(cert)?,
                key_pem,
            };
            Ok(Some(tls::server_config(&identity)?))
        }
    }
}

fn queue_info(spec: &QueueSpec, host: &str, port: u16, tls: bool, plaintext: bool) -> QueueInfo {
    let mut uris = Vec::new();
    if plaintext || !tls {
        uris.push(format!("ipp://{host}:{port}/ipp/print/{}", spec.slug));
    }
    if tls {
        uris.push(format!("ipps://{host}:{port}/ipp/print/{}", spec.slug));
    }
    QueueInfo {
        id: spec.id.clone(),
        name: spec.name.clone(),
        slug: spec.slug.clone(),
        uris,
    }
}

/// Routes each request to its queue's IPP handler.
struct MultiQueueHandler {
    handlers: BTreeMap<String, Arc<IppHandler>>,
    default: Arc<IppHandler>,
    icons: Option<[Vec<u8>; 3]>,
}

impl http::Handler for MultiQueueHandler {
    fn pre_admission(
        &self,
        secure: bool,
        authorization: Option<&str>,
        route: &http::Route,
        operation: Option<u16>,
        config: &ServeConfig,
    ) -> http::Admission {
        match route {
            http::Route::Print { queue: Some(slug) } => match self.handlers.get(slug) {
                Some(handler) => {
                    handler.pre_admission(secure, authorization, route, operation, config)
                }
                None => http::Admission::Deny(icon_not_found()),
            },
            http::Route::Print { queue: None } => {
                self.default
                    .pre_admission(secure, authorization, route, operation, config)
            }
            http::Route::Status | http::Route::Icon { .. } | http::Route::Health => {
                http::Admission::Allow {
                    body_limit: crate::service::PRE_AUTH_BODY_LIMIT.min(config.body_limit),
                }
            }
        }
    }

    fn handle(
        &self,
        request: http::Admitted,
    ) -> ::http::Response<http_body_util::Full<bytes::Bytes>> {
        let handler = match &request.route {
            http::Route::Print { queue } => match queue {
                Some(slug) => match self.handlers.get(slug) {
                    Some(handler) => Arc::clone(handler),
                    None => {
                        let body = crate::service::status_for(&request.body, 0x0406);
                        return crate::service::ipp_response(body);
                    }
                },
                None => Arc::clone(&self.default),
            },
            http::Route::Status | http::Route::Health => Arc::clone(&self.default),
            http::Route::Icon { size, .. } => {
                let Some(icons) = &self.icons else {
                    return icon_not_found();
                };
                let index = match size {
                    48 => 0,
                    128 => 1,
                    512 => 2,
                    _ => return icon_not_found(),
                };
                return image_response(icons[index].clone());
            }
        };
        handler.handle(request)
    }
}

fn image_response(bytes: Vec<u8>) -> ::http::Response<http_body_util::Full<bytes::Bytes>> {
    ::http::Response::builder()
        .status(::http::StatusCode::OK)
        .header(::http::header::CONTENT_TYPE, "image/png")
        .body(http_body_util::Full::new(bytes::Bytes::from(bytes)))
        .expect("static response")
}

fn icon_not_found() -> ::http::Response<http_body_util::Full<bytes::Bytes>> {
    ::http::Response::builder()
        .status(::http::StatusCode::NOT_FOUND)
        .body(http_body_util::Full::new(bytes::Bytes::new()))
        .expect("static response")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::codec::{Attribute, Group, Request, Value, Version, encode_request};
    use crate::jobs::{JobInfo, JobSink, JobState, SubmitError, SubmittedDocument};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    #[derive(Default)]
    struct MemorySink {
        jobs: Mutex<Vec<JobInfo>>,
    }
    impl JobSink for MemorySink {
        fn submit(
            &self,
            document: SubmittedDocument,
            job_id: Option<u32>,
        ) -> Result<JobInfo, SubmitError> {
            let mut jobs = self.jobs.lock().unwrap();
            let job_id = job_id.unwrap_or(jobs.len() as u32 + 1);
            let info = JobInfo {
                job_id,
                state: JobState::Pending,
                name: document.name,
                owner: document.user,
                reasons: Vec::new(),
            };
            jobs.push(info.clone());
            Ok(info)
        }
        fn cancel(&self, _job_id: u32) -> Result<(), SubmitError> {
            Err(SubmitError::NotFound)
        }
        fn info(&self, _job_id: u32) -> Option<JobInfo> {
            None
        }
        fn list(&self) -> Vec<JobInfo> {
            self.jobs.lock().unwrap().clone()
        }
    }

    struct TestQueues {
        specs: Vec<QueueSpec>,
        sinks: BTreeMap<String, Arc<dyn JobSink>>,
    }
    impl QueueSet for TestQueues {
        fn specs(&self) -> Vec<QueueSpec> {
            self.specs.clone()
        }
        fn sink(&self, slug: &str) -> Option<Arc<dyn JobSink>> {
            self.sinks.get(slug).cloned()
        }
    }

    fn spec(slug: &str, id: &str) -> QueueSpec {
        QueueSpec {
            id: id.into(),
            slug: slug.into(),
            name: format!("Queue {slug}"),
            model: "Reyin".into(),
            formats: vec!["image/png".into()],
            uuid: "uuid-1".into(),
            urf: "V1.4".into(),
            facts: crate::attributes::PrinterFacts::default(),
        }
    }

    fn queues() -> Arc<TestQueues> {
        let mut sinks: BTreeMap<String, Arc<dyn JobSink>> = BTreeMap::new();
        sinks.insert("lab".into(), Arc::new(MemorySink::default()));
        sinks.insert("office".into(), Arc::new(MemorySink::default()));
        Arc::new(TestQueues {
            specs: vec![spec("lab", "printer-1"), spec("office", "printer-2")],
            sinks,
        })
    }

    fn config() -> IppConfig {
        IppConfig {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            ..IppConfig::default()
        }
    }

    fn get_printer_request() -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation: 0x000B,
            request_id: 7,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print/lab".into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        encode_request(&request).unwrap()
    }

    async fn post(addr: SocketAddr, path: &str) -> Vec<u8> {
        let body = get_printer_request();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        response[split..].to_vec()
    }

    async fn get_raw(addr: SocketAddr, path: &str) -> Vec<u8> {
        let request = format!(
            "GET {path} HTTP/1.1
Host: localhost
Connection: close

"
        );
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        response
    }

    async fn post_status(addr: SocketAddr, path: &str) -> u16 {
        let body = get_printer_request();
        let head = format!(
            "POST {path} HTTP/1.1
Host: localhost
Content-Type: application/ipp
Content-Length: {}
Connection: close

",
            body.len()
        );
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let text = String::from_utf8_lossy(&response);
        text.split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    async fn get(addr: SocketAddr, path: &str) -> String {
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn serves_queues_and_routes_requests() {
        let server = IppServer::start(queues(), config()).await.unwrap();
        let addr = server.addrs()[0];
        let body = post(addr, "/ipp/print/lab").await;
        assert_eq!(u16::from_be_bytes([body[2], body[3]]), 0x0000);
        let missing = post_status(addr, "/ipp/print/nope").await;
        assert_eq!(missing, 404);
        let page = get(addr, "/").await;
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        assert!(page.contains("text/html"), "{page}");
        server.stop().await.unwrap();
    }

    #[derive(Default)]
    struct FakeRegistrar {
        records: Mutex<Vec<ServiceRecord>>,
        unregistered: Mutex<Vec<RegistrationId>>,
    }
    #[async_trait::async_trait]
    impl DnsSdRegistrar for FakeRegistrar {
        async fn register(&self, record: ServiceRecord) -> Result<RegistrationId, IppServerError> {
            let mut records = self.records.lock().unwrap();
            records.push(record);
            Ok(RegistrationId(records.len() as u64))
        }
        async fn update_txt(
            &self,
            _id: RegistrationId,
            _txt: Vec<(String, String)>,
        ) -> Result<(), IppServerError> {
            Ok(())
        }
        async fn unregister(&self, id: RegistrationId) -> Result<(), IppServerError> {
            self.unregistered.lock().unwrap().push(id);
            Ok(())
        }
    }

    // Unix only: Windows refuses every private key file of a listener other hosts can reach
    // until its access list can be checked, so no such listener starts there.
    #[cfg(unix)]
    #[tokio::test]
    async fn dns_sd_registrations_follow_sharing() {
        // a listener other hosts can reach (wildcard, so TLS and Basic are required)
        let dir = crate::tls::private_tempdir();
        let registrar = Arc::new(FakeRegistrar::default());
        let config = IppConfig {
            bind: vec![SocketAddr::from(([0, 0, 0, 0], 0))],
            tls: TlsMode::SelfSigned {
                dir: dir.path().to_path_buf(),
            },
            admin_auth: AdminAuth::Basic {
                users: vec![("admin".into(), "secret".into())],
            },
            dns_sd: DnsSdMode::Host(registrar.clone()),
            ..IppConfig::default()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        server.set_shared("printer-1", true).await.unwrap();
        // TLS only off loopback: only the _ipps record is advertised.
        assert_eq!(registrar.records.lock().unwrap().len(), 1);
        server.set_shared("printer-1", false).await.unwrap();
        assert_eq!(registrar.unregistered.lock().unwrap().len(), 1);
        server.stop().await.unwrap();
    }

    /// A server that only loopback clients can reach announces nothing on
    /// the LAN, whatever the sharing switch says.
    #[tokio::test]
    async fn loopback_only_server_never_advertises() {
        let registrar = Arc::new(FakeRegistrar::default());
        let both = IppConfig {
            bind: vec![
                SocketAddr::from(([127, 0, 0, 1], 0)),
                SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
            ],
            dns_sd: DnsSdMode::Host(registrar.clone()),
            ..IppConfig::default()
        };
        let server = match IppServer::start(queues(), both).await {
            Ok(server) => server,
            // a host without IPv6 loopback: the one-address case below still runs
            Err(IppServerError::Bind(_)) => IppServer::start(
                queues(),
                IppConfig {
                    dns_sd: DnsSdMode::Host(registrar.clone()),
                    ..config()
                },
            )
            .await
            .unwrap(),
            Err(other) => panic!("{other}"),
        };
        server.set_shared("printer-1", true).await.unwrap();
        server.set_shared("printer-2", true).await.unwrap();
        assert!(registrar.records.lock().unwrap().is_empty());
        server.set_shared("printer-1", false).await.unwrap();
        server.stop().await.unwrap();
        assert!(registrar.unregistered.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn serves_icons_when_configured() {
        let config = IppConfig {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            icon_png: Some([vec![1], vec![2], vec![3]]),
            ..IppConfig::default()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let addr = server.addrs()[0];
        let response = get_raw(addr, "/ipp/print/icon-48.png").await;
        assert!(response.starts_with(b"HTTP/1.1 200"));
        assert!(response.windows(9).any(|window| window == b"image/png"));
        let missing = get_raw(addr, "/ipp/print/icon-99.png").await;
        assert!(missing.starts_with(b"HTTP/1.1 404"));
        server.stop().await.unwrap();
    }

    #[tokio::test]
    async fn hostname_produces_usable_uris() {
        let config = IppConfig {
            hostname: "printer.local".to_string(),
            ..config()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let uris = &server.queues()[0].uris;
        assert!(uris.iter().any(|uri| uri.contains("printer.local")));
        assert!(!uris.iter().any(|uri| uri.contains("0.0.0.0")));
        server.stop().await.unwrap();
    }

    #[test]
    fn pre_admission_routes_to_the_queue_handler() {
        use crate::auth::AuthPolicy;
        use crate::http::Admission;
        use crate::http::Handler as _;
        let restricted = Arc::new(IppHandler::with_policy(
            Arc::new(MemorySink::default()),
            AuthPolicy {
                require_tls: true,
                allow_anonymous: false,
                allow_raw_jobs: false,
                users: Vec::new(),
            },
        ));
        let default = Arc::new(IppHandler::with_policy(
            Arc::new(MemorySink::default()),
            AuthPolicy::default(),
        ));
        let mut handlers: BTreeMap<String, Arc<IppHandler>> = BTreeMap::new();
        handlers.insert("lab".to_string(), Arc::clone(&restricted));
        let multi = MultiQueueHandler {
            handlers,
            default,
            icons: None,
        };
        let config = ServeConfig::default();
        let known = crate::http::Route::Print {
            queue: Some("lab".into()),
        };
        match multi.pre_admission(true, None, &known, Some(crate::service::PRINT_JOB), &config) {
            Admission::Deny(response) => {
                assert_eq!(response.status(), ::http::StatusCode::UNAUTHORIZED)
            }
            Admission::Allow { .. } => panic!("a restricted queue must challenge first"),
        }
        let unknown = crate::http::Route::Print {
            queue: Some("nope".into()),
        };
        match multi.pre_admission(
            true,
            None,
            &unknown,
            Some(crate::service::PRINT_JOB),
            &config,
        ) {
            Admission::Deny(response) => {
                assert_eq!(response.status(), ::http::StatusCode::NOT_FOUND)
            }
            Admission::Allow { .. } => panic!("unknown queues must be rejected"),
        }
    }

    #[tokio::test]
    async fn more_info_follows_the_hostname_and_web_ui_switch() {
        let first = IppConfig {
            hostname: "printer.local".to_string(),
            ..config()
        };
        let server = IppServer::start(queues(), first).await.unwrap();
        let addr = server.addrs()[0];
        let body = post(addr, "/ipp/print/lab").await;
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("printer-more-info"), "{text}");
        assert!(text.contains("http://printer.local"), "{text}");
        server.stop().await.unwrap();

        let config = IppConfig {
            web_ui: false,
            ..config()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let addr = server.addrs()[0];
        let body = post(addr, "/ipp/print/lab").await;
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("printer-more-info"), "{text}");
        server.stop().await.unwrap();
    }

    #[tokio::test]
    async fn local_only_rejects_non_loopback_binds() {
        // without TLS the listener gate answers first, with the registry code
        let config = IppConfig {
            bind: vec![SocketAddr::from(([0, 0, 0, 0], 0))],
            ..IppConfig::default()
        };
        assert!(matches!(
            IppServer::start(queues(), config).await,
            Err(IppServerError::Channel(_))
        ));
        // with TLS the older local-only rule still refuses the address (both rules apply)
        let dir = crate::tls::private_tempdir();
        let config = IppConfig {
            bind: vec![SocketAddr::from(([0, 0, 0, 0], 0))],
            tls: TlsMode::SelfSigned {
                dir: dir.path().to_path_buf(),
            },
            ..IppConfig::default()
        };
        assert!(matches!(
            IppServer::start(queues(), config).await,
            Err(IppServerError::LocalOnlyNonLoopback)
        ));
    }

    #[tokio::test]
    async fn basic_auth_requires_tls() {
        let config = IppConfig {
            admin_auth: AdminAuth::Basic {
                users: vec![("a".into(), "b".into())],
            },
            ..config()
        };
        assert!(matches!(
            IppServer::start(queues(), config).await,
            Err(IppServerError::BasicWithoutTls)
        ));
    }
    // ---- the listener gate (CH-11, CH-4; IPP-1, IPP-2) ----

    /// A TLS listener on the wildcard address (reachable through loopback in the
    /// test) with Basic authentication, which needs TLS.
    async fn wildcard_tls_server(dir: &std::path::Path) -> (IppServer, SocketAddr) {
        let config = IppConfig {
            bind: vec![SocketAddr::from(([0, 0, 0, 0], 0))],
            tls: TlsMode::SelfSigned {
                dir: dir.to_path_buf(),
            },
            admin_auth: AdminAuth::Basic {
                users: vec![("admin".into(), "secret".into())],
            },
            ..IppConfig::default()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let port = server.addrs()[0].port();
        (server, SocketAddr::from(([127, 0, 0, 1], port)))
    }

    fn trusted_roots(dir: &std::path::Path) -> rustls::RootCertStore {
        use rustls::pki_types::pem::PemObject as _;
        let pem = std::fs::read(dir.join(crate::tls::CERT_FILE)).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        for certificate in rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
            roots.add(certificate.unwrap()).unwrap();
        }
        roots
    }

    fn tls_client(
        dir: &std::path::Path,
        versions: &[&'static rustls::SupportedProtocolVersion],
    ) -> tokio_rustls::TlsConnector {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .unwrap()
            .with_root_certificates(trusted_roots(dir))
            .with_no_client_auth();
        tokio_rustls::TlsConnector::from(Arc::new(config))
    }

    async fn tls_get(
        addr: SocketAddr,
        connector: &tokio_rustls::TlsConnector,
    ) -> std::io::Result<String> {
        let tcp = tokio::net::TcpStream::connect(addr).await?;
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut stream = connector.connect(name, tcp).await?;
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await?;
        Ok(String::from_utf8_lossy(&response).into_owned())
    }

    /// IPP-1: a plaintext connection to a TLS listener that is not loopback
    /// is closed without a reply.
    // Unix only: Windows refuses every private key file of a listener other hosts can reach
    // until its access list can be checked, so no such listener starts there.
    #[cfg(unix)]
    #[tokio::test]
    async fn plaintext_connection_dropped_on_tls_listener() {
        let dir = crate::tls::private_tempdir();
        let (server, addr) = wildcard_tls_server(dir.path()).await;
        for request in [
            "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "POST /ipp/print/lab HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ] {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                stream.read_to_end(&mut response),
            )
            .await
            .expect("the plaintext connection must be closed, not held open");
            assert!(
                response.is_empty(),
                "a plaintext client got a reply: {}",
                String::from_utf8_lossy(&response)
            );
        }
        // TLS 1.3 on the same port still works
        let client = tls_client(dir.path(), &[&rustls::version::TLS13]);
        let page = tls_get(addr, &client).await.unwrap();
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        server.stop().await.unwrap();
    }

    /// IPP-1: the one-port plain-and-TLS mode stays for a loopback listener.
    #[tokio::test]
    async fn loopback_listener_keeps_the_one_port_mode() {
        let dir = crate::tls::private_tempdir();
        let config = IppConfig {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            tls: TlsMode::SelfSigned {
                dir: dir.path().to_path_buf(),
            },
            ..IppConfig::default()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let addr = server.addrs()[0];
        let plain = get(addr, "/").await;
        assert!(plain.starts_with("HTTP/1.1 200"), "{plain}");
        let client = tls_client(dir.path(), &[&rustls::version::TLS13]);
        let secure = tls_get(addr, &client).await.unwrap();
        assert!(secure.starts_with("HTTP/1.1 200"), "{secure}");
        server.stop().await.unwrap();
    }

    /// IPP-2: a client that offers only TLS 1.2 is refused, on a wildcard and
    /// on a loopback listener.
    #[tokio::test]
    async fn tls12_client_refused() {
        // The wildcard half is Unix only: Windows refuses every private key file of a listener
        // other hosts can reach until its access list can be checked.
        if cfg!(unix) {
            let dir = crate::tls::private_tempdir();
            let (server, wildcard) = wildcard_tls_server(dir.path()).await;
            let old = tls_client(dir.path(), &[&rustls::version::TLS12]);
            assert!(
                tls_get(wildcard, &old).await.is_err(),
                "TLS 1.2 on the wildcard"
            );
            server.stop().await.unwrap();
        }

        let loopback_dir = crate::tls::private_tempdir();
        let config = IppConfig {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            tls: TlsMode::SelfSigned {
                dir: loopback_dir.path().to_path_buf(),
            },
            ..IppConfig::default()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let old = tls_client(loopback_dir.path(), &[&rustls::version::TLS12]);
        assert!(
            tls_get(server.addrs()[0], &old).await.is_err(),
            "TLS 1.2 on loopback"
        );
        server.stop().await.unwrap();
    }

    /// CH-11: no non-loopback listener without TLS, whatever the administration mode.
    #[tokio::test]
    async fn non_loopback_requires_tls_listener() {
        for bind in [
            SocketAddr::from(([0, 0, 0, 0], 0)),
            "[::]:0".parse().unwrap(),
            SocketAddr::from(([192, 0, 2, 1], 0)),
            "[::ffff:10.0.0.1]:0".parse().unwrap(),
        ] {
            let local = IppConfig {
                bind: vec![bind],
                ..IppConfig::default()
            };
            assert!(
                matches!(
                    IppServer::start(queues(), local).await,
                    Err(IppServerError::Channel(_))
                ),
                "{bind}: local-only without TLS"
            );
            let basic = IppConfig {
                bind: vec![bind],
                admin_auth: AdminAuth::Basic {
                    users: vec![("a".into(), "b".into())],
                },
                ..IppConfig::default()
            };
            assert!(
                matches!(
                    IppServer::start(queues(), basic).await,
                    Err(IppServerError::Channel(_))
                ),
                "{bind}: Basic without TLS"
            );
        }
    }

    /// IPP-1: `require_tls` turns the one-port mode off on a loopback listener too, and
    /// refuses a configuration without TLS.
    #[tokio::test]
    async fn require_tls_drops_plaintext_on_loopback() {
        let dir = crate::tls::private_tempdir();
        let without = IppConfig {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            require_tls: true,
            ..IppConfig::default()
        };
        assert!(matches!(
            IppServer::start(queues(), without).await,
            Err(IppServerError::TlsRequired)
        ));

        let config = IppConfig {
            bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
            tls: TlsMode::SelfSigned {
                dir: dir.path().to_path_buf(),
            },
            require_tls: true,
            ..IppConfig::default()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        let addr = server.addrs()[0];
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response).await;
        assert!(
            response.is_empty(),
            "{}",
            String::from_utf8_lossy(&response)
        );
        let client = tls_client(dir.path(), &[&rustls::version::TLS13]);
        let page = tls_get(addr, &client).await.unwrap();
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        server.stop().await.unwrap();
    }

    /// CH-11: a listener that is reachable from another host loads only a user-only key.
    #[cfg(unix)]
    #[tokio::test]
    async fn non_loopback_listener_refuses_a_shared_key_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::tls::private_tempdir();
        let (cert_pem, key_pem) = {
            let identity = crate::tls::load_or_generate(dir.path(), "localhost", &[]).unwrap();
            (identity.cert_pem, identity.key_pem)
        };
        let cert = dir.path().join("provided-cert.pem");
        let key = dir.path().join("provided-key.pem");
        std::fs::write(&cert, cert_pem).unwrap();
        std::fs::write(&key, key_pem).unwrap();
        let config = |bind: SocketAddr| IppConfig {
            bind: vec![bind],
            tls: TlsMode::Provided {
                cert: cert.clone(),
                key: key.clone(),
            },
            admin_auth: AdminAuth::Basic {
                users: vec![("a".into(), "b".into())],
            },
            ..IppConfig::default()
        };
        let wildcard = SocketAddr::from(([0, 0, 0, 0], 0));
        for mode in [0o644, 0o640, 0o604] {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(
                matches!(
                    IppServer::start(queues(), config(wildcard)).await,
                    Err(IppServerError::Tls(tls::TlsError::KeyFileNotPrivate))
                ),
                "mode {mode:o} was accepted on a non-loopback listener"
            );
        }
        // a loopback listener is not subject to the file-mode rule
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        let server = IppServer::start(queues(), config(SocketAddr::from(([127, 0, 0, 1], 0))))
            .await
            .unwrap();
        server.stop().await.unwrap();
        // and a user-only key passes on the wildcard
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let server = IppServer::start(queues(), config(wildcard)).await.unwrap();
        server.stop().await.unwrap();
    }

    /// The server's own gate error carries the registry code.
    #[tokio::test]
    async fn non_loopback_refusal_carries_the_registry_code() {
        let config = IppConfig {
            bind: vec![SocketAddr::from(([192, 0, 2, 1], 0))],
            ..IppConfig::default()
        };
        let error = IppServer::start(queues(), config).await.err().unwrap();
        assert!(matches!(error, IppServerError::Channel(_)));
        assert!(
            error.to_string().starts_with("E_INSECURE_CHANNEL"),
            "{error}"
        );
    }

    async fn tls_post(addr: SocketAddr, connector: &tokio_rustls::TlsConnector) -> Vec<u8> {
        let body = get_printer_request();
        let head = format!(
            "POST /ipp/print/lab HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut stream = connector.connect(name, tcp).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        response[split..].to_vec()
    }

    /// The text values of one attribute of an IPP response body (a minimal scan of the
    /// RFC 8010 encoding: the response is not a request, so the request parser does not apply).
    fn texts(body: &[u8], name: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut at = 8;
        let mut current = String::new();
        while at < body.len() {
            let tag = body[at];
            at += 1;
            if tag <= 0x05 {
                if tag == 0x03 {
                    break;
                }
                continue;
            }
            let name_len = usize::from(u16::from_be_bytes([body[at], body[at + 1]]));
            at += 2;
            if name_len > 0 {
                current = String::from_utf8_lossy(&body[at..at + name_len]).into_owned();
            }
            at += name_len;
            let value_len = usize::from(u16::from_be_bytes([body[at], body[at + 1]]));
            at += 2;
            if current == name {
                found.push(String::from_utf8_lossy(&body[at..at + value_len]).into_owned());
            }
            at += value_len;
        }
        found
    }

    /// S1, IPP-1: a TLS-only listener (not on loopback, or `require_tls`) announces
    /// and lists only `ipps://` and `https://` and reports TLS as required: no plaintext
    /// address in DNS-SD, `printer-uri-supported`, `uri-security-supported` or the icon
    /// and info links.
    #[tokio::test]
    async fn tls_only_listener_advertises_no_plaintext() {
        // The wildcard case is Unix only: Windows refuses every private key file of a listener
        // other hosts can reach until its access list can be checked.
        let cases: &[&str] = if cfg!(unix) {
            &["wildcard", "require_tls"]
        } else {
            &["require_tls"]
        };
        for &what in cases {
            let dir = crate::tls::private_tempdir();
            let registrar = Arc::new(FakeRegistrar::default());
            let config = if what == "wildcard" {
                IppConfig {
                    bind: vec![SocketAddr::from(([0, 0, 0, 0], 0))],
                    admin_auth: AdminAuth::Basic {
                        users: vec![("admin".into(), "secret".into())],
                    },
                    ..IppConfig::default()
                }
            } else {
                IppConfig {
                    bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
                    require_tls: true,
                    ..IppConfig::default()
                }
            };
            let config = IppConfig {
                tls: TlsMode::SelfSigned {
                    dir: dir.path().to_path_buf(),
                },
                dns_sd: DnsSdMode::Host(registrar.clone()),
                icon_png: Some([vec![1], vec![2], vec![3]]),
                ..config
            };
            let server = IppServer::start(queues(), config).await.unwrap();
            let addr = SocketAddr::from(([127, 0, 0, 1], server.addrs()[0].port()));
            // the library's own description
            for queue in server.queues() {
                assert!(
                    queue.uris.iter().all(|uri| uri.starts_with("ipps://")),
                    "{what}: {:?}",
                    queue.uris
                );
            }
            // DNS-SD: only _ipps._tcp, and no plaintext admin link; the loopback
            // listener advertises nothing at all
            server.set_shared("printer-1", true).await.unwrap();
            {
                let records = registrar.records.lock().unwrap();
                if what == "require_tls" {
                    assert!(records.is_empty(), "{what}: a loopback listener advertises");
                } else {
                    assert!(!records.is_empty(), "{what}: nothing advertised");
                }
                for record in records.iter() {
                    assert_eq!(
                        record.service_type,
                        crate::dnssd::IPPS_SERVICE_TYPE,
                        "{what}"
                    );
                    for (key, value) in &record.txt {
                        assert!(!value.starts_with("http://"), "{what}: {key}={value}");
                    }
                }
            }
            // Get-Printer-Attributes over TLS
            let client = tls_client(dir.path(), &[&rustls::version::TLS13]);
            let body = tls_post(addr, &client).await;
            let uris = texts(&body, "printer-uri-supported");
            assert!(
                !uris.is_empty() && uris.iter().all(|uri| uri.starts_with("ipps://")),
                "{what}: {uris:?}"
            );
            assert_eq!(
                texts(&body, "uri-security-supported"),
                vec!["tls".to_string()],
                "{what}"
            );
            for name in ["printer-more-info", "printer-icons", "printer-uri"] {
                for value in texts(&body, name) {
                    assert!(
                        !value.starts_with("http://") && !value.starts_with("ipp://"),
                        "{what}: {name} = {value}"
                    );
                }
            }
            assert!(
                !String::from_utf8_lossy(&body).contains("http://"),
                "{what}: a plaintext link in the printer description"
            );
            server.stop().await.unwrap();
        }
    }

    /// The loopback default keeps offering both schemes, as before, and announces
    /// nothing on the LAN.
    #[tokio::test]
    async fn loopback_listener_still_offers_ipp_and_ipps() {
        let dir = crate::tls::private_tempdir();
        let registrar = Arc::new(FakeRegistrar::default());
        let config = IppConfig {
            tls: TlsMode::SelfSigned {
                dir: dir.path().to_path_buf(),
            },
            dns_sd: DnsSdMode::Host(registrar.clone()),
            ..config()
        };
        let server = IppServer::start(queues(), config).await.unwrap();
        server.set_shared("printer-1", true).await.unwrap();
        assert!(registrar.records.lock().unwrap().is_empty());
        let uris = server.queues()[0].uris.clone();
        assert!(
            uris[0].starts_with("ipp://") && uris[1].starts_with("ipps://"),
            "{uris:?}"
        );
        server.stop().await.unwrap();
    }
}
