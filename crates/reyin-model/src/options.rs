//! Print options: partial layers that merge, and the complete set drivers receive.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::capabilities::{Capabilities, Features};
use crate::geometry::Rotation;
use crate::media::MediaSize;
use crate::units::{Dpi, Um};

/// What happens to a label after it is printed.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LabelMode {
    /// Stop so the label can be torn off at the tear bar.
    TearOff,
    /// Peel the label off its liner.
    PeelOff,
    /// Cut after each label (or every `cut_every`).
    Cutter,
    /// Cut when the next label starts.
    CutterDelayed,
    /// Rewind the printed labels.
    Rewind,
    /// Print-and-apply applicator.
    Applicator,
    /// Kiosk presenter.
    Kiosk,
}

/// How the printer finds the start of each label.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaTracking {
    /// Gaps between die-cut labels.
    Gap,
    /// Black marks on the back.
    Mark,
    /// Continuous media, no tracking.
    Continuous,
}

/// Direct thermal or thermal transfer (ribbon).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrintMethod {
    /// Heat-sensitive media, no ribbon.
    DirectThermal,
    /// Ribbon.
    ThermalTransfer,
}

/// Which roll to print on.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Roll {
    /// The main (or only) roll.
    Main,
    /// A numbered roll on multi-roll printers.
    Index(u8),
    /// Let the printer choose.
    Auto,
}

/// How grey images become 1-bit.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Dither {
    /// Grey below `level` becomes black.
    Threshold {
        /// Cut-off, 0..=255.
        level: u8,
    },
    /// 8×8 Bayer matrix.
    Ordered,
    /// Floyd–Steinberg error diffusion.
    FloydSteinberg,
    /// Atkinson error diffusion.
    Atkinson,
}

/// How documents are fitted to the label.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scaling {
    /// Print at the document's own size.
    None,
    /// Scale to fit inside the label, keeping proportions.
    Fit,
    /// Scale to fill the label, cropping.
    Fill,
    /// Fit if larger than the label, otherwise none.
    Auto,
}

/// Partial options: every field optional. Layers merge in this order:
/// printer defaults < media profile < template < job.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintOptions {
    /// Label mode.
    pub label_mode: Option<LabelMode>,
    /// Tear-off position adjustment.
    pub tear_offset: Option<Um>,
    /// Media tracking.
    pub media_tracking: Option<MediaTracking>,
    /// Vertical offset of the image on the label.
    pub media_top_offset: Option<Um>,
    /// Horizontal offset of the image on the label.
    pub media_left_offset: Option<Um>,
    /// Darkness, 0..=100 percent of the printer's range.
    pub darkness_pct: Option<u8>,
    /// Resolution.
    pub resolution: Option<Dpi>,
    /// Roll.
    pub roll: Option<Roll>,
    /// Speed in tenths of an inch per second (20 = 2.0 ips).
    pub speed_ips_x10: Option<u16>,
    /// Media size.
    pub media_size: Option<MediaSize>,
    /// Print method.
    pub print_method: Option<PrintMethod>,
    /// Number of copies.
    pub copies: Option<u32>,
    /// Cut after every n labels (cutter only).
    pub cut_every: Option<u32>,
    /// Dithering for images and documents.
    pub dither: Option<Dither>,
    /// Document scaling.
    pub scaling: Option<Scaling>,
    /// Page orientation.
    pub orientation: Option<Rotation>,
}

/// Complete options: what drivers receive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedOptions {
    /// Label mode.
    pub label_mode: LabelMode,
    /// Tear-off position adjustment.
    pub tear_offset: Um,
    /// Media tracking.
    pub media_tracking: MediaTracking,
    /// Vertical image offset.
    pub media_top_offset: Um,
    /// Horizontal image offset.
    pub media_left_offset: Um,
    /// Darkness, 0..=100.
    pub darkness_pct: u8,
    /// Resolution.
    pub resolution: Dpi,
    /// Roll.
    pub roll: Roll,
    /// Speed in tenths of an inch per second.
    pub speed_ips_x10: u16,
    /// Media size.
    pub media_size: MediaSize,
    /// Print method.
    pub print_method: PrintMethod,
    /// Number of copies (≥ 1).
    pub copies: u32,
    /// Cut after every n labels; `None` cuts according to the label mode only.
    pub cut_every: Option<u32>,
    /// Dithering.
    pub dither: Dither,
    /// Document scaling.
    pub scaling: Scaling,
    /// Page orientation.
    pub orientation: Rotation,
}

/// One problem found by [`PrintOptions::resolve`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionViolation {
    /// The option's field name in camelCase, as in files and on the wire.
    pub field: Cow<'static, str>,
    /// The offending value, for messages.
    pub value: String,
    /// Human-readable allowed range or set, for example `0..=100`.
    pub allowed: String,
    /// A value that would be accepted, if one is obvious.
    pub suggestion: Option<String>,
}

/// Default dithering when nothing else is set.
pub const DEFAULT_DITHER: Dither = Dither::Ordered;

macro_rules! over_fields {
    ($upper:ident, $lower:ident; $($f:ident),*) => {
        PrintOptions { $($f: $upper.$f.or($lower.$f)),* }
    };
}

impl PrintOptions {
    /// Merge two layers: `self` wins over `lower`, field by field.
    pub fn over(self, lower: &PrintOptions) -> PrintOptions {
        let lower = lower.clone();
        over_fields!(self, lower; label_mode, tear_offset, media_tracking, media_top_offset,
            media_left_offset, darkness_pct, resolution, roll, speed_ips_x10, media_size,
            print_method, copies, cut_every, dither, scaling, orientation)
    }

    /// Fill every remaining gap from `caps` and produce a complete set, or every
    /// violation found (never just the first).
    pub fn resolve(&self, caps: &Capabilities) -> Result<ResolvedOptions, Vec<OptionViolation>> {
        let mut v = Vec::new();
        let mut bad =
            |field: &'static str, value: String, allowed: String, suggestion: Option<String>| {
                v.push(OptionViolation {
                    field: Cow::Borrowed(field),
                    value,
                    allowed,
                    suggestion,
                });
            };
        let list = |items: Vec<String>| items.join(", ");

        let label_mode = pick(self.label_mode, &caps.label_modes, LabelMode::TearOff);
        if !caps.label_modes.is_empty() && !caps.label_modes.contains(&label_mode) {
            bad(
                "labelMode",
                format!("{label_mode:?}"),
                list(caps.label_modes.iter().map(|m| format!("{m:?}")).collect()),
                caps.label_modes.first().map(|m| format!("{m:?}")),
            );
        }
        // Media without a length is continuous stock: default to continuous tracking.
        let continuous_media = self.media_size.is_some_and(|m| m.length.is_none());
        let media_tracking = if continuous_media && self.media_tracking.is_none() {
            MediaTracking::Continuous
        } else {
            pick(
                self.media_tracking,
                &caps.media_tracking,
                MediaTracking::Gap,
            )
        };
        if media_tracking == MediaTracking::Continuous
            && !caps.features.contains(Features::CONTINUOUS)
        {
            bad(
                "mediaTracking",
                format!("{media_tracking:?}"),
                "gap or mark tracking; this printer has no continuous media".into(),
                caps.media_tracking
                    .iter()
                    .find(|m| **m != MediaTracking::Continuous)
                    .map(|m| format!("{m:?}")),
            );
        } else if continuous_media && media_tracking != MediaTracking::Continuous {
            bad(
                "mediaTracking",
                format!("{media_tracking:?}"),
                "Continuous, because the media has no length".into(),
                Some("Continuous".into()),
            );
        } else if !caps.media_tracking.is_empty() && !caps.media_tracking.contains(&media_tracking)
        {
            bad(
                "mediaTracking",
                format!("{media_tracking:?}"),
                list(
                    caps.media_tracking
                        .iter()
                        .map(|m| format!("{m:?}"))
                        .collect(),
                ),
                caps.media_tracking.first().map(|m| format!("{m:?}")),
            );
        }
        let print_method = pick(
            self.print_method,
            &caps.print_methods,
            PrintMethod::DirectThermal,
        );
        if !caps.print_methods.is_empty() && !caps.print_methods.contains(&print_method) {
            bad(
                "printMethod",
                format!("{print_method:?}"),
                list(
                    caps.print_methods
                        .iter()
                        .map(|m| format!("{m:?}"))
                        .collect(),
                ),
                caps.print_methods.first().map(|m| format!("{m:?}")),
            );
        }

        let darkness_default = caps.darkness_pct.default.clamp(0, 100) as u8;
        let darkness_pct = self.darkness_pct.unwrap_or(darkness_default);
        let d_min = caps.darkness_pct.min.max(0);
        let d_max = caps.darkness_pct.max.min(100);
        if !(d_min..=d_max).contains(&i32::from(darkness_pct)) {
            bad(
                "darknessPct",
                darkness_pct.to_string(),
                format!("{d_min}..={d_max}"),
                Some(
                    i32::from(darkness_pct)
                        .clamp(d_min, d_max.max(d_min))
                        .to_string(),
                ),
            );
        }

        let speed_default = caps.speed_ips_x10.default.clamp(0, i32::from(u16::MAX)) as u16;
        let speed_ips_x10 = self.speed_ips_x10.unwrap_or(speed_default);
        if !caps.speed_ips_x10.contains(i32::from(speed_ips_x10)) {
            bad(
                "speedIpsX10",
                speed_ips_x10.to_string(),
                format!("{}..={}", caps.speed_ips_x10.min, caps.speed_ips_x10.max),
                Some(
                    i32::from(speed_ips_x10)
                        .clamp(
                            caps.speed_ips_x10.min,
                            caps.speed_ips_x10.max.max(caps.speed_ips_x10.min),
                        )
                        .to_string(),
                ),
            );
        }

        let tear_offset = self
            .tear_offset
            .unwrap_or(Um(caps.tear_offset.map_or(0, |r| r.default)));
        check_offset(&mut bad, "tearOffset", tear_offset, caps.tear_offset);
        let media_top_offset = self.media_top_offset.unwrap_or_default();
        check_offset(
            &mut bad,
            "mediaTopOffset",
            media_top_offset,
            caps.media_offset,
        );
        let media_left_offset = self.media_left_offset.unwrap_or_default();
        check_offset(
            &mut bad,
            "mediaLeftOffset",
            media_left_offset,
            caps.media_offset,
        );

        let resolution = self
            .resolution
            .or_else(|| caps.resolutions.first().copied())
            .unwrap_or(Dpi::square(203));
        if !caps.resolutions.is_empty() && !caps.resolutions.contains(&resolution) {
            bad(
                "resolution",
                format!("{}x{}", resolution.x, resolution.y),
                list(
                    caps.resolutions
                        .iter()
                        .map(|d| format!("{}x{}", d.x, d.y))
                        .collect(),
                ),
                caps.resolutions.first().map(|d| format!("{}x{}", d.x, d.y)),
            );
        }

        let roll = self
            .roll
            .or_else(|| caps.rolls.first().copied())
            .unwrap_or(Roll::Main);
        let roll_ok = match roll {
            Roll::Main => caps.rolls.is_empty() || caps.rolls.contains(&Roll::Main),
            Roll::Auto => {
                caps.rolls.is_empty()
                    || caps.rolls.contains(&Roll::Auto)
                    || caps.features.contains(Features::MULTI_ROLL)
            }
            Roll::Index(_) => caps.rolls.contains(&roll),
        };
        if !roll_ok {
            bad(
                "roll",
                format!("{roll:?}"),
                if caps.rolls.is_empty() {
                    "Main".into()
                } else {
                    list(caps.rolls.iter().map(|r| format!("{r:?}")).collect())
                },
                Some(format!(
                    "{:?}",
                    caps.rolls.first().copied().unwrap_or(Roll::Main)
                )),
            );
        }

        let media_size = match self.media_size {
            Some(m) => {
                if m.width.0 <= 0 {
                    bad(
                        "mediaSize",
                        format!("width {} um", m.width.0),
                        "1 or more um".into(),
                        None,
                    );
                }
                const MAX_MEDIA_DOTS: u128 = 100_000_000;
                let stock_length = m.length.unwrap_or(caps.max_length);
                if m.width.0 > 0 && stock_length.0 > 0 {
                    let area = u128::from(m.width.to_dots(resolution.x).0)
                        * u128::from(stock_length.to_dots(resolution.y).0);
                    if area > MAX_MEDIA_DOTS {
                        bad(
                            "mediaSize",
                            format!("stock area {area} dots"),
                            format!("at most {MAX_MEDIA_DOTS} dots"),
                            None,
                        );
                    }
                }
                if let Some(len) = m.length {
                    if len < caps.min_length || len > caps.max_length {
                        bad(
                            "mediaSize",
                            format!("length {} um", len.0),
                            format!("{}..={} um", caps.min_length.0, caps.max_length.0),
                            None,
                        );
                    }
                } else if !caps.features.contains(Features::CONTINUOUS) {
                    bad(
                        "mediaSize",
                        "continuous (no length)".into(),
                        "a fixed length; this printer has no continuous media".into(),
                        None,
                    );
                }
                m
            }
            None => {
                bad(
                    "mediaSize",
                    "missing".into(),
                    "a media size (from the media profile or the job)".into(),
                    None,
                );
                MediaSize {
                    width: Um(0),
                    length: None,
                }
            }
        };

        let copies = self.copies.unwrap_or(1);
        if copies == 0 {
            bad("copies", "0".into(), "1 or more".into(), Some("1".into()));
        }
        if let Some(n) = self.cut_every {
            if n == 0 {
                bad("cutEvery", "0".into(), "1 or more".into(), Some("1".into()));
            }
            if !caps.features.contains(Features::CUTTER) {
                bad(
                    "cutEvery",
                    n.to_string(),
                    "only on printers with a cutter".into(),
                    None,
                );
            }
        }
        if matches!(label_mode, LabelMode::Cutter | LabelMode::CutterDelayed)
            && !caps.features.contains(Features::CUTTER)
        {
            bad(
                "labelMode",
                format!("{label_mode:?}"),
                "cutter modes need a cutter".into(),
                Some("TearOff".into()),
            );
        }

        if !v.is_empty() {
            return Err(v);
        }
        Ok(ResolvedOptions {
            label_mode,
            tear_offset,
            media_tracking,
            media_top_offset,
            media_left_offset,
            darkness_pct,
            resolution,
            roll,
            speed_ips_x10,
            media_size,
            print_method,
            copies,
            cut_every: self.cut_every,
            dither: self.dither.unwrap_or(DEFAULT_DITHER),
            scaling: self.scaling.unwrap_or(Scaling::Auto),
            orientation: self.orientation.unwrap_or_default(),
        })
    }
}

fn pick<T: Copy>(set: Option<T>, allowed: &[T], fallback: T) -> T {
    set.or_else(|| allowed.first().copied()).unwrap_or(fallback)
}

fn check_offset(
    bad: &mut impl FnMut(&'static str, String, String, Option<String>),
    field: &'static str,
    value: Um,
    range: Option<crate::capabilities::IntRange>,
) {
    match range {
        Some(r) if !r.contains(value.0) => bad(
            field,
            format!("{} um", value.0),
            format!("{}..={} um", r.min, r.max),
            Some(value.0.clamp(r.min, r.max.max(r.min)).to_string()),
        ),
        None if value.0 != 0 => bad(
            field,
            format!("{} um", value.0),
            "0 (not adjustable on this printer)".into(),
            Some("0".into()),
        ),
        _ => {}
    }
}
