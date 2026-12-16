//! The raster producer: decodes the document, fits and dithers pages, and
//! streams validated bands to the actor over a bounded channel (capacity 4,
//! per the spec, so memory stays flat whatever the document size).
//!
//! Copies are expanded **page-major**: each source page is rasterized once
//! and emitted `copies` times (copies share one raster buffer). When the
//! driver uses native copies (see [`crate::pipeline::native_copies`]) each
//! page is emitted once and the driver repeats it; the job's copy count is
//! passed through in [`reyin_model::raster::JobSetup`].

#[cfg(feature = "formats")]
use std::io::Cursor;
#[cfg(feature = "pdf")]
use std::sync::Arc;

use bytes::Bytes;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use reyin_model::Error;
use reyin_model::device::DeviceProfile;
use reyin_model::document::DocumentFormat;
use reyin_model::driver::{Confirmation, Driver, PhysicalLabels};
use reyin_model::options::ResolvedOptions;
use reyin_model::raster::PageSetup;
#[cfg(any(feature = "formats", feature = "pdf"))]
use reyin_model::raster::RasterBand;
#[cfg(any(feature = "formats", feature = "pdf"))]
use reyin_model::units::Dpi;

use crate::error;
#[cfg(any(feature = "formats", feature = "pdf"))]
use crate::pipeline::geometry::{self, PageSpec};

/// Band channel capacity (spec: bounded so memory stays flat).
pub(crate) const BAND_CHANNEL: usize = 4;
/// Rows per emitted band.
#[cfg(any(feature = "formats", feature = "pdf"))]
pub(crate) const BAND_ROWS: u32 = 128;
/// Page cap handed to the PDF backend.
#[cfg(feature = "pdf")]
const PDF_MAX_PAGES: u32 = 100;

/// One event from the producer to the job runner.
#[cfg_attr(not(feature = "formats"), allow(dead_code))]
pub(crate) enum SourceEvent {
    /// Document opened; carries the page count and label total when known.
    Begin {
        /// Source pages, when the format reports it.
        pages: Option<u32>,
    },
    /// A raw byte stream (raw jobs only).
    Raw {
        /// The bytes.
        data: Bytes,
    },
    /// Raw commands inside an open label page. The submit-time preflight numbered the
    /// element in document order (from 1) and checked it; the encoder checks the same
    /// bytes again as its last line of defence and does not number them, so a refusal
    /// there has one numbering at most, the submit-time one.
    #[cfg(feature = "render")]
    ElementRaw {
        /// The element's printer commands.
        data: Bytes,
    },
    /// A page begins; the runner calls `begin_page` with this setup.
    Page {
        /// The page setup.
        setup: PageSetup,
    },
    /// One band of the current page, validated against it.
    Band {
        /// First row, dots from the page top.
        y: u32,
        /// Rows in the band.
        rows: u32,
        /// Width in dots.
        width: u32,
        /// `rows * ceil(width / 8)` packed bytes.
        data: Box<[u8]>,
    },
    /// The current page is complete.
    PageEnd,
    /// The producer failed; the runner aborts the job.
    Failed(Error),
    /// The producer finished the document. Only `spawn` sends it, after the
    /// producer returned `Ok`; a stream that closes without it failed.
    End,
}

/// Everything the producer needs for one job attempt.
#[cfg_attr(not(feature = "formats"), allow(dead_code))]
pub(crate) struct ProducerPlan {
    /// The document format.
    pub(crate) format: DocumentFormat,
    /// The document bytes (from the spool or, for secrets, memory).
    pub(crate) data: Bytes,
    /// Resolved options.
    pub(crate) options: ResolvedOptions,
    /// Validated media-specific raster width; raw streams have no raster width.
    pub(crate) printable_width: Option<reyin_model::units::Dots>,
    /// Restart position: skip this many page emissions (resume).
    pub(crate) start_label: u32,
    /// Effective copies per source page in the emitted stream: the job's copy
    /// count for software expansion, 1 when the driver repeats pages itself.
    pub(crate) emissions_per_page: u32,
    #[cfg(feature = "render")]
    pub(crate) render_time: time::OffsetDateTime,
    #[cfg(feature = "render")]
    pub(crate) language: reyin_model::document::Language,
    /// The source is already fitted to the target size (PDF adapter); skip
    /// the fitter and only dither, so media offsets and orientation are
    /// applied exactly once.
    pub(crate) pre_fitted: bool,
    /// PDF backend (feature `pdf`); `None` when the host left PDF input off.
    #[cfg(feature = "pdf")]
    pub(crate) pdf_backend: Option<Arc<dyn reyin_pdf::PdfBackend>>,
}

#[cfg(any(feature = "formats", feature = "pdf", feature = "render"))]
impl ProducerPlan {
    pub(crate) fn raster_width(&self) -> Result<u32, Error> {
        self.printable_width
            .filter(|width| width.0 > 0)
            .map(|width| width.0)
            .ok_or_else(|| error::internal("raster plan has no validated printable width"))
    }
}

/// Whether the driver repeats copies itself (native copies) instead of the
/// pipeline expanding them. Native copies are only used with `BatchCounter`;
/// `PageReplies` and interactive encoders need one emission per label.
pub(crate) fn native_copies(driver: &dyn Driver, profile: &DeviceProfile) -> bool {
    driver.native_copies(profile) && matches!(driver.confirmation(), Confirmation::BatchCounter)
}

/// How many labels `driver` will print for `pages` source pages of a job with `copies`
/// copies, from the encoder's own page and copies model (spec DRV-9), before any page is
/// rendered or encoded.
///
/// It builds the encoder exactly as an attempt does (native copies only for streaming,
/// non-interactive drivers) and asks it, so the answer follows the copy command the
/// encoder will emit and not the requested copies alone. An encoder that refuses the copy
/// count (above its limit) returns its error, which the caller treats as a refusal.
pub(crate) fn expected_physical_labels(
    driver: &dyn Driver,
    profile: &DeviceProfile,
    options: &ResolvedOptions,
    pages: u32,
    copies: u32,
) -> Result<PhysicalLabels, Error> {
    let setup = |copies: u32| reyin_model::raster::JobSetup {
        job: reyin_model::ids::JobId::new(),
        options: options.clone(),
        copies,
        pages: Some(pages),
        title: String::new(),
    };
    let copies = copies.max(1);
    let mut probe = driver.new_job(profile, &setup(1))?;
    let interactive = probe.interactive().is_some();
    drop(probe);
    let native = native_copies(driver, profile) && !interactive;
    let (emissions_per_page, setup_copies) = if native { (1, copies) } else { (copies, 1) };
    let encoder = driver.new_job(profile, &setup(setup_copies))?;
    Ok(pages
        .checked_mul(emissions_per_page)
        .map_or(PhysicalLabels::Unknown, |n| encoder.physical_labels_for(n)))
}

/// Spawn the producer on a blocking thread; returns the event receiver.
pub(crate) fn spawn(runtime: &Handle, plan: ProducerPlan) -> mpsc::Receiver<SourceEvent> {
    spawn_with(runtime, move |tx| run(plan, tx))
}

/// Run `produce` on a blocking thread and end its stream with `End` on success,
/// or with `Failed` on an error or a panic.
///
/// A decoder that panics on hostile input (SE-3 M3) must fail the job: without the
/// catch the thread would unwind and drop `tx`. The runner treats a stream that
/// closes without `End` as a failure too (see `attempt.rs`); the catch keeps the
/// reason an internal error.
fn spawn_with(
    runtime: &Handle,
    produce: impl FnOnce(&mpsc::Sender<SourceEvent>) -> Result<(), Error> + Send + 'static,
) -> mpsc::Receiver<SourceEvent> {
    let (tx, rx) = mpsc::channel(BAND_CHANNEL);
    runtime.spawn_blocking(move || {
        // `AssertUnwindSafe`: after a panic nothing the closure touched is used
        // again; only `tx` is, to send one `Failed` event.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| produce(&tx)))
            .unwrap_or_else(|_| Err(error::internal("the document decoder panicked")));
        send(
            &tx,
            result.map_or_else(SourceEvent::Failed, |()| SourceEvent::End),
        );
        // Dropping `tx` closes the stream.
    });
    rx
}

/// Where a test makes the producer stop early (the producer-fault hook on
/// `Inner`, test builds only).
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum ProducerFault {
    /// Panic before `Begin`.
    PanicBeforeBegin,
    /// Panic after the first band of the first page.
    PanicMidPage,
    /// Close the stream (no `Failed`) after the first band of the first page.
    CloseMidPage,
    /// Close the stream (no `Failed`) before `Begin`.
    CloseBeforeBegin,
    /// Close the stream (no `End`) after the first page ended.
    CloseBetweenPages,
}

/// Wrap a real producer stream so it stops at `fault`.
#[cfg(test)]
pub(crate) fn with_fault(
    runtime: &Handle,
    mut real: mpsc::Receiver<SourceEvent>,
    fault: ProducerFault,
) -> mpsc::Receiver<SourceEvent> {
    use ProducerFault::*;
    // Forward the real stream up to the fault point.
    let mut forward = move |tx: &mpsc::Sender<SourceEvent>| {
        if matches!(fault, PanicBeforeBegin | CloseBeforeBegin) {
            return;
        }
        while let Some(event) = real.blocking_recv() {
            let stop = match fault {
                PanicMidPage | CloseMidPage => matches!(event, SourceEvent::Band { .. }),
                _ => matches!(event, SourceEvent::PageEnd),
            };
            send(tx, event);
            if stop {
                return;
            }
        }
    };
    match fault {
        PanicBeforeBegin | PanicMidPage => spawn_with(runtime, move |tx| {
            forward(tx);
            panic!("test fault: decoder panic")
        }),
        CloseBeforeBegin | CloseMidPage | CloseBetweenPages => {
            // A close with neither `End` nor `Failed`, so not through `spawn_with`.
            let (tx, rx) = mpsc::channel(BAND_CHANNEL);
            runtime.spawn_blocking(move || forward(&tx));
            rx
        }
    }
}

fn send(tx: &mpsc::Sender<SourceEvent>, event: SourceEvent) {
    // If the runner is gone (canceled), stop quietly.
    let _ = tx.blocking_send(event);
}

fn run(plan: ProducerPlan, tx: &mpsc::Sender<SourceEvent>) -> Result<(), Error> {
    match plan.format {
        DocumentFormat::Raw(_) => {
            send(tx, SourceEvent::Begin { pages: None });
            send(
                tx,
                SourceEvent::Raw {
                    data: plan.data.clone(),
                },
            );
            Ok(())
        }
        DocumentFormat::Png
        | DocumentFormat::Jpeg
        | DocumentFormat::PwgRaster
        | DocumentFormat::Urf => run_gray(plan, tx),
        DocumentFormat::Pdf => {
            #[cfg(feature = "pdf")]
            {
                run_pdf(plan, tx)
            }
            #[cfg(not(feature = "pdf"))]
            {
                Err(error::unsupported_format(
                    "PDF support is not compiled in (feature `pdf` is off)",
                ))
            }
        }
        DocumentFormat::Label => {
            #[cfg(feature = "render")]
            {
                crate::labels::produce(&plan, tx)
            }
            #[cfg(not(feature = "render"))]
            {
                Err(error::unsupported_format("label documents require render"))
            }
        }
        // DocumentFormat is non_exhaustive: an unknown format cannot be produced.
        _ => Err(error::unsupported_format("unknown document format")),
    }
}

#[cfg(feature = "formats")]
fn open_gray(
    format: DocumentFormat,
    data: Bytes,
) -> Result<Box<dyn reyin_formats::GraySource>, Error> {
    let limits = reyin_formats::Limits::default();
    let reader = Cursor::new(data);
    match format {
        DocumentFormat::Png => reyin_formats::png(reader, limits),
        DocumentFormat::Jpeg => reyin_formats::jpeg(reader, limits),
        DocumentFormat::PwgRaster => reyin_formats::pwg(reader, limits),
        DocumentFormat::Urf => reyin_formats::urf(reader, limits),
        other => Err(error::internal(format!("not an image format: {other:?}"))),
    }
}

fn run_gray(plan: ProducerPlan, tx: &mpsc::Sender<SourceEvent>) -> Result<(), Error> {
    #[cfg(not(feature = "formats"))]
    {
        let _ = (plan, tx);
        Err(error::unsupported_format(
            "image formats are not compiled in (feature `formats` is off)",
        ))
    }
    #[cfg(feature = "formats")]
    {
        let mut source = open_gray(plan.format.clone(), plan.data.clone())?;
        // Single-image formats have exactly one page; PWG/URF page counts are
        // only known once the stream is consumed.
        let pages = matches!(plan.format, DocumentFormat::Png | DocumentFormat::Jpeg).then_some(1);
        send(tx, SourceEvent::Begin { pages });
        run_source(&plan, &mut *source, tx)
    }
}

#[cfg(feature = "pdf")]
fn run_pdf(plan: ProducerPlan, tx: &mpsc::Sender<SourceEvent>) -> Result<(), Error> {
    let opts = reyin_pdf::PdfOptions {
        password: None,
        max_pages: PDF_MAX_PAGES,
        crop: reyin_pdf::CropMode::AutoLabel,
    };
    // A PDF job journaled while PDF input was on is refused after a restart
    // with it off, never rendered.
    let Some(backend) = &plan.pdf_backend else {
        return Err(error::unsupported_format(crate::manager::PDF_INPUT_OFF));
    };
    let doc = backend.open(plan.data.clone(), None)?;
    let pages = Some(doc.page_count());
    send(tx, SourceEvent::Begin { pages });
    let target = target_setup(&plan)?;
    let mut source = reyin_pdf::source_from_document(doc, &target, opts)?;
    run_source(&plan, &mut *source, tx)
}

/// Shared page loop over any [`reyin_formats::GraySource`].
#[cfg(any(feature = "formats", feature = "pdf"))]
fn run_source(
    plan: &ProducerPlan,
    source: &mut dyn reyin_formats::GraySource,
    tx: &mpsc::Sender<SourceEvent>,
) -> Result<(), Error> {
    let mut source_index: u32 = 0;
    let mut emission: u64 = 0;
    let mut next_page = source.next_page()?;
    while let Some(src_page) = next_page {
        let spec = page_spec(plan, &src_page)?;
        let mut target = setup_from_spec(plan, &spec, source_index)?;
        let raster = rasterize(source, &src_page, &target, plan)?;
        next_page = source.next_page()?;
        for copy_index in 0..plan.emissions_per_page {
            target.last = next_page.is_none() && copy_index + 1 == plan.emissions_per_page;
            let skip = emission < u64::from(plan.start_label);
            emission += 1;
            if skip {
                continue;
            }
            send(
                tx,
                SourceEvent::Page {
                    setup: target.clone(),
                },
            );
            let stride = RasterBand::min_stride(spec.width);
            let mut y = 0u32;
            while y < spec.length {
                let rows = BAND_ROWS.min(spec.length - y);
                spec.check_band(y, rows, spec.width)?;
                let start = y as usize * stride;
                let end = start + rows as usize * stride;
                send(
                    tx,
                    SourceEvent::Band {
                        y,
                        rows,
                        width: spec.width,
                        data: raster[start..end].into(),
                    },
                );
                y += rows;
            }
            send(tx, SourceEvent::PageEnd);
        }
        source_index += 1;
    }
    Ok(())
}

/// Compute the page spec for one source page.
#[cfg(any(feature = "formats", feature = "pdf"))]
fn page_spec(plan: &ProducerPlan, src_page: &reyin_formats::SourcePage) -> Result<PageSpec, Error> {
    let options = &plan.options;
    let dpi = options.resolution;
    let width = plan.raster_width()?;
    let length = match options.media_size.length {
        Some(len) => geometry::fixed_length(len, dpi.y)?,
        None => geometry::continuous_length(
            (src_page.width_px, src_page.height_px),
            src_page.dpi.unwrap_or(Dpi::square(203)),
            width,
            dpi,
            options.scaling,
        )?,
    };
    let spec = PageSpec { width, length, dpi };
    spec.validate()?;
    Ok(spec)
}

/// The target setup for a page (also handed to the PDF adapter).
#[cfg(any(feature = "formats", feature = "pdf"))]
fn setup_from_spec(plan: &ProducerPlan, spec: &PageSpec, index: u32) -> Result<PageSetup, Error> {
    Ok(PageSetup {
        index,
        width: reyin_model::units::Dots(spec.width),
        length: reyin_model::units::Dots(spec.length),
        dpi: spec.dpi,
        options: plan.options.clone(),
        last: false,
    })
}

#[cfg(feature = "pdf")]
fn target_setup(plan: &ProducerPlan) -> Result<PageSetup, Error> {
    // PDF pages are fitted internally by `reyin-pdf`; the target uses the
    // media geometry like any other job.
    let options = &plan.options;
    let dpi = options.resolution;
    let width = plan.raster_width()?;
    let length = match options.media_size.length {
        Some(len) => geometry::fixed_length(len, dpi.y)?,
        // Continuous PDF: the adapter needs a target length upfront; use a
        // 1:1 mapping of the first page's natural size is not available here,
        // so continuous PDF requires fixed-length media for now (documented
        // in the crate spec).
        None => {
            return Err(error::unsupported_format(
                "PDF on continuous media needs a fixed media length in this build",
            ));
        }
    };
    let spec = PageSpec { width, length, dpi };
    spec.validate()?;
    setup_from_spec(plan, &spec, 0)
}

/// Fit (scale/rotate/offset) and dither one page into an owned 1-bit buffer.
/// With `pre_fitted` (the PDF adapter) the source bands are already
/// target-sized: skip the fitter and only dither, so media offsets and
/// orientation are applied exactly once.
#[cfg(any(feature = "formats", feature = "pdf"))]
fn rasterize(
    source: &mut dyn reyin_formats::GraySource,
    src_page: &reyin_formats::SourcePage,
    target: &PageSetup,
    plan: &ProducerPlan,
) -> Result<Vec<u8>, Error> {
    let stride = RasterBand::min_stride(target.width.0);
    let mut page = vec![0u8; stride * target.length.0 as usize];
    let mut ditherer = reyin_formats::ditherer(map_dither(plan.options.dither), target.width.0);
    let mut packed: Vec<u8> = Vec::new();
    let mut place = |info: reyin_formats::RasterBandInfo, data: &[u8]| -> Result<(), Error> {
        // The band lands inside the page by construction; revalidate anyway
        // (geometry is validated before any write).
        let spec = PageSpec {
            width: target.width.0,
            length: target.length.0,
            dpi: target.dpi,
        };
        spec.check_band(info.y, info.rows, info.width)?;
        let start = info.y as usize * stride;
        let end = start + info.rows as usize * info.stride;
        page.get_mut(start..end)
            .ok_or_else(|| {
                error::internal(format!(
                    "fitted band {}..{} outside the page buffer",
                    start, end
                ))
            })?
            .copy_from_slice(&data[..info.rows as usize * info.stride]);
        Ok(())
    };
    if plan.pre_fitted {
        let mut gray = Vec::new();
        while let Some(info) = source.next_band(target.length.0, &mut gray)? {
            let band = reyin_model::raster::GrayBand {
                y: info.y,
                rows: info.rows,
                width: info.width,
                stride: info.stride,
                data: &gray[..info.rows as usize * info.stride],
            };
            packed.clear();
            let out = ditherer.band(&band, &mut packed);
            place(out, &packed)?;
        }
        return Ok(page);
    }
    let mut fitter = reyin_formats::Fitter::new(
        *src_page,
        target,
        map_scaling(plan.options.scaling),
        plan.options.orientation,
    );
    let mut sink = |band: reyin_model::raster::GrayBand<'_>| -> Result<(), Error> {
        packed.clear();
        let info = ditherer.band(&band, &mut packed);
        place(info, &packed)
    };
    fitter.process(source, &mut sink)?;
    Ok(page)
}

#[cfg(any(feature = "formats", feature = "pdf"))]
fn map_scaling(scaling: reyin_model::options::Scaling) -> reyin_formats::fit::Scaling {
    match scaling {
        reyin_model::options::Scaling::None => reyin_formats::fit::Scaling::None,
        reyin_model::options::Scaling::Fit => reyin_formats::fit::Scaling::Fit,
        reyin_model::options::Scaling::Fill => reyin_formats::fit::Scaling::Fill,
        reyin_model::options::Scaling::Auto => reyin_formats::fit::Scaling::Auto,
    }
}

#[cfg(any(feature = "formats", feature = "pdf"))]
fn map_dither(dither: reyin_model::options::Dither) -> reyin_formats::Dither {
    match dither {
        reyin_model::options::Dither::Threshold { level } => {
            reyin_formats::Dither::Threshold { level }
        }
        reyin_model::options::Dither::Ordered => reyin_formats::Dither::Ordered,
        reyin_model::options::Dither::FloydSteinberg => reyin_formats::Dither::FloydSteinberg,
        reyin_model::options::Dither::Atkinson => reyin_formats::Dither::Atkinson,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::options::PrintOptions;
    use reyin_model::testing::test_profile;

    fn options() -> ResolvedOptions {
        PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: reyin_model::units::Um::from_mm(100),
                length: Some(reyin_model::units::Um::from_mm(150)),
            }),
            ..Default::default()
        }
        .resolve(&reyin_model::testing::NullDriver.capabilities(&test_profile()))
        .unwrap()
    }

    #[cfg(not(feature = "formats"))]
    #[test]
    fn disabled_image_decoder_returns_unsupported_format() {
        let plan = ProducerPlan {
            format: DocumentFormat::Png,
            data: Bytes::from_static(b"not decoded"),
            options: options(),
            printable_width: Some(
                reyin_model::testing::NullDriver
                    .printable_width(&test_profile(), &options())
                    .unwrap(),
            ),
            start_label: 0,
            emissions_per_page: 1,
            #[cfg(feature = "render")]
            render_time: time::OffsetDateTime::UNIX_EPOCH,
            #[cfg(feature = "render")]
            language: reyin_model::document::Language::Zpl,
            pre_fitted: false,
        };
        let (tx, _rx) = mpsc::channel(BAND_CHANNEL);
        assert_eq!(
            run(plan, &tx).unwrap_err().code,
            reyin_model::ErrorCode::EUnsupportedFormat
        );
    }

    #[cfg(feature = "formats")]
    #[tokio::test(flavor = "multi_thread")]
    async fn png_produces_a_page_of_bands() {
        let data = reyin_fixtures::input("gradient_400x300.png");
        let plan = ProducerPlan {
            format: DocumentFormat::Png,
            data: data.into(),
            options: options(),
            printable_width: Some(
                reyin_model::testing::NullDriver
                    .printable_width(&test_profile(), &options())
                    .unwrap(),
            ),
            start_label: 0,
            emissions_per_page: 1,
            #[cfg(feature = "render")]
            render_time: time::OffsetDateTime::UNIX_EPOCH,
            #[cfg(feature = "render")]
            language: reyin_model::document::Language::Zpl,
            pre_fitted: false,
            #[cfg(feature = "pdf")]
            pdf_backend: Some(std::sync::Arc::new(
                reyin_pdf::testutil::FakeBackend::simple(),
            )),
        };
        let (tx, mut rx) = mpsc::channel(BAND_CHANNEL);
        let handle = tokio::task::spawn_blocking(move || {
            let _ = run(plan, &tx);
        });
        let mut pages = 0u32;
        let mut bands = 0u32;
        let mut failed = None;
        while let Some(ev) = rx.recv().await {
            match ev {
                SourceEvent::Begin { pages: p } => {
                    assert_eq!(p, Some(1), "a PNG has exactly one page");
                }
                SourceEvent::Page { .. } => pages += 1,
                SourceEvent::Band { .. } => bands += 1,
                SourceEvent::PageEnd | SourceEvent::End => {}
                SourceEvent::Failed(e) => failed = Some(e),
                SourceEvent::Raw { .. } | SourceEvent::ElementRaw { .. } => {
                    panic!("png is not raw")
                }
            }
        }
        handle.await.unwrap();
        assert!(failed.is_none(), "producer failed: {failed:?}");
        assert_eq!(pages, 1, "one page");
        assert!(bands > 0, "bands were produced");
    }
    #[cfg(feature = "pdf")]
    #[tokio::test]
    async fn resume_positions_preserve_page_major_rasters_and_final_marker() {
        async fn collect(start_label: u32) -> Vec<(u32, bool, Vec<u8>)> {
            let backend = reyin_pdf::testutil::FakeBackend {
                pages: vec![
                    reyin_pdf::testutil::FakePage::blank(72.0, 36.0),
                    reyin_pdf::testutil::FakePage::solid(72.0, 36.0),
                    reyin_pdf::testutil::FakePage::letter_with((20.0, 20.0, 200.0, 100.0)),
                ],
            };
            let plan = ProducerPlan {
                format: DocumentFormat::Pdf,
                data: Bytes::from_static(b"fake"),
                options: options(),
                printable_width: Some(
                    reyin_model::testing::NullDriver
                        .printable_width(&test_profile(), &options())
                        .unwrap(),
                ),
                start_label,
                emissions_per_page: 3,
                #[cfg(feature = "render")]
                render_time: time::OffsetDateTime::UNIX_EPOCH,
                #[cfg(feature = "render")]
                language: reyin_model::document::Language::Zpl,
                pre_fitted: true,
                pdf_backend: Some(Arc::new(backend)),
            };
            let mut rx = spawn(&Handle::current(), plan);
            let mut pages: Vec<(u32, bool, Vec<u8>)> = Vec::new();
            while let Some(event) = rx.recv().await {
                match event {
                    SourceEvent::Page { setup } => {
                        pages.push((setup.index, setup.last, Vec::new()))
                    }
                    SourceEvent::Band { data, .. } => {
                        pages.last_mut().unwrap().2.extend_from_slice(&data)
                    }
                    SourceEvent::Failed(e) => panic!("producer failed: {e}"),
                    _ => {}
                }
            }
            pages
        }
        let baseline = collect(0).await;
        assert_eq!(baseline.len(), 9);
        assert_eq!(baseline.iter().filter(|p| p.1).count(), 1);
        assert!(baseline[8].1);
        assert_ne!(baseline[0].2, baseline[3].2);
        for start in [1, 3, 4, 8, 9] {
            assert_eq!(
                collect(start).await,
                baseline[start as usize..],
                "resume {start}"
            );
        }
    }

    /// SE-3 M3: a panic in the producer ends its stream with `Failed(EInternal)`
    /// instead of a silent close.
    #[tokio::test]
    async fn a_producer_panic_sends_failed_with_an_internal_error() {
        let mut events = spawn_with(&Handle::current(), |tx| {
            send(tx, SourceEvent::Begin { pages: Some(1) });
            panic!("test: decoder panic");
        });
        assert!(matches!(
            events.recv().await,
            Some(SourceEvent::Begin { .. })
        ));
        let Some(SourceEvent::Failed(error)) = events.recv().await else {
            panic!("a panic must end the stream with Failed");
        };
        assert_eq!(error.code, reyin_model::ErrorCode::EInternal);
        assert!(events.recv().await.is_none());
    }
}
