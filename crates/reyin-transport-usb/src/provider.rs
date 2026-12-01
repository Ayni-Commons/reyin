#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
use std::collections::HashMap;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reyin_model::{
    device::TransportTuning,
    transport::{
        DeviceAddress, DeviceEvent, DiscoveredDevice, Transport, TransportError, TransportKind,
        TransportProvider,
    },
};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use crate::discovery::{InterfaceSummary, describe_parts, is_candidate};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
use crate::{core::TransportCore, transport::UsbTransport};

/// Discovery and opening for USB printer-class and catalog vendor-bulk devices.
pub struct UsbProvider {
    #[cfg(all(feature = "android", target_os = "android"))]
    android_fds: std::sync::Mutex<HashMap<DeviceAddress, std::os::fd::OwnedFd>>,
}

impl UsbProvider {
    /// Construct a provider. No device access occurs until `discover`, `watch`, or `open`.
    pub fn new() -> Self {
        Self {
            #[cfg(all(feature = "android", target_os = "android"))]
            android_fds: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Register an Android `UsbDeviceConnection` descriptor for a stable USB address.
    ///
    /// The Kotlin/Java caller must request USB permission before transferring this owned
    /// descriptor. Registration replaces neither an existing descriptor nor an open link;
    /// registering the same address twice returns `TransportError::Busy`.
    #[cfg(all(feature = "android", target_os = "android"))]
    pub fn register_android_fd(
        &self,
        fd: std::os::fd::OwnedFd,
        addr: DeviceAddress,
    ) -> Result<(), TransportError> {
        if addr.kind != TransportKind::Usb {
            return Err(TransportError::Unsupported);
        }
        let mut fds = self
            .android_fds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fds.contains_key(&addr) {
            return Err(TransportError::Busy(
                "Android USB address is already registered".into(),
            ));
        }
        fds.insert(addr, fd);
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    async fn discover_now(&self) -> Result<Vec<DiscoveredDevice>, TransportError> {
        let devices = nusb::list_devices()
            .await
            .map_err(crate::nusb_backend::map_nusb_error)?
            .collect::<Vec<_>>();
        let mut found = Vec::new();
        for info in devices {
            if is_nusb_candidate(&info) {
                found.push(crate::discovery::describe(&info, true).await?);
            }
        }
        Ok(found)
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    async fn open_nusb(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        let devices = nusb::list_devices()
            .await
            .map_err(crate::nusb_backend::map_nusb_error)?
            .collect::<Vec<_>>();
        for info in devices {
            if !is_nusb_candidate(&info) {
                continue;
            }
            let described = crate::discovery::describe(&info, false).await?;
            if described.address != *addr {
                continue;
            }
            let id = info.id();
            let opened = crate::nusb_backend::NusbBackend::open(&info, tuning).await;
            match opened {
                Ok(opened) => {
                    let chunk = tuning.chunk_bytes.unwrap_or(16 * 1024) as usize;
                    let core = Arc::new(TransportCore::new(Box::new(opened.backend), chunk));
                    let watcher = spawn_disconnect_watch(id, Arc::clone(&core));
                    return Ok(Box::new(UsbTransport::new(
                        addr.clone(),
                        chunk,
                        opened.bidirectional,
                        core,
                        watcher,
                    )));
                }
                Err(error) => {
                    #[cfg(windows)]
                    if should_use_usbprint_fallback(&error) {
                        tracing::debug!(error = %error, "WinUSB driver unavailable; trying USBPRINT fallback");
                        let backend = crate::windows::WindowsBackend::open(
                            &info,
                            addr,
                            tuning,
                            described.ids.serial.as_deref(),
                        )
                        .await?;
                        let chunk = tuning.chunk_bytes.unwrap_or(16 * 1024) as usize;
                        return Ok(Box::new(UsbTransport::new(
                            addr.clone(),
                            chunk,
                            false,
                            Arc::new(TransportCore::new(Box::new(backend), chunk)),
                            None,
                        )));
                    }
                    return Err(error);
                }
            }
        }
        Err(TransportError::Gone)
    }
}

impl Default for UsbProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TransportProvider for UsbProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Usb
    }

    async fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            return tokio::time::timeout(timeout, self.discover_now())
                .await
                .map_err(|_| TransportError::Timeout)?;
        }
        #[cfg(all(feature = "android", target_os = "android"))]
        {
            let _ = timeout;
            let fds = self
                .android_fds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return Ok(fds.keys().filter_map(registered_description).collect());
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            windows,
            all(feature = "android", target_os = "android")
        )))]
        {
            let _ = timeout;
            Err(TransportError::Unsupported)
        }
    }

    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            use nusb::MaybeFuture as _;

            let Ok(hotplug) = nusb::watch_devices() else {
                return futures_util::stream::empty().boxed();
            };
            let known = nusb::list_devices()
                .wait()
                .map(|devices| {
                    devices
                        .filter_map(|info| {
                            let id = info.id();
                            cached_description(&info).map(|device| (id, device))
                        })
                        .collect::<HashMap<_, _>>()
                })
                .unwrap_or_default();
            futures_util::stream::unfold((hotplug, known), |(mut hotplug, mut known)| async move {
                use nusb::hotplug::HotplugEvent;
                loop {
                    match hotplug.next().await? {
                        HotplugEvent::Connected(info) => {
                            if !is_nusb_candidate(&info) {
                                continue;
                            }
                            let id = info.id();
                            let Ok(device) = crate::discovery::describe(&info, true).await else {
                                continue;
                            };
                            known.insert(id, device.clone());
                            return Some((DeviceEvent::Added(device), (hotplug, known)));
                        }
                        HotplugEvent::Disconnected(id) => {
                            let Some(device) = known.remove(&id) else {
                                continue;
                            };
                            return Some((DeviceEvent::Removed(device.address), (hotplug, known)));
                        }
                    }
                }
            })
            .boxed()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            futures_util::stream::pending().boxed()
        }
    }

    async fn open(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        if addr.kind != TransportKind::Usb {
            return Err(TransportError::Unsupported);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            return self.open_nusb(addr, tuning).await;
        }
        #[cfg(all(feature = "android", target_os = "android"))]
        {
            let fd = self
                .android_fds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(addr)
                .ok_or(TransportError::Gone)?;
            let device = nusb::Device::from_fd(fd)
                .await
                .map_err(crate::nusb_backend::map_nusb_error)?;
            let opened = crate::nusb_backend::NusbBackend::open_device(device, tuning).await?;
            let chunk = tuning.chunk_bytes.unwrap_or(16 * 1024) as usize;
            return Ok(Box::new(UsbTransport::new(
                addr.clone(),
                chunk,
                opened.bidirectional,
                Arc::new(TransportCore::new(Box::new(opened.backend), chunk)),
                None,
            )));
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            windows,
            all(feature = "android", target_os = "android")
        )))]
        {
            let _ = tuning;
            Err(TransportError::Unsupported)
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn is_nusb_candidate(info: &nusb::DeviceInfo) -> bool {
    let interfaces = std::iter::once(InterfaceSummary {
        class: info.class(),
        subclass: info.subclass(),
        protocol: info.protocol(),
    })
    .chain(info.interfaces().map(|interface| InterfaceSummary {
        class: interface.class(),
        subclass: interface.subclass(),
        protocol: interface.protocol(),
    }))
    .collect::<Vec<_>>();
    is_candidate(info.vendor_id(), &interfaces)
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn cached_description(info: &nusb::DeviceInfo) -> Option<DiscoveredDevice> {
    use nusb::MaybeFuture as _;

    is_nusb_candidate(info).then(|| {
        let serial = info.get_serial_number_string().wait().ok().flatten();
        describe_parts(
            info.vendor_id(),
            info.product_id(),
            serial,
            None,
            info.bus_id(),
            info.port_chain(),
        )
    })
}

#[cfg(all(feature = "android", target_os = "android"))]
fn registered_description(address: &DeviceAddress) -> Option<DiscoveredDevice> {
    let mut parts = address.address.split(':');
    let vid = u16::from_str_radix(parts.nth(1)?, 16).ok()?;
    let pid = u16::from_str_radix(parts.next()?, 16).ok()?;
    Some(DiscoveredDevice {
        address: address.clone(),
        ids: reyin_model::transport::DeviceIds {
            usb_vid: Some(vid),
            usb_pid: Some(pid),
            ..Default::default()
        },
        rssi: None,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn spawn_disconnect_watch(
    id: nusb::DeviceId,
    core: Arc<TransportCore>,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut hotplug = nusb::watch_devices().ok()?;
    tokio::runtime::Handle::try_current().ok().map(|runtime| {
        runtime.spawn(async move {
            while let Some(event) = hotplug.next().await {
                if let nusb::hotplug::HotplugEvent::Disconnected(removed) = event
                    && removed == id
                {
                    core.mark_down();
                    break;
                }
            }
        })
    })
}

#[cfg(any(windows, test))]
fn should_use_usbprint_fallback(error: &TransportError) -> bool {
    matches!(error, TransportError::Unsupported)
}

#[cfg(test)]
mod tests {
    use reyin_model::transport::{PermissionKind, TransportError};

    use super::should_use_usbprint_fallback;

    #[test]
    fn usbprint_fallback_preserves_busy_and_permission_errors() {
        assert!(should_use_usbprint_fallback(&TransportError::Unsupported));
        assert!(!should_use_usbprint_fallback(&TransportError::Busy(
            "claimed".into()
        )));
        assert!(!should_use_usbprint_fallback(&TransportError::Permission(
            PermissionKind::Usb
        )));
        assert!(!should_use_usbprint_fallback(&TransportError::Gone));
    }
}
