//! The Print screen: one screen (mockup P-18, part 1). Left, the label at real
//! size with its checks; right, the printer, the copies, the printer's own
//! settings behind one button, and the single Print button.

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_editor_core::store::{PrinterPreset, UserLibrary};
use reyin_model::units::Um;

#[cfg(feature = "desktop")]
use crate::print::calibrate;
use crate::print::discovery::{
    PrinterPicker, choice_ready, listing_revision, printer_display, printer_display_stored,
    profile_ranges,
};
use crate::print::one::{self, AreaCheck, PrintInputs, PrinterFacts, SettingField};
use crate::print::options::{self, choice_is_bluetooth};
use crate::print::prefs;
use crate::print::realsize;
use crate::print::send::{SIM, origin_of, send, transport_of};
use crate::print::status::{self, PrintStatus, ResultBlock};
use crate::printer_picker::PrinterEntry;
use crate::ui::field::Stepper;
use crate::ui::icons::{ChevronDown, Settings};

/// The legacy path of the desktop print panel is re-exported from here so the
/// print pipeline keeps one adjustment type.
pub use crate::print::options::Adjust;

/// What the Print screen says to a person whose printer is not listed, where there is nothing to
/// set up by hand: the app's own words for what this build can drive and where the rest is.
///
/// The phone reaches a network printer by its address (`mobile_tcp`) as well as a print server
/// (`mobile_net`); the browser page has no socket for either kind of address.
#[cfg(not(feature = "desktop"))]
fn not_listed_text(mobile: bool) -> &'static str {
    if mobile {
        "Printer not listed? This app drives Bluetooth printers, network printers by their address and, through a print server on your network, other printers."
    } else {
        "Printer not listed? The web page drives USB printers (in Chrome or Edge) and, through a print server, the printers that server has. Bluetooth printers and network printers by their address need the desktop app."
    }
}

/// The desktop's chooser holds its own "Set it up by hand" form instead.
#[cfg(feature = "desktop")]
fn not_listed_hint(_id: &'static str) -> Element {
    rsx! {}
}

#[cfg(not(feature = "desktop"))]
fn not_listed_hint(id: &'static str) -> Element {
    rsx! { p { class: "hint", id: "{id}", {not_listed_text(cfg!(kind_mobile))} } }
}

/// A printer chosen in the standalone setup dialog for an unresolved device.
/// Opened by the Print screen's "Set up" row; cleared when the dialog closes.
pub(crate) static SETUP_ENTRY: GlobalSignal<Option<PrinterEntry>> = Signal::global(|| None);

/// Printers > Print a test label sets this; the Print screen opens the Printer
/// settings panel, where the test label button is. Nothing is sent until the
/// user presses that button.
pub(crate) static REQUEST_TEST: GlobalSignal<bool> = Signal::global(|| false);

/// Open the standalone printer setup screen, optionally seeded with the device
/// the user pressed Set up on.
pub(crate) fn open_standalone_setup(entry: Option<PrinterEntry>) {
    *SETUP_ENTRY.write() = entry;
    *crate::SETUP_OPEN.write() = true;
}

/// What a press sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    Label,
    TestLabel,
}

impl JobKind {
    fn test(self) -> bool {
        matches!(self, Self::TestLabel)
    }
}

/// The label to print, rendered: PNG bytes plus the stock size in micrometres.
#[derive(Clone, PartialEq)]
pub(crate) struct Rendered {
    /// The dot-true picture that is verified and printed (also the real-size view).
    pub(crate) png: Vec<u8>,
    pub(crate) width_um: i32,
    pub(crate) length_um: i32,
}

/// The exact print request to which a partially sent copy count belongs.
#[derive(PartialEq, Eq)]
struct CopyRequest {
    target: String,
    copies: u32,
    adjust: Adjust,
    size: (i32, i32),
    picture: [u8; 32],
    #[cfg(not(feature = "desktop"))]
    usb_selection: Option<u64>,
}

impl CopyRequest {
    fn new(target: &str, copies: u32, adjust: Adjust, rendered: &Rendered) -> Self {
        use sha2::{Digest as _, Sha256};
        Self {
            target: target.to_string(),
            copies,
            adjust,
            size: (rendered.width_um, rendered.length_um),
            picture: Sha256::digest(&rendered.png).into(),
            #[cfg(not(feature = "desktop"))]
            usb_selection: None,
        }
    }

    #[cfg(not(feature = "desktop"))]
    fn on_usb(mut self, usb: Option<&crate::web_print::UsbSelection>) -> Self {
        self.usb_selection = usb.map(|selection| selection.id);
        self
    }
}

struct PartialPrint {
    request: CopyRequest,
    sent: u32,
}

impl PartialPrint {
    fn sent_for(&self, request: &CopyRequest) -> Option<u32> {
        (&self.request == request).then_some(self.sent)
    }
}

const CHANGED_RETRY_SENTENCE: &str = "Restore the original label, printer, copies and printer settings to retry the remaining copies.";

pub(crate) fn render(editor: &Editor, printer_dpi: Option<u16>) -> Result<Rendered, String> {
    let size = &editor.document().media.size;
    // Printing stays strict; a missing value is said in plain words, not the engine's.
    let missing = crate::missing_values_sentence(editor);
    if !missing.is_empty() {
        return Err(missing);
    }
    let resolved = crate::resolve_at(editor, printer_dpi)?;
    // Printing must not bypass the drawn-QR verification that preview skips.
    let png = crate::render_print_png(&resolved)?;
    Ok(Rendered {
        png,
        width_um: size.width.0,
        length_um: size.length.map(|l| l.0).unwrap_or(0),
    })
}

/// The first and last number the Counter shows over `copies` copies.
fn counter_range(
    editor: &Editor,
    printer_dpi: Option<u16>,
    copies: u32,
) -> Option<(String, String)> {
    fn first_counter(elements: &[reyin_model::label::Element]) -> Option<String> {
        use reyin_model::label::Element;
        elements.iter().find_map(|e| match e {
            Element::Counter(c) => Some(c.common.id.clone()),
            Element::Group(g) => first_counter(&g.children),
            _ => None,
        })
    }
    fn text_of(elements: &[reyin_model::label::Element], id: &str) -> Option<String> {
        use reyin_model::label::Element;
        elements.iter().find_map(|e| match e {
            Element::Text(t) if t.common.id == id => Some(t.text.clone()),
            Element::Group(g) => text_of(&g.children, id),
            _ => None,
        })
    }
    if copies < 2 {
        return None;
    }
    let id = first_counter(&editor.document().elements)?;
    let labels = crate::resolve_copies_at(editor, printer_dpi, copies).ok()?;
    let first = text_of(&labels.first()?.elements, &id)?;
    let last = text_of(&labels.last()?.elements, &id)?;
    Some((first, last))
}

/// What the copies box says about a Counter: the first and last number of the copies.
fn counter_caption(editor: &Editor, printer_dpi: Option<u16>, copies: u32) -> Option<String> {
    let (first, last) = counter_range(editor, printer_dpi, copies)?;
    Some(format!("Counter numbers {first} to {last}."))
}

/// What "Add to queue" tells the person once the label is kept.
pub(crate) struct Added {
    /// The label's name.
    pub(crate) title: String,
    /// The labels kept: the copies asked for.
    pub(crate) copies: u32,
    /// Each copy is queued as its own item with its own number.
    pub(crate) numbered: bool,
    /// The first and last number, when they can be read from the label.
    pub(crate) range: Option<(String, String)>,
}

impl Added {
    /// The sentence the Print screen shows.
    pub(crate) fn sentence(&self) -> String {
        let what = match (&self.range, self.numbered) {
            (Some((first, last)), true) => format!(
                "{} copies, numbered {first} to {last}, queued as {} separate items",
                self.copies, self.copies
            ),
            (None, true) => format!(
                "{} copies, each with its own number, queued as {} separate items",
                self.copies, self.copies
            ),
            (_, false) => reyin_editor_core::queue::copies_text(self.copies),
        };
        format!(
            "Added to the queue: {}, {what}. Nothing is sent until you press Print all.",
            self.title
        )
    }
}

/// The jobs to queue and, for a Counter run, its first and last number.
type QueueJobs = (
    Vec<reyin_editor_core::queue::NewJob>,
    Option<(String, String)>,
);

/// The jobs "Add to queue" keeps. A label without a Counter is one job: its one picture is
/// sent for every copy. A Counter's copies each need their own number, so each becomes a job
/// of one copy with its own picture, in order; the queue stores pictures and never reads a
/// label, so no queue format changes. A Counter run is recognised by having more than one job:
/// that count is also how far the Counter moves on. The range is for the note only.
pub(crate) fn queue_jobs(
    editor: &Editor,
    printer_dpi: Option<u16>,
    choice: &str,
    copies: u32,
    adjust: Adjust,
    rendered: Rendered,
) -> Result<QueueJobs, String> {
    if copies <= 1 || !editor.has_counter() {
        let job = queue_job(editor, printer_dpi, choice, copies, adjust, rendered);
        return Ok((vec![job], None));
    }
    let labels = crate::resolve_copies_at(editor, printer_dpi, copies)?;
    if labels.len() != copies as usize {
        return Err("The Counter's numbers could not be worked out.".to_string());
    }
    let mut jobs = Vec::with_capacity(labels.len());
    for (index, label) in labels.iter().enumerate() {
        // The picture of the first copy is the one already drawn.
        let png = if index == 0 {
            rendered.png.clone()
        } else {
            crate::render_print_png(label)?
        };
        let mut job = queue_job(
            editor,
            printer_dpi,
            choice,
            1,
            adjust,
            Rendered {
                png,
                ..rendered.clone()
            },
        );
        job.name = format!("{} ({} of {copies})", document_title(editor), index + 1);
        jobs.push(job);
    }
    Ok((jobs, counter_range(editor, printer_dpi, copies)))
}

/// The two queue calls `add_all_or_none` makes, so a test can make the second one fail.
#[async_trait::async_trait(?Send)]
pub(crate) trait PictureSink {
    async fn add(
        &self,
        request: reyin_editor_core::screens::queue::PictureRequest,
    ) -> Result<reyin_editor_core::screens::queue::QueueItemRef, reyin_editor_core::screens::ApiError>;
    async fn remove(
        &self,
        item: reyin_editor_core::screens::queue::QueueItemRef,
    ) -> Result<(), reyin_editor_core::screens::ApiError>;
}

#[async_trait::async_trait(?Send)]
impl<T: reyin_editor_core::screens::queue::QueueApi + ?Sized> PictureSink for T {
    async fn add(
        &self,
        request: reyin_editor_core::screens::queue::PictureRequest,
    ) -> Result<reyin_editor_core::screens::queue::QueueItemRef, reyin_editor_core::screens::ApiError>
    {
        self.queue_add_picture(request).await
    }
    async fn remove(
        &self,
        item: reyin_editor_core::screens::queue::QueueItemRef,
    ) -> Result<(), reyin_editor_core::screens::ApiError> {
        self.queue_remove(item).await
    }
}

/// Why `add_all_or_none` kept nothing, and how many items it could not take out again.
#[derive(Debug)]
pub(crate) struct NotAdded {
    /// The first refusal.
    pub(crate) error: reyin_editor_core::screens::ApiError,
    /// Items kept before it that could not be removed again.
    pub(crate) left: usize,
}

impl NotAdded {
    /// The sentence to add after the refusal's own.
    pub(crate) fn outcome(&self) -> String {
        match self.left {
            0 => "Nothing was added.".to_string(),
            1 => "1 copy was already added and could not be removed: remove it in the queue."
                .to_string(),
            n => format!(
                "{n} copies were already added and could not be removed: remove them in the queue."
            ),
        }
    }
}

/// Keep every request or none: a Counter's copies are separate items, and a label queued
/// half-way would leave numbers the person did not ask to keep. On the first refusal the
/// items already kept are taken out again; any that cannot be are counted, never hidden.
pub(crate) async fn add_all_or_none<Q: PictureSink + ?Sized>(
    queue: &Q,
    requests: Vec<reyin_editor_core::screens::queue::PictureRequest>,
) -> Result<usize, NotAdded> {
    let mut kept = Vec::with_capacity(requests.len());
    for request in requests {
        match queue.add(request).await {
            Ok(item) => kept.push(item),
            Err(error) => {
                let mut left = 0;
                for item in kept {
                    if queue.remove(item).await.is_err() {
                        left += 1;
                    }
                }
                return Err(NotAdded { error, left });
            }
        }
    }
    Ok(kept.len())
}

/// Move the Counter past the numbers the queue now holds; the sentence to add to the note.
fn move_counter_on(editor: &mut Editor, reserved: Option<u32>) -> String {
    let Some(copies) = reserved else {
        return String::new();
    };
    match editor.advance_counters(copies) {
        Ok(()) => " The Counter continues after them.".to_string(),
        Err(e) => format!(" The Counter could not be moved on: {e}"),
    }
}

/// What a finished run does to the label and to the retry key. The Counter moves on by the
/// copies sent, so the next press (or the retry of the rest) continues after them; the retry
/// is then keyed to the picture the label shows after that, the first copy still unsent.
///
/// Returns the retry key (`None` when the label cannot be drawn after the advance, so no
/// retry is offered against a stale key) and a plain note when the Counter could not be
/// moved on (the key is then the original one: the label did not change).
fn close_run(
    editor: &mut Editor,
    end: one::RunEnd,
    printer_dpi: Option<u16>,
    key: impl Fn(&Rendered) -> CopyRequest,
    original: CopyRequest,
) -> (Option<CopyRequest>, Option<String>) {
    if end.advance == 0 || !editor.has_counter() {
        return (Some(original), None);
    }
    if let Err(e) = editor.advance_counters(end.advance) {
        let note = format!("Printed, but the counter could not be moved on: {e}");
        return (Some(original), Some(note));
    }
    (
        render(editor, printer_dpi).ok().map(|next| key(&next)),
        None,
    )
}

fn test_label(editor: &Editor, printer_dpi: Option<u16>) -> Result<Rendered, String> {
    let (w, l, _continuous) = test_label_dimensions(editor);
    render(&Editor::new(crate::test_label_document(w, l)), printer_dpi)
}

/// The size of a label in the user-facing form. A continuous label has no
/// length and must never show "0 mm" (H4).
pub(crate) fn size_label(width_um: i32, length_um: Option<i32>) -> String {
    let width = width_um as f64 / 1000.0;
    match length_um {
        Some(length) => format!("{width} × {} mm", length as f64 / 1000.0),
        None => format!("{width} mm wide, continuous"),
    }
}

/// The alt text of the real-size picture.
pub(crate) fn preview_alt_text(size_text: &str, dpi: u16) -> String {
    format!("Label to print, {size_text} at {dpi} dpi")
}

/// The actual dimensions of the built-in test label: the current width, and the
/// current length or a 30 mm test length for continuous stock. The bool says
/// whether the stock is continuous, so the UI can disclose the test length.
fn test_label_dimensions(editor: &Editor) -> (i32, i32, bool) {
    let size = &editor.document().media.size;
    let width = size.width.0;
    match size.length {
        Some(length) => (width, length.0.max(16_000), false),
        None => (width, 30_000, true),
    }
}

/// The selected printer name for headings and summaries: the name the chooser gives its row (the
/// device's own name, or the nickname it was saved with), else the name of its profile.
fn selected_printer(choice: &str, listed: &[PrinterEntry]) -> String {
    #[cfg(feature = "desktop")]
    if let Some(name) = listed_name(listed, choice)
        .or_else(|| listed_name(&crate::printer_picker::saved_rows(), choice))
    {
        return name;
    }
    #[cfg(not(feature = "desktop"))]
    let _ = listed;
    printer_display(choice)
}

/// The name of the row that stands for the chosen printer (the same transport and address).
#[cfg(feature = "desktop")]
fn listed_name(rows: &[PrinterEntry], choice: &str) -> Option<String> {
    rows.iter()
        .find(|row| crate::printer_picker::same_device(row, choice))
        .map(|row| row.name.clone())
}

/// Whether the last search listed the chosen printer. A search keeps its own
/// journal, so a Bluetooth printer comes back unresolved even when the choice
/// already names it; the row is matched by transport kind and address too. A
/// plain choice (no address) still falls back to the settings key.
pub(crate) fn printer_seen(entries: &[PrinterEntry], choice: &str) -> bool {
    // One validated rule: a choice whose profile was removed is not "seen", so
    // the screen opens the chooser and Print is disabled instead of offering a
    // dead target.
    if !crate::printer_picker::choice_is_usable(choice) {
        return false;
    }
    let wanted = prefs::printer_key(choice);
    entries.iter().any(|entry| {
        crate::printer_picker::same_device(entry, choice)
            || prefs::printer_key(&crate::printer_picker::encode_choice_for(entry)) == wanted
    })
}

/// The widest the chosen printer prints, when its profile says so.
fn printer_width_um(choice: &str) -> Option<i32> {
    let id = crate::print::discovery::profile_id_of(choice)?;
    let profile = reyin_profiles::Catalog::builtin().device(&id)?;
    let dpi = profile.media.resolutions.first().map(|d| d.x)?;
    (profile.media.max_width_dots > 0)
        .then(|| crate::printer_detect::printable_width_um(profile.media.max_width_dots, dpi))
}

/// The element id of the "Move inside margins" button.
const MOVE_INSIDE_ID: &str = "print-move-inside";

/// The printable-area line of the checks: its sentence, and the one action when content reaches
/// past the safe margin. After the action the parent re-reads the label, so the line turns to the
/// check mark by itself.
#[component]
fn AreaCheckLine(mut editor: Signal<Editor>, area: AreaCheck, printing: bool) -> Element {
    rsx! {
        li { class: if area.clean() { "ok" } else { "warn" },
            span { class: "check-mark", "aria-hidden": "true", if area.clean() { "✓" } else { "!" } }
            span { "{area.sentence()}" }
            if matches!(area, AreaCheck::PastMargin(..)) {
                button {
                    id: "{MOVE_INSIDE_ID}",
                    r#type: "button",
                    class: "tool",
                    disabled: printing,
                    onclick: move |_| {
                        crate::safe_area::move_inside(&mut editor.write());
                    },
                    "Move inside margins"
                }
            }
        }
    }
}

/// What the checks beside the label say: the QR module readouts, the printable-area
/// check and the text that had to shrink a lot, read from the same resolved labels
/// that are printed.
#[derive(Clone, Debug, PartialEq)]
struct LabelChecks {
    qr: Vec<realsize::ModuleReadout>,
    area: AreaCheck,
    /// Elements whose text had to shrink a lot, with the smallest size in points.
    small: Vec<(String, f32)>,
}

/// The queue job for a label as it is now: the picture that would be printed,
/// the printer, the copies and the adjustments that would be sent.
pub(crate) fn queue_job(
    editor: &Editor,
    printer_dpi: Option<u16>,
    choice: &str,
    copies: u32,
    adjust: Adjust,
    rendered: Rendered,
) -> reyin_editor_core::queue::NewJob {
    let document = editor.document();
    reyin_editor_core::queue::NewJob {
        name: document.name.clone(),
        printer: choice.to_string(),
        // Stored with the job: a print server is named by its address, never by a fetched name.
        printer_name: printer_display_stored(choice),
        width_um: rendered.width_um,
        // The picture carries 0 for continuous stock; the queue says "no length".
        length_um: (rendered.length_um > 0).then_some(rendered.length_um),
        dpi: reyin_editor_core::effective_dpi(document.media.dpi, printer_dpi).x,
        copies,
        options: reyin_editor_core::queue::JobOptions {
            extra_feed_um: adjust.extra_feed_um,
            shift_right_um: adjust.shift_right_um,
            shift_down_um: adjust.shift_down_um,
        },
        snapshot: rendered.png,
    }
}

/// What the Print screen says when the core queue is printing: a single label waits.
#[cfg(feature = "desktop")]
pub(crate) const QUEUE_PRINTING_SENTENCE: &str = "The queue is printing. Nothing was sent. Print again when it has finished, or pause the queue.";

/// What the Print screen says when it cannot learn whether the queue is printing. It refuses:
/// two jobs on one printer must never overlap, and a check that failed is not a "no".
#[cfg(feature = "desktop")]
pub(crate) const QUEUE_UNKNOWN_SENTENCE: &str = "Reyin could not tell whether the queue is printing, so nothing was sent. Try again in a moment.";

/// Why the host's core queue keeps the printer now, or `None` when it is free. A failed check
/// refuses too: a single label (or a calibration) and a queue release must never use the same
/// printer at once.
#[cfg(feature = "desktop")]
async fn queue_refusal() -> Option<&'static str> {
    let sending = match crate::host::installed_packs() {
        Some(apis) => apis.queue.queue_sending().await,
        None => Ok(false),
    };
    match sending {
        Ok(false) => None,
        Ok(true) => Some(QUEUE_PRINTING_SENTENCE),
        Err(_) => Some(QUEUE_UNKNOWN_SENTENCE),
    }
}

/// Whether the queue that owns this build is sending now, for the button rules. The desktop reads
/// the host's core queue (an item printing, or a release in flight); the web build reads its own
/// label queue. The send path re-checks the host asynchronously before it starts: this is the
/// button hint, not the one-sender guard.
fn queue_busy_now() -> bool {
    #[cfg(feature = "desktop")]
    {
        crate::screens::queue::workspace::CORE_SENDING()
    }
    #[cfg(not(feature = "desktop"))]
    {
        crate::print::web_queue::is_sending()
    }
}

/// The "View queue (…)" text from this build's queue owner.
fn queue_summary_now() -> String {
    #[cfg(feature = "desktop")]
    {
        let count = *crate::screens::queue::workspace::CORE_COUNT.read() as usize;
        crate::print::queue_drawer::queue_link_summary(count)
    }
    #[cfg(not(feature = "desktop"))]
    {
        crate::print::web_queue::summary()
    }
}

/// What the queue's storage says (the web build keeps the queue in the browser; the desktop's
/// core queue has its own storage and reports nothing here).
fn queue_storage_notice() -> String {
    #[cfg(feature = "desktop")]
    {
        String::new()
    }
    #[cfg(not(feature = "desktop"))]
    {
        crate::print::web_queue::storage_notice()
    }
}

/// Tell the queue that owns this build which label size is on the printer now: the core queue
/// on desktop (`queue_note_loaded`), the web owner otherwise.
async fn note_loaded(target: &str, width_um: i32, length_um: i32) {
    #[cfg(feature = "desktop")]
    if let Some(apis) = crate::host::installed_packs() {
        let _ = apis
            .queue
            .queue_note_loaded(target.to_string(), width_um, length_um)
            .await;
    }
    #[cfg(not(feature = "desktop"))]
    crate::print::web_queue::note_single_print(target, width_um, length_um);
}

/// Hand a kept label to the core queue (desktop): its picture items, all or none. Nothing
/// prints. Returns the sentence the Print screen shows.
#[cfg(feature = "desktop")]
pub(crate) async fn core_queue_add(
    queue: &dyn reyin_editor_core::screens::queue::QueueApi,
    jobs: Vec<reyin_editor_core::queue::NewJob>,
    contains_secrets: bool,
    added: &Added,
) -> String {
    let requests = jobs
        .into_iter()
        .map(|job| picture_request(job, contains_secrets))
        .collect();
    match add_all_or_none(queue, requests).await {
        Ok(kept) => {
            *crate::screens::queue::workspace::CORE_COUNT.write() += kept as u32;
            format!(
                "{}{}",
                added.sentence(),
                if contains_secrets {
                    " It has a Secret field, so it is kept only until Reyin closes."
                } else {
                    ""
                }
            )
        }
        Err(e) => format!("{} {}", queue_add_error(&e.error), e.outcome()),
    }
}

/// The title the queue shows for a kept label.
fn label_title(job: &reyin_editor_core::queue::NewJob) -> String {
    title_of(&job.name)
}

/// The label's own name as the queue title.
fn document_title(editor: &Editor) -> String {
    title_of(&editor.document().name)
}

fn title_of(name: &str) -> String {
    if name.trim().is_empty() {
        "Label".to_string()
    } else {
        name.trim().to_string()
    }
}

/// The picture item "Add to queue" hands the queue owner. `contains_secrets` is the label's
/// own `LabelDocument::has_secrets`: the desktop keeps such an item in memory only, and the web
/// build refuses it (a browser queue cannot keep a secret off storage).
fn picture_request(
    job: reyin_editor_core::queue::NewJob,
    contains_secrets: bool,
) -> reyin_editor_core::screens::queue::PictureRequest {
    let title = label_title(&job);
    reyin_editor_core::screens::queue::PictureRequest {
        png: job.snapshot,
        width_um: job.width_um,
        length_um: job.length_um.unwrap_or(0),
        dpi: u32::from(job.dpi),
        copies: job.copies,
        title,
        printer: job.printer,
        adjust: reyin_model::queue::PrintAdjust::new(
            job.options.extra_feed_um,
            job.options.shift_right_um,
            job.options.shift_down_um,
        ),
        secret_present: contains_secrets,
    }
}

/// Whether the label holds a secret, so the queue must keep it in memory only. The one place the
/// Print screen decides it.
fn label_has_secrets(editor: &Editor) -> bool {
    editor.document().has_secrets()
}

/// What the Print screen says when the core queue refused to keep a label. Each refusal says what
/// the person can do; a limit names the limit it hit.
#[cfg(feature = "desktop")]
fn queue_add_error(error: &reyin_editor_core::screens::ApiError) -> String {
    use reyin_editor_core::screens::ApiErrorKind;
    use reyin_editor_core::screens::queue::QueueLimitHit;
    match (error.kind, error.code) {
        (_, Some("printer_unknown")) => {
            "This printer cannot be queued. Search for printers, set it up if it needs a profile, and choose it again.".into()
        }
        (_, Some("printer_needs_setup")) => {
            "This printer needs setting up first. Set it up, then add the label again.".into()
        }
        (_, Some("printer_bluetooth_unsupported")) => {
            "The print queue cannot send to a Bluetooth printer yet. Use Print for this printer.".into()
        }
        (_, Some("queue_copies")) => {
            "Too many copies for the queue. Lower the copies and add the label again.".into()
        }
        (_, Some("queue_picture_bytes")) => {
            "The queue has no room for this label's picture. Remove some waiting items and add it again.".into()
        }
        (ApiErrorKind::Limit, code) => QueueLimitHit::of_code(code.unwrap_or_default())
            .map_or_else(
                || "The queue is full. Print or remove some items first.".into(),
                |limit| limit.sentence().to_string(),
            ),
        (ApiErrorKind::Busy, Some("data_dir_locked")) => {
            "Reyin's background service is using the data folder. Try again when it has finished.".into()
        }
        (kind, _) => kind.sentence().to_string(),
    }
}

/// The checks for the `copies` a press would print, or `None` when the label cannot
/// even be resolved (the drawing error says why). Only a Counter makes one copy
/// differ from another, so only then is more than the first resolved.
fn label_checks(editor: &Editor, printer_dpi: Option<u16>, copies: u32) -> Option<LabelChecks> {
    let dpi = reyin_editor_core::effective_dpi(editor.document().media.dpi, printer_dpi);
    let drawn = one::pictures_to_draw(editor.has_counter(), copies);
    // A later number that cannot be resolved is reported when it is drawn; the
    // first copy is still checked.
    let labels = crate::resolve_copies_at(editor, printer_dpi, drawn)
        .or_else(|_| crate::resolve_copies_at(editor, printer_dpi, 1))
        .ok()?;
    let doc = labels.first()?;
    let text = crate::preview::text_check(&labels);
    Some(LabelChecks {
        qr: realsize::qr_readouts(doc, dpi),
        area: one::area_check(doc, text.cut_off),
        small: text.small,
    })
}

/// When Print becomes able to act while the keyboard still rests on the
/// screen heading (where it was put because Print could not act yet), move it
/// to Print so Enter prints.
fn focus_print_if_waiting() {
    let _ = document::eval(
        "setTimeout(() => { const a = document.activeElement; if (a && a.id === 'print-one-title') { const b = document.getElementById('print-primary-action'); if (b && !b.disabled) b.focus(); } }, 0)",
    );
}

/// Put the keyboard on Print when it can act, else on the screen's heading, so
/// Cmd/Ctrl+P then Enter prints with a remembered printer.
pub(crate) fn focus_print_screen() {
    run_fixed_script(FOCUS_PRINT_SCREEN_JS);
}

/// Runs one of this screen's own scripts. It takes `&'static str` so that no text from a file, a
/// printer or a person can ever be the script.
fn run_fixed_script(script: &'static str) {
    #[cfg(test)]
    SCRIPTS_RUN.with(|run| run.borrow_mut().push(script));
    let _ = document::eval(script);
}

#[cfg(test)]
thread_local! {
    /// The scripts a test made the screen run, in order.
    static SCRIPTS_RUN: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The script of [`focus_print_screen`]: the focus, then the scroll of [`REVEAL_PRINTER_CHOOSER_JS`].
const FOCUS_PRINT_SCREEN_JS: &str = concat!(
    include_str!("print_focus.js"),
    include_str!("print_reveal.js")
);

/// An open printer chooser that the pinned bar covers (a phone, where the bar is about 190 px
/// tall) is scrolled up, by just enough to clear the bar and never past the chooser's own top.
/// The scrolling parent is the nearest ancestor that scrolls, since the shell scrolls inside
/// the page.
const REVEAL_PRINTER_CHOOSER_JS: &str = include_str!("print_reveal.js");

/// Scrolls the chooser into view after the person opened it with the printer button: the screen's
/// own entry script runs only when the screen is entered, so without this the list opens under
/// the pinned bar and the tap looks dead.
fn reveal_printer_chooser() {
    run_fixed_script(REVEAL_PRINTER_CHOOSER_JS);
}

pub(crate) fn focus_id(id: &'static str) {
    // Deferred, so a panel opened by the same press is mounted first.
    let _ = document::eval(&format!(
        "setTimeout(() => document.getElementById('{id}')?.focus(), 60)"
    ));
}

/// The bottom row of the Print screen: the one primary button, alone on the
/// right, and the reason when it cannot act.
#[component]
pub(crate) fn PrintFooter(
    /// Why Print is disabled, or `None` when it can send.
    block: Option<String>,
    on_print: EventHandler<()>,
    /// What sits at the bottom left (the queue controls).
    children: Element,
) -> Element {
    let blocked = block.is_some();
    rsx! {
        div { class: "print-one-bottom",
            // Always mounted, so a reason that appears later is announced.
            p {
                id: "print-block-reason",
                class: if blocked { "notice warn print-block" } else { "sr-only" },
                role: "status",
                "aria-live": "polite",
                "{block.clone().unwrap_or_default()}"
            }
            div { class: "print-one-foot",
                div { class: "print-foot-left", {children} }
                button {
                    id: "print-primary-action",
                    "data-testid": "print-send",
                    class: "primary print-go",
                    r#type: "button",
                    disabled: blocked,
                    "aria-describedby": if blocked { "print-block-reason" } else { "print-honest-note" },
                    onclick: move |_| on_print.call(()),
                    "Print"
                }
            }
            p { id: "print-honest-note", class: "hint print-honest", "Sent is not the same as printed: the result shows what the printer reported." }
        }
    }
}

/// What the Print screen keeps about the label it last printed.
#[derive(Clone, Copy)]
struct NewLabelState {
    copies: Signal<u32>,
    copies_text: Signal<String>,
    copies_note: Signal<String>,
    queue_note: Signal<String>,
    partial_print: Signal<Option<PartialPrint>>,
    status: Signal<PrintStatus>,
}

/// Notes and copies belong to the label that made them: a different label (New, Open, a
/// template) starts fresh. A job still going out keeps its copies and notes.
fn use_fresh_for_new_label(state: NewLabelState) {
    let NewLabelState {
        mut copies,
        mut copies_text,
        mut copies_note,
        mut queue_note,
        mut partial_print,
        mut status,
    } = state;
    use_effect(move || {
        let _ = crate::file_bar::LABEL_EPOCH();
        if status.peek().is_busy() {
            return;
        }
        copies.set(one::MIN_COPIES);
        copies_text.set(one::MIN_COPIES.to_string());
        copies_note.set(String::new());
        queue_note.set(String::new());
        partial_print.set(None);
        status.set(PrintStatus::idle());
    });
}

/// A finished result is cleared when the screen is left: the person has seen it. A failure is
/// kept, so is the result of a send that was still going out when they left (the screen is
/// only hidden, the send goes on): coming back must show how it ended and how many copies
/// went out, and nothing is sent again to find out.
fn use_wipe_seen_result_when_left(
    active: ReadSignal<bool>,
    mut status: Signal<PrintStatus>,
    mut copies_note: Signal<String>,
    mut partial_print: Signal<Option<PartialPrint>>,
) {
    let mut left_while_sending = use_signal(|| false);
    use_effect(move || {
        let current = status();
        if active() {
            left_while_sending.set(false);
            return;
        }
        if current.is_busy() {
            left_while_sending.set(true);
        }
        if current.wiped_while_away(*left_while_sending.peek()) {
            status.set(PrintStatus::idle());
            copies_note.set(String::new());
            partial_print.set(None);
        }
    });
}

/// A failure that choosing another printer cleared, kept with the printer it was for: choosing
/// that printer again brings it back, with its record of the copies already sent. Otherwise a
/// wrong tap on another printer, and back, would leave a screen that sends all the copies again.
struct ClearedFailure {
    printer: String,
    status: PrintStatus,
    note: String,
    partial: Option<PartialPrint>,
}

/// A failed result belongs to the job that failed, and its warning ("if a label is there, do not
/// send again") is for the person who has not yet decided what to do. It is cleared when that
/// person, on this screen, chooses another printer (and comes back if they choose that printer
/// again before anything newer happens), or when the queue finishes a run that began while this
/// failure was on this screen. It is never cleared by leaving the screen (see
/// [`use_wipe_seen_result_when_left`]), nor by a run that began elsewhere: they may not have read
/// it. A send of this screen itself is not a queue run: its own result replaces the old one.
fn use_clear_old_failure(
    active: ReadSignal<bool>,
    choice: ReadSignal<String>,
    queue_running: ReadSignal<bool>,
    mut status: Signal<PrintStatus>,
    mut copies_note: Signal<String>,
    mut partial_print: Signal<Option<PartialPrint>>,
) {
    let mut cleared = use_signal(|| None::<ClearedFailure>);
    // Anything newer than the stored failure (a send, another result) or another label makes it
    // stale: it comes back only to a screen that is still empty and still on the same label.
    use_effect(move || {
        if !matches!(status(), PrintStatus::Idle) {
            cleared.set(None);
        }
    });
    use_effect(move || {
        let _ = crate::file_bar::LABEL_EPOCH();
        cleared.set(None);
    });
    let mut forget = move || {
        status.set(PrintStatus::idle());
        copies_note.set(String::new());
        partial_print.set(None);
    };
    let mut chosen = use_signal(move || choice.peek().clone());
    use_effect(move || {
        let now = choice();
        let before = std::mem::replace(&mut *chosen.write(), now.clone());
        if before == now || !*active.peek() {
            return;
        }
        if matches!(*status.peek(), PrintStatus::Failed { .. }) {
            cleared.set(Some(ClearedFailure {
                printer: before,
                status: status.peek().clone(),
                note: copies_note.peek().clone(),
                partial: partial_print.write().take(),
            }));
            forget();
        } else if matches!(*status.peek(), PrintStatus::Idle)
            && partial_print.peek().is_none()
            && cleared.peek().as_ref().is_some_and(|c| c.printer == now)
            && let Some(back) = cleared.write().take()
        {
            status.set(back.status);
            copies_note.set(back.note);
            partial_print.set(back.partial);
        }
    });
    let mut was_running = use_signal(move || *queue_running.peek());
    // The failure that was in view on this screen when a queue run began.
    let mut began_with = use_signal(|| None::<PrintStatus>);
    use_effect(move || {
        let running = queue_running();
        if running == *was_running.peek() {
            return;
        }
        was_running.set(running);
        let in_view = Some(status.peek().clone())
            .filter(|shown| matches!(shown, PrintStatus::Failed { .. }) && *active.peek());
        if running {
            began_with.set(in_view);
        } else if let Some(old) = began_with.write().take() {
            // Only that same failure goes: a newer one of this screen's own send stays.
            if in_view == Some(old) {
                forget();
            }
        }
    });
}

#[component]
pub fn PrintTab(
    editor: Signal<Editor>,
    active: ReadSignal<bool>,
    library: Signal<(UserLibrary, Option<String>)>,
    #[props(default)] on_edit_design: Option<EventHandler<()>>,
    #[props(default)] on_done: Option<EventHandler<()>>,
    /// Opens the Batch workspace; None where there is no Batch (the web build).
    #[props(default)]
    on_batch: Option<EventHandler<()>>,
) -> Element {
    let mut choice = use_context::<crate::PrinterChoice>().0;
    // The app sets the resolution from the shared choice; this screen reads it.
    let printer_dpi = use_context::<crate::PrinterDpi>().0;
    let mut status = use_signal(PrintStatus::idle);
    let scanning = use_signal(|| false);
    let mut options_draft = use_signal(|| prefs::load_draft(&choice.peek()));
    let mut copies = use_signal(|| one::MIN_COPIES);
    let mut copies_text = use_signal(|| one::MIN_COPIES.to_string());
    let mut copies_note = use_signal(String::new);
    // A printed job whose printer could not be kept for next time: a note, never a
    // failure (the label did go out).
    let mut keep_note = use_signal(String::new);
    let mut printing_flag = use_signal(|| false);
    let mut live = use_signal(String::new);
    // The printer chooser is open on first use, when there is nothing to show.
    let mut picker_open = use_signal(|| !choice_ready(&choice.peek()));
    let mut settings_open = use_signal(|| false);
    // The printers the last search listed. `searched` is set only when a
    // search published its list: one that was stopped or discarded says nothing.
    let mut found = use_signal(Vec::<PrinterEntry>::new);
    let mut searched = use_signal(|| false);
    // How many copies the last press sent before it failed (a retry skips them),
    // and whether the user asked to stop between copies.
    let mut partial_print = use_signal(|| None::<PartialPrint>);
    let mut stop_requested = use_signal(|| false);
    let mut copies_running = use_signal(|| false);
    // "Calibrate for this roll" (Printer settings). While it runs, nothing prints.
    #[cfg(feature = "desktop")]
    let mut calibration = use_signal(calibrate::Step::default);
    // Whether a calibration runs (desktop only); reactive where it is read.
    let calibrating = move || {
        #[cfg(feature = "desktop")]
        {
            calibration().is_sending()
        }
        #[cfg(not(feature = "desktop"))]
        {
            false
        }
    };
    use_effect(move || printing_flag.set(status().is_busy() || calibrating()));
    // The web queue waits while this screen sends. The desktop host coordinates its own queue.
    #[cfg(not(feature = "desktop"))]
    use_effect(move || {
        let busy = status().is_busy();
        if *crate::print::web_queue::SCREEN_SENDING.peek() != busy {
            *crate::print::web_queue::SCREEN_SENDING.write() = busy;
        }
    });
    let queue_busy = queue_busy_now();
    let queue_summary = queue_summary_now();
    let mut queue_note = use_signal(String::new);
    // Each new sentence is scrolled to: it can appear below the fold of a stacked screen.
    let mut note_element = use_signal(|| None::<std::rc::Rc<MountedData>>);
    use_effect(move || {
        if queue_note.read().is_empty() {
            return;
        }
        if let Some(note) = note_element.peek().clone() {
            spawn(async move {
                let _ = note
                    .scroll_to_with_options(ScrollToOptions {
                        behavior: ScrollBehavior::Instant,
                        vertical: ScrollLogicalPosition::Center,
                        horizontal: ScrollLogicalPosition::Nearest,
                    })
                    .await;
            });
        }
    });
    // Opening the queue ends the "Added to the queue" note: what it says stops being true
    // once the person prints or removes the items there.
    use_effect(move || {
        if crate::print::queue_drawer::QUEUE_OPEN() && !queue_note.peek().is_empty() {
            queue_note.set(String::new());
        }
    });
    use_fresh_for_new_label(NewLabelState {
        copies,
        copies_text,
        copies_note,
        queue_note,
        partial_print,
        status,
    });
    // Each printer keeps its own settings: changing the printer loads them.
    use_effect(move || {
        let chosen = choice();
        options_draft.set(prefs::load_draft(&chosen));
    });
    // H5: one persistent polite region announces the selected target; the
    // picker itself announces discovery and profile changes.
    use_effect(move || {
        let chosen = choice();
        // A print server's printer name can arrive after the choice was made.
        let _ = listing_revision();
        live.set(if chosen.is_empty() {
            "No printer selected.".to_string()
        } else {
            format!("Selected {}.", selected_printer(&chosen, &found.read()))
        });
    });
    // A result is announced and its heading receives focus.
    use_effect(move || {
        if status().is_terminal() {
            status::focus_result_heading();
        }
    });
    // The Print screen is the active tab; the picker only polls while active.
    let initial_active = active();
    let mut active_flag = use_signal(move || initial_active);
    use_effect(move || {
        let now = active();
        if now && !*active_flag.peek() {
            focus_print_screen();
        }
        active_flag.set(now);
    });
    use_hook(focus_print_screen);
    use_wipe_seen_result_when_left(active, status, copies_note, partial_print);
    let queue_running = use_memo(queue_busy_now);
    use_clear_old_failure(
        active,
        choice.into(),
        queue_running.into(),
        status,
        copies_note,
        partial_print,
    );

    // Drawn only while this screen is showing, and only when the label changes.
    let label_memo = use_memo(move || {
        // Capture mode counts the render as pending work until its frame is committed.
        #[cfg(not(feature = "desktop"))]
        let _pending = crate::capture::pending_through_frame();
        active().then(|| render(&editor.read(), printer_dpi()))
    });
    let label = label_memo().unwrap_or_else(|| Err("Drawing…".to_string()));
    let checks_memo = use_memo(move || {
        if !active() {
            return None;
        }
        label_checks(&editor.read(), printer_dpi(), copies())
    });
    let checks = checks_memo().unwrap_or(LabelChecks {
        qr: Vec::new(),
        area: AreaCheck::Inside,
        small: Vec::new(),
    });
    // The Counter's numbers for the copies box: worked out again only when the label
    // (its fingerprint), the printer's resolution or the copies change, not on every render.
    let caption_key = use_memo(move || {
        (
            crate::file_bar::fingerprint(&editor.read()),
            printer_dpi(),
            copies(),
        )
    });
    let counter_caption_now = use_memo(move || {
        let (_, dpi, copies) = caption_key();
        counter_caption(&editor.peek(), dpi, copies)
    });
    let size_text = {
        let ed = editor.read();
        let s = &ed.document().media.size;
        size_label(s.width.0, s.length.map(|l| l.0))
    };
    let label_width_um = editor.read().document().media.size.width.0;
    let (test_width_um, test_length_um, test_continuous) = {
        let ed = editor.read();
        test_label_dimensions(&ed)
    };
    let test_size_text = size_label(test_width_um, Some(test_length_um));
    let dpi_text =
        reyin_editor_core::effective_dpi(editor.read().document().media.dpi, printer_dpi()).x;
    let preview_alt = preview_alt_text(&size_text, dpi_text);
    let chosen_now = choice.read().clone();
    let ready = choice_ready(&chosen_now);
    let transport = transport_of(&chosen_now);
    let support = options::support(transport, profile_ranges(&chosen_now));
    let options_note = options::note(transport, support);
    let fields = one::setting_fields(support);
    let settings_summary = options::summary_for(support, options_draft.read().sent_adjust(support));
    let bluetooth = cfg!(feature = "desktop") && choice_is_bluetooth(&chosen_now);
    let printing = status().is_busy() || calibrating();
    // Drawn again when a print server's printer name arrives (`print::server_printer`).
    let _ = listing_revision();
    let printer_name = selected_printer(&chosen_now, &found.read());
    let state = one::printer_state(PrinterFacts {
        // A chosen printer whose profile was removed is still "chosen" for the
        // state word: `seen` is false, so the chooser opens for a new profile.
        chosen: ready || (cfg!(feature = "desktop") && !chosen_now.is_empty()),
        simulator: chosen_now == SIM,
        cannot_ask: ready && crate::print::send::cannot_be_asked(&chosen_now),
        scanning: scanning(),
        // Compared by the printer's own name, never by how it was found (the
        // Bluetooth switch, the address), so a remembered printer is recognised.
        // A re-discovered device is matched by transport kind and address: the
        // search keeps its own journal, so a Bluetooth printer comes back
        // unresolved even when the choice already names it.
        seen: (cfg!(feature = "desktop") && searched())
            .then(|| printer_seen(&found.read(), &chosen_now)),
    });
    // A remembered printer the search did not find: open the chooser once, so
    // the printers that were found (and Search again) are in view.
    let not_seen = state == one::PrinterState::NotSeen;
    let mut not_seen_shown = use_signal(String::new);
    use_effect(use_reactive!(|(not_seen,)| {
        if not_seen && *not_seen_shown.peek() != *choice.peek() {
            not_seen_shown.set(choice.peek().clone());
            picker_open.set(true);
            settings_open.set(false);
        }
    }));
    let width_warning = one::width_warning(label_width_um, printer_width_um(&chosen_now));
    let dpi_warning = match (editor.read().document().media.dpi, printer_dpi()) {
        (reyin_model::media::DpiChoice::Fixed(d), Some(p)) if d.x != p => Some(format!(
            "This label is set to {} dpi but the printer is {p} dpi, so it will print at the wrong size. Choose Follow printer in Design unless you mean it.",
            d.x
        )),
        _ => None,
    };
    let block = one::print_block(&PrintInputs {
        printer_chosen: ready,
        draw_error: label.as_ref().err().map(String::as_str),
        qr: &checks.qr,
        area: &checks.area,
        copies_ok: one::copies_valid(&copies_text.read()),
        searching: scanning(),
        sending: printing,
        queue_running: queue_busy,
    });
    // Add to queue sends nothing, so a printer search does not stop it; a
    // missing printer or a failing check does. Nothing joins a queue that is
    // already printing: a new job needs its own press of Print all.
    let add_block = one::print_block(&PrintInputs {
        printer_chosen: ready,
        draw_error: label.as_ref().err().map(String::as_str),
        qr: &checks.qr,
        area: &checks.area,
        copies_ok: one::copies_valid(&copies_text.read()),
        searching: false,
        sending: false,
        queue_running: queue_busy,
    });
    let changed_retry = partial_print.read().as_ref().is_some_and(|partial| {
        !one::copies_valid(&copies_text.read())
            || label.as_ref().map_or(true, |rendered| {
                let request = CopyRequest::new(
                    &chosen_now,
                    copies(),
                    options_draft.read().sent_adjust(support),
                    rendered,
                );
                #[cfg(not(feature = "desktop"))]
                let request =
                    request.on_usb(crate::web_print::selected_usb_for(&chosen_now).as_ref());
                partial.sent_for(&request).is_none()
            })
    });
    let storage_problem = queue_storage_notice();
    let can_print = block.is_none();
    use_effect(use_reactive!(|(can_print,)| {
        if can_print && *active.peek() {
            focus_print_if_waiting();
        }
    }));
    let label_problem = label.is_err() || checks.qr.iter().any(|r| !r.meets()) || !checks.area.ok();
    // Printers > Print a test label: open the settings panel, where the test
    // label button is, and put the keyboard on it. Nothing is sent here.
    use_effect(move || {
        if !REQUEST_TEST() {
            return;
        }
        *REQUEST_TEST.write() = false;
        if choice_ready(&choice.peek()) {
            picker_open.set(false);
            settings_open.set(true);
            focus_id("print-test-label");
        } else {
            picker_open.set(true);
            focus_id("print-printer-select");
        }
    });

    let mut preset_name = use_signal(String::new);
    let mut preset_note = use_signal(String::new);
    // The setup just removed, so Remove can be undone.
    let mut removed_setup = use_signal(|| None::<PrinterPreset>);
    let saved = library.read().0.printer_presets.clone();

    let mut save_preset = move || {
        let feed = options_draft.read().feed_text.clone();
        let preset =
            make_printer_preset(&preset_name.read(), &choice.read(), &editor.read(), &feed);
        let Some(preset) = preset else {
            preset_note.set("Pick a printer first, then save.".into());
            return;
        };
        let mut lib = library.read().0.clone();
        let name = preset.name.trim().chars().take(80).collect::<String>();
        let replaced = lib.printer_presets.iter().any(|p| p.name == name);
        let result = lib
            .save_printer_preset(preset)
            .map_err(|e| e.to_string())
            .and_then(|_| crate::storage::save_library(&lib));
        match result {
            Ok(()) => {
                library.set((lib, None));
                preset_note.set(if replaced {
                    format!("Replaced your setup \"{name}\".")
                } else {
                    format!("Saved \"{name}\".")
                });
                preset_name.set(String::new());
            }
            Err(e) => preset_note.set(format!("Not saved: {e}")),
        }
    };

    // One press: the label (as many copies as asked) or one test label. Each
    // copy is the same one-label job, sent again; a failure stops the rest.
    let mut run = move |kind: JobKind, retry: bool| {
        if status.peek().is_busy() || calibrating() {
            return;
        }
        // A print makes an earlier Undo offer stale.
        crate::ui::toast::dismiss_actions();
        let test = kind.test();
        let target = choice.read().clone();
        let rendered = match kind {
            JobKind::Label => render(&editor.read(), printer_dpi()),
            JobKind::TestLabel => test_label(&editor.read(), printer_dpi()),
        };
        // The same rule as the Print button, checked again here so no path
        // (a retry, a key press) can send past a failing check or a search.
        if kind == JobKind::Label {
            // A retry prints only what is left, so only those numbers are checked.
            let sent = match partial_print.peek().as_ref() {
                Some(failed) if retry => failed.sent,
                _ => 0,
            };
            let checks = label_checks(&editor.read(), printer_dpi(), copies().saturating_sub(sent));
            let blocked = one::print_block(&PrintInputs {
                printer_chosen: choice_ready(&target),
                // A label that cannot be drawn is reported as its own result below.
                draw_error: None,
                qr: checks.as_ref().map_or(&[][..], |c| c.qr.as_slice()),
                area: checks.as_ref().map_or(&AreaCheck::Inside, |c| &c.area),
                copies_ok: one::copies_valid(&copies_text.peek()),
                searching: *scanning.peek(),
                sending: false,
                queue_running: queue_busy_now(),
            });
            if rendered.is_ok() && blocked.is_some() {
                return;
            }
        } else if !choice_ready(&target) || *scanning.peek() || queue_busy_now() {
            // The test label button is disabled in both cases.
            return;
        }
        let rendered = match rendered {
            Ok(rendered) => rendered,
            Err(e) => {
                if retry && partial_print.peek().is_some() {
                    return;
                }
                partial_print.set(None);
                copies_note.set(String::new());
                keep_note.set(String::new());
                status.set(PrintStatus::cannot_draw(e, test));
                return;
            }
        };
        let origin = origin_of(&target);
        let support = options::support(transport_of(&target), profile_ranges(&target));
        let adjust = options_draft.read().sent_adjust(support);
        let total = if test { 1 } else { copies() };
        let request = CopyRequest::new(&target, total, adjust, &rendered);
        #[cfg(feature = "desktop")]
        let calibrate_offered =
            calibrate::tracking_for(&target, editor.read().document().media.kind).is_some();
        #[cfg(not(feature = "desktop"))]
        let usb = crate::web_print::selected_usb_for(&target);
        #[cfg(not(feature = "desktop"))]
        let request = request.on_usb(usb.as_ref());
        let already_sent = if retry {
            let failed = partial_print.peek();
            match failed.as_ref() {
                Some(old) => match old.sent_for(&request) {
                    Some(sent) => sent,
                    None => return,
                },
                None => 0,
            }
        } else {
            partial_print.set(None);
            0
        };
        if already_sent == 0 {
            copies_note.set(String::new());
            keep_note.set(String::new());
        }
        stop_requested.set(false);
        let mut copy_run = one::CopyRun::new(total, already_sent);
        // The labels of the copies still to send, from the label as it is now (a retry
        // continues from the numbers after the copies already sent). A label without a
        // Counter is resolved once and its picture sent for every copy. A Counter's
        // pictures are drawn one at a time as their copy is sent, so a long run does not
        // hold the screen (there is no worker thread to draw them on in the browser).
        let labels = if test {
            Vec::new()
        } else {
            let left = copy_run.total - copy_run.sent;
            let drawn = one::pictures_to_draw(editor.read().has_counter(), left);
            match crate::resolve_copies_at(&editor.read(), printer_dpi(), drawn) {
                Ok(labels) => labels,
                Err(e) => {
                    if retry && partial_print.peek().is_some() {
                        return;
                    }
                    partial_print.set(None);
                    copies_note.set(String::new());
                    keep_note.set(String::new());
                    status.set(PrintStatus::cannot_draw(e, test));
                    return;
                }
            }
        };
        let first_png: std::sync::Arc<[u8]> = rendered.png.as_slice().into();
        if !test {
            // The result takes the place of the open panels.
            picker_open.set(false);
            settings_open.set(false);
        }
        copies_running.set(copy_run.total > 1);
        status.set(PrintStatus::Sending { test, origin });
        spawn(async move {
            let mut last = PrintStatus::idle();
            // Desktop: one sender per printer. The core queue's release refuses while this
            // run is counted, and this run does not start while the queue is printing.
            #[cfg(feature = "desktop")]
            let _one_sender = crate::print::wire::SendInFlight::start();
            #[cfg(feature = "desktop")]
            if let Some(sentence) = queue_refusal().await {
                copies_running.set(false);
                status.set(PrintStatus::failed(sentence.to_string(), test, origin));
                return;
            }
            // Each copy goes through `send`, which waits for printer searches
            // to end and holds the transports until the copy returns.
            while copy_run.wants_more() {
                copies_note.set(copy_run.progress());
                let index = copy_run.picture_index(already_sent, labels.len());
                let png = if index == 0 {
                    first_png.clone()
                } else {
                    match crate::render_print_png(&labels[index]) {
                        Ok(png) => png.into(),
                        Err(e) => {
                            last = PrintStatus::failed(e, test, origin);
                            copy_run.copy_failed();
                            continue;
                        }
                    }
                };
                let result = send(
                    target.clone(),
                    png,
                    rendered.width_um,
                    rendered.length_um,
                    adjust,
                    #[cfg(feature = "desktop")]
                    calibrate_offered,
                    #[cfg(not(feature = "desktop"))]
                    usb.as_ref(),
                )
                .await;
                last = match result {
                    Ok(result) => PrintStatus::from_send(result, test),
                    Err(e) => PrintStatus::failed(e, test, origin),
                };
                if matches!(last, PrintStatus::Failed { .. }) {
                    copy_run.copy_failed();
                } else {
                    copy_run.copy_sent();
                    if *stop_requested.peek() {
                        copy_run.stop();
                    }
                }
            }
            if copy_run.sent > already_sent {
                if !prefs::save_last_printer(&target) {
                    keep_note.set(PRINTED_NOT_KEPT_SENTENCE.to_string());
                } else {
                    keep_note.set(String::new());
                }
                // The queue's roll question starts from what was really sent.
                if !test {
                    note_loaded(&target, rendered.width_um, rendered.length_um).await;
                }
            }
            let end = copy_run.end(already_sent);
            // A Counter moves on by the copies sent now, so the next press (or the retry
            // of the rest) continues after them. The retry is then keyed to the picture
            // the label shows after that: the first copy still unsent.
            let mut request = Some(request);
            let mut counter_note = None;
            if !test {
                let key = |next: &Rendered| {
                    let key = CopyRequest::new(&target, total, adjust, next);
                    #[cfg(not(feature = "desktop"))]
                    let key = key.on_usb(usb.as_ref());
                    key
                };
                let closed = close_run(
                    &mut editor.write(),
                    end,
                    printer_dpi(),
                    key,
                    request.take().expect("the request is set"),
                );
                (request, counter_note) = closed;
            }
            partial_print.set(request.filter(|_| end.resume_sent > 0).map(|request| {
                PartialPrint {
                    request,
                    sent: end.resume_sent,
                }
            }));
            copies_running.set(false);
            copies_note.set(match counter_note {
                Some(note) => format!("{} {note}", copy_run.summary()).trim().to_string(),
                None => copy_run.summary(),
            });
            status.set(last.of_last_copy(total));
        });
    };

    // Calibrate the chosen printer for the loaded roll, after the confirmation. The same
    // one-sender rules as a print: nothing else prints, searches or releases the queue meanwhile.
    // The one-sender guard is taken here, before the queue check (as a print does), and held
    // by the calibration until the printer is idle again.
    #[cfg(feature = "desktop")]
    let mut start_calibration = move |tracking| {
        if status.peek().is_busy() || calibrating() || *scanning.peek() || queue_busy_now() {
            return;
        }
        let target = choice.read().clone();
        calibration.set(calibrate::Step::Sending);
        spawn(async move {
            let one_sender = crate::print::wire::SendInFlight::start();
            if let Some(sentence) = queue_refusal().await {
                let refused = crate::real_print::CalibrateError::NotSent(sentence.to_string());
                calibration.set(calibrate::finished(target, Err(refused)));
                return;
            }
            calibration.set(calibrate::calibrate(target, tracking, one_sender).await);
        });
    };
    // Printer settings' calibration action, for the label's own stock (desktop only).
    #[cfg(feature = "desktop")]
    let calibrate_section =
        match calibrate::tracking_for(&chosen_now, editor.read().document().media.kind) {
            Some(tracking) => rsx! {
                calibrate::CalibrateRoll {
                    step: calibration,
                    choice: chosen_now.clone(),
                    blocked: status().is_busy() || scanning() || queue_busy,
                    on_confirm: move |_| start_calibration(tracking),
                }
            },
            None => rsx! {},
        };
    #[cfg(not(feature = "desktop"))]
    let calibrate_section = rsx! {};

    // Keep the label for later: the picture as it is now, this printer, these
    // copies and these settings. Nothing is sent.
    let mut add_to_queue = move || {
        crate::ui::toast::dismiss_actions();
        // Emptied first, so a repeated sentence can be announced again once a render falls between.
        queue_note.set(String::new());
        let target = choice.read().clone();
        let checks = label_checks(&editor.read(), printer_dpi(), copies());
        let rendered = render(&editor.read(), printer_dpi());
        let blocked = one::print_block(&PrintInputs {
            printer_chosen: choice_ready(&target),
            draw_error: rendered.as_ref().err().map(String::as_str),
            qr: checks.as_ref().map_or(&[][..], |c| c.qr.as_slice()),
            area: checks.as_ref().map_or(&AreaCheck::Inside, |c| &c.area),
            copies_ok: one::copies_valid(&copies_text.peek()),
            searching: false,
            sending: false,
            queue_running: queue_busy_now(),
        });
        if let Some(reason) = blocked {
            queue_note.set(reason);
            return;
        }
        let Ok(rendered) = rendered else { return };
        let support = options::support(transport_of(&target), profile_ranges(&target));
        let (jobs, range) = match queue_jobs(
            &editor.read(),
            printer_dpi(),
            &target,
            copies(),
            options_draft.read().sent_adjust(support),
            rendered,
        ) {
            Ok(made) => made,
            Err(e) => {
                queue_note.set(format!(
                    "The label could not be drawn, so nothing was added: {e}"
                ));
                return;
            }
        };
        let added = Added {
            title: document_title(&editor.read()),
            copies: copies(),
            numbered: jobs.len() > 1,
            range,
        };
        // A Counter's numbers sit in the queue now: the label moves on past them, so the next
        // label queued continues after them instead of repeating them.
        let reserved = (jobs.len() > 1).then_some(jobs.len() as u32);
        // Desktop: the core queue is the one queue (D2).
        #[cfg(feature = "desktop")]
        {
            let secrets = label_has_secrets(&editor.read());
            match crate::host::installed_packs() {
                Some(apis) => {
                    spawn(async move {
                        let mut text = core_queue_add(&*apis.queue, jobs, secrets, &added).await;
                        if text.starts_with("Added to the queue") {
                            text.push_str(&move_counter_on(&mut editor.write(), reserved));
                        }
                        queue_note.set(text);
                    });
                }
                None => {
                    queue_note.set(
                        "The print queue is not available in this build. Nothing was sent."
                            .to_string(),
                    );
                }
            }
        }
        // Web: the browser owner of the contract (D2, P4). A label with a Secret field is
        // refused before it reaches the queue; the queue never stores a secret.
        #[cfg(not(feature = "desktop"))]
        {
            let secrets = label_has_secrets(&editor.read());
            let requests = jobs
                .into_iter()
                .map(|job| picture_request(job, secrets))
                .collect();
            spawn(async move {
                let mut text =
                    match crate::print::web_queue::add_to_queue(requests, secrets, &added).await {
                        Ok(text) | Err(text) => text,
                    };
                if text.starts_with("Added to the queue") {
                    text.push_str(&move_counter_on(&mut editor.write(), reserved));
                }
                queue_note.set(text);
            });
        }
    };

    let scale = crate::view_scale::UI_SCALE();
    let guard = realsize::guard_of(editor.read().document());
    let test_note = if test_continuous {
        format!(
            "The test label is built in: {test_size_text} at {dpi_text} dpi (30 mm test length on continuous stock). It never changes your label."
        )
    } else {
        format!(
            "The test label is built in: {test_size_text} at {dpi_text} dpi. It never changes your label."
        )
    };
    let mut set_copies = move |next: u32| {
        copies.set(next);
        copies_text.set(next.to_string());
    };
    let mut set_field = move |field: SettingField, text: String| {
        {
            let mut draft = options_draft.write();
            match field {
                SettingField::ExtraFeed => draft.feed_text = text,
                SettingField::ShiftRight => draft.shift_right_text = text,
                SettingField::ShiftDown => draft.shift_down_text = text,
            }
        }
        prefs::save_draft(&choice.peek(), &options_draft.peek());
    };

    // The paper the label is printed on (P-19; display only).
    let (paper_style, paper_bg, paper_warn) =
        crate::paper_picker::paper_view(editor.read().document(), "var(--canvas-surface)");
    let paper_note = crate::paper_picker::preview_note(&paper_style);
    rsx! {
        div { class: "print-one",
            p { class: "sr-only", role: "status", "aria-live": "polite", "aria-atomic": "true", "{live}" }
            section { class: "print-one-preview", "aria-labelledby": "print-one-title",
                div { class: "print-one-head",
                    h2 { id: "print-one-title", tabindex: "-1", "Real size" }
                    span { class: "print-one-size", "{size_text} at {dpi_text} dpi" }
                }
                match &label {
                    Ok(rendered) => rsx! {
                        LabelPreview { rendered: rendered.clone(), alt: preview_alt.clone(), guard, scale, paper_bg: paper_bg.clone(), ink_css: paper_style.ink_css() }
                        p { class: "hint paper-shown",
                            "Shown on: {paper_style.name} ({paper_note})"
                            if let Some(edit) = on_edit_design {
                                " \u{b7} "
                                button {
                                    r#type: "button",
                                    class: "link",
                                    onclick: move |_| {
                                        edit.call(());
                                        crate::paper_picker::open_picker();
                                    },
                                    "Change"
                                }
                            }
                        }
                    },
                    Err(e) => rsx! {
                        p { class: "notice warn", role: "alert", "This label cannot be drawn yet: {e}" }
                    },
                }
                ul { class: "print-checks", "aria-label": "Label checks",
                    if paper_warn {
                        li { class: "warn",
                            span { class: "check-mark", "aria-hidden": "true", "!" }
                            span { "{crate::paper_picker::LOW_CONTRAST_WARNING}" }
                        }
                    }
                    for r in checks.qr.iter() {
                        li { key: "{r.element}", class: if r.meets() { "ok" } else { "warn" },
                            span { class: "check-mark", "aria-hidden": "true", if r.meets() { "✓" } else { "!" } }
                            span { "{r.sentence()}" }
                        }
                    }
                    if label.is_ok() {
                        AreaCheckLine { editor, area: checks.area.clone(), printing }
                    }
                    if let Some(text) = one::small_text_notice(&checks.small) {
                        li { class: "warn",
                            span { class: "check-mark", "aria-hidden": "true", "!" }
                            span { "{text}" }
                        }
                    }
                    if let Some(text) = &width_warning {
                        li { class: "warn",
                            span { class: "check-mark", "aria-hidden": "true", "!" }
                            span { "{text}" }
                        }
                    }
                    if let Some(text) = &dpi_warning {
                        li { class: "warn",
                            span { class: "check-mark", "aria-hidden": "true", "!" }
                            span { "{text}" }
                        }
                    }
                }
                if label_problem {
                    if let Some(edit) = on_edit_design {
                        button { r#type: "button", disabled: printing, onclick: move |_| edit.call(()), "Edit in Design" }
                    }
                }
                p { class: "hint print-one-approx", "{realsize::approx_note(scale)} {realsize::guard_note(guard)}" }
            }
            section { class: "print-one-side", "aria-label": "Printer and copies",
                div { class: "field",
                    span { class: "field-label", id: "print-printer-label", "Printer" }
                    button {
                        id: "print-printer-select",
                        "data-testid": "print-printer",
                        class: "printer-select",
                        r#type: "button",
                        disabled: printing,
                        "aria-labelledby": "print-printer-label print-printer-value",
                        "aria-expanded": if picker_open() { "true" } else { "false" },
                        "aria-controls": "print-printer-panel",
                        onclick: move |_| {
                            let open = !picker_open();
                            picker_open.set(open);
                            if open {
                                settings_open.set(false);
                                reveal_printer_chooser();
                            }
                        },
                        span { id: "print-printer-value", class: "printer-select-value",
                            if ready {
                                span { class: "printer-select-name", "{printer_name}" }
                                span { class: "printer-select-dot", "aria-hidden": "true", " · " }
                                span { class: "{state.class()}", title: "As of the last search for printers", "{state.word()}" }
                            } else {
                                span { class: "printer-select-name", "Choose a printer" }
                            }
                        }
                        ChevronDown {}
                    }
                }
                // Kept mounted so the search and the hot-plug watch keep running
                // while the chooser is folded away.
                div {
                    id: "print-printer-panel",
                    class: "print-pop",
                    role: "group",
                    "aria-label": "Choose a printer",
                    hidden: !picker_open(),
                    onkeydown: move |e| {
                        if e.key() == Key::Escape {
                            e.stop_propagation();
                            picker_open.set(false);
                            focus_id("print-printer-select");
                        }
                    },
                    if !ready {
                        p { class: "hint", "Choose the printer for this label. It is remembered for next time." }
                    }
                    PrinterPicker {
                        choice,
                        printing: printing_flag,
                        scanning,
                        id_prefix: "print",
                        active: active_flag,
                        auto_scan: true,
                        on_setup_device: Some(EventHandler::new(move |entry: PrinterEntry| {
                            open_standalone_setup(Some(entry));
                        })),
                        on_found: Some(EventHandler::new(move |list: Vec<PrinterEntry>| {
                            found.set(list);
                            searched.set(true);
                        })),
                    }
                    {not_listed_hint("print-printer-limits")}
                    details { class: "print-save",
                        summary { "Saved setups ({saved.len()})" }
                        p { class: "hint", "A setup remembers the printer, the label size and the extra feed." }
                        for p in saved {
                            div { key: "{p.name}", class: "printer saved",
                                div { class: "printer-main",
                                    span { class: "printer-copy",
                                        b { "{p.name}" }
                                        small { "{p.printer_name} — {preset_size_text(&p)}, feed {p.extra_feed.0 as f64 / 1000.0} mm" }
                                    }
                                }
                                div { class: "printer-actions",
                                    button { r#type: "button", disabled: printing, "aria-label": "Use the setup {p.name}", onclick: {
                                        let p = p.clone();
                                        move |_| {
                                            let applied = apply_printer_preset(&mut editor.write(), &p);
                                            if applied {
                                                // The setup's feed becomes that printer's setting.
                                                let mut draft = prefs::load_draft(&p.printer);
                                                draft.feed_text = format!("{}", p.extra_feed.0 as f64 / 1000.0);
                                                prefs::save_draft(&p.printer, &draft);
                                                options_draft.set(draft);
                                                choice.set(p.printer.clone());
                                                preset_note.set(format!("Applied \"{}\". Undo brings the old label size back; the printer's feed setting stays.", p.name));
                                            } else {
                                                preset_note.set("This setup's label size is not valid.".into());
                                            }
                                        }
                                    }, "Use" }
                                    button { r#type: "button", disabled: printing, "aria-label": "Remove the setup {p.name}", onclick: {
                                        let name = p.name.clone();
                                        move |_| {
                                            let mut lib = library.read().0.clone();
                                            let gone = lib.printer_presets.iter().find(|p| p.name == name).cloned();
                                            if lib.remove_printer_preset(&name) {
                                                match crate::storage::save_library(&lib) {
                                                    Ok(()) => {
                                                        library.set((lib, None));
                                                        removed_setup.set(gone);
                                                        preset_note.set(format!("Removed \"{name}\"."));
                                                    }
                                                    Err(e) => preset_note.set(format!("Not removed: {e}")),
                                                }
                                            }
                                        }
                                    }, "Remove" }
                                }
                            }
                        }
                        if removed_setup().is_some() {
                            button {
                                r#type: "button",
                                onclick: move |_| {
                                    let Some(p) = removed_setup() else { return };
                                    let name = p.name.clone();
                                    let mut lib = library.read().0.clone();
                                    if lib.printer_presets.iter().any(|q| q.name == name) {
                                        removed_setup.set(None);
                                        preset_note.set(format!("A setup called \"{name}\" exists again, so nothing was restored."));
                                        return;
                                    }
                                    let result = lib
                                        .save_printer_preset(p)
                                        .map_err(|e| e.to_string())
                                        .and_then(|_| crate::storage::save_library(&lib));
                                    match result {
                                        Ok(()) => {
                                            library.set((lib, None));
                                            removed_setup.set(None);
                                            preset_note.set(format!("Put back \"{name}\"."));
                                        }
                                        Err(e) => preset_note.set(format!("Not restored: {e}")),
                                    }
                                },
                                "Undo remove of {removed_setup().map(|p| p.name).unwrap_or_default()}"
                            }
                        }
                        label { class: "hint", r#for: "setup-name", "Save the current printer and label size as a setup" }
                        input {
                            id: "setup-name",
                            placeholder: "Setup name",
                            maxlength: "80",
                            value: "{preset_name}",
                            oninput: move |e| preset_name.set(e.value()),
                        }
                        div { class: "actions",
                            button { r#type: "button", disabled: printing, onclick: move |_| save_preset(), "Save setup" }
                        }
                        if !preset_note.read().is_empty() {
                            p { class: "hint", role: "status", "{preset_note}" }
                        }
                    }
                    div { class: "print-pop-actions",
                        span { class: "print-spacer" }
                        button {
                            r#type: "button",
                            onclick: move |_| {
                                picker_open.set(false);
                                focus_id("print-printer-select");
                            },
                            "Done"
                        }
                    }
                }
                div { class: "print-copies-row",
                    Stepper {
                        id: "print-copies".to_string(),
                        label: "Copies".to_string(),
                        value: copies_text(),
                        disabled: printing,
                        error: if one::copies_valid(&copies_text.read()) { String::new() } else { one::COPIES_ERROR.to_string() },
                        on_input: move |text: String| {
                            copies.set(one::copies_from_text(&text));
                            copies_text.set(text);
                        },
                        on_step: move |delta: i32| set_copies(one::step_copies(copies(), delta)),
                    }
                    button {
                        id: "print-settings-button",
                        class: "print-settings-button",
                        r#type: "button",
                        disabled: !ready || printing,
                        title: if ready { "The driver settings of this printer" } else { "Choose a printer first" },
                        "aria-expanded": if settings_open() && ready { "true" } else { "false" },
                        "aria-controls": if settings_open() && ready { Some("print-settings-panel") } else { None },
                        onclick: move |_| {
                            let open = !settings_open();
                            settings_open.set(open);
                            if open {
                                picker_open.set(false);
                            }
                        },
                        Settings {}
                        span { "Printer settings" }
                    }
                }
                if let Some(caption) = counter_caption_now() {
                    p { class: "hint print-counter-numbers", "{caption}" }
                }
                if ready && support.any() {
                    p { class: "hint print-settings-summary", "Settings for this printer: {settings_summary}." }
                }
                if settings_open() && ready {
                    div {
                        id: "print-settings-panel",
                        class: "print-pop",
                        role: "group",
                        "aria-labelledby": "print-settings-title",
                        onkeydown: move |e| {
                            if e.key() == Key::Escape {
                                e.stop_propagation();
                                settings_open.set(false);
                                focus_id("print-settings-button");
                            }
                        },
                        h3 { id: "print-settings-title", class: "print-pop-title", "Printer settings" }
                        p { class: "hint print-pop-printer", "{printer_name}" }
                        if !fields.is_empty() {
                            div { class: "print-settings-grid",
                                for field in fields.iter().copied() {
                                    SettingInput {
                                        key: "{field:?}",
                                        field,
                                        value: match field {
                                            SettingField::ExtraFeed => options_draft.read().feed_text.clone(),
                                            SettingField::ShiftRight => options_draft.read().shift_right_text.clone(),
                                            SettingField::ShiftDown => options_draft.read().shift_down_text.clone(),
                                        },
                                        on_input: move |text: String| set_field(field, text),
                                    }
                                }
                            }
                        }
                        if !options_note.is_empty() {
                            p { class: if support.any() { "notice" } else { "hint" }, "{options_note}" }
                        }
                        if bluetooth {
                            p { class: "notice warn", "{options::BLUETOOTH_NOTE}" }
                        }
                        p { class: "hint", "{test_note}" }
                        div { class: "print-pop-actions",
                            button {
                                id: "print-test-label",
                                r#type: "button",
                                disabled: printing || scanning() || queue_busy,
                                title: if queue_busy { Some("Wait for the print queue or pause it first") } else if scanning() { Some("Wait for the printer search to end") } else { None },
                                onclick: move |_| run(JobKind::TestLabel, false),
                                "Print a test label"
                            }
                            button {
                                class: "ghost",
                                r#type: "button",
                                disabled: printing,
                                onclick: move |_| open_standalone_setup(None),
                                "Set up another printer…"
                            }
                        }
                        {calibrate_section}
                        div { class: "print-pop-actions",
                            span { class: "print-spacer" }
                            button {
                                r#type: "button",
                                onclick: move |_| {
                                    settings_open.set(false);
                                    focus_id("print-settings-button");
                                },
                                "Done"
                            }
                        }
                        p { class: "hint", "Only the settings this printer supports are shown. They are remembered per printer." }
                    }
                }
                ResultBlock {
                    status: status(),
                    on_print_another: move |_| {
                        let next = status().dismiss();
                        status.set(next);
                        copies_note.set(String::new());
                        status::focus_primary_print();
                    },
                    on_done: move |_| {
                        status.set(PrintStatus::idle());
                        copies_note.set(String::new());
                        partial_print.set(None);
                        if let Some(done) = on_done { done.call(()); }
                        status::focus_mode_button();
                    },
                    on_retry: (!changed_retry).then(|| EventHandler::new(move |()| {
                        let test = status().test();
                        run(if test { JobKind::TestLabel } else { JobKind::Label }, true);
                    })),
                    on_dismiss: move |_| {
                        let next = status().dismiss();
                        status.set(next);
                        copies_note.set(String::new());
                        status::focus_primary_print();
                    },
                    on_edit_design: move |_| {
                        status.set(PrintStatus::idle());
                        copies_note.set(String::new());
                        if let Some(edit) = on_edit_design { edit.call(()); }
                        status::focus_mode_button();
                    },
                }
                if !copies_note.read().is_empty() {
                    p { class: "hint print-copies-note", role: "status", "{copies_note}" }
                }
                if !printing && changed_retry {
                    p { class: "hint", role: "status", "{CHANGED_RETRY_SENTENCE}" }
                }
                if !keep_note.read().is_empty() {
                    p { class: "hint print-keep-note", role: "status", "{keep_note}" }
                }
                // Here and not in the pinned bar, which it would make tall on a phone.
                // Always mounted, so each sentence that appears is announced.
                p {
                    class: if queue_note.read().is_empty() { "sr-only" } else { "hint print-queue-note" },
                    role: "status",
                    onmounted: move |e| note_element.set(Some(e.data())),
                    "{queue_note}"
                }
                if printing && copies_running() {
                    button {
                        id: "print-stop-copies",
                        r#type: "button",
                        disabled: stop_requested(),
                        onclick: move |_| stop_requested.set(true),
                        if stop_requested() { "Stopping after this copy…" } else { "Stop after this copy" }
                    }
                }
            }
            // A direct child of the screen grid, so it stays in reach when the
            // screen stacks and scrolls on a narrow window.
            PrintFooter {
                block: block.clone(),
                on_print: move |_| run(JobKind::Label, false),
                button {
                    id: "print-add-queue",
                    r#type: "button",
                    disabled: add_block.is_some(),
                    title: add_block.clone().unwrap_or_else(|| "Keep this label, printer, copies and settings for later".to_string()),
                    onclick: move |_| add_to_queue(),
                    "Add to queue"
                }
                button {
                    id: "print-view-queue",
                    class: "link queue-trigger",
                    r#type: "button",
                    "aria-haspopup": "dialog",
                    onclick: move |_| crate::print::queue_drawer::open_drawer(),
                    "View queue ({queue_summary})"
                }
                BatchLink { on_batch }
                if !storage_problem.is_empty() {
                    p { class: "notice warn print-queue-note", role: "alert", "{storage_problem}" }
                }
            }
        }
    }
}

/// The Print screen's way into Batch: the natural place to look for it now that
/// the toolbar has no Print menu (S25). Drawn only where Batch exists.
#[component]
pub(crate) fn BatchLink(on_batch: Option<EventHandler<()>>) -> Element {
    let Some(open) = on_batch else {
        return rsx! {};
    };
    rsx! {
        button {
            id: "print-batch-link",
            class: "link",
            r#type: "button",
            onclick: move |_| open.call(()),
            "Batch print from data\u{2026}"
        }
    }
}

/// One field of the Printer settings panel.
#[component]
fn SettingInput(field: SettingField, value: String, on_input: EventHandler<String>) -> Element {
    let (id, label, min, max, hint) = match field {
        SettingField::ExtraFeed => (
            "extra-feed",
            "Extra feed",
            "0",
            "5",
            "0 to 5 mm. Raise it if labels stop too short to tear off.",
        ),
        SettingField::ShiftRight => (
            "shift-right",
            "Shift right",
            "0",
            "20",
            "0 to 20 mm, for a printer that prints off-centre.",
        ),
        SettingField::ShiftDown => (
            "shift-down",
            "Shift down",
            "-20",
            "20",
            "-20 to 20 mm, for a printer that prints off-centre.",
        ),
    };
    rsx! {
        label { class: "field", r#for: "{id}",
            span { class: "field-label", "{label}" }
            span { class: "field-control",
                input {
                    id: "{id}",
                    r#type: "number",
                    min: "{min}",
                    max: "{max}",
                    step: "0.5",
                    value: "{value}",
                    "aria-describedby": "{id}-hint",
                    oninput: move |e| on_input.call(e.value()),
                }
                span { class: "field-unit", "mm" }
            }
            span { id: "{id}-hint", class: "field-hint", "{hint}" }
        }
    }
}

/// The label image at true millimetres, with its ruler and margin guard. With `bare` the picture
/// has neither (a drawing of a label that is not the one to print, in the batch step), and
/// `group_label` names the group for a screen reader.
#[component]
pub(crate) fn LabelPreview(
    rendered: Rendered,
    alt: String,
    guard: realsize::Guard,
    scale: u32,
    #[props(default = "var(--canvas-surface)".to_string())] paper_bg: String,
    #[props(default)] ink_css: &'static str,
    #[props(default)] bare: bool,
    #[props(default = "Real-size label preview")] group_label: &'static str,
) -> Element {
    let src = format!("data:image/png;base64,{}", base64_png(&rendered.png));
    let (width_mm, length_mm) = realsize::true_size_mm(
        rendered.width_um,
        rendered.length_um,
        realsize::png_size(&rendered.png),
    );
    let w = realsize::mm_to_px(width_mm, scale);
    let h = realsize::mm_to_px(length_mm, scale);
    let rendering = realsize::image_rendering(
        realsize::png_size(&rendered.png).map_or(0, |(iw, _)| iw),
        // The drawn width is the zoomed shell's, which the caller's `scale` may exceed.
        w * f64::from(crate::view_scale::UI_SCALE().max(1)) / 100.0,
    );
    let ticks = realsize::ruler_ticks(width_mm);
    let (top, right) = (
        realsize::mm_to_px(guard.top, scale),
        realsize::mm_to_px(guard.right, scale),
    );
    let (bottom, left) = (
        realsize::mm_to_px(guard.bottom, scale),
        realsize::mm_to_px(guard.left, scale),
    );
    rsx! {
        div { class: "real-scroll", tabindex: "0", role: "group", "aria-label": "{group_label}",
            div { class: "real-size", style: "width:{w}px",
                div { class: "real-label", style: "width:{w}px;height:{h}px;background:{paper_bg}",
                    img { class: "real-img", alt: "{alt}", src: "{src}", style: "image-rendering:{rendering};{ink_css}" }
                    if !bare {
                        div { class: "real-guard", "aria-hidden": "true", style: "top:{top}px;right:{right}px;bottom:{bottom}px;left:{left}px" }
                    }
                }
                if !bare {
                    svg { class: "real-ruler", width: "{w}", height: "24", "aria-hidden": "true",
                    for tick in ticks {
                        line {
                            key: "{tick.mm}",
                            x1: "{realsize::mm_to_px(f64::from(tick.mm), scale)}",
                            x2: "{realsize::mm_to_px(f64::from(tick.mm), scale)}",
                            y1: "0",
                            y2: if tick.major { "12" } else { "6" },
                        }
                        if tick.major {
                            text { x: "{realsize::mm_to_px(f64::from(tick.mm), scale) + 2.0}", y: "22", "{tick.mm}" }
                        }
                    }
                    }
                    p { class: "hint real-caption", "{realsize::fmt_mm(width_mm)} × {realsize::fmt_mm(length_mm)} mm (ruler in mm)" }
                }
            }
        }
    }
}

fn preset_size_text(p: &PrinterPreset) -> String {
    size_label(p.width.0, p.length.map(|l| l.0))
}

/// The setup to save for the current printer choice, label size and feed text;
/// None when no printer is chosen.
fn make_printer_preset(
    name: &str,
    choice: &str,
    editor: &Editor,
    feed_text: &str,
) -> Option<PrinterPreset> {
    if choice.is_empty() {
        return None;
    }
    let size = &editor.document().media.size;
    let name = name.trim();
    // Stored with the setup: a print server is named by its address, never by a fetched name.
    let shown = printer_display_stored(choice);
    Some(PrinterPreset {
        name: if name.is_empty() {
            shown.clone()
        } else {
            name.to_string()
        },
        printer: choice.to_string(),
        printer_name: shown,
        width: size.width,
        length: size.length,
        extra_feed: Um(options::feed_um_from_text(feed_text)),
    })
}

/// Resize the label to the setup's paper as one undoable step (a continuous
/// setup keeps the current length); false when the size is out of range.
fn apply_printer_preset(editor: &mut Editor, p: &PrinterPreset) -> bool {
    let current = editor.document().media.size.length.map_or(30_000, |l| l.0);
    let length = p.length.map(|l| l.0).unwrap_or(current);
    crate::inspector::label::resize_label(
        editor,
        f64::from(p.width.0) / 1000.0,
        Some(f64::from(length) / 1000.0),
    )
}

/// The resolution of the printer a choice refers to, when it is known.
#[cfg(feature = "desktop")]
pub(crate) fn printer_dpi_of(choice: &str) -> Option<u16> {
    let profile = crate::real_print::profile_of_choice(choice)?;
    reyin_editor_core::library::printers()
        .into_iter()
        .find(|p| p.id == profile)
        .map(|p| p.dpi)
}

/// A USB printer chosen in the browser has its profile's resolution; a web
/// print server does not say what its printer's resolution is.
#[cfg(not(feature = "desktop"))]
pub(crate) fn printer_dpi_of(choice: &str) -> Option<u16> {
    crate::raster_job::profile_of_choice(choice).and_then(crate::raster_job::profile_dpi)
}

fn base64_png(png: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(png)
}

/// Commit a standalone-setup draft to the app-owned choice and keep it as the
/// printer used last, so an applied setup survives a restart even when its first
/// print fails. An empty draft (or the Simulator in a release build) changes
/// nothing. The durability of the write is checked with
/// [`prefs::last_printer_kept`], because a setup the app cannot keep must say so.
pub(crate) fn apply_setup_draft(draft: &str, app: &mut String) -> bool {
    if !choice_ready(draft) {
        return false;
    }
    if draft == SIM && !cfg!(debug_assertions) {
        return false;
    }
    *app = draft.to_string();
    prefs::save_last_printer(app);
    true
}

/// What the setup screen says when the printer choice was applied but the app
/// data folder refused to keep it (the next run would use the previous printer).
pub(crate) const NOT_KEPT_SENTENCE: &str = "The printer is chosen for this session, but Reyin could not save it for next time. Check the app data folder and set it up again.";

/// What the Print screen says when a printed job's printer could not be kept for
/// next time. Non-blocking: the label did go out.
pub(crate) const PRINTED_NOT_KEPT_SENTENCE: &str = "The label was sent, but Reyin could not remember this printer for next time. Check the app data folder.";

/// The note a commit shows: only when the choice was applied, this platform
/// restores it from the setting (a desktop choice or a web print server), and the
/// write did not stick. A browser USB printer is remembered by the browser
/// itself, so it is not a failure.
pub(crate) fn setup_keep_note(
    applied: bool,
    kept: bool,
    restores_from_setting: bool,
) -> Option<&'static str> {
    (applied && !kept && restores_from_setting).then_some(NOT_KEPT_SENTENCE)
}

/// Done, Escape and Use this printer all commit the setup draft first, on the
/// desktop and in the browser, so leaving the screen never discards a target. A
/// keep the app data folder refused stays on screen as a note.
fn finish_setup(
    mut app_choice: Signal<String>,
    draft: Signal<String>,
    mut keep_note: Signal<String>,
    on_close: EventHandler<()>,
) {
    let choice = draft.read();
    let mut app = app_choice.write();
    let applied = apply_setup_draft(&choice, &mut app);
    let kept = prefs::last_printer_kept(&app);
    let restores = prefs::restorable(&app);
    drop(app);
    if applied && let Some(note) = setup_keep_note(true, kept, restores) {
        keep_note.set(note.to_string());
        return;
    }
    keep_note.set(String::new());
    on_close.call(());
}

/// Standalone printer setup: the same discovery and picker as the Print screen,
/// reachable before any label and from the Print screen's Set up row. The menu
/// path has no observed device, so a row is built from the restored choice: the
/// saved printer is visible, ready and selected before any search. An applied
/// profile, a chosen row, Done, Escape or Use this printer commits the draft and
/// keeps it as the printer used last, so leaving the screen or quitting the app
/// never loses a setup. Opening it never starts discovery or prints.
#[component]
pub(crate) fn PrinterSetupView(on_close: EventHandler<()>) -> Element {
    let mut app_choice = use_context::<crate::PrinterChoice>().0;
    let draft = use_signal(|| app_choice.read().to_string());
    let mut keep_note = use_signal(String::new);
    let scanning = use_signal(|| false);
    let no_printing = use_signal(|| false);
    let not_active = use_signal(|| false);
    let has_draft = choice_ready(&draft.read());
    // A row pressed on the Print screen; the menu path passes none, so the saved
    // choice becomes the row (solved when its profile is still in the catalog).
    let pressed = SETUP_ENTRY();
    let seeded = pressed
        .clone()
        .or_else(|| crate::printer_picker::entry_from_choice(&app_choice.read()))
        .map(|mut row| {
            // The name the person gave it, as the Print screen shows it.
            if let Some(saved) = crate::printer_picker::saved_rows()
                .into_iter()
                .find(|saved| saved.device == row.device)
            {
                row.name = saved.name;
            }
            row
        });
    let initial_entries: Vec<PrinterEntry> = seeded.iter().cloned().collect();
    use_effect(move || {
        let _ = document::eval(
            "const d = document.getElementById('printer-setup'); if (d && !d.open) { try { d.showModal(); } catch (e) { d.setAttribute('open', ''); } } const h = document.getElementById('printer-setup-title'); if (h) h.focus();",
        );
    });
    // The picker's own commit (a row, an applied profile, a browser device) is an
    // explicit decision: the app keeps it immediately, so there is no draft to lose.
    let commit = move |chosen: String| {
        let mut app = app_choice.write();
        if app.as_str() != chosen {
            apply_setup_draft(&chosen, &mut app);
        } else {
            // Choosing the same row again retries a keep that was refused.
            prefs::save_last_printer(&chosen);
        }
        let kept = prefs::last_printer_kept(&chosen);
        let restores = prefs::restorable(&chosen);
        drop(app);
        match setup_keep_note(true, kept, restores) {
            Some(note) => keep_note.set(note.to_string()),
            None => keep_note.set(String::new()),
        }
    };
    rsx! {
        dialog {
            id: "printer-setup",
            class: "setup-screen",
            "aria-labelledby": "printer-setup-title",
            oncancel: move |e| {
                e.prevent_default();
                finish_setup(app_choice, draft, keep_note, on_close);
            },
            div { class: "setup-body",
                header { class: "setup-head",
                    h2 { id: "printer-setup-title", tabindex: "-1", "Printer setup" }
                    // Done, not Cancel: the draft is committed before closing, so
                    // leaving this screen cannot undo a chosen printer.
                    button { id: "printer-setup-close", r#type: "button", onclick: move |_| finish_setup(app_choice, draft, keep_note, on_close), "Done" }
                }
                p { class: "hint", "Set up the printer before designing. Nothing is printed here; a profile you apply or a printer you choose is kept at once, also when you close this screen." }
                PrinterPicker {
                    choice: draft,
                    printing: no_printing,
                    scanning,
                    id_prefix: "setup",
                    active: not_active,
                    auto_scan: false,
                    initial_entries,
                    initial_setup: pressed,
                    on_choice: Some(EventHandler::new(commit)),
                }
                {not_listed_hint("setup-printer-limits")}
                if !keep_note.read().is_empty() {
                    p { class: "hint", role: "status", "{keep_note}" }
                }
                footer { class: "setup-foot",
                    button { class: "primary", r#type: "button", disabled: !has_draft, onclick: move |_| finish_setup(app_choice, draft, keep_note, on_close), "Use this printer" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The browser build has nothing to set up by hand, so it says what it can drive instead of
    /// offering a link to a screen that repeats the chooser (A3-09).
    #[cfg(all(not(feature = "desktop"), not(kind_mobile)))]
    #[test]
    fn the_browser_print_screen_says_what_it_can_drive_instead_of_a_hand_setup_link() {
        fn app() -> Element {
            not_listed_hint("print-printer-limits")
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("need the desktop app"), "{html}");
        assert!(
            !html.contains("<button"),
            "no link to a repeat screen: {html}"
        );
    }

    /// The phone build shows its own sentence and, like the web page, no link to a repeat screen.
    #[cfg(all(not(feature = "desktop"), kind_mobile))]
    #[test]
    fn the_phone_print_screen_says_what_it_can_drive_instead_of_a_hand_setup_link() {
        fn app() -> Element {
            not_listed_hint("print-printer-limits")
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Bluetooth printers,"), "{html}");
        assert!(
            !html.contains("<button"),
            "no link to a repeat screen: {html}"
        );
    }

    /// The phone sentence names what the phone drives (Bluetooth, a network printer by its
    /// address, a print server), never USB, and no longer sends a person to the desktop app for
    /// a network printer.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn the_phone_and_the_web_sentences_name_what_each_build_drives() {
        let phone = not_listed_text(true);
        assert!(phone.contains("Bluetooth printers,") && phone.contains("print server"));
        assert!(
            phone.contains("network printers by their address"),
            "{phone}"
        );
        assert!(
            !phone.contains("USB") && !phone.contains("desktop app"),
            "{phone}"
        );
        let web = not_listed_text(false);
        assert!(web.contains("USB") && web.contains("need the desktop app"));
    }

    /// After the screen takes focus, the Printer section (the open chooser,
    /// when there is one) and the Copies row are scrolled clear of the pinned bar (a phone) or
    /// of the foot of the scrolling column (a tablet), by just enough and never past the
    /// section's own top.
    #[test]
    fn the_print_screen_scrolls_the_printer_section_clear_of_the_bar() {
        let js = FOCUS_PRINT_SCREEN_JS;
        assert!(js.contains("print-printer-panel") && js.contains("!p.hidden"));
        assert!(js.contains("print-printer-select"), "a closed chooser too");
        assert!(js.contains("print-copies-row"), "and the copies row");
        assert!(
            js.contains("=== 'sticky'"),
            "the bar clears only where it is pinned"
        );
        assert!(
            js.contains("getBoundingClientRect().top"),
            "measured from the bar"
        );
        assert!(
            js.contains(
                "Math.max(0, Math.min(over, target.getBoundingClientRect().top - ceiling - 8))"
            ),
            "never past the section's top"
        );
        assert!(
            js.find("focus()").expect("focus") < js.find("scrollBy").expect("scroll"),
            "after the focus"
        );
    }

    /// A tap on "Choose a printer" opens the list under the pinned bar of a phone unless it is
    /// scrolled into view: replayed under node, the scroll alone (no focus move) and the button
    /// that runs it.
    #[test]
    fn a_tap_on_the_printer_button_scrolls_the_open_list_clear_of_the_pinned_bar() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let out = std::process::Command::new("node")
            .arg(dir.join("print_reveal_check.js"))
            .arg(dir.join("print_reveal.js"))
            .output()
            .expect("node is required to replay the scroll");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // What the button calls runs that very script, whose effect the replay above shows.
        fn press() -> Element {
            use_hook(reveal_printer_chooser);
            rsx! {}
        }
        SCRIPTS_RUN.with(|run| run.borrow_mut().clear());
        VirtualDom::new(press).rebuild_in_place();
        SCRIPTS_RUN.with(|run| {
            let run = run.borrow();
            assert_eq!(run.as_slice(), [include_str!("print_reveal.js")]);
            assert!(run[0].contains("scrollBy"), "it scrolls");
        });
        let source = include_str!("print_tab.rs");
        let handler = &source[source
            .find("\"aria-controls\": \"print-printer-panel\"")
            .expect("the printer button")..];
        let handler = &handler[..handler
            .find("span { id: \"print-printer-value\"")
            .expect("its label")];
        assert!(handler.contains("reveal_printer_chooser();"), "{handler}");
    }

    /// The rows of the printed raster that hold ink.
    fn inked_rows(png: &[u8]) -> Vec<bool> {
        let img = image::load_from_memory(png).expect("png").to_luma8();
        (0..img.height())
            .map(|y| (0..img.width()).any(|x| img.get_pixel(x, y)[0] < 128))
            .collect()
    }

    #[test]
    fn the_real_size_preview_keeps_every_dot_row_of_small_text() {
        // The library's printed raster of a small-text label at 203 dpi, drawn at real size at
        // 100%: the browser shrinks it, so nearest-neighbour would sample only some dot rows.
        let mut ed = Editor::new(crate::test_label_document(50_000, 30_000));
        crate::palette::add(&mut ed, crate::palette::Kind::Text).expect("add text");
        let rendered = render(&ed, Some(203)).expect("renders");
        let (iw, ih) = realsize::png_size(&rendered.png).expect("png size");
        let (wmm, lmm) =
            realsize::true_size_mm(rendered.width_um, rendered.length_um, Some((iw, ih)));
        let css_w = realsize::mm_to_px(wmm, 100);
        let css_h = realsize::mm_to_px(lmm, 100).round() as u32;
        let rows = inked_rows(&rendered.png);
        let inked = rows.iter().filter(|r| **r).count();
        assert!(inked > 0, "the label has ink");
        // What `pixelated` shows: one source row per screen row.
        let sampled: std::collections::BTreeSet<usize> = (0..css_h)
            .map(|y| ((f64::from(y) + 0.5) * f64::from(ih) / f64::from(css_h)) as usize)
            .filter(|y| rows.get(*y).copied().unwrap_or(false))
            .collect();
        assert!(sampled.len() < inked, "nearest-neighbour drops inked rows");
        // The preview therefore shrinks with the smooth filter, which averages every row.
        assert_eq!(realsize::image_rendering(iw, css_w), "auto");
        // Enlarged (one dot per pixel or more), it stays crisp.
        assert_eq!(
            realsize::image_rendering(iw, f64::from(iw) * 2.0),
            "pixelated"
        );
    }

    #[test]
    fn the_real_size_image_is_drawn_smooth_at_100_percent() {
        #[component]
        fn Probe() -> Element {
            let mut ed = Editor::new(crate::test_label_document(50_000, 30_000));
            crate::palette::add(&mut ed, crate::palette::Kind::Text).expect("add text");
            let rendered = render(&ed, Some(203)).expect("renders");
            let guard = realsize::Guard {
                top: 3.0,
                right: 3.0,
                bottom: 3.0,
                left: 3.0,
            };
            rsx! { LabelPreview { rendered, alt: "label".to_string(), guard, scale: 100 } }
        }
        let mut dom = dioxus::prelude::VirtualDom::new(Probe);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains("image-rendering:auto"),
            "{}",
            &html[..html.len().min(400)]
        );
        assert!(!html.contains("image-rendering:pixelated"));
    }

    #[test]
    fn a_setup_draft_commits_only_when_it_names_a_printer() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut app = String::from("sim");
        assert!(!apply_setup_draft("", &mut app));
        assert!(!apply_setup_draft("   ", &mut app));
        assert_eq!(app, "sim");
        #[cfg(feature = "desktop")]
        let target = "n|usb:1";
        #[cfg(not(feature = "desktop"))]
        let target = {
            assert!(!apply_setup_draft("no-server", &mut app));
            "http://print.test:8632"
        };
        assert!(apply_setup_draft(target, &mut app));
        assert_eq!(app, target);
    }

    #[test]
    fn closing_an_invalid_printer_draft_preserves_the_choice_and_exits_setup() {
        let mut dom = VirtualDom::new(|| rsx! {});
        dom.rebuild_in_place();
        dom.in_scope(ScopeId::ROOT, || {
            let app = Signal::new("previous".to_string());
            #[cfg(feature = "desktop")]
            let invalid = format!(
                "b|ble:test{0}ble{0}test{0}removed-profile",
                crate::printer_picker::FIELD
            );
            #[cfg(not(feature = "desktop"))]
            let invalid = "https://:8632".to_string();
            assert!(!choice_ready(&invalid));
            let mut closed = Signal::new(false);
            finish_setup(
                app,
                Signal::new(invalid),
                Signal::new(String::new()),
                EventHandler::new(move |()| closed.set(true)),
            );
            assert!(closed());
            assert_eq!(app(), "previous");
        });
    }

    fn counter_editor() -> Editor {
        counter_editor_with(1, 1, 4)
    }

    fn counter_editor_with(start: i64, step: i64, pad: u8) -> Editor {
        let json = format!(
            r#"{{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
            "media":{{"size":{{"width":50000,"length":30000}},"kind":"die-cut","dpi":"use-printer"}},
            "elements":[{{"type":"counter","id":"n","name":"serial","frame":{{"x":3000,"y":3000,"w":30000,"h":8000}},
                "start":{start},"step":{step},"pad":{pad},"prefix":"","suffix":""}}],
            "meta":{{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}}}"#
        );
        reyin_editor_core::Editor::new(
            reyin_model::label::LabelDocument::from_json_slice(json.as_bytes())
                .expect("label parses"),
        )
    }

    /// A 50 x 30 mm label with one text box that starts at `x` and ends on the
    /// label's right edge.
    fn edge_text_editor(x: i32, body: &str, extra: &str, counter_start: i64) -> Editor {
        let w = 50_000 - x;
        let json = format!(
            r#"{{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
            "media":{{"size":{{"width":50000,"length":30000}},"kind":"die-cut","dpi":"use-printer"}},
            "variables":[{{"key":"lot","label":"Lot","kind":{{"type":"counter","start":{counter_start},"step":1,"pad":0}}}}],
            "elements":[{{"type":"text","id":"line","frame":{{"x":{x},"y":3000,"w":{w},"h":8000}},
                "text":"{body}","sizePt":10.0{extra}}}],
            "meta":{{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}}}"#
        );
        reyin_editor_core::Editor::new(
            reyin_model::label::LabelDocument::from_json_slice(json.as_bytes())
                .expect("label parses"),
        )
    }

    #[test]
    fn a_later_copy_whose_number_outgrows_the_label_is_caught() {
        // "Lot 999" ends inside the label; "Lot 1000" passes its right edge.
        let ed = edge_text_editor(36_500, "Lot {{lot}}", "", 998);
        let area = |copies| label_checks(&ed, Some(203), copies).expect("resolves").area;
        // The box reaches the label edge, past the safe margin: that still prints.
        assert!(area(1).ok());
        assert!(area(2).ok());
        assert_eq!(area(3), AreaCheck::Outside(vec!["line".to_string()]));
        // The last of the most copies one press sends is checked too.
        let ed = edge_text_editor(36_500, "Lot {{lot}}", "", 902);
        let area = |copies| label_checks(&ed, Some(203), copies).expect("resolves").area;
        assert!(area(one::MAX_COPIES - 1).ok());
        assert!(!area(one::MAX_COPIES).ok());
    }

    #[test]
    fn text_that_shrinks_below_six_points_is_noted_and_still_prints() {
        let shrink = r#","fit":"shrink""#;
        let ed = edge_text_editor(28_000, "Refrigerated after opening", shrink, 1);
        let checks = label_checks(&ed, Some(203), 1).expect("resolves");
        assert!(checks.area.ok(), "{:?}", checks.area);
        assert!(
            matches!(&checks.small[..], [(id, pt)] if id == "line" && *pt < 6.0),
            "{:?}",
            checks.small
        );
        // Shrunk, but still readable: nothing to say.
        let ed = edge_text_editor(28_000, "Refrigerated", shrink, 1);
        let checks = label_checks(&ed, Some(203), 1).expect("resolves");
        assert_eq!(checks.small, Vec::new());
    }

    /// The PNGs of `copies` printed copies, drawn as the run draws them.
    fn pngs(editor: &Editor, copies: u32) -> Vec<Vec<u8>> {
        crate::resolve_copies_at(editor, Some(203), copies)
            .expect("resolves")
            .iter()
            .map(|label| crate::render_print_png(label).expect("draws"))
            .collect()
    }

    #[test]
    fn a_queued_counter_is_one_job_per_copy_each_with_its_own_number() {
        let ed = counter_editor();
        let rendered = render(&ed, Some(203)).expect("renders");
        let (jobs, range) =
            queue_jobs(&ed, Some(203), "sim", 3, Adjust::default(), rendered).expect("jobs");
        assert_eq!(range, Some(("0001".to_string(), "0003".to_string())));
        let drawn = pngs(&ed, 3);
        assert_eq!(jobs.len(), 3);
        for (n, job) in jobs.iter().enumerate() {
            assert_eq!(job.copies, 1, "one printed label per job");
            assert_eq!(job.snapshot, drawn[n], "copy {n} has its own number");
            assert_eq!(job.name, format!("t ({} of 3)", n + 1));
        }
        assert_ne!(jobs[0].snapshot, jobs[1].snapshot);
        assert_ne!(jobs[1].snapshot, jobs[2].snapshot);
        let added = Added {
            title: "t".into(),
            copies: 3,
            numbered: true,
            range,
        };
        assert_eq!(
            added.sentence(),
            "Added to the queue: t, 3 copies, numbered 0001 to 0003, queued as 3 separate items. Nothing is sent until you press Print all."
        );
    }

    #[test]
    fn a_label_without_a_counter_or_with_one_copy_stays_one_job() {
        let plain = Editor::new(crate::test_label_document(50_000, 30_000));
        let rendered = render(&plain, Some(203)).expect("renders");
        let (jobs, range) =
            queue_jobs(&plain, Some(203), "sim", 4, Adjust::default(), rendered).expect("jobs");
        assert_eq!((jobs.len(), jobs[0].copies, range), (1, 4, None));
        let ed = counter_editor();
        let rendered = render(&ed, Some(203)).expect("renders");
        let (jobs, range) =
            queue_jobs(&ed, Some(203), "sim", 1, Adjust::default(), rendered).expect("jobs");
        assert_eq!((jobs.len(), range), (1, None));
    }

    /// A queue that keeps two requests, refuses the third, and cannot remove what it kept.
    struct Stubborn {
        kept: std::cell::Cell<u32>,
        can_remove: bool,
    }

    #[async_trait::async_trait(?Send)]
    impl PictureSink for Stubborn {
        async fn add(
            &self,
            _request: reyin_editor_core::screens::queue::PictureRequest,
        ) -> Result<
            reyin_editor_core::screens::queue::QueueItemRef,
            reyin_editor_core::screens::ApiError,
        > {
            use reyin_editor_core::screens::{ApiError, ApiErrorKind};
            if self.kept.get() == 2 {
                return Err(ApiError::new(ApiErrorKind::Limit));
            }
            self.kept.set(self.kept.get() + 1);
            Ok(reyin_editor_core::screens::queue::QueueItemRef::issue(
                u64::from(self.kept.get()),
            ))
        }
        async fn remove(
            &self,
            _item: reyin_editor_core::screens::queue::QueueItemRef,
        ) -> Result<(), reyin_editor_core::screens::ApiError> {
            use reyin_editor_core::screens::{ApiError, ApiErrorKind};
            if self.can_remove {
                self.kept.set(self.kept.get() - 1);
                Ok(())
            } else {
                Err(ApiError::new(ApiErrorKind::Busy))
            }
        }
    }

    fn requests(n: u32) -> Vec<reyin_editor_core::screens::queue::PictureRequest> {
        (0..n)
            .map(|i| reyin_editor_core::screens::queue::PictureRequest {
                png: vec![1],
                width_um: 40_000,
                length_um: 40_000,
                dpi: 203,
                copies: 1,
                title: format!("t ({} of {n})", i + 1),
                printer: "sim".into(),
                adjust: reyin_model::queue::PrintAdjust::default(),
                secret_present: false,
            })
            .collect()
    }

    fn run<F: std::future::Future>(future: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let mut future = std::pin::pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return value;
            }
        }
    }

    #[test]
    fn a_refused_counter_run_is_taken_out_again_and_a_failed_removal_is_reported() {
        let clean = Stubborn {
            kept: 0.into(),
            can_remove: true,
        };
        let refused = run(add_all_or_none(&clean, requests(3))).expect_err("refused");
        assert_eq!((clean.kept.get(), refused.left), (0, 0));
        assert_eq!(refused.outcome(), "Nothing was added.");
        let stuck = Stubborn {
            kept: 0.into(),
            can_remove: false,
        };
        let refused = run(add_all_or_none(&stuck, requests(3))).expect_err("refused");
        assert_eq!(refused.left, 2);
        assert!(
            refused
                .outcome()
                .starts_with("2 copies were already added and could not be removed")
        );
        assert_eq!(run(add_all_or_none(&clean, requests(2))).expect("kept"), 2);
    }

    /// A Counter that is only a variable used inside a text (no Counter element) is a
    /// Counter all the same: each queued copy has its own number and the label moves on by 3.
    #[test]
    fn a_counter_variable_in_a_text_is_queued_with_distinct_numbers() {
        let json = r#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
            "media":{"size":{"width":50000,"length":30000},"kind":"die-cut","dpi":"use-printer"},
            "variables":[{"key":"serial","kind":{"type":"counter","start":7,"step":1,"pad":4},"label":"Serial"}],
            "elements":[{"type":"text","id":"x","name":"t","frame":{"x":3000,"y":3000,"w":30000,"h":8000},"text":"No {{serial}}"}],
            "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#;
        let mut ed = Editor::new(
            reyin_model::label::LabelDocument::from_json_slice(json.as_bytes()).expect("parses"),
        );
        assert!(ed.has_counter(), "a Counter variable counts");
        let rendered = render(&ed, Some(203)).expect("renders");
        let (jobs, _) =
            queue_jobs(&ed, Some(203), "sim", 3, Adjust::default(), rendered).expect("jobs");
        assert_eq!(jobs.len(), 3);
        assert_ne!(jobs[0].snapshot, jobs[1].snapshot);
        assert_ne!(jobs[1].snapshot, jobs[2].snapshot);
        assert_ne!(jobs[0].snapshot, jobs[2].snapshot);
        assert_eq!(
            move_counter_on(&mut ed, Some(3)),
            " The Counter continues after them."
        );
        let next = render(&ed, Some(203)).expect("renders");
        let rendered = render(&ed, Some(203)).expect("renders");
        let (again, _) =
            queue_jobs(&ed, Some(203), "sim", 3, Adjust::default(), rendered).expect("jobs");
        assert_eq!(again[0].snapshot, next.png, "the next label starts at 10");
        for job in &jobs {
            assert!(
                !again.iter().any(|a| a.snapshot == job.snapshot),
                "no number repeats"
            );
        }
    }

    #[test]
    fn the_counter_moves_past_the_queued_numbers() {
        let mut ed = counter_editor();
        assert_eq!(move_counter_on(&mut ed, None), "");
        assert!(move_counter_on(&mut ed, Some(3)).contains("continues"));
        let next = render(&ed, Some(203)).expect("renders");
        assert_eq!(
            next.png,
            pngs(&counter_editor_with(4, 1, 4), 1)[0],
            "starts at 0004"
        );
    }

    #[test]
    fn five_copies_of_a_counter_are_five_different_pictures_numbered_in_order() {
        let ed = counter_editor();
        let pictures = pngs(&ed, 5);
        assert_eq!(pictures.len(), 5);
        for pair in pictures.windows(2) {
            assert_ne!(pair[0], pair[1], "each copy takes the next number");
        }
        // The first copy is the label as the screen shows it.
        assert_eq!(pictures[0], render(&ed, Some(203)).expect("renders").png);
        assert_eq!(
            counter_caption(&ed, Some(203), 5).as_deref(),
            Some("Counter numbers 0001 to 0005.")
        );
        assert_eq!(counter_caption(&ed, Some(203), 1), None);
    }

    #[test]
    fn the_numbers_follow_the_counters_start_step_and_padding() {
        let ed = counter_editor_with(100, 5, 6);
        assert_eq!(
            counter_caption(&ed, Some(203), 3).as_deref(),
            Some("Counter numbers 000100 to 000110.")
        );
    }

    #[test]
    fn after_a_print_the_counter_continues_and_the_label_is_marked_changed() {
        let mut ed = counter_editor();
        let before = crate::file_bar::fingerprint(&ed);
        ed.advance_counters(5).expect("advances");
        assert_ne!(
            crate::file_bar::fingerprint(&ed),
            before,
            "the label now counts as changed since it was saved"
        );
        assert_eq!(
            counter_caption(&ed, Some(203), 2).as_deref(),
            Some("Counter numbers 0006 to 0007.")
        );
        assert!(ed.has_counter());
        let plain = Editor::new(crate::test_label_document(50_000, 30_000));
        assert!(!plain.has_counter());
        assert_eq!(counter_caption(&plain, Some(203), 5), None);
        let unchanged = crate::file_bar::fingerprint(&plain);
        let mut plain = plain;
        plain.advance_counters(5).expect("no counter");
        assert_eq!(crate::file_bar::fingerprint(&plain), unchanged);
    }

    #[test]
    fn closing_a_run_advances_the_counter_and_rekeys_the_retry_to_the_first_unsent_copy() {
        let mut ed = counter_editor();
        let adjust = Adjust::default();
        let key = |r: &Rendered| CopyRequest::new("p", 5, adjust, r);
        let original = key(&render(&ed, Some(203)).expect("renders"));
        let before = key(&render(&ed, Some(203)).expect("renders"));
        let mut run = one::CopyRun::new(5, 0);
        run.copy_sent();
        run.copy_sent();
        run.copy_failed();
        let (request, note) = close_run(&mut ed, run.end(0), Some(203), key, before);
        assert_eq!(note, None);
        let request = request.expect("a retry key");
        assert!(original != request, "the label shows copy three now");
        // What the retry computes from the label on screen is the stored key.
        let partial = PartialPrint { request, sent: 2 };
        let now = key(&render(&ed, Some(203)).expect("renders"));
        assert_eq!(partial.sent_for(&now), Some(2));
    }

    #[test]
    fn a_counter_that_cannot_move_on_is_said_in_plain_words_and_keeps_the_key() {
        let json = r#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
            "media":{"size":{"width":50000,"length":30000},"kind":"die-cut","dpi":"use-printer"},
            "elements":[{"type":"counter","id":"n","name":"serial","frame":{"x":3000,"y":3000,"w":30000,"h":8000},
                "start":1,"step":1,"pad":4,"prefix":"{{missing","suffix":""}],
            "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#;
        let mut ed = reyin_editor_core::Editor::new(
            reyin_model::label::LabelDocument::from_json_slice(json.as_bytes()).expect("parses"),
        );
        let adjust = Adjust::default();
        let rendered = Rendered {
            png: vec![1],
            width_um: 1,
            length_um: 1,
        };
        let original = CopyRequest::new("p", 5, adjust, &rendered);
        let mut run = one::CopyRun::new(2, 0);
        run.copy_sent();
        let (request, note) = close_run(
            &mut ed,
            run.end(0),
            Some(203),
            |r| CopyRequest::new("p", 5, adjust, r),
            CopyRequest::new("p", 5, adjust, &rendered),
        );
        assert!(
            note.as_deref()
                .is_some_and(|n| n.starts_with("Printed, but the counter could not be moved on: "))
        );
        assert!(request.is_some_and(|r| r == original));
    }

    #[test]
    fn a_failure_after_two_of_five_then_a_retry_numbers_copies_three_to_five() {
        let mut ed = counter_editor();
        // The first press: 5 copies planned, 2 sent, then a failure.
        let mut run = one::CopyRun::new(5, 0);
        run.copy_sent();
        run.copy_sent();
        run.copy_failed();
        let end = run.end(0);
        ed.advance_counters(end.advance).expect("advances");
        // The retry draws the 3 copies left from the advanced label.
        assert_eq!(
            counter_caption(&ed, Some(203), 5 - end.resume_sent).as_deref(),
            Some("Counter numbers 0003 to 0005.")
        );
    }

    #[test]
    fn partial_print_progress_belongs_to_the_original_copy_request() {
        let label = Rendered {
            png: vec![1, 2, 3],
            width_um: 50_000,
            length_um: 30_000,
        };
        let changed_label = Rendered {
            png: vec![1, 2, 4],
            ..label.clone()
        };
        let changed_size = Rendered {
            width_um: 50_001,
            ..label.clone()
        };
        let adjust = Adjust::default();
        let shifted = Adjust {
            shift_right_um: 500,
            ..adjust
        };
        let partial = PartialPrint {
            request: CopyRequest::new("first", 5, adjust, &label),
            sent: 2,
        };
        assert_eq!(
            partial.sent_for(&CopyRequest::new("first", 5, adjust, &label)),
            Some(2)
        );
        for request in [
            CopyRequest::new("second", 5, adjust, &label),
            CopyRequest::new("first", 2, adjust, &label),
            CopyRequest::new("first", 5, shifted, &label),
            CopyRequest::new("first", 5, adjust, &changed_label),
            CopyRequest::new("first", 5, adjust, &changed_size),
        ] {
            assert_eq!(partial.sent_for(&request), None);
        }
    }

    #[cfg(all(not(feature = "desktop"), not(target_arch = "wasm32")))]
    #[test]
    fn partial_print_progress_cannot_move_to_a_same_model_usb_printer() {
        use crate::web_print::UsbSelection;
        use crate::web_usb::test_printer;

        let label = Rendered {
            png: vec![1],
            width_um: 50_000,
            length_um: 30_000,
        };
        let request = || {
            CopyRequest::new(
                "usb|generic-tspl-203-usb-0416-5011",
                5,
                Adjust::default(),
                &label,
            )
        };
        let first = UsbSelection::new(test_printer("first"));
        let second = UsbSelection::new(test_printer("second"));
        let partial = PartialPrint {
            request: request().on_usb(Some(&first)),
            sent: 2,
        };
        assert_eq!(partial.sent_for(&request().on_usb(Some(&first))), Some(2));
        assert_eq!(partial.sent_for(&request().on_usb(Some(&second))), None);
        assert_eq!(partial.sent_for(&request().on_usb(None)), None);
    }

    /// A reported case: a Bluetooth printer is identified, set up, and the
    /// next run must still know it. The setup used to live in memory only (a
    /// failed first print meant nothing was written), so it was set up again every
    /// time. An applied setup must be in the real store at once and reload with
    /// its profile, address and settings key.
    #[cfg(feature = "desktop")]
    #[test]
    fn an_applied_setup_is_kept_for_the_next_run() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use crate::printer_picker::FIELD;
        let choice = format!(
            "b|ble:ble:setup-test{FIELD}ble{FIELD}ble:setup-test{FIELD}generic-tspl-203-usb-0416-5011"
        );
        let mut app = String::new();
        assert!(
            apply_setup_draft(&choice, &mut app),
            "an applied setup is a choice"
        );
        assert_eq!(app, choice);
        // A fresh read from storage is what the next launch sees.
        assert_eq!(prefs::load_last_printer().as_deref(), Some(choice.as_str()));
        assert!(prefs::last_printer_kept(&choice));
        // The same record keeps the profile, the address and the settings key.
        assert_eq!(
            prefs::printer_key(&choice),
            "ble:ble:setup-test@generic-tspl-203-usb-0416-5011"
        );
        // The settings edited for it come back with it.
        let draft = crate::print::options::OptionsDraft {
            feed_text: "4".into(),
            shift_right_text: "1.5".into(),
            shift_down_text: "-2".into(),
        };
        prefs::save_draft(&choice, &draft);
        assert_eq!(prefs::load_draft(&choice), draft);
        // An empty draft never overwrites the kept setup.
        assert!(!apply_setup_draft("", &mut app));
        assert_eq!(prefs::load_last_printer().as_deref(), Some(choice.as_str()));
    }

    /// M1: `Printers > Printer setup…` can open before the Print screen ever
    /// mounts, with no observed device (`SETUP_ENTRY` is None) and no search. The
    /// saved Bluetooth printer must be shown ready and selected from the choice
    /// restored at startup, not asked for its profile again.
    #[cfg(feature = "desktop")]
    #[test]
    fn the_setup_screen_shows_the_saved_printer_without_the_print_screen() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use crate::printer_picker::FIELD;
        let saved = format!(
            "b|ble:ble:setup-start{FIELD}ble{FIELD}ble:setup-start{FIELD}generic-tspl-203-usb-0416-5011"
        );
        assert!(prefs::save_last_printer(&saved));
        fn screen() -> Element {
            // The real menu path: no pressed device and no automatic search.
            use_hook(|| assert!(SETUP_ENTRY().is_none(), "a pressed device was left behind"));
            // What the app does at startup; no PrintTab is mounted here.
            let restored = use_hook(crate::print::prefs::startup_restore);
            let choice = use_signal(|| restored.0.clone());
            use_context_provider(|| crate::PrinterChoice(choice));
            let bluetooth = use_signal(|| true);
            let server = use_signal(|| restored.1.clone());
            use_context_provider(|| crate::PrinterDiscovery { bluetooth, server });
            rsx! { PrinterSetupView { on_close: move |_| {} } }
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("runtime");
        let html = runtime.block_on(async {
            let mut dom = VirtualDom::new(screen);
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        });
        assert!(
            html.contains("Generic TSPL 203 dpi"),
            "the saved row is seeded: {html}"
        );
        assert!(html.contains("Bluetooth · Ready"), "{html}");
        assert!(!html.contains("No printer yet."), "{html}");
        assert!(!html.contains("Needs setup"), "{html}");
        assert!(
            html.contains("Profile: generic-tspl-203-usb-0416-5011"),
            "the applied profile is shown: {html}"
        );
        assert!(
            html.contains("checked=true"),
            "the saved row is selected: {html}"
        );
        // Done commits the draft; it no longer promises to discard the choice.
        assert!(html.contains(">Done<"), "{html}");
    }

    /// L3: a saved Bluetooth choice is "seen" when the search lists its address
    /// even though the fresh journal called the row unresolved.
    #[test]
    fn a_saved_bluetooth_choice_is_seen_at_its_address() {
        use crate::printer_picker::FIELD;
        let saved = format!("b|ble:seen{FIELD}ble{FIELD}ble:seen{FIELD}generic-tspl-203");
        let row = PrinterEntry {
            id: "ble:ble:seen".into(),
            scan_bluetooth: true,
            name: "BlueTooth Printer".into(),
            address: "ble:seen".into(),
            needs_setup: true,
            profile_id: "unknown".into(),
            device: reyin_model::transport::DeviceAddress {
                kind: reyin_model::transport::TransportKind::Ble,
                address: "ble:seen".into(),
            },
            ids: Default::default(),
            candidates: Vec::new(),
        };
        assert!(printer_seen(std::slice::from_ref(&row), &saved));
        let mut other = row.clone();
        other.device.address = "ble:other".into();
        assert!(!printer_seen(&[other], &saved));
        // A plain choice still matches the row's own settings key.
        let plain = "b|ble:ble:seen";
        assert_eq!(crate::printer_picker::encode_choice_for(&row), plain);
        assert!(printer_seen(std::slice::from_ref(&row), plain));
        assert!(!printer_seen(&[], &saved));
        // The same validated rule as the picker: a removed profile is not seen
        // and is not ready, so the chooser opens and Print is disabled.
        let dead = format!("b|ble:seen{FIELD}ble{FIELD}ble:seen{FIELD}removed-profile");
        assert!(!printer_seen(std::slice::from_ref(&row), &dead));
        assert!(!choice_ready(&dead));
    }

    /// The queue's Bluetooth refusal is worded for the person (the item is never kept).
    #[cfg(feature = "desktop")]
    #[test]
    fn a_bluetooth_printer_is_refused_by_the_queue_with_words_for_the_person() {
        use reyin_editor_core::screens::{ApiError, ApiErrorKind};
        let error = ApiError::new(ApiErrorKind::Refused).with_code("printer_bluetooth_unsupported");
        let text = queue_add_error(&error);
        assert!(text.contains("Bluetooth"), "{text}");
        assert!(text.contains("Use Print"), "{text}");
    }

    #[test]
    fn a_printer_setup_round_trips_through_save_and_apply() {
        let ed = crate::resized(
            &Editor::new(crate::test_label_document(50_000, 30_000)),
            62.0,
            100.0,
        )
        .expect("valid");
        assert!(make_printer_preset("x", "", &ed, "3").is_none());
        let p = make_printer_preset(" Shipping ", "sim", &ed, "2.5").expect("preset");
        assert_eq!(p.name, "Shipping");
        assert_eq!(p.printer_name, "Simulator");
        assert_eq!(p.extra_feed, Um(2500));
        let mut other = Editor::new(crate::test_label_document(40_000, 20_000));
        let count = other.document().elements.len();
        crate::palette::add(&mut other, crate::palette::Kind::Text).expect("add");
        assert!(apply_printer_preset(&mut other, &p));
        let size = &other.document().media.size;
        assert_eq!(
            (size.width.0, size.length.map(|l| l.0)),
            (62_000, Some(100_000))
        );
        // "Use setup" is one undo step: the size comes back, the history stays.
        assert!(other.undo().is_some());
        assert_eq!(other.document().media.size.width.0, 40_000);
        assert_eq!(other.document().elements.len(), count + 1);
        assert!(other.undo().is_some());
        assert_eq!(other.document().elements.len(), count);
        let unnamed = make_printer_preset("", "sim", &ed, "0").expect("preset");
        assert_eq!(unnamed.name, "Simulator");
        let cont = PrinterPreset {
            length: None,
            ..p.clone()
        };
        assert_eq!(preset_size_text(&cont), "62 mm wide, continuous");
        assert!(apply_printer_preset(&mut other, &cont));
        let bad = PrinterPreset {
            width: Um(1000),
            ..p
        };
        assert!(!apply_printer_preset(&mut other, &bad));
    }

    #[test]
    fn the_test_label_uses_the_label_size_and_never_the_user_label() {
        let editor = crate::resized(
            &Editor::new(crate::test_label_document(50_000, 30_000)),
            62.0,
            100.0,
        )
        .expect("valid");
        let rendered = test_label(&editor, Some(203)).expect("draws");
        assert_eq!(rendered.width_um, 62_000);
        assert_eq!(rendered.length_um, 100_000);
        // The user's label is untouched.
        let size = &editor.document().media.size;
        assert_eq!(
            (size.width.0, size.length.map(|l| l.0)),
            (62_000, Some(100_000))
        );
        assert_eq!(editor.document().elements.len(), 2);
    }

    #[test]
    fn continuous_labels_never_show_zero_mm() {
        assert_eq!(size_label(62_000, None), "62 mm wide, continuous");
        assert_eq!(size_label(100_000, Some(150_000)), "100 × 150 mm");
        let preset = PrinterPreset {
            name: "roll".into(),
            printer: "sim".into(),
            printer_name: "Simulator".into(),
            width: Um(62_000),
            length: None,
            extra_feed: Um(0),
        };
        assert_eq!(preset_size_text(&preset), "62 mm wide, continuous");
        assert!(!size_label(62_000, None).contains("0 mm"));
    }

    #[test]
    fn the_test_label_discloses_its_real_dimensions_on_continuous_stock() {
        let document = reyin_model::label::LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"lengthMode":{"mode":"auto","endMargin":2000,"min":10000,"max":300000},"id":"01J8PK2R0V0A1B2C3D4E5FGH9K","name":"continuous",
                "media":{"size":{"width":62000},"kind":"continuous","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
        )
        .expect("continuous label parses");
        let editor = Editor::new(document);
        let (width, length, continuous) = test_label_dimensions(&editor);
        assert_eq!(width, 62_000);
        assert_eq!(length, 30_000);
        assert!(continuous);
        let rendered = test_label(&editor, Some(203)).expect("draws");
        assert_eq!(rendered.length_um, 30_000);
        // The user label stays continuous.
        assert!(editor.document().media.size.length.is_none());
    }

    #[test]
    fn a_saved_setup_does_not_show_the_raw_encoded_choice() {
        use crate::printer_picker::FIELD;
        let editor = Editor::new(crate::test_label_document(50_000, 30_000));
        let encoded = format!("n|usb-a{FIELD}usb{FIELD}usb-a{FIELD}generic-zpl-203");
        let preset = make_printer_preset("setup", &encoded, &editor, "3").expect("preset");
        assert!(
            !preset.printer_name.contains('|'),
            "{}",
            preset.printer_name
        );
        assert!(
            !preset.printer_name.contains(FIELD),
            "{}",
            preset.printer_name
        );
    }

    #[test]
    fn the_print_screen_has_exactly_one_primary_button() {
        let source = include_str!("print_tab.rs");
        let footer_at = source.find("pub(crate) fn PrintFooter").expect("footer");
        let screen_at = source.find("pub fn PrintTab").expect("screen");
        let end = source.find("fn SettingInput").expect("end of the screen");
        // The footer owns the one primary button; the screen mounts it once
        // and styles no other button as primary.
        assert_eq!(
            source[footer_at..screen_at]
                .matches("class: \"primary")
                .count(),
            1
        );
        assert_eq!(source[screen_at..end].matches("\"primary").count(), 0);
        assert_eq!(source[screen_at..end].matches("PrintFooter {").count(), 1);
        // The toolbar never adds a second Print button on this screen.
        assert!(!crate::app_toolbar::shows_print_button(crate::Tab::Print));
    }

    /// The disabled flags and the texts the footer mounts with.
    fn footer_mount(app: fn() -> Element) -> (Vec<bool>, Vec<String>) {
        use dioxus::core::{AttributeValue, Mutation};
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec().edits;
        let disabled = edits
            .iter()
            .filter_map(|e| match e {
                Mutation::SetAttribute {
                    name: "disabled",
                    value: AttributeValue::Bool(b),
                    ..
                } => Some(*b),
                _ => None,
            })
            .collect();
        let texts = edits
            .iter()
            .filter_map(|e| match e {
                Mutation::CreateTextNode { value, .. } => Some(value.clone()),
                _ => None,
            })
            .collect();
        (disabled, texts)
    }

    #[test]
    fn move_inside_margins_on_the_print_screen_turns_the_warning_into_the_check_line() {
        use crate::inspector_tests::{click_event, element_id, install_test_converter};
        fn app() -> Element {
            let editor = use_signal(|| {
                // The test label's text lines start 1 mm from the edge, past the 3 mm guard.
                Editor::new(crate::test_label_document(50_000, 30_000))
            });
            let area = one::area_check(editor.read().document(), Vec::new());
            rsx! { AreaCheckLine { editor, area, printing: false } }
        }
        install_test_converter();
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        let before = dioxus_ssr::render(&dom);
        assert!(
            before.contains("safe margin") && before.contains("Move inside margins"),
            "{before}"
        );
        assert!(!before.contains("Everything is inside"), "{before}");
        let button = element_id(&edits, MOVE_INSIDE_ID);
        dom.runtime().handle_event("click", click_event(), button);
        dom.process_events();
        dom.render_immediate_to_vec();
        let after = dioxus_ssr::render(&dom);
        assert!(
            after.contains("Everything is inside the printable area."),
            "{after}"
        );
        assert!(!after.contains("Move inside margins"), "{after}");
    }

    #[test]
    fn print_is_disabled_with_its_reason_on_screen_when_a_check_fails() {
        fn blocked() -> Element {
            let area = AreaCheck::Outside(vec!["title".to_string()]);
            let block = one::print_block(&PrintInputs {
                printer_chosen: true,
                draw_error: None,
                qr: &[],
                area: &area,
                copies_ok: true,
                searching: false,
                sending: false,
                queue_running: false,
            });
            rsx! { PrintFooter { block, on_print: move |_| {} } }
        }
        fn free() -> Element {
            rsx! { PrintFooter { block: None::<String>, on_print: move |_| {} } }
        }
        let (disabled, texts) = footer_mount(blocked);
        assert_eq!(disabled, vec![true], "Print is disabled");
        assert!(
            texts.iter().any(|t| t.contains("title")),
            "the reason is on screen: {texts:?}"
        );
        let (disabled, texts) = footer_mount(free);
        assert!(!disabled.contains(&true), "Print is enabled");
        assert!(
            texts.iter().all(|t| t.is_empty()),
            "no reason is shown: {texts:?}"
        );
    }

    #[test]
    fn the_test_label_and_another_printer_are_reachable_inside_printer_settings() {
        let source = include_str!("print_tab.rs");
        let panel_at = source.find("id: \"print-settings-panel\"").expect("panel");
        let panel_end = source[panel_at..].find("ResultBlock {").expect("end") + panel_at;
        let panel = &source[panel_at..panel_end];
        assert!(panel.contains("\"Print a test label\""));
        assert!(panel.contains("run(JobKind::TestLabel, false)"));
        assert!(panel.contains("\"Set up another printer…\""));
        assert!(panel.contains("remembered per printer"));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn a_label_prints_end_to_end_on_the_simulator() {
        use crate::print::status::{SendOrigin, SendOutcome};
        let editor = Editor::new(crate::test_label_document(50_000, 30_000));
        let rendered = render(&editor, Some(203)).expect("renders");
        // The send waits for printer searches, so the runtime needs a clock.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        // Two copies, driven by the same run model the screen uses: the same
        // one-label job, sent twice.
        let mut copies = one::CopyRun::new(2, 0);
        let mut sends = 0;
        while copies.wants_more() {
            let result = runtime
                .block_on(send(
                    SIM.to_string(),
                    rendered.png.as_slice().into(),
                    rendered.width_um,
                    rendered.length_um,
                    Adjust::default(),
                    false,
                ))
                .expect("sent");
            assert_eq!(result.origin, SendOrigin::Simulator);
            assert!(matches!(result.outcome, SendOutcome::Sent { .. }));
            // Sent is never shown as printed.
            let status = PrintStatus::from_send(result, false);
            assert!(matches!(status, PrintStatus::Sent { .. }), "{status:?}");
            copies.copy_sent();
            sends += 1;
        }
        assert_eq!(sends, 2);
        assert_eq!(copies.summary(), "2 of 2 copies sent.");
    }

    /// The label's secret flag reaches the queue: a Secret field makes the picture memory-only,
    /// and a label without one is kept normally. Flipping `label_has_secrets` fails this.
    #[cfg(feature = "desktop")]
    #[test]
    fn a_secret_label_is_handed_to_the_queue_with_its_secret_flag() {
        use reyin_model::label::{VariableDecl, VariableKind};
        let mut document = crate::test_label_document(40_000, 30_000);
        document.variables.push(VariableDecl {
            key: "code".into(),
            kind: VariableKind::Secret { multiline: false },
            label: "Code".into(),
            required: false,
            default: None,
        });
        let editor = Editor::new(document);
        let rendered = render(&editor, Some(203)).expect("renders");
        let job = queue_job(&editor, Some(203), "sim", 1, Adjust::default(), rendered);
        let request = picture_request(job, label_has_secrets(&editor));
        assert!(request.secret_present, "the queue keeps it in memory only");
        assert_eq!(request.title, "printer test", "the title the drawer shows");
        // A label without a Secret field is not marked.
        let plain = Editor::new(crate::test_label_document(40_000, 30_000));
        assert!(!label_has_secrets(&plain));
        let rendered = render(&plain, Some(203)).expect("renders");
        let job = queue_job(&plain, Some(203), "sim", 1, Adjust::default(), rendered);
        assert!(!picture_request(job, label_has_secrets(&plain)).secret_present);
    }

    /// Each refusal of "Add to queue" says what the person can do; a limit names the limit.
    #[cfg(feature = "desktop")]
    #[test]
    fn a_queue_refusal_says_what_the_person_can_do() {
        use reyin_editor_core::screens::queue::QueueLimitHit;
        use reyin_editor_core::screens::{ApiError, ApiErrorKind};
        for limit in QueueLimitHit::ALL {
            let error = ApiError::new(ApiErrorKind::Limit).with_code(limit.code());
            assert_eq!(queue_add_error(&error), limit.sentence());
        }
        // The two other limit codes the host can send are not all "the queue is full".
        let copies = ApiError::new(ApiErrorKind::Limit).with_code("queue_copies");
        assert!(queue_add_error(&copies).contains("copies"), "{copies:?}");
        let picture = ApiError::new(ApiErrorKind::Limit).with_code("queue_picture_bytes");
        assert!(queue_add_error(&picture).contains("picture"), "{picture:?}");
        // A limit with a code this build does not know still says something useful.
        let unknown = ApiError::new(ApiErrorKind::Limit).with_code("queue_other");
        assert!(queue_add_error(&unknown).contains("queue is full"));
        // A printer that needs setting up is told apart from one that cannot be queued at all.
        let setup = ApiError::new(ApiErrorKind::Refused).with_code("printer_needs_setup");
        assert!(
            queue_add_error(&setup).contains("Set it up"),
            "{}",
            queue_add_error(&setup)
        );
        let gone = ApiError::new(ApiErrorKind::Refused).with_code("printer_unknown");
        assert!(queue_add_error(&gone).contains("Search for printers"));
    }

    /// A queue check that failed is not a "no": the Print screen must refuse, never send.
    #[cfg(feature = "desktop")]
    #[test]
    fn a_queue_check_that_failed_never_lets_a_print_start() {
        assert!(QUEUE_UNKNOWN_SENTENCE.contains("could not tell"));
        assert!(QUEUE_UNKNOWN_SENTENCE.contains("nothing was sent"));
        assert!(QUEUE_PRINTING_SENTENCE.contains("Nothing was sent"));
        let source = include_str!("print_tab.rs");
        let at = source
            .find("apis.queue.queue_sending().await")
            .expect("the send path asks the queue");
        let check = &source[at..(at + 400).min(source.len())];
        assert!(
            !check.contains("unwrap_or(false)"),
            "an error must not read as 'not sending'"
        );
    }

    /// A print server's listed name is shown but never stored: the queued job and the saved
    /// setup name the server by its address.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn a_fetched_printer_name_never_reaches_a_stored_job_or_setup() {
        use crate::print::server_printer;
        let editor = Editor::new(crate::test_label_document(50_000, 30_000));
        let rendered = render(&editor, Some(203)).expect("renders");
        server_printer::clear();
        server_printer::publish("http://127.0.0.1:8632/print", "Zebra ZD421");
        assert_eq!(
            selected_printer("127.0.0.1:8632", &[]),
            "Zebra ZD421 (print server)",
            "shown"
        );
        let job = queue_job(
            &editor,
            None,
            "127.0.0.1:8632",
            1,
            Adjust::default(),
            rendered,
        );
        assert_eq!(job.printer_name, "Print server (127.0.0.1:8632)");
        let preset = make_printer_preset("", "127.0.0.1:8632", &editor, "0").expect("preset");
        assert_eq!(preset.printer_name, "Print server (127.0.0.1:8632)");
        assert_eq!(preset.name, "Print server (127.0.0.1:8632)");
        server_printer::clear();
    }

    #[test]
    fn a_queue_job_is_the_label_as_it_would_be_printed() {
        let editor = Editor::new(crate::test_label_document(50_000, 30_000));
        let rendered = render(&editor, Some(203)).expect("renders");
        let png = rendered.png.clone();
        let adjust = Adjust {
            extra_feed_um: 3000,
            shift_right_um: 500,
            shift_down_um: -500,
        };
        let job = queue_job(&editor, Some(203), "sim", 4, adjust, rendered);
        assert_eq!(job.snapshot, png, "the picture that Print would send");
        assert_eq!((job.width_um, job.length_um), (50_000, Some(30_000)));
        assert_eq!(job.printer, "sim");
        assert_eq!(job.printer_name, "Simulator");
        assert_eq!((job.copies, job.dpi), (4, 203));
        assert_eq!(job.options.extra_feed_um, 3000);
        assert_eq!(job.options.shift_down_um, -500);
        assert_eq!(job.name, editor.document().name);
        // Continuous stock has no length in the queue.
        let continuous = Rendered {
            png: vec![1],
            width_um: 62_000,
            length_um: 0,
        };
        let job = queue_job(&editor, None, "sim", 1, Adjust::default(), continuous);
        assert_eq!(job.length_um, None);
    }

    /// On the desktop the Print screen's queue controls read the host's one list: its sending
    /// state for the button rule and its count for "View queue".
    #[cfg(feature = "desktop")]
    #[test]
    fn the_print_screen_reads_the_host_queue_state_and_count() {
        fn app() -> Element {
            use_hook(|| {
                *crate::screens::queue::workspace::CORE_SENDING.write() = true;
                *crate::screens::queue::workspace::CORE_COUNT.write() = 3;
                assert!(queue_busy_now(), "the host says it is sending");
                assert_eq!(queue_summary_now(), "3 items");
                *crate::screens::queue::workspace::CORE_SENDING.write() = false;
                *crate::screens::queue::workspace::CORE_COUNT.write() = 0;
                assert!(!queue_busy_now());
                assert_eq!(queue_summary_now(), "empty");
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        assert!(dioxus_ssr::render(&dom).contains("ok"));
    }

    /// One drawer list on both builds (D2, P4): the contract's, through the same `QueueApi`.
    #[test]
    fn there_is_one_queue_list_on_both_builds() {
        let drawer = include_str!("print/queue_drawer.rs");
        assert!(
            !drawer.contains("mod legacy;"),
            "the old label list is not compiled"
        );
        assert!(
            !drawer.contains("queue-print-all"),
            "one list, one Print all"
        );
        assert!(
            drawer.contains("crate::print::web_queue::WebQueueSection"),
            "the web build draws the contract's list"
        );
    }

    #[test]
    fn add_to_queue_and_view_queue_sit_at_the_bottom_left() {
        fn app() -> Element {
            rsx! {
                PrintFooter { block: None::<String>, on_print: move |_| {},
                    button { id: "print-add-queue", r#type: "button", "{\"Add to queue\"}" }
                }
            }
        }
        let (_, texts) = footer_mount(app);
        assert!(texts.iter().any(|t| t == "Add to queue"), "{texts:?}");
        let source = include_str!("print_tab.rs");
        let screen_at = source.find("pub fn PrintTab").expect("screen");
        let end = source.find("fn SettingInput").expect("end of the screen");
        let screen = &source[screen_at..end];
        let footer = &screen[screen.find("PrintFooter {").expect("footer")..];
        let add = footer.find("\"Add to queue\"").expect("add");
        let view = footer.find("View queue (").expect("view");
        assert!(add < view, "the link sits under the button");
        // Adding never calls the send path.
        let add_fn = &screen[screen.find("let mut add_to_queue").expect("add fn")
            ..screen.find("let scale = ").expect("end")];
        assert!(!add_fn.contains("send("));
        assert!(add_fn.contains("web_queue::add_to_queue("));
    }

    /// S25: the Print screen links to Batch where Batch exists, beside the queue
    /// link, and draws nothing where it does not (the web build).
    #[test]
    fn the_print_screen_links_to_batch_only_where_batch_exists() {
        fn render(on_batch: bool) -> String {
            #[component]
            fn Host(on_batch: bool) -> Element {
                let handler = on_batch.then(|| EventHandler::new(move |()| {}));
                rsx! { BatchLink { on_batch: handler } }
            }
            let mut dom = VirtualDom::new_with_props(Host, HostProps { on_batch });
            dom.rebuild_in_place();
            dioxus_ssr::render(&dom)
        }
        let with = render(true);
        assert!(
            with.contains("print-batch-link") && with.contains("Batch print from data\u{2026}"),
            "{with}"
        );
        assert_eq!(render(false), "", "no link without Batch");
        // The screen mounts it in the footer, after the queue link.
        let source = include_str!("print_tab.rs");
        let screen_at = source.find("pub fn PrintTab").expect("screen");
        let end = source.find("fn SettingInput").expect("end of the screen");
        let footer = &source[screen_at..end];
        let footer = &footer[footer.find("PrintFooter {").expect("footer")..];
        assert!(
            footer.find("View queue (").expect("view") < footer.find("BatchLink {").expect("link")
        );
    }

    #[test]
    fn every_send_path_goes_through_the_one_guarded_closure() {
        let source = include_str!("print_tab.rs");
        let screen_at = source.find("pub fn PrintTab").expect("screen");
        let end = source.find("fn SettingInput").expect("end of the screen");
        let screen = &source[screen_at..end];
        // One call to the send path, inside `run`, after the block rule. The
        // send path itself waits for printer searches (see print/send.rs).
        assert_eq!(screen.matches("= send(").count(), 1);
        let run_at = screen.find("let mut run = move").expect("run");
        let send_at = screen.find("= send(").expect("send");
        let block_at = screen[run_at..].find("one::print_block").expect("rule") + run_at;
        assert!(run_at < block_at && block_at < send_at);
    }

    #[test]
    fn the_print_screen_has_a_persistent_polite_live_region() {
        let source = include_str!("print_tab.rs");
        assert!(source.contains("role: \"status\""), "a status live region");
        assert!(source.contains("\"aria-live\": \"polite\""), "polite");
        assert!(source.contains("aria-atomic"), "atomic announcements");
    }

    #[test]
    fn the_test_label_uses_the_actual_test_length_on_continuous_stock() {
        let document = reyin_model::label::LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"lengthMode":{"mode":"auto","endMargin":2000,"min":10000,"max":300000},"id":"01J8PK2R0V0A1B2C3D4E5FGH9K","name":"continuous",
                "media":{"size":{"width":62000},"kind":"continuous","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
        )
        .expect("continuous label parses");
        let editor = Editor::new(document);
        let rendered = test_label(&editor, Some(203)).expect("draws");
        assert_eq!(rendered.width_um, 62_000);
        assert_eq!(rendered.length_um, 30_000, "the disclosed test length");
    }

    /// Leaving the Print screen (Back or a tap on Design) while a send is going out keeps its
    /// result for the return; a result the person had already seen is cleared on leaving, and a
    /// failure stays either way. Coming back clears the memory of the leave.
    #[test]
    fn a_result_that_arrives_while_the_person_is_away_is_kept_and_a_seen_one_is_cleared() {
        use crate::print::status::{SendOrigin, SendOutcome, SendResult};
        use std::cell::RefCell;
        use std::rc::Rc;
        type Out = Rc<RefCell<Option<(Signal<bool>, Signal<PrintStatus>)>>>;
        fn app() -> Element {
            let out = use_context::<Out>();
            let active = use_signal(|| true);
            let status = use_signal(PrintStatus::idle);
            *out.borrow_mut() = Some((active, status));
            use_wipe_seen_result_when_left(
                active.into(),
                status,
                use_signal(String::new),
                use_signal(|| None),
            );
            rsx! {}
        }
        // Built once: a sent result carries the time it was made.
        let sent = {
            let result = PrintStatus::from_send(
                SendResult {
                    origin: SendOrigin::Printer,
                    outcome: SendOutcome::Sent {
                        detail: "Sent.".into(),
                    },
                },
                false,
            );
            move || result.clone()
        };
        let sending = PrintStatus::Sending {
            test: false,
            origin: SendOrigin::Printer,
        };
        let out: Out = Default::default();
        let mut dom = VirtualDom::new(app).with_root_context(out.clone());
        dom.rebuild_in_place();
        dom.process_events();
        let (mut active, mut status) = out.borrow().expect("signals");
        let mut set = move |dom: &mut VirtualDom, on: Option<bool>, now: Option<PrintStatus>| {
            dom.in_runtime(|| {
                if let Some(on) = on {
                    active.set(on);
                }
                if let Some(now) = now {
                    status.set(now);
                }
            });
            dom.process_events();
        };
        let shown = move |dom: &VirtualDom| dom.in_runtime(|| status.read().clone());

        // Leave while the send goes out: its result is still there on the way back.
        set(&mut dom, None, Some(sending));
        set(&mut dom, Some(false), None);
        set(&mut dom, None, Some(sent()));
        assert_eq!(shown(&dom), sent(), "kept while away");
        set(&mut dom, Some(true), None);
        assert_eq!(shown(&dom), sent(), "shown on the return");

        // The result was seen: leaving clears it, and the leave does not carry over.
        set(&mut dom, Some(false), None);
        assert_eq!(shown(&dom), PrintStatus::idle(), "a seen result is cleared");
        set(&mut dom, Some(true), None);
        set(&mut dom, None, Some(sent()));
        set(&mut dom, Some(false), None);
        assert_eq!(
            shown(&dom),
            PrintStatus::idle(),
            "no memory of the first leave"
        );

        // A failure stays when the person was away.
        let failed = PrintStatus::failed("cover open", false, SendOrigin::Printer);
        set(&mut dom, Some(true), Some(failed.clone()));
        set(&mut dom, Some(false), None);
        assert_eq!(shown(&dom), failed);
    }

    /// The signals `use_clear_old_failure` reads and writes, mounted alone in a page of their own.
    #[derive(Clone, Copy)]
    struct OldFailureKnobs {
        active: Signal<bool>,
        choice: Signal<String>,
        running: Signal<bool>,
        status: Signal<PrintStatus>,
        note: Signal<String>,
        partial: Signal<Option<PartialPrint>>,
    }

    type OldFailureOut = std::rc::Rc<std::cell::RefCell<Option<OldFailureKnobs>>>;

    fn old_failure_page() -> (VirtualDom, OldFailureKnobs) {
        fn app() -> Element {
            let out = use_context::<OldFailureOut>();
            let knobs = OldFailureKnobs {
                active: use_signal(|| true),
                choice: use_signal(|| "printer-a".to_string()),
                running: use_signal(|| false),
                status: use_signal(PrintStatus::idle),
                note: use_signal(String::new),
                partial: use_signal(|| None),
            };
            *out.borrow_mut() = Some(knobs);
            use_clear_old_failure(
                knobs.active.into(),
                knobs.choice.into(),
                knobs.running.into(),
                knobs.status,
                knobs.note,
                knobs.partial,
            );
            rsx! {}
        }
        let out: OldFailureOut = Default::default();
        let mut dom = VirtualDom::new(app).with_root_context(out.clone());
        dom.rebuild_in_place();
        dom.process_events();
        let knobs = out.borrow().expect("signals");
        (dom, knobs)
    }

    /// An old failure goes when the person on this screen chooses another printer, or when the
    /// queue finishes a run that began with the failure in view. It stays when they were away,
    /// when the run began elsewhere, and when the failure is the screen's own newer one.
    #[test]
    fn an_old_failure_is_cleared_by_a_new_printer_or_a_queue_run_but_never_unseen() {
        use crate::print::status::SendOrigin;
        let (mut dom, mut k) = old_failure_page();
        let failed = || PrintStatus::failed("cover open", false, SendOrigin::Printer);
        let mut act = move |dom: &mut VirtualDom, change: &dyn Fn(&mut OldFailureKnobs)| {
            dom.in_runtime(|| change(&mut k));
            dom.process_events();
        };
        let shown = move |dom: &VirtualDom| dom.in_runtime(|| k.status.read().clone());

        // Another printer, chosen here: the old failure and its note go.
        act(&mut dom, &|k| {
            k.status.set(failed());
            k.note.set("2 of 5 copies were sent.".into());
        });
        act(&mut dom, &|k| k.choice.set("printer-b".into()));
        assert_eq!(shown(&dom), PrintStatus::idle());
        assert_eq!(dom.in_runtime(|| k.note.read().clone()), "");

        // Chosen while away: not read yet, so it stays, and it stays on the return.
        act(&mut dom, &|k| k.status.set(failed()));
        act(&mut dom, &|k| k.active.set(false));
        act(&mut dom, &|k| k.choice.set("printer-a".into()));
        act(&mut dom, &|k| k.active.set(true));
        assert_eq!(shown(&dom), failed(), "a change while away leaves it");

        // A queue run that began with the failure in view clears it when the run ends.
        act(&mut dom, &|k| k.running.set(true));
        assert_eq!(shown(&dom), failed(), "still there while the queue runs");
        act(&mut dom, &|k| k.running.set(false));
        assert_eq!(shown(&dom), PrintStatus::idle());

        // A run that began while the person was elsewhere does not clear it.
        act(&mut dom, &|k| k.status.set(failed()));
        act(&mut dom, &|k| k.active.set(false));
        act(&mut dom, &|k| k.running.set(true));
        act(&mut dom, &|k| k.active.set(true));
        act(&mut dom, &|k| k.running.set(false));
        assert_eq!(shown(&dom), failed(), "a run they did not see start");

        // The screen's own send is not a queue run: the busy flag follows it, and its new failure
        // is the one to keep.
        let sending = PrintStatus::Sending {
            test: false,
            origin: SendOrigin::Printer,
        };
        act(&mut dom, &|k| k.status.set(sending.clone()));
        act(&mut dom, &|k| k.running.set(true));
        let newer = PrintStatus::failed("paper out", false, SendOrigin::Printer);
        act(&mut dom, &|k| k.status.set(newer.clone()));
        act(&mut dom, &|k| k.running.set(false));
        assert_eq!(shown(&dom), newer, "the newer failure stays");

        // Even if the busy flag came before the send (the other order): a different failure than
        // the one in view when the run began is not the one to clear.
        act(&mut dom, &|k| k.running.set(true));
        let latest = PrintStatus::failed("jam", false, SendOrigin::Printer);
        act(&mut dom, &|k| k.status.set(latest.clone()));
        act(&mut dom, &|k| k.running.set(false));
        assert_eq!(shown(&dom), latest, "a failure that arrived during the run");

        // A result that is not a failure is left to the rules it already has.
        let sent = PrintStatus::Sent {
            test: false,
            origin: SendOrigin::Printer,
            detail: "Sent.".into(),
            at: "now".into(),
        };
        act(&mut dom, &|k| k.status.set(sent.clone()));
        act(&mut dom, &|k| k.choice.set("printer-c".into()));
        assert_eq!(shown(&dom), sent);
    }

    /// What a test does to the page's values in one step.
    type Change<'a> = &'a dyn Fn(&mut OldFailureKnobs);

    /// 2 of 5 copies went out on printer A and the job failed. A tap on printer B clears the
    /// screen, but a tap back on A brings the failure, its note and the copies already sent back,
    /// so the retry sends the remaining 3 and not all 5 again. Anything newer than the failure
    /// (a send, another label) makes the stored one stale.
    #[test]
    fn choosing_the_failed_printer_again_brings_back_the_failure_and_its_retry() {
        use crate::print::status::SendOrigin;
        let (mut dom, mut k) = old_failure_page();
        let failed = || PrintStatus::failed("cover open", false, SendOrigin::Printer);
        let note = "2 of 5 copies were sent.";
        let label = Rendered {
            png: vec![1, 2, 3],
            width_um: 50_000,
            length_um: 30_000,
        };
        let adjust = Adjust::default();
        let mut act = move |dom: &mut VirtualDom, change: &dyn Fn(&mut OldFailureKnobs)| {
            dom.in_runtime(|| change(&mut k));
            dom.process_events();
        };
        let fail_on_a = |dom: &mut VirtualDom, act: &mut dyn FnMut(&mut VirtualDom, Change<'_>)| {
            act(dom, &|k| k.choice.set("printer-a".into()));
            act(dom, &|k| {
                k.status.set(failed());
                k.note.set(note.into());
                k.partial.set(Some(PartialPrint {
                    request: CopyRequest::new("printer-a", 5, adjust, &label),
                    sent: 2,
                }));
            });
        };
        let sent_of = move |dom: &VirtualDom| {
            dom.in_runtime(|| k.partial.read().as_ref().map(|partial| partial.sent))
        };

        fail_on_a(&mut dom, &mut act);
        act(&mut dom, &|k| k.choice.set("printer-b".into()));
        assert_eq!(
            dom.in_runtime(|| k.status.read().clone()),
            PrintStatus::idle()
        );
        assert_eq!(sent_of(&dom), None, "cleared on printer B");
        act(&mut dom, &|k| k.choice.set("printer-a".into()));
        assert_eq!(dom.in_runtime(|| k.status.read().clone()), failed());
        assert_eq!(dom.in_runtime(|| k.note.read().clone()), note);
        assert_eq!(sent_of(&dom), Some(2), "the retry sends only the rest");

        // A different printer than the one that failed brings nothing back.
        act(&mut dom, &|k| k.choice.set("printer-b".into()));
        act(&mut dom, &|k| k.choice.set("printer-c".into()));
        assert_eq!(
            dom.in_runtime(|| k.status.read().clone()),
            PrintStatus::idle()
        );

        // A newer result in between: the old failure is stale and stays away.
        act(&mut dom, &|k| k.choice.set("printer-a".into()));
        act(&mut dom, &|k| k.choice.set("printer-b".into()));
        act(&mut dom, &|k| {
            k.status.set(PrintStatus::Sending {
                test: false,
                origin: SendOrigin::Printer,
            })
        });
        act(&mut dom, &|k| k.status.set(PrintStatus::idle()));
        act(&mut dom, &|k| k.choice.set("printer-a".into()));
        assert_eq!(
            dom.in_runtime(|| k.status.read().clone()),
            PrintStatus::idle()
        );

        // A different label: the stored failure is for the old one.
        fail_on_a(&mut dom, &mut act);
        act(&mut dom, &|k| k.choice.set("printer-b".into()));
        dom.in_runtime(|| *crate::file_bar::LABEL_EPOCH.write() += 1);
        dom.process_events();
        act(&mut dom, &|k| k.choice.set("printer-a".into()));
        assert_eq!(
            dom.in_runtime(|| k.status.read().clone()),
            PrintStatus::idle()
        );
    }

    /// The rule above is tested on its own; the screen's signals cannot be reached from outside,
    /// so this checks that the screen uses it, with its own status, note and record of copies.
    #[test]
    fn the_print_screen_uses_the_old_failure_rule() {
        let source = include_str!("print_tab.rs");
        let screen = &source[source.find("pub fn PrintTab(").expect("the screen")..];
        let screen = &screen[..screen
            .find("#[cfg(test)]\nmod tests")
            .expect("the tests after it")];
        assert!(
            screen.contains("use_clear_old_failure(\n        active,\n        choice.into(),")
                && screen.contains(
                    "        status,\n        copies_note,\n        partial_print,\n    );"
                ),
            "the call"
        );
    }

    /// A different label starts the Print screen fresh (copies, notes, zoom), but never under
    /// a job that is still going out, and an edit of the same label (its size) leaves it be.
    #[test]
    fn a_different_label_starts_the_print_screen_fresh_but_not_under_a_running_job() {
        use std::cell::RefCell;
        use std::rc::Rc;
        type Out = Rc<RefCell<Option<NewLabelState>>>;
        fn app() -> Element {
            let out = use_context::<Out>();
            let state = NewLabelState {
                copies: use_signal(|| 1),
                copies_text: use_signal(|| "1".to_string()),
                copies_note: use_signal(String::new),
                queue_note: use_signal(String::new),
                partial_print: use_signal(|| None),
                status: use_signal(PrintStatus::idle),
            };
            *out.borrow_mut() = Some(state);
            use_fresh_for_new_label(state);
            rsx! {}
        }
        let out: Out = Default::default();
        let mut dom = VirtualDom::new(app).with_root_context(out.clone());
        dom.rebuild_in_place();
        dom.process_events();
        let mut state = out.borrow().expect("state");
        let fill = |dom: &mut VirtualDom, state: &mut NewLabelState| {
            dom.in_runtime(|| {
                state.copies.set(5);
                state.copies_text.set("5".into());
                state.queue_note.set("Added to the queue: x".into());
                *crate::menu_bar::ZOOM_CHOICE.write() = 800;
            });
            dom.process_events();
        };
        let epoch = |dom: &VirtualDom| dom.in_runtime(|| *crate::file_bar::LABEL_EPOCH.read());
        let before = epoch(&dom);

        // A size edit of the same label is not a different label.
        let mut editor = Editor::new(crate::test_label_document(40_000, 30_000));
        assert!(
            crate::inspector::label::resize_label_report(&mut editor, 50.0, Some(30.0)).is_some()
        );
        fill(&mut dom, &mut state);
        assert_eq!(epoch(&dom), before);
        assert_eq!(dom.in_runtime(|| (state.copies)()), 5);
        assert_eq!(dom.in_runtime(|| *crate::menu_bar::ZOOM_CHOICE.read()), 800);

        // A running job keeps its copies and notes.
        dom.in_runtime(|| {
            state.status.set(PrintStatus::Sending {
                test: false,
                origin: crate::print::status::SendOrigin::Printer,
            });
            crate::file_bar::label_replaced();
        });
        dom.process_events();
        assert_eq!(dom.in_runtime(|| (state.copies)()), 5);
        assert_eq!(
            dom.in_runtime(|| state.queue_note.read().clone()),
            "Added to the queue: x"
        );

        // A different label: copies 1, no notes, and the zoom fits again.
        dom.in_runtime(|| state.status.set(PrintStatus::idle()));
        dom.process_events();
        dom.in_runtime(crate::file_bar::label_replaced);
        dom.process_events();
        assert_eq!(dom.in_runtime(|| (state.copies)()), 1);
        assert_eq!(dom.in_runtime(|| state.copies_text.read().clone()), "1");
        assert_eq!(dom.in_runtime(|| state.queue_note.read().clone()), "");
        assert_eq!(dom.in_runtime(|| *crate::menu_bar::ZOOM_CHOICE.read()), 0);
        assert!(epoch(&dom) > before);
    }
}
