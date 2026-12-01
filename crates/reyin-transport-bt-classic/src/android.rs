//! Android platform entry point: the Kotlin side pairs the printer, requests
//! `BLUETOOTH_CONNECT` permission, creates the RFCOMM socket and hands the
//! owned `ParcelFileDescriptor` fd to [`BtClassicProvider::register_android_fd`].
//!
//! Discovery lists registered addresses; opening consumes the registration,
//! puts the socket fd into non-blocking mode and drives it through Tokio's
//! reactor. Reopening an fd-based link is impossible without a new fd, so
//! `reopen` returns [`TransportError::Unsupported`] and recovery reconnects
//! through the provider.
#![allow(unsafe_code)]

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    time::Duration,
};

use async_trait::async_trait;
use reyin_model::transport::{DeviceAddress, DiscoveredDevice, TransportError};
use tokio::io::unix::AsyncFd;

use crate::{address::BtAddr, backend::Backend, discovery::describe};

/// `read` length cap; callers retain leftovers through the transport core.
const MAX_READ: usize = 16 * 1024;

pub(crate) fn discover(fds: &HashMap<DeviceAddress, OwnedFd>) -> Vec<DiscoveredDevice> {
    fds.keys()
        .filter_map(|addr| {
            let bt_addr = crate::address::parse_device_address(addr).ok()?;
            Some(describe(bt_addr, None, None))
        })
        .collect()
}

pub(crate) fn open_fd(addr: BtAddr, fd: OwnedFd) -> Result<Box<dyn Backend>, TransportError> {
    // SAFETY: fcntl on a live, owned fd; F_SETFL only changes status flags.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags == -1 {
        return Err(map_io_error(std::io::Error::last_os_error()));
    }
    // SAFETY: as above; adding O_NONBLOCK prepares the fd for AsyncFd.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(map_io_error(std::io::Error::last_os_error()));
    }
    let file: std::fs::File = fd.into();
    // SAFETY: the fd is owned, kept open until the registration is dropped,
    // and was put into non-blocking mode above, which `AsyncFd` requires.
    let async_fd =
        unsafe { AsyncFd::register(file) }.map_err(|error| map_io_error(error.into_parts().1))?;
    Ok(Box::new(AndroidBackend { addr, async_fd }))
}

fn map_io_error(error: std::io::Error) -> TransportError {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::PermissionDenied => {
            TransportError::Permission(reyin_model::transport::PermissionKind::Bluetooth)
        }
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

struct AndroidBackend {
    addr: BtAddr,
    async_fd: AsyncFd<std::fs::File>,
}

#[async_trait]
impl Backend for AndroidBackend {
    async fn write_all(&mut self, mut data: &[u8]) -> Result<(), TransportError> {
        loop {
            let mut guard = self.async_fd.writable().await.map_err(map_io_error)?;
            match guard.try_io(|inner| inner.get_ref().write(data)) {
                Ok(Ok(n)) => {
                    data = &data[n..];
                    if data.is_empty() {
                        return Ok(());
                    }
                }
                Ok(Err(error)) => return Err(map_io_error(error)),
                Err(_would_block) => continue,
            }
        }
    }

    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
        let len = len.min(MAX_READ);
        let read = async {
            loop {
                let mut guard = self.async_fd.readable().await.map_err(map_io_error)?;
                let mut buf = vec![0u8; len];
                match guard.try_io(|inner| inner.get_ref().read(&mut buf)) {
                    Ok(Ok(0)) => return Err(TransportError::Gone),
                    Ok(Ok(n)) => {
                        buf.truncate(n);
                        return Ok(buf);
                    }
                    Ok(Err(error)) => return Err(map_io_error(error)),
                    Err(_would_block) => continue,
                }
            }
        };
        match tokio::time::timeout(timeout, read).await {
            Ok(result) => result,
            Err(_) => Ok(Vec::new()),
        }
    }

    async fn reopen(&mut self) -> Result<(), TransportError> {
        let _ = self.addr;
        Err(TransportError::Unsupported)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        // Dropping the AsyncFd closes the fd.
        Ok(())
    }
}
