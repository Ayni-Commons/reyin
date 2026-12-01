//! Platform backend contract: one open RFCOMM byte stream.

use std::time::Duration;

use async_trait::async_trait;
use reyin_model::transport::TransportError;

/// One open RFCOMM channel to one printer.
///
/// Platform shims (Linux `bluer`, macOS IOBluetooth, Windows Winsock
/// `AF_BTH`, Android socket fd) implement this trait; unit tests use a mock.
#[async_trait]
pub(crate) trait Backend: Send {
    /// Write every byte of `data`, returning once the controller accepted the
    /// whole chunk. `data` is never empty and never exceeds the negotiated
    /// chunk size, so lengths fit protocol fields without truncation.
    async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError>;

    /// Read up to `len` bytes, returning whatever arrived within `timeout`.
    /// `Ok(vec![])` means the timeout elapsed with no data.
    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError>;

    /// Close and reopen the RFCOMM channel (SDP is re-resolved by the
    /// backend when it does not trust its cached channel).
    async fn reopen(&mut self) -> Result<(), TransportError>;

    /// The RFCOMM channel number this connection ended up on, if the backend
    /// knows it. The provider caches it for the next `open`. Reported by the
    /// macOS and Windows shims; the Linux profile API and the Android fd
    /// entry point do not expose the resolved channel.
    #[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
    fn resolved_channel(&self) -> Option<u8> {
        None
    }

    /// Close the channel for good.
    async fn close(&mut self) -> Result<(), TransportError>;
}
