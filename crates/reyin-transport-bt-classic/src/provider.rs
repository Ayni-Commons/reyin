//! Provider: discovery, SDP channel caching and opening.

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
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use reyin_model::{
    device::TransportTuning,
    transport::{
        DeviceAddress, DeviceEvent, DiscoveredDevice, Transport, TransportError, TransportKind,
        TransportProvider,
    },
};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use crate::address::BtAddr;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
use crate::{
    address::parse_device_address,
    core::{TransportCore, validated_chunk, validated_chunk_delay},
    transport::BtClassicTransport,
};

/// Discovery and opening for Bluetooth Classic (SPP/RFCOMM) printers.
///
/// Pairing stays with the operating system; the provider only lists paired
/// devices and never stores link keys. RFCOMM channel numbers resolved
/// through SDP are cached per device and re-resolved after a failed connect.
pub struct BtClassicProvider {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    channels: Mutex<HashMap<BtAddr, u8>>,
    #[cfg(all(feature = "android", target_os = "android"))]
    android_fds: Mutex<HashMap<DeviceAddress, std::os::fd::OwnedFd>>,
}

impl BtClassicProvider {
    /// Construct a provider. No radio access occurs until `discover` or `open`.
    pub fn new() -> Self {
        Self {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            channels: Mutex::new(HashMap::new()),
            #[cfg(all(feature = "android", target_os = "android"))]
            android_fds: Mutex::new(HashMap::new()),
        }
    }

    /// Register an Android `BluetoothSocket` descriptor for a stable address.
    ///
    /// The Kotlin caller must request `BLUETOOTH_CONNECT` permission, pair the
    /// printer in system settings and create the RFCOMM socket before passing
    /// the owned descriptor. Registration replaces neither an existing
    /// descriptor nor an open link; registering the same address twice returns
    /// [`TransportError::Busy`].
    #[cfg(all(feature = "android", target_os = "android"))]
    pub fn register_android_fd(
        &self,
        fd: std::os::fd::OwnedFd,
        addr: DeviceAddress,
    ) -> Result<(), TransportError> {
        if addr.kind != TransportKind::BtClassic {
            return Err(TransportError::Unsupported);
        }
        let mut fds = self
            .android_fds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fds.contains_key(&addr) {
            return Err(TransportError::Busy(
                "Android Bluetooth address is already registered".into(),
            ));
        }
        fds.insert(addr, fd);
        Ok(())
    }
}

impl Default for BtClassicProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// Open a backend through the SDP channel cache: a cached channel is tried
/// first; a failed cached open evicts the entry and retries once with a fresh
/// resolution; a backend that reports its resolved channel seeds the cache.
///
/// Kept outside the provider so the policy is testable with a mock opener.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn open_with_cache<F, Fut>(
    channels: &Mutex<HashMap<BtAddr, u8>>,
    addr: BtAddr,
    open: F,
) -> Result<Box<dyn crate::backend::Backend>, TransportError>
where
    F: Fn(Option<u8>) -> Fut,
    Fut: std::future::Future<Output = Result<Box<dyn crate::backend::Backend>, TransportError>>,
{
    let mut cached = channels
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&addr)
        .copied();
    loop {
        match open(cached).await {
            Ok(backend) => {
                if let Some(channel) = backend.resolved_channel() {
                    channels
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(addr, channel);
                }
                return Ok(backend);
            }
            Err(error) => {
                if cached.is_none() {
                    return Err(error);
                }
                tracing::debug!(error = %error, "cached RFCOMM channel failed; re-resolving");
                channels
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&addr);
                cached = None;
            }
        }
    }
}

#[async_trait]
impl TransportProvider for BtClassicProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::BtClassic
    }

    async fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
        #[cfg(all(feature = "android", target_os = "android"))]
        {
            let _ = timeout;
            let fds = self
                .android_fds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return Ok(crate::platform::discover(&fds));
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            return tokio::time::timeout(timeout, crate::platform::discover())
                .await
                .map_err(|_| TransportError::Timeout)?;
        }
        // iOS: SPP is MFi-only and unsupported; report no devices.
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            windows,
            all(feature = "android", target_os = "android")
        )))]
        {
            let _ = timeout;
            Ok(Vec::new())
        }
    }

    fn watch(&self) -> BoxStream<'static, DeviceEvent> {
        // No cross-platform paired-device hot-plug event source is wired yet;
        // arrivals are picked up by the next `discover` pass.
        futures_util::stream::pending().boxed()
    }

    async fn open(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            windows,
            all(feature = "android", target_os = "android")
        ))]
        {
            let bt_addr = parse_device_address(addr)?;
            let chunk = validated_chunk(tuning.chunk_bytes);
            let delay = validated_chunk_delay(tuning.chunk_delay_ms);

            #[cfg(all(feature = "android", target_os = "android"))]
            let backend = {
                let fd = self
                    .android_fds
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(addr)
                    .ok_or(TransportError::Gone)?;
                crate::platform::open_fd(bt_addr, fd)?
            };
            #[cfg(not(all(feature = "android", target_os = "android")))]
            let backend = open_with_cache(&self.channels, bt_addr, |cached| {
                crate::platform::open(bt_addr, cached)
            })
            .await?;

            let core = std::sync::Arc::new(TransportCore::new(backend, chunk, delay));
            return Ok(Box::new(BtClassicTransport::new(
                reyin_model::transport::TransportInfo {
                    address: addr.clone(),
                    mtu: None,
                    bidirectional: true,
                },
                core,
            )));
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            windows,
            all(feature = "android", target_os = "android")
        )))]
        {
            let _ = (addr, tuning);
            Err(TransportError::Unsupported)
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex as StdMutex},
        time::Duration,
    };

    use async_trait::async_trait;

    use super::*;
    use crate::{address::BtAddr, backend::Backend};

    #[derive(Default)]
    struct MockBackend {
        channel: Option<u8>,
    }

    #[async_trait]
    impl Backend for MockBackend {
        async fn write_all(&mut self, _data: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }

        async fn read(
            &mut self,
            _len: usize,
            _timeout: Duration,
        ) -> Result<Vec<u8>, TransportError> {
            Ok(Vec::new())
        }

        async fn reopen(&mut self) -> Result<(), TransportError> {
            Ok(())
        }

        fn resolved_channel(&self) -> Option<u8> {
            self.channel
        }

        async fn close(&mut self) -> Result<(), TransportError> {
            Ok(())
        }
    }

    type OpenCalls = Arc<StdMutex<Vec<Option<u8>>>>;
    type OpenScript = Arc<StdMutex<VecDeque<Result<Option<u8>, TransportError>>>>;

    struct Opener {
        calls: OpenCalls,
        script: OpenScript,
    }

    impl Opener {
        fn new(
            script: Vec<Result<Option<u8>, TransportError>>,
        ) -> (Self, Arc<StdMutex<Vec<Option<u8>>>>) {
            let calls = Arc::new(StdMutex::new(Vec::new()));
            (
                Self {
                    calls: Arc::clone(&calls),
                    script: Arc::new(StdMutex::new(script.into())),
                },
                calls,
            )
        }

        fn open(&self, cached: Option<u8>) -> Result<Box<dyn Backend>, TransportError> {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(cached);
            match self
                .script
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front()
            {
                Some(Ok(channel)) => Ok(Box::new(MockBackend { channel })),
                Some(Err(error)) => Err(error),
                None => panic!("unexpected open call"),
            }
        }
    }

    fn test_addr() -> BtAddr {
        BtAddr::parse("AA:BB:CC:DD:EE:FF").unwrap()
    }

    #[tokio::test]
    async fn resolved_channel_is_cached_and_used_next_open() {
        let channels = Mutex::new(HashMap::new());
        let (opener, calls) = Opener::new(vec![Ok(Some(7)), Ok(Some(9))]);

        let backend = open_with_cache(&channels, test_addr(), |cached| {
            let opener = &opener;
            async move { opener.open(cached) }
        })
        .await
        .unwrap();
        assert_eq!(backend.resolved_channel(), Some(7));
        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![None]
        );
        assert_eq!(
            channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&test_addr())
                .copied(),
            Some(7)
        );

        // The second open is offered the cached channel.
        let backend = open_with_cache(&channels, test_addr(), |cached| {
            let opener = &opener;
            async move { opener.open(cached) }
        })
        .await
        .unwrap();
        assert_eq!(backend.resolved_channel(), Some(9));
        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![None, Some(7)]
        );
        // The cache follows the newly resolved channel.
        assert_eq!(
            channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&test_addr())
                .copied(),
            Some(9)
        );
    }

    #[tokio::test]
    async fn failed_cached_open_is_evicted_and_retried_with_fresh_resolution() {
        let channels = Mutex::new(HashMap::new());
        channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(test_addr(), 3);
        let (opener, calls) = Opener::new(vec![Err(TransportError::Gone), Ok(Some(12))]);

        let backend = open_with_cache(&channels, test_addr(), |cached| {
            let opener = &opener;
            async move { opener.open(cached) }
        })
        .await
        .unwrap();
        assert_eq!(backend.resolved_channel(), Some(12));
        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![Some(3), None]
        );
        assert_eq!(
            channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&test_addr())
                .copied(),
            Some(12)
        );
    }

    #[tokio::test]
    async fn failed_open_without_cache_is_not_retried() {
        let channels = Mutex::new(HashMap::new());
        let (opener, calls) = Opener::new(vec![Err(TransportError::Gone)]);

        assert!(
            open_with_cache(&channels, test_addr(), |cached| {
                let opener = &opener;
                async move { opener.open(cached) }
            })
            .await
            .is_err()
        );
        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec![None]
        );
        assert!(
            channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );
    }
}
