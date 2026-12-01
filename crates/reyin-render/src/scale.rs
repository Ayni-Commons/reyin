//! Deterministic greyscale scaling for image elements.
//!
//! Downscaling averages the source rectangle a destination pixel covers (box
//! filtering); upscaling uses bilinear interpolation. All arithmetic is exact
//! integer/f64 — no platform-specific fast paths — so golden files are stable.
//! (A lesson from the formats fitter: keep the scaling math small enough to
//! audit.)

use crate::error::RenderError;

/// 8-bit greyscale image.
#[derive(Clone, Debug)]
pub(crate) struct Gray {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// `width * height` bytes, row-major.
    pub(crate) data: Vec<u8>,
}

impl Gray {
    pub(crate) fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self, RenderError> {
        let need = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| RenderError::TooLarge(format!("grey {width}x{height} overflows")))?;
        if data.len() != need {
            return Err(RenderError::Image(format!(
                "grey buffer has {} bytes, expected {need}",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    fn at(&self, x: u32, y: u32) -> u8 {
        self.data[(y as usize) * (self.width as usize) + (x as usize)]
    }
}

/// Scale `src` to `dst_w × dst_h`.
///
/// * `dst_w <= src.width && dst_h <= src.height`: box average over the covered source
///   rectangle (per axis independently, so non-uniform scaling still averages
///   correctly).
/// * otherwise: bilinear with clamped sample points.
pub(crate) fn scale_gray(src: &Gray, dst_w: u32, dst_h: u32) -> Gray {
    if dst_w == 0 || dst_h == 0 {
        return Gray {
            width: dst_w,
            height: dst_h,
            data: vec![],
        };
    }
    if src.width == 0 || src.height == 0 {
        return Gray {
            width: dst_w,
            height: dst_h,
            data: vec![255; dst_w as usize * dst_h as usize],
        };
    }
    let mut out = vec![0u8; dst_w as usize * dst_h as usize];
    let down_w = dst_w <= src.width;
    let down_h = dst_h <= src.height;
    for dy in 0..dst_h {
        for dx in 0..dst_w {
            let v = if down_w && down_h {
                box_sample(src, dx, dy, dst_w, dst_h)
            } else {
                bilinear(src, dx, dy, dst_w, dst_h)
            };
            out[(dy as usize) * (dst_w as usize) + (dx as usize)] = v;
        }
    }
    Gray {
        width: dst_w,
        height: dst_h,
        data: out,
    }
}

/// Average of the source pixels whose centres fall in destination pixel (`dx`,`dy`)'s
/// footprint. When the ratio is integral this covers exactly `ratio` pixels per axis.
fn box_sample(src: &Gray, dx: u32, dy: u32, dst_w: u32, dst_h: u32) -> u8 {
    let fx0 = f64::from(dx) * f64::from(src.width) / f64::from(dst_w);
    let fx1 = f64::from(dx + 1) * f64::from(src.width) / f64::from(dst_w);
    let fy0 = f64::from(dy) * f64::from(src.height) / f64::from(dst_h);
    let fy1 = f64::from(dy + 1) * f64::from(src.height) / f64::from(dst_h);
    let x0 = (fx0.floor() as u32).min(src.width - 1);
    let x1 = ((fx1.ceil() as u32).min(src.width)).max(x0 + 1);
    let y0 = (fy0.floor() as u32).min(src.height - 1);
    let y1 = ((fy1.ceil() as u32).min(src.height)).max(y0 + 1);
    let mut sum = 0u64;
    let mut n = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            sum += u64::from(src.at(x, y));
            n += 1;
        }
    }
    (sum / n.max(1)) as u8
}

/// Bilinear sample of `src` at the destination pixel centre, clamped to the source.
fn bilinear(src: &Gray, dx: u32, dy: u32, dst_w: u32, dst_h: u32) -> u8 {
    // Clamp the sample point into the image first so edge pixels replicate
    // instead of blending toward the interior.
    let sx = ((f64::from(dx) + 0.5) * f64::from(src.width) / f64::from(dst_w) - 0.5)
        .clamp(0.0, f64::from(src.width.saturating_sub(1)));
    let sy = ((f64::from(dy) + 0.5) * f64::from(src.height) / f64::from(dst_h) - 0.5)
        .clamp(0.0, f64::from(src.height.saturating_sub(1)));
    let x0 = sx.floor() as u32;
    let y0 = sy.floor() as u32;
    let x1 = (x0 + 1).min(src.width - 1);
    let y1 = (y0 + 1).min(src.height - 1);
    let tx = sx - sx.floor();
    let ty = sy - sy.floor();
    let p00 = f64::from(src.at(x0, y0));
    let p10 = f64::from(src.at(x1, y0));
    let p01 = f64::from(src.at(x0, y1));
    let p11 = f64::from(src.at(x1, y1));
    let top = p00 + (p10 - p00) * tx;
    let bottom = p01 + (p11 - p01) * tx;
    (top + (bottom - top) * ty).round() as u8
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn gray(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Gray {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.push(f(x, y));
            }
        }
        Gray {
            width: w,
            height: h,
            data,
        }
    }

    #[test]
    fn downscale_by_integer_factor_averages() {
        // 4x4 with the left half black and the right half white: 2x2 averages are
        // 0 and 255; a checkerboard averages to 127.
        let src = gray(4, 4, |x, _| if x < 2 { 0 } else { 255 });
        let out = scale_gray(&src, 2, 2);
        assert_eq!(out.data, vec![0, 255, 0, 255]);
        let check = gray(4, 4, |x, y| if (x + y) % 2 == 0 { 0 } else { 255 });
        let out = scale_gray(&check, 2, 2);
        assert_eq!(out.data, vec![127, 127, 127, 127]);
    }

    #[test]
    fn upscale_repeats_neighbouring_edges() {
        // 2x1 black/white → 4x1 samples black, a mix, a mix, white.
        let src = gray(2, 1, |x, _| if x == 0 { 0 } else { 255 });
        let out = scale_gray(&src, 4, 1);
        assert_eq!(out.data[0], 0);
        assert_eq!(out.data[3], 255);
        assert!(out.data[1] > 0 && out.data[1] < 255);
    }

    #[test]
    fn same_size_is_a_copy() {
        let src = gray(3, 2, |x, y| (x * 40 + y * 7) as u8);
        let out = scale_gray(&src, 3, 2);
        assert_eq!(out.data, src.data);
    }

    #[test]
    fn nonuniform_downscale_averages_per_axis() {
        // 4x2 → 2x1: each dst pixel averages a 2x2 block.
        // dx=0: (0+1+1+2)/4 = 1; dx=1: (2+3+3+4)/4 = 3.
        let src = gray(4, 2, |x, y| (x + y) as u8);
        let out = scale_gray(&src, 2, 1);
        assert_eq!(out.data, vec![1, 3]);
    }
}
