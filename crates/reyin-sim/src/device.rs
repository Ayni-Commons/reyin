//! A simulated printer: emulator, print buffer, faults and a timeline.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use reyin_model::transport::{
    DeviceAddress, DeviceEvent, DeviceIds, DiscoveredDevice, LinkState, TransportError,
    TransportKind,
};

use crate::engine::{Action, CpclStatus, Emulator, Engine, Status};
use crate::zpl::HostStatus;

/// Most printed pages kept by [`SimDevice::printed`]; older pages are dropped.
pub const MAX_KEPT_PAGES: usize = 10_000;
/// Most raster bytes kept by [`SimDevice::printed`] (copies share one raster).
pub const MAX_KEPT_RASTER_BYTES: usize = 128 * 1024 * 1024;
/// Most events kept by [`SimDevice::timeline`]; older events are dropped.
pub const MAX_TIMELINE_EVENTS: usize = 100_000;
/// Most raw bytes kept by [`SimDevice::received_bytes`]; later bytes are not recorded.
pub const MAX_RECORDED_BYTES: usize = 16 * 1024 * 1024;
/// Most formats waiting in the print buffer; further formats are rejected, like a
/// printer whose memory is full.
pub const MAX_BUFFERED_FORMATS: usize = 1024;
/// Most raster bytes waiting in the print buffer (by page size, drawn or not); further
/// formats are rejected.
pub const MAX_BUFFERED_RASTER_BYTES: usize = 128 * 1024 * 1024;
/// Largest reply buffer kept for the host; older bytes are dropped (like a printer FIFO).
const MAX_REPLY_BUFFER: usize = 64 * 1024;
const MAX_TIMELINE_STRING_BYTES: usize = 256;
const MAX_TIMELINE_BYTES: usize = 16 * 1024 * 1024;

/// A fault to inject. Byte-triggered faults fire in trigger order.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// Paper runs out after this many labels have printed.
    PaperOutAfterLabels(u32),
    /// The cover opens after this many bytes and closes after `duration`.
    CoverOpenAt {
        /// Bytes received before opening.
        after_bytes: u64,
        /// Time the cover stays open.
        duration: Duration,
    },
    /// Ribbon runs out after this many labels have printed.
    RibbonOutAfterLabels(u32),
    /// The device disappears after this many bytes were received; optionally comes back
    /// after `replug_after`, on a new address if `new_port`.
    UnplugAt {
        /// Bytes received before the unplug.
        after_bytes: u64,
        /// Delay before it comes back; `None` stays unplugged until [`SimDevice::replug`].
        replug_after: Option<Duration>,
        /// Comes back with a new address (another USB port).
        new_port: bool,
    },
    /// Power is lost after this many bytes, clearing the unprinted buffer.
    PowerCycleAt {
        /// Bytes received before power loss.
        after_bytes: u64,
        /// Delay before the device returns.
        off_for: Duration,
    },
    /// The write that crosses this byte count fails with a pipe error (USB stall) and
    /// delivers nothing; the next write goes through.
    StallAt {
        /// Bytes received before the stall.
        after_bytes: u64,
    },
    /// Delay writes to simulate link throughput.
    SlowLink {
        /// Bytes per second; zero is rejected when the fault is installed.
        bytes_per_sec: u32,
    },
    /// Drop replies with a deterministic seeded probability from 0 to 1.
    DropReplies {
        /// Probability of dropping each reply.
        probability: f32,
    },
    /// Append these bytes to every reply (a clone that sends CR LF after its status byte).
    TrailingReplyBytes {
        /// The bytes appended to each reply.
        bytes: Vec<u8>,
    },
    /// BLE disconnects after this many bytes and stays down until replug.
    BleDisconnectAt {
        /// Bytes received before disconnecting.
        after_bytes: u64,
    },
}

/// A page the device physically printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimPage {
    /// Width in dots.
    pub width: u32,
    /// Length in dots.
    pub length: u32,
    /// Resolution.
    pub dpi: u16,
    /// Packed 1-bit raster, MSB-first, 1 = black, stride `ceil(width / 8)`, exactly
    /// `stride * length` bytes; shared between copies of the same format.
    pub raster: Arc<Vec<u8>>,
    /// Commands seen that the emulator does not model, with their parameters.
    pub options_seen: Arc<std::collections::BTreeMap<String, String>>,
}

/// Things that happened, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum SimEvent {
    /// Bytes received.
    Received(usize),
    /// A label printed (0-based count of labels printed so far, before this one).
    Printed(u32),
    /// Paper ran out.
    PaperOut,
    /// Media reloaded.
    MediaReloaded,
    /// Cover opened.
    CoverOpened,
    /// Cover closed.
    CoverClosed,
    /// Ribbon ran out.
    RibbonOut,
    /// Power was lost and the receive buffer discarded.
    PowerCycled,
    /// A reply was dropped by the scripted link fault.
    ReplyDropped(usize),
    /// Unplugged.
    Unplugged,
    /// Plugged back in, with this address.
    Replugged(String),
    /// A write stalled.
    Stalled,
    /// The emulator rejected input.
    Rejected(String),
    /// Formats canceled (`~JA`).
    Canceled(usize),
    /// One blank label fed; not counted as a printed job label.
    BlankFed,
    /// A media-sensor calibration command (ZPL `~JC`, TSPL `GAPDETECT` or `BLINEDETECT`).
    Calibrated,
}

/// A format waiting to print.
struct Queued {
    width: u32,
    length: u32,
    raster: Arc<Vec<u8>>,
    options_seen: Arc<std::collections::BTreeMap<String, String>>,
}

pub(crate) struct State {
    kind: Emulator,
    emulator: Engine,
    faults: Vec<Fault>,
    bytes_received: u64,
    buffer: VecDeque<(Queued, u32)>, // format, copies left
    buffered_bytes: usize,
    /// Bumped on every unplug and replug, so a stale automatic replug does nothing.
    plug_generation: u64,
    printed: VecDeque<SimPage>,
    printed_bytes: usize,
    pages_dropped: u64,
    labels_printed: u32,
    pages_completed: u16,
    paper_out: bool,
    cover_open: bool,
    ribbon_out: bool,
    print_period: Option<Duration>,
    elapsed: Duration,
    next_print_at: Option<Duration>,
    buffer_format_limit: usize,
    buffer_byte_limit: usize,
    reply_random: u64,
    pub(crate) replies: VecDeque<u8>,
    timeline: VecDeque<SimEvent>,
    recorded: Vec<u8>,
    timeline_bytes: usize,
    pub(crate) plugged: bool,
    pub(crate) port: u32,
    darkness: Option<u8>,
    pub(crate) link: tokio::sync::watch::Sender<LinkState>,
    pub(crate) watchers: Vec<tokio::sync::broadcast::Sender<DeviceEvent>>,
}

impl State {
    fn log(&mut self, e: SimEvent) {
        let mut e = e;
        if let SimEvent::Rejected(message) = &mut e
            && message.len() > MAX_TIMELINE_STRING_BYTES
        {
            let mut cut = MAX_TIMELINE_STRING_BYTES;
            while !message.is_char_boundary(cut) {
                cut -= 1;
            }
            message.truncate(cut);
        }
        let event_bytes = match &e {
            SimEvent::Rejected(message) => message.len(),
            SimEvent::Replugged(address) => address.len(),
            _ => 64,
        };
        self.timeline_bytes = self.timeline_bytes.saturating_add(event_bytes);
        self.timeline.push_back(e);
        while self.timeline.len() > MAX_TIMELINE_EVENTS
            || (self.timeline_bytes > MAX_TIMELINE_BYTES && self.timeline.len() > 1)
        {
            let Some(old) = self.timeline.pop_front() else {
                break;
            };
            let old_bytes = match old {
                SimEvent::Rejected(message) => message.len(),
                SimEvent::Replugged(address) => address.len(),
                _ => 64,
            };
            self.timeline_bytes = self.timeline_bytes.saturating_sub(old_bytes);
        }
    }

    fn notify(&self, e: DeviceEvent) {
        for w in &self.watchers {
            // Fails only while nobody is watching, which is fine.
            let _ = w.send(e.clone());
        }
    }
}

/// A simulated printer. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct SimDevice {
    kind: Emulator,
    profile_id: String,
    serial: String,
    dpi: u16,
    state: Arc<Mutex<State>>,
}

impl SimDevice {
    /// A new device speaking `kind`, matching device profile `profile_id`.
    pub fn new(kind: Emulator, profile_id: &str, serial: &str) -> Self {
        let (link, _) = tokio::sync::watch::channel(LinkState::Up);
        Self {
            kind,
            profile_id: profile_id.to_string(),
            serial: serial.to_string(),
            dpi: 203,
            state: Arc::new(Mutex::new(State {
                kind,
                emulator: Engine::new(kind),
                faults: Vec::new(),
                bytes_received: 0,
                buffer: VecDeque::new(),
                buffered_bytes: 0,
                plug_generation: 0,
                printed: VecDeque::new(),
                printed_bytes: 0,
                pages_dropped: 0,
                labels_printed: 0,
                pages_completed: 0,
                paper_out: false,
                cover_open: false,
                ribbon_out: false,
                print_period: None,
                elapsed: Duration::ZERO,
                next_print_at: None,
                buffer_format_limit: MAX_BUFFERED_FORMATS,
                buffer_byte_limit: MAX_BUFFERED_RASTER_BYTES,
                reply_random: 0x4D59_5DF4_D0F3_3173,
                replies: VecDeque::new(),
                timeline: VecDeque::new(),
                recorded: Vec::new(),
                timeline_bytes: 0,
                plugged: true,
                port: 1,
                darkness: None,
                link,
                watchers: Vec::new(),
            })),
        }
    }

    /// Set the resolution reported in printed pages (default 203).
    pub fn with_dpi(mut self, dpi: u16) -> Self {
        self.dpi = dpi;
        self
    }

    /// Set the Brother raster head width in bytes (90 for 720 dots, 162 for 1296).
    pub fn with_head_bytes(self, head_bytes: usize) -> Self {
        let mut state = self.lock();
        match &mut state.emulator {
            Engine::BrotherQl(emulator) | Engine::BrotherPt(emulator) => {
                emulator.with_head_bytes(head_bytes)
            }
            _ => state.log(SimEvent::Rejected(
                "head width is only valid for Brother".into(),
            )),
        }
        drop(state);
        self
    }

    /// Configure print speed in labels per second; zero means immediate printing.
    pub fn with_print_speed(self, labels_per_second: u32) -> Self {
        self.lock().print_period = (labels_per_second > 0)
            .then(|| Duration::from_secs_f64(1.0 / f64::from(labels_per_second)));
        self
    }

    /// Configure the receive buffer limits for this device.
    pub fn with_buffer_limits(self, formats: usize, raster_bytes: usize) -> Self {
        let mut state = self.lock();
        state.buffer_format_limit = formats.max(1);
        state.buffer_byte_limit = raster_bytes.max(1);
        drop(state);
        self
    }

    /// Advance the deterministic device clock and print every label now due.
    pub fn advance_time(&self, elapsed: Duration) {
        let mut state = self.lock();
        state.elapsed = state.elapsed.saturating_add(elapsed);
        Self::print_buffer(&mut state, self.dpi);
    }

    /// Add valid faults. Invalid rates or probabilities are reported in the timeline.
    pub fn with_faults(self, faults: Vec<Fault>) -> Self {
        let mut state = self.lock();
        for fault in faults {
            let valid = match fault {
                Fault::SlowLink { bytes_per_sec } => bytes_per_sec > 0,
                Fault::DropReplies { probability } => {
                    probability.is_finite() && (0.0..=1.0).contains(&probability)
                }
                _ => true,
            };
            if valid {
                state.faults.push(fault);
            } else {
                state.log(SimEvent::Rejected("invalid fault configuration".into()));
            }
        }
        drop(state);
        self
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The emulated language.
    pub fn emulator(&self) -> Emulator {
        self.kind
    }

    /// Device profile id this device should match.
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Serial number.
    pub fn serial(&self) -> &str {
        &self.serial
    }

    fn address_at(&self, port: u32) -> String {
        format!("sim:{}:{}", self.serial, port)
    }

    /// Current address (`sim:<serial>:<port>`).
    pub fn address(&self) -> String {
        self.address_at(self.lock().port)
    }

    /// Identifiers as a USB Zebra printer would report them.
    pub fn ids(&self) -> DeviceIds {
        DeviceIds {
            usb_vid: Some(0x0A5F),
            usb_pid: Some(0x0181),
            ieee1284: Some("MFG:Zebra Technologies;CMD:ZPL;MDL:ZTC ZD421-203dpi;".into()),
            serial: Some(self.serial.clone()),
            ..Default::default()
        }
    }

    fn discovered_at(&self, port: u32) -> DiscoveredDevice {
        DiscoveredDevice {
            address: DeviceAddress {
                kind: TransportKind::Sim,
                address: self.address_at(port),
            },
            ids: self.ids(),
            rssi: None,
        }
    }

    /// As discovery reports it.
    pub fn discovered(&self) -> DiscoveredDevice {
        self.discovered_at(self.lock().port)
    }

    pub(crate) fn add_watcher(&self, w: tokio::sync::broadcast::Sender<DeviceEvent>) {
        self.lock().watchers.push(w);
    }

    /// Pages physically printed, oldest first (at most [`MAX_KEPT_PAGES`] and
    /// [`MAX_KEPT_RASTER_BYTES`]; see [`Self::pages_dropped`]).
    pub fn printed(&self) -> Vec<SimPage> {
        self.lock().printed.iter().cloned().collect()
    }

    /// Pages printed but no longer kept because of the limits.
    pub fn pages_dropped(&self) -> u64 {
        self.lock().pages_dropped
    }

    /// Everything that happened, in order (the last [`MAX_TIMELINE_EVENTS`]).
    pub fn timeline(&self) -> Vec<SimEvent> {
        self.lock().timeline.iter().cloned().collect()
    }

    /// The raw bytes received so far, in order (at most `MAX_RECORDED_BYTES`), so a test
    /// can look for the commands that reached the device.
    pub fn received_bytes(&self) -> Vec<u8> {
        self.lock().recorded.clone()
    }

    /// Whether the device is plugged in.
    pub fn is_plugged(&self) -> bool {
        self.lock().plugged
    }

    /// Last darkness set with `~SD`.
    pub fn darkness(&self) -> Option<u8> {
        self.lock().darkness
    }

    /// The `~HS` values right now.
    pub fn host_status(&self) -> HostStatus {
        Self::status_of(&self.lock())
    }

    /// Simulate loss of power without automatically replugging. Discards the
    /// receive buffer and unprinted labels; media faults remain until reload.
    /// Call [`Self::replug`] to restore the link.
    pub fn power_off(&self) {
        let mut state = self.lock();
        state.emulator.reset();
        state.buffer.clear();
        state.buffered_bytes = 0;
        state.next_print_at = None;
        state.log(SimEvent::PowerCycled);
        self.unplug_locked(&mut state);
    }

    /// Load new media: clears paper-out and prints what is waiting.
    pub fn reload_media(&self) {
        let mut s = self.lock();
        s.paper_out = false;
        s.log(SimEvent::MediaReloaded);
        Self::print_buffer(&mut s, self.dpi);
    }

    /// Open the cover now; it stays open until [`Self::close_cover`]. Unlike
    /// [`Fault::CoverOpenAt`] no timer closes it, so a test on a paused clock decides when.
    pub fn open_cover(&self) {
        let mut state = self.lock();
        if !state.cover_open {
            state.cover_open = true;
            state.log(SimEvent::CoverOpened);
        }
    }

    /// Close the cover and resume labels that are ready to print.
    pub fn close_cover(&self) {
        let mut state = self.lock();
        if state.cover_open {
            state.cover_open = false;
            state.log(SimEvent::CoverClosed);
        }
        Self::print_buffer(&mut state, self.dpi);
    }

    /// Replace the ribbon and resume printing.
    pub fn reload_ribbon(&self) {
        let mut state = self.lock();
        state.ribbon_out = false;
        state.log(SimEvent::MediaReloaded);
        Self::print_buffer(&mut state, self.dpi);
    }

    /// Plug the device back in. With `new_port` it comes back at a new address and links
    /// opened on the old one stay gone. Unplugging keeps the emulator state (a partial
    /// command or open format), as a USB unplug does on a printer that stays powered.
    pub fn replug(&self, new_port: bool) {
        self.replug_if(new_port, None);
    }

    /// Replug unless the plug state changed since `generation` was taken.
    fn replug_if(&self, new_port: bool, generation: Option<u64>) {
        let mut s = self.lock();
        if s.plugged || generation.is_some_and(|g| g != s.plug_generation) {
            return;
        }
        s.plug_generation += 1;
        if new_port {
            s.port += 1;
            // Links on the old address keep their own (closed) view; start a fresh one.
            let (link, _) = tokio::sync::watch::channel(LinkState::Up);
            s.link = link;
        } else {
            s.link.send_replace(LinkState::Up);
        }
        s.plugged = true;
        let port = s.port;
        s.log(SimEvent::Replugged(self.address_at(port)));
        let found = self.discovered_at(port);
        s.notify(DeviceEvent::Added(found));
    }

    /// Unplug the device now (no effect if already unplugged).
    pub fn unplug(&self) {
        let mut s = self.lock();
        if s.plugged {
            self.unplug_locked(&mut s);
        }
    }

    fn unplug_locked(&self, s: &mut State) {
        let old = DeviceAddress {
            kind: TransportKind::Sim,
            address: self.address_at(s.port),
        };
        s.plugged = false;
        s.plug_generation += 1;
        s.link.send_replace(LinkState::Down);
        s.log(SimEvent::Unplugged);
        s.notify(DeviceEvent::Removed(old));
    }

    /// Feed bytes from the host.
    pub(crate) async fn receive(&self, data: &[u8]) -> Result<(), TransportError> {
        let rate = self.lock().faults.iter().find_map(|fault| match fault {
            Fault::SlowLink { bytes_per_sec } => Some(*bytes_per_sec),
            _ => None,
        });
        if let Some(rate) = rate {
            tokio::time::sleep(Duration::from_secs_f64(data.len() as f64 / f64::from(rate))).await;
        }

        enum Effect {
            Unplug(Option<Duration>, bool),
            Cover(Duration),
            Power(Duration),
            Ble,
        }

        let mut state = self.lock();
        if !state.plugged {
            return Err(TransportError::Gone);
        }
        let before = state.bytes_received;
        let after = before.saturating_add(data.len() as u64);
        let trigger = |fault: &Fault| match fault {
            Fault::CoverOpenAt { after_bytes, .. }
            | Fault::PowerCycleAt { after_bytes, .. }
            | Fault::BleDisconnectAt { after_bytes }
            | Fault::StallAt { after_bytes }
            | Fault::UnplugAt { after_bytes, .. } => {
                (*after_bytes <= after).then_some(*after_bytes)
            }
            _ => None,
        };
        let first = state
            .faults
            .iter()
            .enumerate()
            .filter_map(|(index, fault)| trigger(fault).map(|at| (at, index)))
            .min()
            .map(|(_, index)| index);
        let fault = first.map(|index| state.faults.remove(index));
        let mut effect = None;
        let take = match fault {
            Some(Fault::StallAt { .. }) => {
                state.log(SimEvent::Stalled);
                return Err(TransportError::Pipe("endpoint stalled".into()));
            }
            Some(Fault::UnplugAt {
                after_bytes,
                replug_after,
                new_port,
            }) => {
                effect = Some(Effect::Unplug(replug_after, new_port));
                (after_bytes.max(before) - before) as usize
            }
            Some(Fault::CoverOpenAt { duration, .. }) => {
                effect = Some(Effect::Cover(duration));
                data.len()
            }
            Some(Fault::PowerCycleAt {
                after_bytes,
                off_for,
            }) => {
                effect = Some(Effect::Power(off_for));
                (after_bytes.max(before) - before) as usize
            }
            Some(Fault::BleDisconnectAt { after_bytes }) => {
                effect = Some(Effect::Ble);
                (after_bytes.max(before) - before) as usize
            }
            _ => data.len(),
        };
        state.bytes_received += take as u64;
        let room = MAX_RECORDED_BYTES.saturating_sub(state.recorded.len());
        let kept = take.min(room);
        state.recorded.extend_from_slice(&data[..kept]);
        state.log(SimEvent::Received(take));
        if matches!(effect, Some(Effect::Cover(_))) {
            state.cover_open = true;
            state.log(SimEvent::CoverOpened);
        }
        let actions = state.emulator.feed(&data[..take]);
        for action in actions {
            Self::act(&mut state, action, self.dpi);
        }
        let Some(effect) = effect else {
            return Ok(());
        };
        match effect {
            Effect::Cover(duration) => {
                drop(state);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let device = self.clone();
                    runtime.spawn(async move {
                        tokio::time::sleep(duration).await;
                        device.close_cover();
                    });
                }
                Ok(())
            }
            Effect::Power(off_for) => {
                state.emulator.reset();
                state.buffer.clear();
                state.buffered_bytes = 0;
                state.next_print_at = None;
                state.log(SimEvent::PowerCycled);
                self.unplug_locked(&mut state);
                let generation = state.plug_generation;
                drop(state);
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let device = self.clone();
                    runtime.spawn(async move {
                        tokio::time::sleep(off_for).await;
                        device.replug_if(false, Some(generation));
                    });
                }
                Err(TransportError::Gone)
            }
            Effect::Ble => {
                self.unplug_locked(&mut state);
                Err(TransportError::Gone)
            }
            Effect::Unplug(replug_after, new_port) => {
                self.unplug_locked(&mut state);
                let generation = state.plug_generation;
                drop(state);
                if let (Some(delay), Ok(runtime)) =
                    (replug_after, tokio::runtime::Handle::try_current())
                {
                    let device = self.clone();
                    runtime.spawn(async move {
                        tokio::time::sleep(delay).await;
                        device.replug_if(new_port, Some(generation));
                    });
                }
                Err(TransportError::Gone)
            }
        }
    }

    fn status_of(s: &State) -> HostStatus {
        let remaining: u64 = s.buffer.iter().map(|(_, c)| u64::from(*c)).sum();
        HostStatus {
            paper_out: s.paper_out,
            paused: false,
            label_length: s.buffer.front().map_or(0, |(f, _)| f.length),
            formats_in_buffer: u32::try_from(s.buffer.len()).unwrap_or(u32::MAX),
            head_up: s.cover_open,
            ribbon_out: s.ribbon_out,
            labels_remaining: u32::try_from(remaining).unwrap_or(u32::MAX),
        }
    }

    fn act(s: &mut State, a: Action, dpi: u16) {
        match a {
            Action::Format(f) => {
                let expected = (f.width as usize).div_ceil(8) * f.length as usize;
                if f.width > crate::engine::MAX_DOTS
                    || f.length > crate::engine::MAX_LENGTH_DOTS
                    || u64::from(f.width) * u64::from(f.length) > crate::engine::MAX_PAGE_DOTS
                    || f.raster.len() != expected
                    || ((f.width == 0 || f.length == 0) && !f.raster.is_empty())
                {
                    s.log(SimEvent::Rejected(
                        "invalid page dimensions or raster length".into(),
                    ));
                    return;
                }
                let bytes = f.raster.len();
                if s.buffer.len() >= s.buffer_format_limit
                    || s.buffered_bytes.saturating_add(bytes) > s.buffer_byte_limit
                {
                    s.log(SimEvent::Rejected("print buffer full".into()));
                    return;
                }
                // No copy: a zeroed canvas costs no memory until it is drawn on.
                let q = Queued {
                    width: f.width,
                    length: f.length,
                    raster: Arc::new(f.raster),
                    options_seen: Arc::new(f.options_seen),
                };
                s.buffered_bytes += bytes;
                s.buffer.push_back((q, f.copies));
                Self::print_buffer(s, dpi);
            }
            Action::Reply(reply) => Self::push_reply(s, &reply),
            Action::Status(status) => {
                let reply = match status {
                    Status::ZplHost => Self::status_of(s).reply(),
                    Status::ZplIdentification => {
                        b"\x02ZD421-203dpi,V84.20.18Z,8,8192KB\x03\r\n".to_vec()
                    }
                    Status::Tspl => vec![
                        (u8::from(s.cover_open) * 0x41)
                            | (u8::from(s.paper_out) * 0x04)
                            | (u8::from(s.ribbon_out) * 0x08),
                    ],
                    Status::TsplModel => b"TE210\r".to_vec(),
                    Status::EscPos(1) => vec![0x12],
                    Status::EscPos(2) => {
                        vec![
                            0x12 | (u8::from(s.cover_open) * 0x04) | (u8::from(s.paper_out) * 0x20),
                        ]
                    }
                    Status::EscPos(3) => vec![0x12],
                    Status::EscPos(4) => vec![0x12 | (u8::from(s.paper_out) * 0x60)],
                    Status::EscPos(_) => Vec::new(),
                    Status::EscPosId(67) => b"REYIN ESC/POS SIM\0".to_vec(),
                    Status::EscPosId(_) => Vec::new(),
                    Status::Brother => {
                        crate::brother::status_reply(false, s.paper_out, s.cover_open)
                    }
                    Status::BrotherPt => {
                        crate::brother::pt_status_reply(false, s.paper_out, s.cover_open)
                    }
                    Status::Dymo => vec![u8::from(s.paper_out) << 5],
                    Status::NiimbotPages => {
                        crate::niimbot::frame(0xA3, &s.pages_completed.to_be_bytes())
                            .expect("the pages reply is two bytes")
                    }
                    Status::Cpcl(CpclStatus::Languages) => b"\"CPCL\"\r\n".to_vec(),
                    Status::Cpcl(CpclStatus::Product) => b"\"Reyin CPCL Simulator\"\r\n".to_vec(),
                    Status::Cpcl(CpclStatus::Latch) => {
                        let value = if s.cover_open { "open" } else { "ok" };
                        format!("\"{value}\"\r\n").into_bytes()
                    }
                    Status::Cpcl(CpclStatus::Media) => {
                        let value = if s.paper_out { "out" } else { "ok" };
                        format!("\"{value}\"\r\n").into_bytes()
                    }
                    Status::Cpcl(CpclStatus::Power) => b"\"100\"\r\n".to_vec(),
                };
                Self::push_reply(s, &reply);
            }
            Action::FeedBlank => s.log(SimEvent::BlankFed),
            Action::CancelAll => {
                let n = s.buffer.len();
                s.buffer.clear();
                s.buffered_bytes = 0;
                s.log(SimEvent::Canceled(n));
            }
            Action::Darkness(d) => s.darkness = Some(d),
            Action::TearOff(value) => {
                let _ = value;
            }
            Action::Calibrate => s.log(SimEvent::Calibrated),
            Action::Error(e) => s.log(SimEvent::Rejected(e)),
        }
    }

    fn push_reply(s: &mut State, reply: &[u8]) {
        let probability = s.faults.iter().find_map(|fault| match fault {
            Fault::DropReplies { probability } => Some(*probability),
            _ => None,
        });
        if let Some(probability) = probability {
            s.reply_random = s
                .reply_random
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let sample = (s.reply_random >> 32) as f32 / u32::MAX as f32;
            if sample < probability {
                s.log(SimEvent::ReplyDropped(reply.len()));
                return;
            }
        }
        s.replies.extend(reply);
        let trailing = s.faults.iter().find_map(|fault| match fault {
            Fault::TrailingReplyBytes { bytes } => Some(bytes.clone()),
            _ => None,
        });
        if let Some(bytes) = trailing {
            s.replies.extend(bytes);
        }
        while s.replies.len() > MAX_REPLY_BUFFER {
            s.replies.pop_front();
        }
    }

    fn keep(s: &mut State, page: SimPage) {
        let shared = s
            .printed
            .back()
            .is_some_and(|p| Arc::ptr_eq(&p.raster, &page.raster));
        if !shared {
            s.printed_bytes += page.raster.len();
        }
        s.printed.push_back(page);
        match s.kind {
            Emulator::BrotherQl => {
                let reply = crate::brother::status_reply(true, s.paper_out, s.cover_open);
                Self::push_reply(s, &reply);
            }
            Emulator::BrotherPt => {
                let reply = crate::brother::pt_status_reply(true, s.paper_out, s.cover_open);
                Self::push_reply(s, &reply);
            }
            Emulator::Niimbot => {
                s.pages_completed = s.pages_completed.saturating_add(1);
            }
            _ => {}
        }
        while s.printed.len() > MAX_KEPT_PAGES
            || (s.printed_bytes > MAX_KEPT_RASTER_BYTES && s.printed.len() > 1)
        {
            let Some(old) = s.printed.pop_front() else {
                break;
            };
            let still_used = s
                .printed
                .front()
                .is_some_and(|p| Arc::ptr_eq(&p.raster, &old.raster));
            if !still_used {
                s.printed_bytes -= old.raster.len();
            }
            s.pages_dropped += 1;
        }
    }

    fn print_buffer(s: &mut State, dpi: u16) {
        while !s.paper_out && !s.cover_open && !s.ribbon_out {
            if s.buffer.is_empty() {
                s.next_print_at = None;
                break;
            }
            if let Some(period) = s.print_period {
                let due = *s.next_print_at.get_or_insert(s.elapsed + period);
                if due > s.elapsed {
                    break;
                }
            }
            let Some((fmt, left)) = s.buffer.front_mut() else {
                break;
            };
            if *left == 0 {
                Self::pop_buffered(s);
                continue;
            }
            *left -= 1;
            let page = SimPage {
                width: fmt.width,
                length: fmt.length,
                dpi,
                raster: fmt.raster.clone(),
                options_seen: fmt.options_seen.clone(),
            };
            Self::keep(s, page);
            let n = s.labels_printed;
            s.log(SimEvent::Printed(n));
            s.labels_printed = n.saturating_add(1);
            let printed = s.labels_printed;
            if s.faults
                .iter()
                .any(|f| matches!(f, Fault::PaperOutAfterLabels(n) if *n == printed))
            {
                s.paper_out = true;
                s.log(SimEvent::PaperOut);
            }
            if s.faults
                .iter()
                .any(|f| matches!(f, Fault::RibbonOutAfterLabels(n) if *n == printed))
            {
                s.ribbon_out = true;
                s.log(SimEvent::RibbonOut);
            }
            if let Some(period) = s.print_period {
                s.next_print_at = s.next_print_at.map(|due| due + period);
            }
        }
        while matches!(s.buffer.front(), Some((_, 0))) {
            Self::pop_buffered(s);
        }
        if s.buffer.is_empty() {
            s.next_print_at = None;
        }
    }

    fn pop_buffered(s: &mut State) {
        if let Some((q, _)) = s.buffer.pop_front() {
            s.buffered_bytes -= q.raster.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Format;

    #[test]
    fn invalid_rasters_are_rejected_at_the_device_boundary() {
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "RASTER");
        for format in [
            Format::new(9, 1, 1, vec![0]),
            Format::new(0, 1, 1, vec![0]),
            Format::new(8193, 1, 1, vec![0; 1025]),
        ] {
            SimDevice::act(&mut device.lock(), Action::Format(format), 203);
        }

        assert!(device.printed().is_empty());
        assert_eq!(device.host_status().formats_in_buffer, 0);
        assert_eq!(
            device
                .timeline()
                .iter()
                .filter(|event| matches!(event, SimEvent::Rejected(_)))
                .count(),
            3
        );
    }
}
