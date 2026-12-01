//! Windows platform shim: Winsock `AF_BTH` RFCOMM sockets and paired-device
//! enumeration through the Win32 Bluetooth APIs.
//!
//! All socket calls are blocking; they run on `spawn_blocking` threads with
//! `SO_RCVTIMEO`/`SO_SNDTIMEO` bounding each operation.
#![allow(unsafe_code)]

use std::{sync::Once, time::Duration};

use async_trait::async_trait;
use reyin_model::transport::{DiscoveredDevice, PermissionKind, TransportError};
use windows_sys::Win32::Devices::Bluetooth::{
    AF_BTH, BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BTHPROTO_RFCOMM,
    BluetoothEnumerateInstalledServices, BluetoothFindDeviceClose, BluetoothFindFirstDevice,
    BluetoothFindFirstRadio, BluetoothFindNextDevice, BluetoothFindRadioClose, SOCKADDR_BTH,
};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    INVALID_SOCKET, SO_RCVTIMEO, SO_SNDTIMEO, SOCKADDR, SOCKET, SOCKET_ERROR, SOL_SOCKET, WSADATA,
    WSAEACCES, WSAEADDRNOTAVAIL, WSAECONNABORTED, WSAECONNREFUSED, WSAECONNRESET, WSAEHOSTDOWN,
    WSAEHOSTUNREACH, WSAENOTCONN, WSAETIMEDOUT, WSAGetLastError, WSAStartup, closesocket, connect,
    recv, send, setsockopt, socket,
};
use windows_sys::core::GUID;

use crate::{
    address::BtAddr,
    backend::Backend,
    discovery::describe,
    sdp::{is_printer_candidate, valid_channel},
};

/// `SerialPortServiceClass_UUID` from `bthdef.h`: the SPP service GUID that
/// Winsock resolves through SDP when `SOCKADDR_BTH.port` is 0.
const SPP_GUID: GUID = GUID::from_u128(crate::sdp::SPP_SERVICE_CLASS_UUID);

/// `read` length cap; callers retain leftovers through the transport core.
const MAX_READ: usize = 16 * 1024;

/// How long a single blocking `send` may wait before Winsock unblocks it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Start Winsock once per process (WSAStartup is reference-counted by Windows).
fn ensure_wsa_started() -> Result<(), TransportError> {
    static START: Once = Once::new();
    let mut result = Ok(());
    START.call_once(|| {
        // SAFETY: `data` is a valid out pointer for the call's duration.
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: standard WSAStartup usage; `data` points at writable memory.
        let code = unsafe { WSAStartup(0x0202, &mut data) };
        if code != 0 {
            result = Err(map_wsa(code));
        }
    });
    result
}

fn map_wsa(code: i32) -> TransportError {
    match code {
        WSAEACCES => TransportError::Permission(PermissionKind::Bluetooth),
        WSAETIMEDOUT => TransportError::Timeout,
        WSAECONNREFUSED | WSAECONNRESET | WSAECONNABORTED | WSAEHOSTDOWN | WSAEHOSTUNREACH
        | WSAENOTCONN | WSAEADDRNOTAVAIL => TransportError::Gone,
        other => TransportError::Io(std::io::Error::other(format!("Winsock error {other}"))),
    }
}

fn last_wsa_error() -> TransportError {
    // SAFETY: no parameters; reads thread-local error state.
    map_wsa(unsafe { WSAGetLastError() })
}

/// Pack six address bytes into the little-endian `btAddr` convention Winsock
/// uses (byte 0 is the least significant byte), matching `BLUETOOTH_ADDRESS`.
fn pack_addr(bytes: [u8; 6]) -> u64 {
    u64::from(bytes[0])
        | (u64::from(bytes[1]) << 8)
        | (u64::from(bytes[2]) << 16)
        | (u64::from(bytes[3]) << 24)
        | (u64::from(bytes[4]) << 32)
        | (u64::from(bytes[5]) << 40)
}

struct OwnedSocket(SOCKET);

impl OwnedSocket {
    /// Connect and report the explicit RFCOMM channel that was dialed, if
    /// any. When `channel` is `None`, Winsock resolves the channel from SDP
    /// (`port = 0`) and the resolved number is not reported back to us.
    fn connect(addr: BtAddr, channel: Option<u8>) -> Result<(Self, Option<u8>), TransportError> {
        ensure_wsa_started()?;
        // SAFETY: standard socket creation with constants.
        let raw = unsafe {
            socket(
                AF_BTH as i32,
                1, /* SOCK_STREAM */
                BTHPROTO_RFCOMM as i32,
            )
        };
        if raw == INVALID_SOCKET {
            return Err(last_wsa_error());
        }
        let socket = Self(raw);
        let used = channel.filter(|c| valid_channel(*c));
        let service = SOCKADDR_BTH {
            addressFamily: AF_BTH,
            btAddr: pack_addr(addr.bytes()),
            serviceClassId: SPP_GUID,
            port: u32::from(used.unwrap_or(0)),
        };
        // SAFETY: `service` is a valid packed sockaddr for the call's duration.
        let status = unsafe {
            connect(
                socket.0,
                &service as *const SOCKADDR_BTH as *const SOCKADDR,
                std::mem::size_of::<SOCKADDR_BTH>() as i32,
            )
        };
        if status == SOCKET_ERROR {
            return Err(last_wsa_error());
        }
        Ok((socket, used))
    }
}

/// Set `SO_RCVTIMEO`/`SO_SNDTIMEO` so a stalled peer cannot block a blocking
/// `recv`/`send` forever.
fn set_timeout(socket: SOCKET, optname: i32, timeout: Duration) -> Result<(), TransportError> {
    // Winsock treats 0 as "block forever", so a zero or sub-millisecond timeout (the
    // engine's input flush) is clamped to the shortest real timeout.
    let ms = timeout.as_millis().clamp(1, u128::from(u32::MAX)) as u32;
    // SAFETY: `ms` is a valid DWORD for the call's duration.
    let status = unsafe {
        setsockopt(
            socket,
            SOL_SOCKET,
            optname,
            &ms as *const u32 as *const u8,
            std::mem::size_of::<u32>() as i32,
        )
    };
    if status == SOCKET_ERROR {
        return Err(last_wsa_error());
    }
    Ok(())
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        // SAFETY: the socket is owned by self and closed exactly once.
        unsafe { closesocket(self.0) };
    }
}

pub(crate) async fn discover() -> Result<Vec<DiscoveredDevice>, TransportError> {
    tokio::task::spawn_blocking(discover_sync)
        .await
        .map_err(|e| TransportError::Io(std::io::Error::other(format!("join: {e}"))))?
}

fn discover_sync() -> Result<Vec<DiscoveredDevice>, TransportError> {
    // SAFETY: zeroed params struct with dwSize set, as the API requires.
    let mut radio_params: windows_sys::Win32::Devices::Bluetooth::BLUETOOTH_FIND_RADIO_PARAMS =
        unsafe { std::mem::zeroed() };
    radio_params.dwSize = std::mem::size_of::<
        windows_sys::Win32::Devices::Bluetooth::BLUETOOTH_FIND_RADIO_PARAMS,
    >() as u32;
    let mut radio: HANDLE = std::ptr::null_mut();
    // SAFETY: valid out pointers for the call's duration.
    let find = unsafe { BluetoothFindFirstRadio(&radio_params, &mut radio) };
    if find.is_null() {
        // No radio: report none rather than an error.
        return Ok(Vec::new());
    }
    // SAFETY: `find` came from BluetoothFindFirstRadio and is closed once here.
    unsafe { BluetoothFindRadioClose(find) };

    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: 1,
        fReturnRemembered: 1,
        fReturnUnknown: 0,
        fReturnConnected: 0,
        fIssueInquiry: 0,
        cTimeoutMultiplier: 0,
        hRadio: radio,
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: params/info are valid for the call's duration.
    let device_find = unsafe { BluetoothFindFirstDevice(&params, &mut info) };
    if device_find.is_null() {
        return Ok(Vec::new());
    }

    let mut found = Vec::new();
    loop {
        // Remembered devices were paired at some point; `fReturnAuthenticated`
        // alone only reports currently-paired ones, so accept either flag.
        let remembered = info.fRemembered != 0 || info.fAuthenticated != 0;
        if remembered {
            let has_spp = has_service(radio, &info, &SPP_GUID);
            let cod = (info.ulClassofDevice != 0).then_some(info.ulClassofDevice);
            if is_printer_candidate(has_spp, cod) {
                let bytes = unsafe { info.Address.Anonymous.rgBytes };
                let name = String::from_utf16_lossy(&info.szName)
                    .trim_end_matches('\0')
                    .to_string();
                found.push(describe(
                    BtAddr::new(bytes),
                    (!name.is_empty()).then_some(name),
                    None,
                ));
            }
        }
        // SAFETY: `device_find` is live; `info` is reinitialised per call.
        if unsafe { BluetoothFindNextDevice(device_find, &mut info) } == 0 {
            break;
        }
    }
    // SAFETY: `device_find` is closed exactly once here.
    unsafe { BluetoothFindDeviceClose(device_find) };
    Ok(found)
}

/// Whether the device advertises the SPP service class GUID.
fn has_service(radio: HANDLE, info: &BLUETOOTH_DEVICE_INFO, guid: &GUID) -> bool {
    let mut count: u32 = 0;
    // SAFETY: valid pointers; a null GUID buffer requests the count only.
    let code = unsafe {
        BluetoothEnumerateInstalledServices(radio, info, &mut count, std::ptr::null_mut())
    };
    if code != 0 || count == 0 {
        return false;
    }
    let mut services = vec![GUID::default(); count as usize];
    // SAFETY: the buffer holds exactly `count` GUIDs.
    let code = unsafe {
        BluetoothEnumerateInstalledServices(radio, info, &mut count, services.as_mut_ptr())
    };
    if code != 0 {
        return false;
    }
    services.truncate(count as usize);
    services.iter().any(|g| {
        g.data1 == guid.data1
            && g.data2 == guid.data2
            && g.data3 == guid.data3
            && g.data4 == guid.data4
    })
}

pub(crate) async fn open(
    addr: BtAddr,
    cached: Option<u8>,
) -> Result<Box<dyn Backend>, TransportError> {
    // Connect on a blocking thread; the cached channel is tried first and
    // Winsock's SDP lookup (port 0) is the fallback.
    let (socket, channel) = tokio::task::spawn_blocking(move || OwnedSocket::connect(addr, cached))
        .await
        .map_err(|e| TransportError::Io(std::io::Error::other(format!("join: {e}"))))??;
    Ok(Box::new(WindowsBackend {
        addr,
        channel,
        socket,
    }))
}

struct WindowsBackend {
    addr: BtAddr,
    /// The explicit RFCOMM channel dialed, when one was passed; `None` when
    /// Winsock resolved the channel through SDP.
    channel: Option<u8>,
    socket: OwnedSocket,
}

#[async_trait]
impl Backend for WindowsBackend {
    async fn write_all(&mut self, data: &[u8]) -> Result<(), TransportError> {
        let socket = self.socket.0;
        let mut written = 0usize;
        while written < data.len() {
            let chunk_end = (written + 512 * 1024).min(data.len());
            let chunk = data[written..chunk_end].to_vec();
            let n = tokio::task::spawn_blocking(move || {
                set_timeout(socket, SO_SNDTIMEO, WRITE_TIMEOUT)?;
                // SAFETY: `chunk` outlives the call; the socket is valid.
                let result = unsafe { send(socket, chunk.as_ptr(), chunk.len() as i32, 0) };
                if result == SOCKET_ERROR {
                    Err(last_wsa_error())
                } else {
                    Ok(result as usize)
                }
            })
            .await
            .map_err(|e| TransportError::Io(std::io::Error::other(format!("join: {e}"))))??;
            written += n;
        }
        Ok(())
    }

    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
        let socket = self.socket.0;
        let len = len.min(MAX_READ);
        tokio::task::spawn_blocking(move || {
            set_timeout(socket, SO_RCVTIMEO, timeout)?;
            let mut buf = vec![0u8; len];
            // SAFETY: `buf` outlives the call; the socket is valid.
            let result = unsafe { recv(socket, buf.as_mut_ptr(), buf.len() as i32, 0) };
            if result == SOCKET_ERROR {
                let error = last_wsa_error();
                return match error {
                    TransportError::Timeout => Ok(Vec::new()),
                    other => Err(other),
                };
            }
            if result == 0 {
                return Err(TransportError::Gone);
            }
            buf.truncate(result as usize);
            Ok(buf)
        })
        .await
        .map_err(|e| TransportError::Io(std::io::Error::other(format!("join: {e}"))))?
    }

    async fn reopen(&mut self) -> Result<(), TransportError> {
        let addr = self.addr;
        let (socket, channel) =
            tokio::task::spawn_blocking(move || OwnedSocket::connect(addr, None))
                .await
                .map_err(|e| TransportError::Io(std::io::Error::other(format!("join: {e}"))))??;
        self.socket = socket;
        self.channel = channel;
        Ok(())
    }

    fn resolved_channel(&self) -> Option<u8> {
        self.channel
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        // Dropping the socket closes it; nothing else is required by Winsock.
        Ok(())
    }
}
