use std::collections::BTreeMap;
use std::str::FromStr;

use crate::zpl::{ZplAction, ZplEmulator};

pub(crate) const MAX_DOTS: u32 = 8192;
pub(crate) const MAX_LENGTH_DOTS: u32 = 32_000;
pub(crate) const MAX_PAGE_DOTS: u64 = 100_000_000;
pub(crate) const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;

/// Which printer language the device speaks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Emulator {
    /// Zebra ZPL II.
    Zpl,
    /// TSC TSPL/TSPL2.
    Tspl,
    /// ESC/POS raster.
    EscPos,
    /// Brother QL raster.
    BrotherQl,
    /// Brother P-touch raster (128-pin head, 12 mm laminated tape loaded).
    BrotherPt,
    /// DYMO LabelWriter 4xx.
    DymoLw4,
    /// Niimbot BLE protocol.
    Niimbot,
    /// Zebra CPCL.
    Cpcl,
    /// Eltron/Zebra EPL2.
    Epl,
    /// GB0x/MX0x cat printer.
    CatPrinter,
}

impl Emulator {
    /// Stable command-line id.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Zpl => "zpl",
            Self::Tspl => "tspl",
            Self::EscPos => "escpos",
            Self::BrotherQl => "brother-ql",
            Self::BrotherPt => "brother-pt",
            Self::DymoLw4 => "dymo-lw4",
            Self::Niimbot => "niimbot",
            Self::Cpcl => "cpcl",
            Self::Epl => "epl",
            Self::CatPrinter => "catprinter",
        }
    }

    /// Every supported emulator, in command-line order.
    pub const ALL: [Self; 10] = [
        Self::Zpl,
        Self::Tspl,
        Self::EscPos,
        Self::BrotherQl,
        Self::BrotherPt,
        Self::DymoLw4,
        Self::Niimbot,
        Self::Cpcl,
        Self::Epl,
        Self::CatPrinter,
    ];
}

impl FromStr for Emulator {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|emulator| emulator.id() == value)
            .ok_or_else(|| format!("unknown emulator `{value}`"))
    }
}

#[derive(Debug)]
pub(crate) struct Format {
    pub(crate) width: u32,
    pub(crate) length: u32,
    pub(crate) copies: u32,
    pub(crate) raster: Vec<u8>,
    pub(crate) options_seen: BTreeMap<String, String>,
}

impl Format {
    pub(crate) fn new(width: u32, length: u32, copies: u32, raster: Vec<u8>) -> Self {
        Self {
            width,
            length,
            copies: copies.max(1),
            raster,
            options_seen: BTreeMap::new(),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    ZplHost,
    ZplIdentification,
    Tspl,
    TsplModel,
    EscPos(u8),
    EscPosId(u8),
    Brother,
    BrotherPt,
    Dymo,
    NiimbotPages,
    Cpcl(CpclStatus),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum CpclStatus {
    Languages,
    Product,
    Latch,
    Media,
    Power,
}

#[derive(Debug)]
pub(crate) enum Action {
    Format(Format),
    Reply(Vec<u8>),
    Status(Status),
    CancelAll,
    FeedBlank,
    Darkness(u8),
    TearOff(i32),
    Calibrate,
    Error(String),
}

pub(crate) enum Engine {
    Zpl(ZplEmulator),
    Tspl(crate::tspl::TsplEmulator),
    EscPos(crate::escpos::EscPosEmulator),
    BrotherQl(crate::brother::BrotherEmulator),
    BrotherPt(crate::brother::BrotherEmulator),
    DymoLw4(crate::dymo::DymoEmulator),
    Niimbot(crate::niimbot::NiimbotEmulator),
    Cpcl(crate::cpcl::CpclEmulator),
    Epl(crate::epl::EplEmulator),
    CatPrinter(crate::catprinter::CatPrinterEmulator),
}

impl Engine {
    pub(crate) fn new(kind: Emulator) -> Self {
        match kind {
            Emulator::Zpl => Self::Zpl(ZplEmulator::new()),
            Emulator::Tspl => Self::Tspl(Default::default()),
            Emulator::EscPos => Self::EscPos(Default::default()),
            Emulator::BrotherQl => Self::BrotherQl(Default::default()),
            Emulator::BrotherPt => {
                let mut emulator = crate::brother::BrotherEmulator::default();
                emulator.ptouch();
                Self::BrotherPt(emulator)
            }
            Emulator::DymoLw4 => Self::DymoLw4(Default::default()),
            Emulator::Niimbot => Self::Niimbot(Default::default()),
            Emulator::Cpcl => Self::Cpcl(Default::default()),
            Emulator::Epl => Self::Epl(Default::default()),
            Emulator::CatPrinter => Self::CatPrinter(Default::default()),
        }
    }

    pub(crate) fn feed(&mut self, data: &[u8]) -> Vec<Action> {
        match self {
            Self::Zpl(emulator) => emulator.feed(data).into_iter().map(Action::from).collect(),
            Self::Tspl(emulator) => emulator.feed(data),
            Self::EscPos(emulator) => emulator.feed(data),
            Self::BrotherQl(emulator) => emulator.feed_actions(data),
            Self::BrotherPt(emulator) => emulator
                .feed_actions(data)
                .into_iter()
                .map(|action| match action {
                    Action::Status(Status::Brother) => Action::Status(Status::BrotherPt),
                    other => other,
                })
                .collect(),
            Self::DymoLw4(emulator) => emulator.feed(data),
            Self::Niimbot(emulator) => emulator.feed(data).into_iter().map(Action::from).collect(),
            Self::Cpcl(emulator) => emulator.feed(data),
            Self::Epl(emulator) => emulator.feed(data),
            Self::CatPrinter(emulator) => emulator.feed(data),
        }
    }

    pub(crate) fn reset(&mut self) {
        *self = match self {
            Self::Zpl(_) => Self::new(Emulator::Zpl),
            Self::Tspl(_) => Self::new(Emulator::Tspl),
            Self::EscPos(_) => Self::new(Emulator::EscPos),
            Self::BrotherQl(_) => Self::new(Emulator::BrotherQl),
            Self::BrotherPt(_) => Self::new(Emulator::BrotherPt),
            Self::DymoLw4(_) => Self::new(Emulator::DymoLw4),
            Self::Niimbot(_) => Self::new(Emulator::Niimbot),
            Self::Cpcl(_) => Self::new(Emulator::Cpcl),
            Self::Epl(_) => Self::new(Emulator::Epl),
            Self::CatPrinter(_) => Self::new(Emulator::CatPrinter),
        };
    }
}

impl From<ZplAction> for Action {
    fn from(action: ZplAction) -> Self {
        match action {
            ZplAction::Format(format) => Self::Format(Format {
                width: format.width,
                length: format.length,
                copies: format.copies,
                raster: format.raster,
                options_seen: format.options_seen,
            }),
            ZplAction::HostStatus => Self::Status(Status::ZplHost),
            ZplAction::HostIdentification => Self::Status(Status::ZplIdentification),
            ZplAction::CancelAll => Self::CancelAll,
            ZplAction::FeedBlank => Self::FeedBlank,
            ZplAction::Calibrate => Self::Calibrate,
            ZplAction::Darkness(value) => Self::Darkness(value),
            ZplAction::TearOff(value) => Self::TearOff(value),
            ZplAction::Error(error) => Self::Error(error),
        }
    }
}

impl From<crate::niimbot::NiimbotAction> for Action {
    fn from(action: crate::niimbot::NiimbotAction) -> Self {
        use crate::niimbot::NiimbotAction;
        match action {
            NiimbotAction::Format(format) => Self::Format(Format {
                width: format.width,
                length: format.length,
                copies: format.copies,
                raster: format.raster,
                options_seen: Default::default(),
            }),
            NiimbotAction::Pages => Self::Status(Status::NiimbotPages),
            NiimbotAction::Reply(reply) => Self::Reply(reply),
            NiimbotAction::Error(error) => Self::Error(error),
        }
    }
}

pub(crate) fn checked_len(width: u32, length: u32) -> Result<usize, String> {
    if width == 0
        || length == 0
        || width > MAX_DOTS
        || length > MAX_LENGTH_DOTS
        || u64::from(width) * u64::from(length) > MAX_PAGE_DOTS
    {
        return Err(format!("invalid page dimensions {width}x{length}"));
    }
    Ok((width as usize).div_ceil(8) * length as usize)
}

pub(crate) fn hex(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}
