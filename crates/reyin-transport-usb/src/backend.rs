use std::time::Duration;

use async_trait::async_trait;
use reyin_model::transport::TransportError;

#[derive(Debug)]
pub(crate) enum WriteError {
    Stall,
    Other(TransportError),
}

impl From<TransportError> for WriteError {
    fn from(value: TransportError) -> Self {
        Self::Other(value)
    }
}

#[async_trait]
pub(crate) trait Backend: Send {
    fn submit_write(&mut self, data: Vec<u8>) -> Result<(), TransportError>;
    async fn next_write(&mut self, timeout: Duration) -> Result<usize, WriteError>;
    async fn cancel_writes(&mut self);
    async fn cancel_reads(&mut self);
    async fn clear_out_halt(&mut self) -> Result<(), TransportError>;
    async fn clear_in_halt(&mut self) -> Result<(), TransportError>;
    fn max_in_packet_size(&self) -> Option<usize>;
    fn interface_number(&self) -> u8;
    async fn read(&mut self, len: usize, timeout: Duration) -> Result<Vec<u8>, TransportError>;
    async fn control_in(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        len: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>, TransportError>;
    async fn control_out(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        timeout: Duration,
    ) -> Result<(), TransportError>;
    async fn close(&mut self) -> Result<(), TransportError>;
}

pub(crate) const CATALOG_VENDORS: &[u16] = &[
    0x04f9, // Brother
    0x0922, // DYMO
    0x0a5f, // Zebra
];

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
pub(crate) const GET_DEVICE_ID: u8 = 0;
pub(crate) const GET_PORT_STATUS: u8 = 1;
pub(crate) const SOFT_RESET: u8 = 2;

pub(crate) fn decode_port_status(byte: u8) -> reyin_model::transport::PortStatus {
    reyin_model::transport::PortStatus {
        paper_empty: byte & (1 << 5) != 0,
        selected: byte & (1 << 4) != 0,
        error: byte & (1 << 3) == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_status_bits_follow_printer_class() {
        assert_eq!(
            decode_port_status(0b0011_1000),
            reyin_model::transport::PortStatus {
                paper_empty: true,
                selected: true,
                error: false,
            }
        );
        assert!(decode_port_status(0).error);
        assert!(!decode_port_status(0b0000_1000).error);
    }
}
