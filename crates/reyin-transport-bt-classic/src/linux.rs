//! Linux platform shim: BlueZ D-Bus device enumeration and RFCOMM streams
//! through the `bluer` crate.

use std::{collections::HashSet, pin::Pin, time::Duration};

use async_trait::async_trait;
use bluer::rfcomm;
use futures_util::StreamExt;
use reyin_model::transport::{DiscoveredDevice, PermissionKind, TransportError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    address::BtAddr,
    backend::Backend,
    discovery::describe,
    sdp::{SPP_SERVICE_CLASS_UUID, is_printer_candidate},
};

const SPP_UUID: Uuid = Uuid::from_u128(SPP_SERVICE_CLASS_UUID);

/// `read` length cap; callers retain leftovers through the transport core.
const MAX_READ: usize = 16 * 1024;

/// Map a BlueZ D-Bus error to a transport error.
fn map_bluer_error(error: &bluer::Error) -> TransportError {
    use bluer::ErrorKind;
    match error.kind {
        // polkit / agent denial: the OS refused Bluetooth access.
        ErrorKind::NotPermitted | ErrorKind::NotAuthorized | ErrorKind::AuthenticationRejected => {
            TransportError::Permission(PermissionKind::Bluetooth)
        }
        ErrorKind::DoesNotExist => TransportError::Gone,
        ErrorKind::AlreadyConnected | ErrorKind::AlreadyExists => {
            TransportError::Busy(error.message.clone())
        }
        ErrorKind::AuthenticationTimeout => TransportError::Timeout,
        ErrorKind::NotSupported => TransportError::Unsupported,
        // Radio off or adapter missing: retryable once Bluetooth comes up.
        ErrorKind::NotReady | ErrorKind::NotAvailable => {
            TransportError::Busy(error.message.clone())
        }
        _ => TransportError::Io(std::io::Error::other(format!("bluer: {}", error.message))),
    }
}

/// Map a socket-level I/O error to a transport error.
fn map_io_error(error: std::io::Error) -> TransportError {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::PermissionDenied => TransportError::Permission(PermissionKind::Bluetooth),
        ErrorKind::NotFound
        | ErrorKind::BrokenPipe
        | ErrorKind::NotConnected
        | ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted => TransportError::Gone,
        ErrorKind::TimedOut | ErrorKind::WouldBlock => TransportError::Timeout,
        _ => TransportError::Io(error),
    }
}

pub(crate) async fn discover() -> Result<Vec<DiscoveredDevice>, TransportError> {
    let session = bluer::Session::new()
        .await
        .map_err(|e| map_bluer_error(&e))?;
    let adapter = session
        .default_adapter()
        .await
        .map_err(|e| map_bluer_error(&e))?;
    let addresses = adapter
        .device_addresses()
        .await
        .map_err(|e| map_bluer_error(&e))?;

    let mut found = Vec::new();
    for raw in addresses {
        let addr = BtAddr::new(raw.0);
        let device = adapter.device(raw).map_err(|e| map_bluer_error(&e))?;
        if !device.is_paired().await.unwrap_or(false) {
            continue;
        }
        let uuids: Option<HashSet<Uuid>> = device.uuids().await.ok().flatten();
        let has_spp = uuids
            .iter()
            .flatten()
            .any(|u| u.as_u128() == SPP_SERVICE_CLASS_UUID);
        let class = device.class().await.ok().flatten();
        if !is_printer_candidate(has_spp, class) {
            continue;
        }
        let name = device.name().await.ok().flatten();
        let rssi = device.rssi().await.ok().flatten();
        found.push(describe(addr, name, rssi));
    }
    Ok(found)
}

/// Establish an RFCOMM stream by registering the SPP client profile and
/// letting BlueZ resolve the channel number from the SDP record.
async fn connect(
    session: &bluer::Session,
    addr: BtAddr,
) -> Result<
    (
        Pin<Box<rfcomm::ProfileHandle>>,
        bluer::Device,
        rfcomm::Stream,
    ),
    TransportError,
> {
    let adapter = session
        .default_adapter()
        .await
        .map_err(|e| map_bluer_error(&e))?;
    let device = adapter
        .device(bluer::Address(addr.bytes()))
        .map_err(|e| map_bluer_error(&e))?;

    let profile = rfcomm::Profile {
        uuid: SPP_UUID,
        name: Some("reyin-spp".to_string()),
        service: None,
        role: None,
        channel: None,
        psm: None,
        require_authentication: None,
        require_authorization: None,
        auto_connect: None,
        service_record: None,
        version: None,
        features: None,
        _non_exhaustive: (),
    };
    let mut handle = Box::pin(
        session
            .register_profile(profile)
            .await
            .map_err(|e| map_bluer_error(&e))?,
    );

    device
        .connect_profile(&SPP_UUID)
        .await
        .map_err(|e| map_bluer_error(&e))?;

    // BlueZ hands the connected socket to the profile as a connect request.
    loop {
        let Some(request) = handle.next().await else {
            return Err(TransportError::Gone);
        };
        if request.device() == bluer::Address(addr.bytes()) {
            let stream = request.accept().map_err(|e| map_bluer_error(&e))?;
            return Ok((handle, device, stream));
        }
        request.reject(rfcomm::ReqError::Rejected);
    }
}

pub(crate) async fn open(
    addr: BtAddr,
    _cached: Option<u8>,
) -> Result<Box<dyn Backend>, TransportError> {
    let session = bluer::Session::new()
        .await
        .map_err(|e| map_bluer_error(&e))?;
    let (profile, device, stream) = connect(&session, addr).await?;
    Ok(Box::new(LinuxBackend {
        _session: session,
        _profile: profile,
        addr,
        device,
        stream,
    }))
}

struct LinuxBackend {
    _session: bluer::Session,
    _profile: Pin<Box<rfcomm::ProfileHandle>>,
    addr: BtAddr,
    device: bluer::Device,
    stream: rfcomm::Stream,
}

#[async_trait]
impl Backend for LinuxBackend {
    async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
        self.stream.write_all(data).await.map_err(map_io_error)
    }

    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
        let mut buf = vec![0u8; len.min(MAX_READ)];
        match tokio::time::timeout(timeout, self.stream.read(&mut buf)).await {
            Err(_) => Ok(Vec::new()),
            Ok(Ok(0)) => Err(TransportError::Gone),
            Ok(Ok(n)) => {
                buf.truncate(n);
                Ok(buf)
            }
            Ok(Err(error)) => Err(map_io_error(error)),
        }
    }

    async fn reopen(&mut self) -> Result<(), TransportError> {
        let _ = self.device.disconnect_profile(&SPP_UUID).await;
        let (profile, device, stream) = connect(&self._session, self.addr).await?;
        self._profile = profile;
        self.device = device;
        self.stream = stream;
        Ok(())
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        // Dropping the stream closes the socket; disconnect the profile so
        // BlueZ tears the ACL link down promptly.
        let _ = self.device.disconnect_profile(&SPP_UUID).await;
        Ok(())
    }
}
