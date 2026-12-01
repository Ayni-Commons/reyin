//! Packed 1-bit raster payloads (`reyin-raster.v1`).
//!
//! The connector carries raster jobs as a compact, self-describing payload:
//! a magic and version byte, a length-prefixed CBOR header (width, height, dpi
//! and row bytes) and a zstd stream of packed 1-bit rows, most-significant bit
//! first. The header and the decompressed size are validated before allocating,
//! so a hostile payload cannot force a large allocation.
//!
//! The PNG stand-in used by the connector before this crate existed remains
//! accepted by the connector; this crate converts a payload to PNG for the
//! existing print pipeline (`to_png`).
#![forbid(unsafe_code)]
#![warn(missing_docs)]

use serde::{Deserialize, Serialize};

/// Wire format version.
pub const VERSION: u8 = 1;
/// Maximum width or height in pixels.
pub const MAX_DIMENSION: u32 = 32_768;
/// Maximum total pixels.
pub const MAX_PIXELS: u64 = 64_000_000;
/// Maximum encoded payload size.
pub const MAX_ENCODED_BYTES: usize = 64 * 1024 * 1024;
/// Maximum header size in bytes.
const MAX_HEADER_BYTES: usize = 64;
/// Maximum dpi (the print pipeline's plausibility cap).
pub const MAX_DPI: u32 = 4_800;
/// Payload magic.
const MAGIC: [u8; 4] = *b"RYRA";

/// A packed 1-bit raster.
///
/// `data` holds `height` rows of `(width + 7) / 8` bytes, most-significant bit
/// first; a set bit is a black dot (1 = black), matching the PWG raster
/// convention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raster {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Render resolution in dots per inch.
    pub dpi: u32,
    /// Packed 1-bit rows.
    pub data: Vec<u8>,
}

impl Raster {
    /// Validate and construct a raster from packed rows.
    pub fn new(width: u32, height: u32, dpi: u32, data: Vec<u8>) -> Result<Self, RasterError> {
        let raster = Self {
            width,
            height,
            dpi,
            data,
        };
        raster.validate()?;
        Ok(raster)
    }

    /// Bytes per row.
    pub fn row_bytes(&self) -> usize {
        (self.width as usize).div_ceil(8)
    }

    fn validate(&self) -> Result<(), RasterError> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_DIMENSION
            || self.height > MAX_DIMENSION
        {
            return Err(RasterError::Size(format!(
                "{}x{} is outside 1..={MAX_DIMENSION}",
                self.width, self.height
            )));
        }
        let pixels = u64::from(self.width) * u64::from(self.height);
        if pixels > MAX_PIXELS {
            return Err(RasterError::Size(format!(
                "{pixels} pixels exceed {MAX_PIXELS}"
            )));
        }
        if self.dpi == 0 || self.dpi > MAX_DPI {
            return Err(RasterError::Size(format!(
                "dpi {} is outside 1..={MAX_DPI}",
                self.dpi
            )));
        }
        let expected = self
            .row_bytes()
            .checked_mul(self.height as usize)
            .ok_or_else(|| RasterError::Size("row bytes overflow".to_string()))?;
        if self.data.len() != expected {
            return Err(RasterError::Size(format!(
                "data is {} bytes, expected {expected}",
                self.data.len()
            )));
        }
        Ok(())
    }

    /// Encode to the `reyin-raster.v1` wire format.
    pub fn encode(&self) -> Result<Vec<u8>, RasterError> {
        self.validate()?;
        let header = Header {
            width: self.width,
            height: self.height,
            dpi: self.dpi,
            row_bytes: u32::try_from(self.row_bytes())
                .map_err(|_| RasterError::Size("row bytes do not fit u32".to_string()))?,
        };
        let mut header_bytes = Vec::new();
        ciborium::ser::into_writer(&header, &mut header_bytes)
            .map_err(|error| RasterError::Header(error.to_string()))?;
        if header_bytes.len() > MAX_HEADER_BYTES {
            return Err(RasterError::Header("header too large".to_string()));
        }
        let compressed = zstd::bulk::compress(&self.data, 3)
            .map_err(|error| RasterError::Compression(error.to_string()))?;
        let mut out = Vec::with_capacity(MAGIC.len() + 3 + header_bytes.len() + compressed.len());
        out.extend_from_slice(&MAGIC);
        out.push(VERSION);
        out.extend_from_slice(&(header_bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&header_bytes);
        out.extend_from_slice(&compressed);
        Ok(out)
    }

    /// Decode a `reyin-raster.v1` payload.
    pub fn decode(bytes: &[u8]) -> Result<Self, RasterError> {
        if bytes.len() > MAX_ENCODED_BYTES {
            return Err(RasterError::Size(format!(
                "payload is {} bytes, limit {MAX_ENCODED_BYTES}",
                bytes.len()
            )));
        }
        if bytes.len() < MAGIC.len() + 3 {
            return Err(RasterError::Truncated);
        }
        if bytes[..MAGIC.len()] != MAGIC {
            return Err(RasterError::Magic);
        }
        let version = bytes[MAGIC.len()];
        if version != VERSION {
            return Err(RasterError::Version(version));
        }
        let header_len = usize::from(u16::from_be_bytes([bytes[5], bytes[6]]));
        if header_len == 0 || header_len > MAX_HEADER_BYTES {
            return Err(RasterError::Header(format!("header length {header_len}")));
        }
        let body_start = 7 + header_len;
        if bytes.len() < body_start {
            return Err(RasterError::Truncated);
        }
        let mut cursor = std::io::Cursor::new(&bytes[7..body_start]);
        let header: Header = ciborium::de::from_reader(&mut cursor)
            .map_err(|error| RasterError::Header(error.to_string()))?;
        if cursor.position() as usize != header_len {
            return Err(RasterError::Header("trailing header bytes".to_string()));
        }
        let raster = Self {
            width: header.width,
            height: header.height,
            dpi: header.dpi,
            data: Vec::new(),
        };
        if header.row_bytes as usize != raster.row_bytes() {
            return Err(RasterError::Header(format!(
                "row bytes {} do not match width {}",
                header.row_bytes, header.width
            )));
        }
        // Validate the dimensions before allocating the decompression buffer.
        if raster.width == 0
            || raster.height == 0
            || raster.width > MAX_DIMENSION
            || raster.height > MAX_DIMENSION
        {
            return Err(RasterError::Size(format!(
                "{}x{} is outside 1..={MAX_DIMENSION}",
                raster.width, raster.height
            )));
        }
        let pixels = u64::from(raster.width) * u64::from(raster.height);
        if pixels > MAX_PIXELS {
            return Err(RasterError::Size(format!(
                "{pixels} pixels exceed {MAX_PIXELS}"
            )));
        }
        let expected = header
            .row_bytes
            .checked_mul(header.height)
            .map(|bytes| bytes as usize)
            .ok_or_else(|| RasterError::Size("row bytes overflow".to_string()))?;
        let data = zstd::bulk::decompress(&bytes[body_start..], expected)
            .map_err(|error| RasterError::Compression(error.to_string()))?;
        Self::new(header.width, header.height, header.dpi, data)
    }

    /// Convert to a 1-bit greyscale PNG for the existing print pipeline.
    ///
    /// The pipeline treats a low sample as a black dot and a high sample as
    /// white, while a set raster bit is a black dot, so the packed bits are
    /// inverted. Padding bits past the width are cleared and the dpi is written
    /// as the PNG pixel dimensions.
    pub fn to_png(&self) -> Result<Vec<u8>, RasterError> {
        self.validate()?;
        let mut inverted: Vec<u8> = self.data.iter().map(|byte| !byte).collect();
        let row = self.row_bytes();
        let remainder = self.width % 8;
        if remainder != 0 {
            let mask = 0xFFu8 << (8 - remainder);
            for chunk in inverted.chunks_mut(row) {
                if let Some(last) = chunk.last_mut() {
                    *last &= mask;
                }
            }
        }
        let pixels_per_metre = ((f64::from(self.dpi) / 0.0254).round() as u32).max(1);
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::One);
            encoder.set_pixel_dims(Some(png::PixelDimensions {
                xppu: pixels_per_metre,
                yppu: pixels_per_metre,
                unit: png::Unit::Meter,
            }));
            let mut writer = encoder
                .write_header()
                .map_err(|error| RasterError::Png(error.to_string()))?;
            writer
                .write_image_data(&inverted)
                .map_err(|error| RasterError::Png(error.to_string()))?;
        }
        Ok(out)
    }
}

/// CBOR header.
#[derive(Debug, Deserialize, Serialize)]
struct Header {
    width: u32,
    height: u32,
    dpi: u32,
    row_bytes: u32,
}

/// Raster payload errors.
#[derive(Debug, thiserror::Error)]
pub enum RasterError {
    /// The payload does not carry the raster magic.
    #[error("not a reyin-raster payload")]
    Magic,
    /// The payload uses an unsupported version.
    #[error("unsupported reyin-raster version {0}")]
    Version(u8),
    /// The header is malformed.
    #[error("invalid header: {0}")]
    Header(String),
    /// A size limit was violated.
    #[error("invalid size: {0}")]
    Size(String),
    /// The payload is truncated.
    #[error("truncated payload")]
    Truncated,
    /// The zstd stream could not be decoded within the declared size.
    #[error("decompression failed: {0}")]
    Compression(String),
    /// PNG encoding failed.
    #[error("png encoding failed: {0}")]
    Png(String),
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn example() -> Raster {
        // 10x3 pixels: two bytes per row.
        Raster::new(
            10,
            3,
            203,
            vec![0b1010_1010, 0b1100_0000, 0, 0, 0xFF, 0b0100_0000],
        )
        .unwrap()
    }

    #[test]
    fn round_trips_through_the_wire_format() {
        let raster = example();
        let encoded = raster.encode().unwrap();
        assert_eq!(Raster::decode(&encoded).unwrap(), raster);
    }

    #[test]
    fn rejects_a_bad_magic_and_version() {
        let encoded = example().encode().unwrap();
        let mut bad = encoded.clone();
        bad[0] = b'X';
        assert!(matches!(Raster::decode(&bad), Err(RasterError::Magic)));
        let mut version = encoded;
        version[4] = 9;
        assert!(matches!(
            Raster::decode(&version),
            Err(RasterError::Version(9))
        ));
    }

    #[test]
    fn rejects_truncated_payloads() {
        let encoded = example().encode().unwrap();
        for cut in [0, 4, 6, 8, encoded.len() - 1] {
            assert!(Raster::decode(&encoded[..cut]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn rejects_invalid_dimensions_and_data_lengths() {
        assert!(Raster::new(0, 1, 203, vec![]).is_err());
        assert!(Raster::new(MAX_DIMENSION + 1, 1, 203, vec![]).is_err());
        assert!(Raster::new(10, 3, 203, vec![0; 5]).is_err());
        assert!(Raster::new(10_000, 10_000, 203, vec![]).is_err());
    }

    #[test]
    fn a_hostile_header_cannot_force_a_large_allocation() {
        let real = example();
        let encoded = real.encode().unwrap();
        // Rewrite the header with a huge height while keeping the tiny stream.
        let header = Header {
            width: 10,
            height: MAX_DIMENSION,
            dpi: 203,
            row_bytes: 2,
        };
        let mut header_bytes = Vec::new();
        ciborium::ser::into_writer(&header, &mut header_bytes).unwrap();
        let mut payload = Vec::new();
        payload.extend_from_slice(&MAGIC);
        payload.push(VERSION);
        payload.extend_from_slice(&(header_bytes.len() as u16).to_be_bytes());
        payload.extend_from_slice(&header_bytes);
        payload.extend_from_slice(
            &encoded[7 + u16::from_be_bytes([encoded[5], encoded[6]]) as usize..],
        );
        assert!(matches!(
            Raster::decode(&payload),
            Err(RasterError::Size(_))
        ));
    }

    #[test]
    fn rejects_trailing_header_bytes_and_bad_streams() {
        let encoded = example().encode().unwrap();
        let header_len = usize::from(u16::from_be_bytes([encoded[5], encoded[6]]));
        let mut trailing = encoded[..5].to_vec();
        trailing.extend_from_slice(&((header_len + 1) as u16).to_be_bytes());
        trailing.extend_from_slice(&encoded[7..7 + header_len]);
        trailing.push(0);
        trailing.extend_from_slice(&encoded[7 + header_len..]);
        assert!(matches!(
            Raster::decode(&trailing),
            Err(RasterError::Header(_))
        ));

        // A valid header with a garbage zstd stream.
        let mut garbage = encoded[..7 + header_len].to_vec();
        garbage.extend_from_slice(b"not a zstd frame");
        assert!(matches!(
            Raster::decode(&garbage),
            Err(RasterError::Compression(_))
        ));
    }

    #[test]
    fn rejects_an_implausible_dpi() {
        assert!(matches!(
            Raster::new(8, 1, 0, vec![0]),
            Err(RasterError::Size(_))
        ));
        assert!(matches!(
            Raster::new(8, 1, MAX_DPI + 1, vec![0]),
            Err(RasterError::Size(_))
        ));
    }

    #[test]
    fn converts_to_a_decodable_one_bit_png() {
        let raster = example();
        let png = raster.to_png().unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!((info.width, info.height), (raster.width, raster.height));
        assert_eq!(info.color_type, png::ColorType::Grayscale);
        assert_eq!(info.bit_depth, png::BitDepth::One);
        assert_eq!(
            reader.info().pixel_dims.map(|dims| dims.xppu),
            Some(7_992),
            "the dpi is written as the PNG pixel dimensions"
        );
        // The pipeline treats a low sample as black, so the raster bits are
        // inverted and the padding bits past the width are cleared.
        let mut expected: Vec<u8> = raster.data.iter().map(|byte| !byte).collect();
        let row = raster.row_bytes();
        let remainder = raster.width % 8;
        if remainder != 0 {
            let mask = 0xFFu8 << (8 - remainder);
            for chunk in expected.chunks_mut(row) {
                if let Some(last) = chunk.last_mut() {
                    *last &= mask;
                }
            }
        }
        assert_eq!(&buffer[..info.buffer_size()], &expected[..]);
    }

    #[test]
    fn a_black_raster_produces_black_samples() {
        let raster = Raster::new(8, 1, 203, vec![0xFF]).unwrap();
        let png = raster.to_png().unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!(
            &buffer[..info.buffer_size()],
            &[0x00],
            "a set raster bit is a black dot in the pipeline"
        );
    }
}
