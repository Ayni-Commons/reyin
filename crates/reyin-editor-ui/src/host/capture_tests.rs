//! What a test run says in its logs and panics, captured so a test can read it.
//! `reyin` reports through `tracing` and a panic prints its message: with no subscriber and
//! no hook those texts are lost, and a scan that never sees them proves nothing about them.
//!
//! The capture is process-wide (the engine logs from its own threads) and switched on only while a
//! [`Recording`] is alive, so the other tests of the process pay nothing. Every level is recorded,
//! down to `TRACE`, with the fields of events and of spans. A recording sees what other tests log
//! during its time as well; that only widens what a scan must not find.

use dioxus::logger::tracing::field::{Field, Visit};
use dioxus::logger::tracing::span::{Attributes, Id, Record};
use dioxus::logger::tracing::subscriber::Interest;
use dioxus::logger::tracing::{
    Event, Metadata, Subscriber, dispatcher, level_filters::LevelFilter,
};
use std::fmt::{Debug, Write as _};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};

fn sink() -> &'static Mutex<Vec<String>> {
    static SINK: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    SINK.get_or_init(|| Mutex::new(Vec::new()))
}

/// How many recordings are alive.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst) > 0
}

fn push(text: String) {
    if let Ok(mut lines) = sink().lock() {
        lines.push(text);
    }
}

/// The fields of an event or a span, as text.
struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, " {}={:?}", field.name(), value);
    }
}

struct Capture {
    next: AtomicU64,
}

impl Subscriber for Capture {
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        // Asked again at every event: whether a recording is alive changes.
        Interest::sometimes()
    }

    fn enabled(&self, _: &Metadata<'_>) -> bool {
        active()
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::TRACE)
    }

    fn new_span(&self, attributes: &Attributes<'_>) -> Id {
        if active() {
            let mut fields = Fields(String::new());
            attributes.record(&mut fields);
            push(format!(
                "span {} {}{}",
                attributes.metadata().level(),
                attributes.metadata().name(),
                fields.0
            ));
        }
        Id::from_u64(self.next.fetch_add(1, Ordering::SeqCst) + 1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        if active() {
            let mut fields = Fields(String::new());
            values.record(&mut fields);
            push(format!("span-record{}", fields.0));
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if active() {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            push(format!(
                "event {} {}{}",
                event.metadata().level(),
                event.metadata().target(),
                fields.0
            ));
        }
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// Install the subscriber and the panic hook, once per process. Reports whether the subscriber is
/// ours (another global one would make a capture blind; the positive control tests for it).
fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = dispatcher::set_global_default(dispatcher::Dispatch::new(Capture {
            next: AtomicU64::new(0),
        }));
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if active() {
                push(format!("panic {info}"));
            }
            previous(info);
        }));
    });
}

/// A recording: everything logged and every panic message from now until it is dropped.
pub(super) struct Recording {
    from: usize,
}

impl Recording {
    pub(super) fn start() -> Self {
        install();
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        let from = sink().lock().map_or(0, |lines| lines.len());
        Self { from }
    }

    /// What was captured since the start, one line per event, span and panic.
    pub(super) fn lines(&self) -> Vec<String> {
        sink()
            .lock()
            .map(|lines| lines.get(self.from..).unwrap_or_default().to_vec())
            .unwrap_or_default()
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

#[test]
fn the_capture_sees_events_of_every_level_spans_and_panics() {
    use dioxus::logger::tracing;
    let recording = Recording::start();
    tracing::trace!(marker = "trace-marker", "t");
    tracing::debug!("debug-marker");
    tracing::info!("info-marker");
    tracing::warn!(code = "warn-marker", "w");
    tracing::error!("error-marker");
    let span = tracing::info_span!("span-marker", field = "span-field-marker");
    drop(span);
    let thread = std::thread::spawn(|| tracing::warn!("other-thread-marker"));
    thread.join().expect("thread");
    let caught = std::panic::catch_unwind(|| panic!("panic-marker"));
    assert!(caught.is_err());
    let text = recording.lines().join("\n");
    for marker in [
        "trace-marker",
        "debug-marker",
        "info-marker",
        "warn-marker",
        "error-marker",
        "span-marker",
        "span-field-marker",
        "other-thread-marker",
        "panic-marker",
    ] {
        assert!(text.contains(marker), "{marker} was not captured: {text}");
    }
}
