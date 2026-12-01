use std::time::Duration;

use async_trait::async_trait;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use nusb::DeviceInfo;
use nusb::{
    Device, Endpoint, ErrorKind, Interface,
    descriptors::{ConfigurationDescriptor, InterfaceDescriptor, TransferType},
    transfer::{
        Buffer, Bulk, ControlIn, ControlOut, ControlType, In, Out, Recipient, TransferError,
    },
};
use reyin_model::{
    device::TransportTuning,
    transport::{PermissionKind, TransportError},
};

use crate::backend::{Backend, WriteError};

pub(crate) struct Opened {
    pub backend: NusbBackend,
    pub bidirectional: bool,
}

pub(crate) struct NusbBackend {
    device: Option<Device>,
    interface: Option<Interface>,
    out: Option<Endpoint<Bulk, Out>>,
    input: Option<Endpoint<Bulk, In>>,
    interface_number: u8,
}

impl NusbBackend {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub async fn open(
        info: &DeviceInfo,
        tuning: &TransportTuning,
    ) -> Result<Opened, TransportError> {
        let device = info.open().await.map_err(map_nusb_error)?;
        Self::open_device(device, tuning).await
    }

    pub async fn open_device(
        device: Device,
        tuning: &TransportTuning,
    ) -> Result<Opened, TransportError> {
        ensure_configured(&device).await?;
        let selected = select_interface(&device, tuning)?;
        let interface = device
            .detach_and_claim_interface(selected.number)
            .await
            .map_err(map_nusb_error)?;
        if selected.alt != 0 {
            interface
                .set_alt_setting(selected.alt)
                .await
                .map_err(map_nusb_error)?;
        }
        let out = interface
            .endpoint::<Bulk, Out>(selected.out)
            .map_err(map_nusb_error)?;
        let input = selected
            .input
            .map(|address| {
                interface
                    .endpoint::<Bulk, In>(address)
                    .map_err(map_nusb_error)
            })
            .transpose()?;
        Ok(Opened {
            backend: Self {
                device: Some(device),
                interface: Some(interface),
                out: Some(out),
                input,
                interface_number: selected.number,
            },
            bidirectional: selected.input.is_some(),
        })
    }

    fn release(&mut self) {
        self.out = None;
        self.input = None;
        self.interface = None;
        self.device = None;
    }
}

impl Drop for NusbBackend {
    fn drop(&mut self) {
        self.release();
    }
}

#[async_trait]
impl Backend for NusbBackend {
    fn submit_write(&mut self, data: Vec<u8>) -> Result<(), TransportError> {
        self.out
            .as_mut()
            .ok_or(TransportError::Gone)?
            .submit(data.into());
        Ok(())
    }

    async fn next_write(&mut self, timeout: Duration) -> Result<usize, WriteError> {
        let out = self.out.as_mut().ok_or(TransportError::Gone)?;
        if out.pending() == 0 {
            return Err(TransportError::Pipe("no pending USB write".into()).into());
        }
        let completion = match tokio::time::timeout(timeout, out.next_complete()).await {
            Ok(completion) => completion,
            Err(_) => {
                cancel_out(out).await;
                return Err(TransportError::Timeout.into());
            }
        };
        completion.status.map_or_else(
            |error| Err(map_transfer_error(error).into()),
            |()| Ok(completion.actual_len),
        )
    }

    async fn cancel_writes(&mut self) {
        if let Some(out) = &mut self.out {
            cancel_out(out).await;
        }
    }

    async fn cancel_reads(&mut self) {
        if let Some(input) = &mut self.input {
            input.cancel_all();
            while input.pending() != 0 {
                input.next_complete().await;
            }
        }
    }

    async fn clear_out_halt(&mut self) -> Result<(), TransportError> {
        self.out
            .as_mut()
            .ok_or(TransportError::Gone)?
            .clear_halt()
            .await
            .map_err(map_nusb_error)
    }

    async fn clear_in_halt(&mut self) -> Result<(), TransportError> {
        if let Some(input) = &mut self.input {
            input.clear_halt().await.map_err(map_nusb_error)?;
        }
        Ok(())
    }

    fn max_in_packet_size(&self) -> Option<usize> {
        self.input.as_ref().map(Endpoint::max_packet_size)
    }

    fn interface_number(&self) -> u8 {
        self.interface_number
    }

    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError> {
        let input = self.input.as_mut().ok_or(TransportError::Unsupported)?;
        input.submit(Buffer::new(len));
        let completion = match tokio::time::timeout(timeout, input.next_complete()).await {
            Ok(completion) => completion,
            Err(_) => {
                input.cancel_all();
                while input.pending() != 0 {
                    input.next_complete().await;
                }
                return Ok(Vec::new());
            }
        };
        completion.status.map_err(map_transfer_error)?;
        Ok(completion.buffer[..completion.actual_len].to_vec())
    }

    async fn control_in(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        len: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, TransportError> {
        self.interface
            .as_ref()
            .ok_or(TransportError::Gone)?
            .control_in(
                ControlIn {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request,
                    value,
                    index,
                    length: len as u16,
                },
                timeout,
            )
            .await
            .map_err(map_transfer_error)
    }

    async fn control_out(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        timeout: Duration,
    ) -> Result<(), TransportError> {
        self.interface
            .as_ref()
            .ok_or(TransportError::Gone)?
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request,
                    value,
                    index,
                    data: &[],
                },
                timeout,
            )
            .await
            .map_err(map_transfer_error)
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.release();
        Ok(())
    }
}

async fn cancel_out(out: &mut Endpoint<Bulk, Out>) {
    out.cancel_all();
    while out.pending() != 0 {
        out.next_complete().await;
    }
}

async fn ensure_configured(device: &Device) -> Result<(), TransportError> {
    if device.active_configuration().is_ok() {
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let configuration = device
            .configurations()
            .next()
            .ok_or_else(|| TransportError::Pipe("USB device has no configuration".into()))?
            .configuration_value();
        device
            .set_configuration(configuration)
            .await
            .map_err(map_nusb_error)
    }
    #[cfg(windows)]
    {
        Err(TransportError::Pipe("USB device is not configured".into()))
    }
}

#[derive(Copy, Clone)]
struct Selected {
    number: u8,
    alt: u8,
    protocol: u8,
    out: u8,
    input: Option<u8>,
}

#[cfg(windows)]
pub(crate) async fn select_interface_number(
    info: &DeviceInfo,
    tuning: &TransportTuning,
) -> Result<u8, TransportError> {
    let device = info.open().await.map_err(map_nusb_error)?;
    ensure_configured(&device).await?;
    select_interface(&device, tuning).map(|selected| selected.number)
}

fn select_interface(device: &Device, tuning: &TransportTuning) -> Result<Selected, TransportError> {
    let requested = tuning.usb.as_ref().map(|usb| usb.interface);
    let config = device
        .active_configuration()
        .map_err(|error| TransportError::Io(error.into()))?;
    select_candidates(&config, device.device_descriptor().vendor_id(), requested)
        .into_iter()
        .next()
        .ok_or_else(|| TransportError::Pipe("no usable USB bulk OUT interface".into()))
}

fn select_candidates(
    config: &ConfigurationDescriptor<'_>,
    vid: u16,
    requested: Option<u8>,
) -> Vec<Selected> {
    let mut candidates = config
        .interface_alt_settings()
        .filter(|descriptor| requested.is_none_or(|number| descriptor.interface_number() == number))
        .filter(|descriptor| descriptor.protocol() != 4)
        .filter(|descriptor| {
            requested.is_some()
                || (descriptor.class() == 7
                    && descriptor.subclass() == 1
                    && matches!(descriptor.protocol(), 1..=3))
                || (descriptor.class() == 0xff && crate::backend::CATALOG_VENDORS.contains(&vid))
        })
        .filter_map(select_alt)
        .collect::<Vec<_>>();
    candidates.sort_by_key(|selected| {
        (
            !matches!(selected.protocol, 2 | 3),
            selected.input.is_none(),
            selected.alt,
        )
    });
    candidates
}

fn select_alt(descriptor: InterfaceDescriptor<'_>) -> Option<Selected> {
    let mut out = None;
    let mut input = None;
    for endpoint in descriptor.endpoints() {
        if endpoint.transfer_type() != TransferType::Bulk {
            continue;
        }
        if endpoint.address() & 0x80 == 0 {
            out = out.or(Some(endpoint.address()));
        } else {
            input = input.or(Some(endpoint.address()));
        }
    }
    out.map(|out| Selected {
        number: descriptor.interface_number(),
        alt: descriptor.alternate_setting(),
        protocol: descriptor.protocol(),
        out,
        input,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub async fn read_device_id(info: &DeviceInfo) -> Result<Option<String>, TransportError> {
    let Some(interface) = info.interfaces().find(|interface| {
        interface.class() == 7 && interface.subclass() == 1 && matches!(interface.protocol(), 2 | 3)
    }) else {
        return Ok(None);
    };
    let device = info.open().await.map_err(map_nusb_error)?;
    ensure_configured(&device).await?;
    let active = device
        .active_configuration()
        .map_err(|error| TransportError::Io(error.into()))?;
    let config_index = device
        .configurations()
        .position(|config| config.configuration_value() == active.configuration_value())
        .ok_or_else(|| TransportError::Pipe("active USB configuration is missing".into()))?;
    let data = request_device_id_transfer(
        &DeviceControl(&device),
        config_index as u16,
        interface.interface_number(),
    )
    .await?;
    Ok(crate::ieee1284::parse_ieee1284(&data))
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
struct DeviceControl<'a>(&'a Device);

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[async_trait]
trait DeviceIdControl: Send + Sync {
    #[cfg(not(windows))]
    async fn unclaimed(
        &self,
        request: ControlIn,
        timeout: Duration,
    ) -> Result<Vec<u8>, TransportError>;
    #[cfg(windows)]
    async fn claimed(
        &self,
        interface: u8,
        request: ControlIn,
        timeout: Duration,
    ) -> Result<Vec<u8>, TransportError>;
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[async_trait]
impl DeviceIdControl for DeviceControl<'_> {
    #[cfg(not(windows))]
    async fn unclaimed(
        &self,
        request: ControlIn,
        timeout: Duration,
    ) -> Result<Vec<u8>, TransportError> {
        self.0
            .control_in(request, timeout)
            .await
            .map_err(map_transfer_error)
    }

    #[cfg(windows)]
    async fn claimed(
        &self,
        interface: u8,
        request: ControlIn,
        timeout: Duration,
    ) -> Result<Vec<u8>, TransportError> {
        let claimed = self
            .0
            .claim_interface(interface)
            .await
            .map_err(map_nusb_error)?;
        claimed
            .control_in(request, timeout)
            .await
            .map_err(map_transfer_error)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn request_device_id_transfer<C: DeviceIdControl>(
    control: &C,
    config_index: u16,
    interface: u8,
) -> Result<Vec<u8>, TransportError> {
    let request = || ControlIn {
        control_type: ControlType::Class,
        recipient: Recipient::Interface,
        request: crate::backend::GET_DEVICE_ID,
        value: config_index,
        index: u16::from(interface) << 8,
        length: 4096,
    };
    #[cfg(not(windows))]
    {
        control.unclaimed(request(), Duration::from_secs(2)).await
    }
    #[cfg(windows)]
    {
        control
            .claimed(interface, request(), Duration::from_secs(2))
            .await
    }
}

pub fn map_nusb_error(error: nusb::Error) -> TransportError {
    match error.kind() {
        ErrorKind::Disconnected | ErrorKind::NotFound => TransportError::Gone,
        ErrorKind::Busy => TransportError::Busy("USB device or interface is claimed".into()),
        ErrorKind::PermissionDenied => TransportError::Permission(PermissionKind::Usb),
        ErrorKind::Unsupported => TransportError::Unsupported,
        ErrorKind::Other => TransportError::Io(error.into()),
        _ => TransportError::Io(error.into()),
    }
}

fn map_transfer_error(error: TransferError) -> TransportError {
    match error {
        TransferError::Cancelled => TransportError::Timeout,
        TransferError::Disconnected => TransportError::Gone,
        TransferError::Stall => TransportError::Pipe("USB endpoint stalled".into()),
        TransferError::Fault => TransportError::Pipe("USB hardware or protocol fault".into()),
        TransferError::InvalidArgument => TransportError::Pipe("invalid USB transfer".into()),
        TransferError::Unknown(code) => map_os_error(code),
    }
}

impl From<TransferError> for WriteError {
    fn from(value: TransferError) -> Self {
        if value == TransferError::Stall {
            Self::Stall
        } else {
            Self::Other(map_transfer_error(value))
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn map_os_error(code: u32) -> TransportError {
    match code as i32 {
        13 => TransportError::Permission(PermissionKind::Usb),
        16 => TransportError::Busy("USB device is busy".into()),
        19 => TransportError::Gone,
        32 => TransportError::Pipe("USB pipe error".into()),
        _ => TransportError::Io(std::io::Error::from_raw_os_error(code as i32)),
    }
}

#[cfg(windows)]
fn map_os_error(code: u32) -> TransportError {
    match code {
        5 => TransportError::Permission(PermissionKind::Usb),
        32 | 170 => TransportError::Busy("USB device is busy".into()),
        109 | 231 => TransportError::Pipe("USB pipe error".into()),
        1167 | 1168 => TransportError::Gone,
        _ => TransportError::Io(std::io::Error::from_raw_os_error(code as i32)),
    }
}

#[cfg(target_os = "macos")]
fn map_os_error(code: u32) -> TransportError {
    let _ = code;
    TransportError::Pipe("USB transfer failed".into())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use crate::backend::GET_DEVICE_ID;

    fn config_with_bulk_interface(class: u8, subclass: u8, protocol: u8) -> Vec<u8> {
        let mut bytes = vec![9, 2, 32, 0, 1, 1, 0, 0x80, 50];
        bytes.extend_from_slice(&[9, 4, 3, 0, 2, class, subclass, protocol, 0]);
        bytes.extend_from_slice(&[7, 5, 0x01, 2, 64, 0, 0]);
        bytes.extend_from_slice(&[7, 5, 0x82, 2, 64, 0, 0]);
        bytes
    }

    #[test]
    fn automatic_selection_accepts_only_supported_classes() {
        let printer_bytes = config_with_bulk_interface(7, 1, 2);
        let printer = ConfigurationDescriptor::new(&printer_bytes).unwrap();
        let selected = select_candidates(&printer, 0x1234, None);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].number, 3);
        assert_eq!(selected[0].out, 1);
        assert_eq!(selected[0].input, Some(0x82));

        let vendor_bytes = config_with_bulk_interface(0xff, 0, 0);
        let vendor = ConfigurationDescriptor::new(&vendor_bytes).unwrap();
        assert_eq!(select_candidates(&vendor, 0x04f9, None).len(), 1);
        assert!(select_candidates(&vendor, 0x1234, None).is_empty());

        let other_bytes = config_with_bulk_interface(8, 6, 0);
        let other = ConfigurationDescriptor::new(&other_bytes).unwrap();
        assert!(select_candidates(&other, 0x04f9, None).is_empty());
        let ipp_bytes = config_with_bulk_interface(7, 1, 4);
        let ipp = ConfigurationDescriptor::new(&ipp_bytes).unwrap();
        assert!(select_candidates(&ipp, 0x04f9, None).is_empty());
    }

    #[test]
    fn composite_selection_skips_preferred_interface_without_bulk_out() {
        let mut bytes = vec![9, 2, 41, 0, 2, 1, 0, 0x80, 50];
        bytes.extend_from_slice(&[9, 4, 0, 0, 1, 7, 1, 2, 0]);
        bytes.extend_from_slice(&[7, 5, 0x81, 2, 64, 0, 0]);
        bytes.extend_from_slice(&[9, 4, 1, 0, 1, 7, 1, 1, 0]);
        bytes.extend_from_slice(&[7, 5, 0x02, 2, 64, 0, 0]);
        let config = ConfigurationDescriptor::new(&bytes).unwrap();
        let selected = select_candidates(&config, 0x1234, None);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].number, 1);
        assert_eq!(selected[0].out, 2);
        assert_eq!(selected[0].input, None);
    }

    #[test]
    fn explicit_interface_tuning_overrides_class_filter() {
        let bytes = config_with_bulk_interface(0xff, 0, 0);
        let config = ConfigurationDescriptor::new(&bytes).unwrap();
        assert!(select_candidates(&config, 0x1234, Some(2)).is_empty());
        let selected = select_candidates(&config, 0x1234, Some(3));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].number, 3);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[derive(Default)]
    struct IdCalls {
        unclaimed: usize,
        claimed: usize,
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    struct AttachedDriverMock {
        calls: std::sync::Mutex<IdCalls>,
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[async_trait]
    impl DeviceIdControl for AttachedDriverMock {
        #[cfg(not(windows))]
        async fn unclaimed(
            &self,
            request: ControlIn,
            _timeout: Duration,
        ) -> Result<Vec<u8>, TransportError> {
            self.calls.lock().unwrap().unclaimed += 1;
            assert_eq!(request.request, GET_DEVICE_ID);
            assert_eq!(request.value, 0);
            assert_eq!(request.index, 2 << 8);
            let id = b"MFG:Zebra;MDL:ZD421;";
            let mut response = vec![0, (id.len() + 2) as u8];
            response.extend_from_slice(id);
            Ok(response)
        }

        #[cfg(windows)]
        async fn claimed(
            &self,
            _interface: u8,
            _request: ControlIn,
            _timeout: Duration,
        ) -> Result<Vec<u8>, TransportError> {
            self.calls.lock().unwrap().claimed += 1;
            Err(TransportError::Busy("usblp attached".into()))
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn attached_driver_does_not_block_device_id_read() {
        let mock = AttachedDriverMock {
            calls: std::sync::Mutex::new(IdCalls::default()),
        };
        let response = request_device_id_transfer(&mock, 0, 2).await;
        #[cfg(not(windows))]
        {
            let response = response.unwrap();
            assert_eq!(
                crate::ieee1284::parse_ieee1284(&response).as_deref(),
                Some("MFG:Zebra;MDL:ZD421;")
            );
            let calls = mock.calls.lock().unwrap();
            assert_eq!(calls.unclaimed, 1);
            assert_eq!(calls.claimed, 0);
        }
        #[cfg(windows)]
        {
            assert!(matches!(response, Err(TransportError::Busy(_))));
            let calls = mock.calls.lock().unwrap();
            assert_eq!(calls.unclaimed, 0);
            assert_eq!(calls.claimed, 1);
        }
    }
}
