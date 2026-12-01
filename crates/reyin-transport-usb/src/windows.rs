#![allow(unsafe_code)]

use std::{
    collections::VecDeque,
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle, RawHandle},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use reyin_model::transport::{DeviceAddress, PermissionKind, TransportError};
use windows_sys::Win32::{
    Devices::{
        DeviceAndDriverInstallation::{
            DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
            SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
            SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
            SetupDiGetDevicePropertyW,
        },
        Properties::{
            DEVPKEY_Device_InstanceId, DEVPKEY_Device_LocationPaths, DEVPKEY_Device_Parent,
        },
    },
    Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::{CreateEventW, INFINITE, WaitForSingleObject},
    },
};

use crate::backend::{Backend, WriteError};

const USBPRINT_GUID: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x28d78fad,
    data2: 0x5a12,
    data3: 0x11d1,
    data4: [0xae, 0x5b, 0x00, 0x00, 0xf8, 0x03, 0xa8, 0xc2],
};

pub(crate) struct WindowsBackend {
    handle: Option<Arc<OwnedHandle>>,
    writes: VecDeque<Vec<u8>>,
    in_flight: Option<InFlight>,
}

struct InFlight {
    operation: Arc<WindowsOperation>,
}

impl WindowsBackend {
    pub async fn open(
        info: &nusb::DeviceInfo,
        addr: &DeviceAddress,
        tuning: &reyin_model::device::TransportTuning,
        enumerated_serial: Option<&str>,
    ) -> Result<Self, TransportError> {
        let interface = crate::nusb_backend::select_interface_number(info, tuning).await?;
        let path = find_usbprint_path(info, addr, interface, enumerated_serial)?;
        let wide = wide(&path);
        let raw = tokio::task::spawn_blocking(move || {
            // SAFETY: `wide` is NUL-terminated and remains alive for the call; all optional
            // pointers are null and the flags request a write-only overlapped file handle.
            let raw = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    std::ptr::null_mut(),
                )
            };
            if raw == INVALID_HANDLE_VALUE {
                Err(last_error())
            } else {
                Ok(raw as isize)
            }
        })
        .await
        .map_err(join_error)??;
        // SAFETY: `CreateFileW` returned a new, valid handle whose ownership is transferred here.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) };
        Ok(Self {
            handle: Some(Arc::new(handle)),
            writes: VecDeque::new(),
            in_flight: None,
        })
    }
}

struct SendOverlapped(Box<OVERLAPPED>);

// SAFETY: the allocation remains alive until all waiters and the I/O task are done;
// Win32 only reads/writes it through the synchronized overlapped I/O APIs.
unsafe impl Send for SendOverlapped {}
// SAFETY: concurrent access is limited to thread-safe Win32 overlapped I/O calls.
unsafe impl Sync for SendOverlapped {}

struct WindowsOperation {
    file: Arc<OwnedHandle>,
    overlapped: SendOverlapped,
    event: EventHandle,
    start_lock: std::sync::Mutex<()>,
    cancelled: std::sync::atomic::AtomicBool,
    result: std::sync::Mutex<Option<Result<usize, TransportError>>>,
    notify: tokio::sync::Notify,
}

impl WindowsOperation {
    fn new(file: Arc<OwnedHandle>) -> Result<Arc<Self>, TransportError> {
        // SAFETY: null security/name pointers are permitted and the manual-reset event is initially unsignaled.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(last_error());
        }
        Ok(Arc::new(Self {
            file,
            overlapped: SendOverlapped(Box::new(OVERLAPPED {
                hEvent: event,
                ..Default::default()
            })),
            event: EventHandle(event as isize),
            start_lock: std::sync::Mutex::new(()),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            result: std::sync::Mutex::new(None),
            notify: tokio::sync::Notify::new(),
        }))
    }

    fn start(
        file: Arc<OwnedHandle>,
        data: Vec<u8>,
        timeout: Duration,
    ) -> Result<InFlight, TransportError> {
        let operation = Self::new(file)?;
        drop(tokio::task::spawn_blocking({
            let operation = Arc::clone(&operation);
            move || {
                let result = write_overlapped(&operation, &data, timeout);
                operation.complete(result);
            }
        }));
        Ok(InFlight { operation })
    }

    async fn wait(&self) -> Result<usize, TransportError> {
        loop {
            let notified = self.notify.notified();
            if let Some(result) = self.take_result()? {
                return result;
            }
            notified.await;
        }
    }

    fn take_result(&self) -> Result<Option<Result<usize, TransportError>>, TransportError> {
        self.result
            .lock()
            .map_err(|_| TransportError::Io(std::io::Error::other("USBPRINT operation poisoned")))
            .map(|mut result| result.take())
    }

    fn complete(&self, result: Result<usize, TransportError>) {
        *self
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
        self.notify.notify_waiters();
    }

    fn cancel(&self) {
        use std::os::windows::io::AsRawHandle;

        let _start = self
            .start_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        let file = self.file.as_raw_handle() as HANDLE;
        let overlapped = self.overlapped.0.as_ref() as *const OVERLAPPED;
        // SAFETY: the file and overlapped allocation remain alive until `wait` completes;
        // cancellation is idempotent for this operation and may race normal completion.
        unsafe { CancelIoEx(file, overlapped) };
    }
}

#[async_trait]
impl Backend for WindowsBackend {
    fn submit_write(&mut self, data: Vec<u8>) -> Result<(), TransportError> {
        if self.handle.is_none() {
            return Err(TransportError::Gone);
        }
        self.writes.push_back(data);
        Ok(())
    }

    async fn next_write(&mut self, timeout: Duration) -> Result<usize, WriteError> {
        if self.in_flight.is_none() {
            let data = self.writes.pop_front().ok_or_else(|| {
                WriteError::Other(TransportError::Pipe("no queued USBPRINT write".into()))
            })?;
            let handle = Arc::clone(self.handle.as_ref().ok_or(TransportError::Gone)?);
            self.in_flight = Some(WindowsOperation::start(handle, data, timeout)?);
        }
        let operation = Arc::clone(
            &self
                .in_flight
                .as_ref()
                .ok_or(TransportError::Gone)?
                .operation,
        );
        let result = operation.wait().await;
        self.in_flight = None;
        result.map_err(WriteError::Other)
    }

    async fn cancel_writes(&mut self) {
        self.writes.clear();
        if let Some(operation) = self
            .in_flight
            .as_ref()
            .map(|in_flight| Arc::clone(&in_flight.operation))
        {
            operation.cancel();
            let _ = operation.wait().await;
        }
        self.in_flight = None;
    }

    async fn cancel_reads(&mut self) {}

    async fn clear_out_halt(&mut self) -> Result<(), TransportError> {
        Err(TransportError::Unsupported)
    }

    async fn clear_in_halt(&mut self) -> Result<(), TransportError> {
        Err(TransportError::Unsupported)
    }

    fn max_in_packet_size(&self) -> Option<usize> {
        None
    }

    fn interface_number(&self) -> u8 {
        0
    }

    async fn read(&mut self, _len: usize, _timeout: Duration) -> Result<Vec<u8>, TransportError> {
        Err(TransportError::Unsupported)
    }

    async fn control_in(
        &mut self,
        _request: u8,
        _value: u16,
        _index: u16,
        _len: usize,
        _timeout: Duration,
    ) -> Result<Vec<u8>, TransportError> {
        Err(TransportError::Unsupported)
    }

    async fn control_out(
        &mut self,
        _request: u8,
        _value: u16,
        _index: u16,
        _timeout: Duration,
    ) -> Result<(), TransportError> {
        Err(TransportError::Unsupported)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.cancel_writes().await;
        self.handle = None;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UsbIdentity {
    instance_id: String,
    vid: u16,
    pid: u16,
    serial: String,
    interface: Option<u8>,
    parent_instance_id: Option<String>,
    location_paths: Vec<String>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum MatchError {
    NotFound,
    Ambiguous,
}

fn find_usbprint_path(
    info: &nusb::DeviceInfo,
    addr: &DeviceAddress,
    interface: u8,
    enumerated_serial: Option<&str>,
) -> Result<String, TransportError> {
    let expected = expected_identity(info, addr, interface, enumerated_serial)?;
    // SAFETY: the GUID pointer is valid and the remaining input parameters are null as permitted.
    let set = unsafe {
        SetupDiGetClassDevsW(
            &USBPRINT_GUID,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if set == INVALID_HANDLE_VALUE as HDEVINFO {
        return Err(last_error());
    }
    let set = DeviceInfoSet(set);
    let mut matches = Vec::new();
    for index in 0u32.. {
        let mut data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `set` is live and `data` points to a correctly sized writable structure.
        if unsafe {
            SetupDiEnumDeviceInterfaces(set.0, std::ptr::null(), &USBPRINT_GUID, index, &mut data)
        } == 0
        {
            break;
        }
        let mut required = 0u32;
        // SAFETY: this sizing call accepts a null detail buffer; `required` is writable.
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set.0,
                &data,
                std::ptr::null_mut(),
                0,
                &mut required,
                std::ptr::null_mut(),
            );
        }
        if required < 8 {
            continue;
        }
        let mut buffer = vec![0u16; (required as usize).div_ceil(2)];
        let detail = buffer
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let mut devinfo = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `buffer` is writable for `required` bytes and its first field is initialized
        // to the structure size required by SetupAPI; `devinfo` is also writable.
        unsafe {
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(
                set.0,
                &data,
                detail,
                required,
                std::ptr::null_mut(),
                &mut devinfo,
            ) == 0
            {
                continue;
            }
        }
        // SAFETY: SetupAPI populated a NUL-terminated DevicePath within the allocated buffer.
        let path_ptr = unsafe { std::ptr::addr_of!((*detail).DevicePath).cast::<u16>() };
        // SAFETY: both pointers refer into the same live `buffer` allocation.
        let offset = unsafe { path_ptr.offset_from(buffer.as_ptr()) } as usize;
        let len = buffer[offset..]
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len() - offset);
        let path = String::from_utf16_lossy(&buffer[offset..offset + len]);
        let Some(instance) = device_property_wide(set.0, &devinfo, &DEVPKEY_Device_InstanceId)
        else {
            continue;
        };
        let Some(locations) = device_property_wide(set.0, &devinfo, &DEVPKEY_Device_LocationPaths)
        else {
            continue;
        };
        let parent = device_property_wide(set.0, &devinfo, &DEVPKEY_Device_Parent)
            .map(|value| decode_single_string(&value));
        let instance_id = decode_single_string(&instance);
        let Ok(mut identity) = parse_usb_instance_id(&instance_id) else {
            continue;
        };
        identity.parent_instance_id = parent;
        identity.location_paths = decode_multi_string(&locations);
        if identity_matches(&expected, &identity) {
            matches.push((path, identity));
        }
    }
    unique_path(&expected, matches).map_err(|error| match error {
        MatchError::NotFound => TransportError::Gone,
        MatchError::Ambiguous => TransportError::Pipe("ambiguous USBPRINT device identity".into()),
    })
}

fn expected_identity(
    info: &nusb::DeviceInfo,
    addr: &DeviceAddress,
    interface: u8,
    enumerated_serial: Option<&str>,
) -> Result<UsbIdentity, TransportError> {
    let mut parts = addr.address.split(':');
    let (Some("usb"), Some(vid), Some(pid), Some(identity), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(TransportError::Gone);
    };
    let address_vid = u16::from_str_radix(vid, 16).map_err(|_| TransportError::Gone)?;
    let address_pid = u16::from_str_radix(pid, 16).map_err(|_| TransportError::Gone)?;
    if address_vid != info.vendor_id() || address_pid != info.product_id() {
        return Err(TransportError::Gone);
    }
    let instance_id = info.instance_id().to_string_lossy().into_owned();
    let mut expected = parse_usb_instance_id(&instance_id).map_err(|_| TransportError::Gone)?;
    expected.interface = Some(interface);
    expected.location_paths = info
        .location_paths()
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if let Some(serial) = nonempty_serial(enumerated_serial) {
        if !expected.serial.eq_ignore_ascii_case(serial)
            || !percent_decode(identity).eq_ignore_ascii_case(serial)
        {
            return Err(TransportError::Gone);
        }
    } else {
        let expected_address = crate::address::make_address(
            info.vendor_id(),
            info.product_id(),
            None,
            info.bus_id(),
            info.port_chain(),
        );
        if expected_address != *addr {
            return Err(TransportError::Gone);
        }
    }
    Ok(expected)
}

fn nonempty_serial(serial: Option<&str>) -> Option<&str> {
    serial.filter(|serial| !serial.is_empty())
}

fn parse_usb_instance_id(value: &str) -> Result<UsbIdentity, ()> {
    let mut components = value.split('\\');
    if !components
        .next()
        .is_some_and(|part| part.eq_ignore_ascii_case("USB"))
    {
        return Err(());
    }
    let hardware = components.next().ok_or(())?;
    let serial = components.next().ok_or(())?;
    if serial.is_empty() || components.next().is_some() {
        return Err(());
    }
    let mut vid = None;
    let mut pid = None;
    let mut interface = None;
    for field in hardware.split('&') {
        if let Some(hex) = field
            .strip_prefix("VID_")
            .or_else(|| field.strip_prefix("vid_"))
        {
            vid = Some(u16::from_str_radix(hex, 16).map_err(|_| ())?);
        } else if let Some(hex) = field
            .strip_prefix("PID_")
            .or_else(|| field.strip_prefix("pid_"))
        {
            pid = Some(u16::from_str_radix(hex, 16).map_err(|_| ())?);
        } else if let Some(hex) = field
            .strip_prefix("MI_")
            .or_else(|| field.strip_prefix("mi_"))
        {
            if hex.len() != 2 {
                return Err(());
            }
            interface = Some(u8::from_str_radix(hex, 16).map_err(|_| ())?);
        }
    }
    Ok(UsbIdentity {
        instance_id: value.to_owned(),
        vid: vid.ok_or(())?,
        pid: pid.ok_or(())?,
        serial: serial.to_owned(),
        interface,
        parent_instance_id: None,
        location_paths: Vec::new(),
    })
}

fn identity_matches(expected: &UsbIdentity, candidate: &UsbIdentity) -> bool {
    if expected.vid != candidate.vid || expected.pid != candidate.pid {
        return false;
    }
    let same_node = expected
        .instance_id
        .eq_ignore_ascii_case(&candidate.instance_id);
    let composite_child = !same_node
        && candidate
            .parent_instance_id
            .as_ref()
            .is_some_and(|parent| parent.eq_ignore_ascii_case(&expected.instance_id))
        && candidate.interface.is_some()
        && candidate.interface == expected.interface;
    if !same_node && !composite_child {
        return false;
    }
    if same_node && !expected.serial.eq_ignore_ascii_case(&candidate.serial) {
        return false;
    }
    let location_prefix_matches = expected.location_paths.len() <= candidate.location_paths.len()
        && expected
            .location_paths
            .iter()
            .zip(&candidate.location_paths)
            .all(|(expected, candidate)| expected.eq_ignore_ascii_case(candidate));
    location_prefix_matches
        && (composite_child || expected.location_paths.len() == candidate.location_paths.len())
}

fn unique_path(
    expected: &UsbIdentity,
    candidates: Vec<(String, UsbIdentity)>,
) -> Result<String, MatchError> {
    let mut paths = candidates
        .into_iter()
        .filter(|(_, identity)| identity_matches(expected, identity))
        .map(|(path, _)| path);
    let path = paths.next().ok_or(MatchError::NotFound)?;
    if paths.next().is_some() {
        Err(MatchError::Ambiguous)
    } else {
        Ok(path)
    }
}

fn device_property_wide(
    set: HDEVINFO,
    devinfo: &SP_DEVINFO_DATA,
    key: &windows_sys::Win32::Foundation::DEVPROPKEY,
) -> Option<Vec<u16>> {
    let mut property_type = 0;
    let mut required = 0u32;
    // SAFETY: this sizing call accepts a null buffer; all other pointers are valid.
    unsafe {
        SetupDiGetDevicePropertyW(
            set,
            devinfo,
            key,
            &mut property_type,
            std::ptr::null_mut(),
            0,
            &mut required,
            0,
        );
    }
    if required == 0 {
        return None;
    }
    let mut buffer = vec![0u16; (required as usize).div_ceil(2)];
    // SAFETY: `buffer` contains at least `required` writable bytes and the key/devinfo remain live.
    let result = unsafe {
        SetupDiGetDevicePropertyW(
            set,
            devinfo,
            key,
            &mut property_type,
            buffer.as_mut_ptr().cast::<u8>(),
            required,
            &mut required,
            0,
        )
    };
    (result != 0).then_some(buffer)
}

fn decode_single_string(value: &[u16]) -> String {
    let len = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..len])
}

fn decode_multi_string(value: &[u16]) -> Vec<String> {
    value
        .split(|unit| *unit == 0)
        .filter(|part| !part.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn write_overlapped(
    operation: &WindowsOperation,
    data: &[u8],
    timeout: Duration,
) -> Result<usize, TransportError> {
    use std::os::windows::io::AsRawHandle;

    let raw = operation.file.as_raw_handle() as HANDLE;
    let event = operation.event.0 as HANDLE;
    let overlapped = operation.overlapped.0.as_ref() as *const OVERLAPPED as *mut OVERLAPPED;
    let mut written = 0u32;
    let immediate = {
        let _start = operation
            .start_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if operation
            .cancelled
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(TransportError::Timeout);
        }
        // SAFETY: the handle is open, `data` is valid for its length, and both output pointers
        // remain valid until the overlapped operation is completed or cancelled below.
        unsafe {
            WriteFile(
                raw,
                data.as_ptr(),
                data.len().min(u32::MAX as usize) as u32,
                &mut written,
                overlapped,
            )
        }
    };
    if immediate == 0 {
        // SAFETY: called on the current thread immediately after the failed Win32 call.
        if unsafe { GetLastError() } != ERROR_IO_PENDING {
            return Err(last_error());
        }
        let millis = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: the event remains alive until the operation has finished.
        if unsafe { WaitForSingleObject(event, millis) } == WAIT_TIMEOUT {
            // SAFETY: `overlapped` identifies this live operation on `raw`.
            unsafe { CancelIoEx(raw, overlapped) };
            // SAFETY: wait for cancellation/completion before releasing the overlapped storage.
            unsafe { WaitForSingleObject(event, INFINITE) };
            return Err(TransportError::Timeout);
        }
        // SAFETY: the operation has completed and `written` is writable.
        if unsafe { GetOverlappedResult(raw, overlapped, &mut written, 0) } == 0 {
            return Err(last_error());
        }
    }
    Ok(written as usize)
}

struct DeviceInfoSet(HDEVINFO);
impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the live SetupAPI set.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

struct EventHandle(isize);
impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the live event handle.
        unsafe { CloseHandle(self.0 as HANDLE) };
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16)
        {
            decoded.push(byte);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn last_error() -> TransportError {
    map_io(std::io::Error::last_os_error())
}

fn map_io(error: std::io::Error) -> TransportError {
    match error.raw_os_error().map(|code| code as u32) {
        Some(5) => TransportError::Permission(PermissionKind::Usb),
        Some(32 | 170) => TransportError::Busy("USBPRINT device is busy".into()),
        Some(109 | 231) => TransportError::Pipe("USBPRINT pipe error".into()),
        Some(1167 | 1168) => TransportError::Gone,
        _ => TransportError::Io(error),
    }
}

fn join_error(error: tokio::task::JoinError) -> TransportError {
    TransportError::Io(std::io::Error::other(error))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn identity(serial: &str, port: u8) -> UsbIdentity {
        UsbIdentity {
            instance_id: format!("USB\\VID_04F9&PID_209D\\{serial}"),
            vid: 0x04f9,
            pid: 0x209d,
            serial: serial.into(),
            interface: None,
            parent_instance_id: None,
            location_paths: vec![format!("PCIROOT(0)#USBROOT(0)#USB({port})")],
        }
    }

    #[test]
    fn serial_matching_requires_the_exact_component() {
        let expected = identity("SN123", 2);
        let exact = identity("SN123", 2);
        let substring = identity("SN12", 2);
        let containing = identity("SN1234", 2);
        assert_eq!(
            unique_path(&expected, vec![("exact".into(), exact)]),
            Ok("exact".into())
        );
        assert_eq!(
            unique_path(
                &expected,
                vec![
                    ("substring".into(), substring),
                    ("containing".into(), containing)
                ]
            ),
            Err(MatchError::NotFound)
        );
    }

    #[test]
    fn location_mismatch_and_ambiguity_are_rejected() {
        let expected = identity("SN123", 2);
        assert_eq!(
            unique_path(&expected, vec![("moved".into(), identity("SN123", 3))]),
            Err(MatchError::NotFound)
        );
        assert_eq!(
            unique_path(
                &expected,
                vec![
                    ("first".into(), identity("SN123", 2)),
                    ("second".into(), identity("SN123", 2)),
                ]
            ),
            Err(MatchError::Ambiguous)
        );
    }

    fn composite_child(parent: &UsbIdentity, interface: u8, port: u8) -> UsbIdentity {
        let mut child = identity("CHILD-INSTANCE", port);
        child.instance_id = format!("USB\\VID_04F9&PID_209D&MI_{interface:02X}\\CHILD-INSTANCE");
        child.interface = Some(interface);
        child.parent_instance_id = Some(parent.instance_id.clone());
        child.location_paths.push(format!("#USBMI({interface})"));
        child
    }

    #[test]
    fn composite_child_matches_parent_and_interface_not_child_serial() {
        let mut parent = identity("PARENT-SERIAL", 2);
        parent.interface = Some(0);
        let child = composite_child(&parent, 0, 2);
        assert_ne!(parent.serial, child.serial);
        assert_eq!(
            unique_path(&parent, vec![("composite".into(), child)]),
            Ok("composite".into())
        );
    }

    #[test]
    fn composite_fallback_resolves_selected_usable_interface() {
        let mut parent = identity("PARENT-SERIAL", 2);
        parent.interface = Some(1);
        assert_eq!(
            unique_path(
                &parent,
                vec![("usable-mi-01".into(), composite_child(&parent, 1, 2))]
            ),
            Ok("usable-mi-01".into())
        );
    }

    #[test]
    fn composite_child_rejects_wrong_parent_interface_location_and_duplicates() {
        let mut parent = identity("PARENT-SERIAL", 2);
        parent.interface = Some(0);
        let wrong_interface = composite_child(&parent, 1, 2);
        let moved = composite_child(&parent, 0, 3);
        let mut wrong_parent = composite_child(&parent, 0, 2);
        wrong_parent.parent_instance_id = Some("USB\\VID_04F9&PID_209D\\OTHER".into());
        assert_eq!(
            unique_path(
                &parent,
                vec![
                    ("wrong-interface".into(), wrong_interface),
                    ("moved".into(), moved),
                    ("wrong-parent".into(), wrong_parent),
                ]
            ),
            Err(MatchError::NotFound)
        );
        assert_eq!(
            unique_path(
                &parent,
                vec![
                    ("first".into(), composite_child(&parent, 0, 2)),
                    ("second".into(), composite_child(&parent, 0, 2)),
                ]
            ),
            Err(MatchError::Ambiguous)
        );
    }

    #[test]
    fn enumerated_serial_controls_address_form_not_prefixes() {
        assert_eq!(
            nonempty_serial(Some("bus-printer-port7")),
            Some("bus-printer-port7")
        );
        assert_eq!(nonempty_serial(Some("bus")), Some("bus"));
        assert_eq!(nonempty_serial(Some("")), None);
        assert_eq!(nonempty_serial(None), None);
    }

    #[test]
    fn instance_parser_uses_hardware_and_serial_components() {
        let parsed = parse_usb_instance_id("USB\\VID_0A5F&PID_0181&MI_00\\A:B").unwrap();
        assert_eq!(parsed.vid, 0x0a5f);
        assert_eq!(parsed.pid, 0x0181);
        assert_eq!(parsed.serial, "A:B");
        assert_eq!(parsed.interface, Some(0));
        assert!(parse_usb_instance_id("USB\\VID_0A5F&PID_0181\\SN\\extra").is_err());
        assert!(parse_usb_instance_id("USBPRINT\\VID_0A5F&PID_0181\\SN").is_err());
    }

    fn nul_handle() -> Arc<OwnedHandle> {
        let path = wide("NUL");
        // SAFETY: `path` is a live NUL-terminated literal and all optional pointers are null.
        let raw = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(raw, INVALID_HANDLE_VALUE);
        // SAFETY: `NUL` returned a new valid handle owned by this test.
        Arc::new(unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) })
    }

    #[tokio::test]
    async fn dropped_write_is_retained_and_close_waits_for_completion() {
        let handle = nul_handle();
        let operation = WindowsOperation::new(Arc::clone(&handle)).unwrap();
        let mut backend = WindowsBackend {
            handle: Some(handle),
            writes: VecDeque::new(),
            in_flight: Some(InFlight {
                operation: Arc::clone(&operation),
            }),
        };
        {
            let write = backend.next_write(Duration::ZERO);
            tokio::pin!(write);
            tokio::select! {
                result = &mut write => panic!("write unexpectedly completed: {result:?}"),
                () = tokio::task::yield_now() => {}
            }
        }
        assert!(backend.in_flight.is_some());

        {
            let close = backend.close();
            tokio::pin!(close);
            tokio::select! {
                result = &mut close => panic!("close unexpectedly completed: {result:?}"),
                () = tokio::task::yield_now() => {}
            }
            operation.complete(Err(TransportError::Timeout));
            close.as_mut().await.unwrap();
        }
        assert!(backend.in_flight.is_none());
        assert!(backend.handle.is_none());
    }

    #[tokio::test]
    async fn completion_before_close_does_not_wait() {
        let handle = nul_handle();
        let operation = WindowsOperation::new(Arc::clone(&handle)).unwrap();
        operation.complete(Ok(0));
        let mut backend = WindowsBackend {
            handle: Some(handle),
            writes: VecDeque::new(),
            in_flight: Some(InFlight { operation }),
        };
        backend.close().await.unwrap();
        assert!(backend.in_flight.is_none());
        assert!(backend.handle.is_none());
    }
}
