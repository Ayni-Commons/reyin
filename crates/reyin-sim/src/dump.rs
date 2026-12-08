//! Write what a simulated printer printed to files, and compare a printed page with a
//! reference picture: the virtual-printer harness's output and its check.
//!
//! A dump is output files, never state the simulator reads back: page PNGs (8-bit
//! grayscale, black and white only) and a `timeline.log` of the device's events. The
//! standalone `reyin-sim` and the development `reyin-server` both write with these
//! functions, so a page from either looks the same.
//!
//! A printed label can carry personal data, so on Unix the files are created readable by
//! their owner only (0600) and a directory this module creates is 0700. One run writes at
//! most [`MAX_DUMP_FILES`] files and [`MAX_DUMP_BYTES`] bytes ([`DumpBudget`]); past that the
//! prints go on and nothing more is written. The timeline is one `Debug` line per event, a
//! development log, not a stable format.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{SimDevice, SimEvent, SimPage};

/// Largest page, in pixels, that is written as a PNG or compared (10 000 x 10 000 dots).
pub const MAX_DUMP_PIXELS: usize = 100_000_000;

/// Largest PNG [`compare_png`] decodes, in bytes.
pub const MAX_COMPARE_PNG_BYTES: usize = 64 * 1024 * 1024;

/// The timeline file name inside a dump directory.
pub const TIMELINE_FILE: &str = "timeline.log";

/// Most files one run keeps in its dump directory (pages, and the server's per-job timelines).
pub const MAX_DUMP_FILES: u64 = 10_000;

/// Most bytes one run writes into kept files of its dump directory (1 GiB).
pub const MAX_DUMP_BYTES: u64 = 1 << 30;

/// What one run may still write into its dump directory, shared by all its connections. A
/// timeline that replaces the previous one (`reyin-sim`) is bounded by the device's own
/// timeline cap and is not counted.
#[derive(Debug)]
pub struct DumpBudget {
    max_files: u64,
    max_bytes: u64,
    /// Files and bytes reserved so far, and whether a refusal was already reported.
    used: std::sync::Mutex<(u64, u64, bool)>,
}

impl Default for DumpBudget {
    fn default() -> Self {
        Self::new(MAX_DUMP_FILES, MAX_DUMP_BYTES)
    }
}

impl DumpBudget {
    /// A budget of `max_files` files and `max_bytes` bytes.
    pub fn new(max_files: u64, max_bytes: u64) -> Self {
        Self {
            max_files,
            max_bytes,
            used: std::sync::Mutex::new((0, 0, false)),
        }
    }

    /// Reserve room for one file of `bytes`. When it would pass a limit nothing is reserved
    /// and the error says whether this is the first refusal (report it once).
    pub fn take(&self, bytes: usize) -> Result<(), DumpError> {
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        let (files, total, reported) = &mut *used;
        if *files < self.max_files && total.saturating_add(bytes) <= self.max_bytes {
            *files += 1;
            *total += bytes;
            return Ok(());
        }
        let first = !*reported;
        *reported = true;
        Err(DumpError::LimitReached { first })
    }
}

/// Why a dump or a comparison failed.
#[derive(Debug)]
pub enum DumpError {
    /// The page has no area, is larger than [`MAX_DUMP_PIXELS`], or its raster is not
    /// `ceil(width / 8) * length` bytes.
    InvalidPage,
    /// A PNG could not be read or written.
    Png(String),
    /// A file could not be written.
    Io(std::io::Error),
    /// The run's [`DumpBudget`] is spent: the page was printed but not written. `first` is
    /// true only for the first refusal of the run.
    LimitReached {
        /// Whether this is the run's first refusal.
        first: bool,
    },
}

impl std::fmt::Display for DumpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPage => f.write_str("invalid or oversized page for a PNG dump"),
            Self::Png(why) => write!(f, "PNG: {why}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::LimitReached { .. } => write!(
                f,
                "dump limit reached ({MAX_DUMP_FILES} files or {MAX_DUMP_BYTES} bytes per run by \
                 default): later pages are printed but not written"
            ),
        }
    }
}

impl std::error::Error for DumpError {}

impl From<std::io::Error> for DumpError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Encode one printed page as an 8-bit grayscale PNG: a black dot is 0, a blank dot 255.
pub fn page_png(page: &SimPage) -> Result<Vec<u8>, DumpError> {
    let width = page.width as usize;
    let length = page.length as usize;
    let stride = width.div_ceil(8);
    let pixels = width.checked_mul(length).ok_or(DumpError::InvalidPage)?;
    if width == 0
        || length == 0
        || pixels > MAX_DUMP_PIXELS
        || Some(page.raster.len()) != stride.checked_mul(length)
    {
        return Err(DumpError::InvalidPage);
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, page.width, page.length);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let png_error = |e: png::EncodingError| DumpError::Png(e.to_string());
        let mut writer = encoder.write_header().map_err(png_error)?;
        let mut stream = writer.stream_writer().map_err(png_error)?;
        let mut row = vec![0u8; width];
        for y in 0..length {
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = if page.raster[y * stride + x / 8] & (0x80 >> (x % 8)) == 0 {
                    255
                } else {
                    0
                };
            }
            stream.write_all(&row)?;
        }
        stream.finish().map_err(png_error)?;
    }
    Ok(out)
}

/// Write `bytes` to a new file at `path` (0600 on Unix); an existing file is never replaced.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), DumpError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

/// Create `directory` and any missing parent, each 0700 on Unix. A directory that already
/// exists keeps its mode.
pub fn create_directory(directory: &Path) -> Result<(), DumpError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(directory)?;
    Ok(())
}

/// Create `directory` if needed (see [`create_directory`]) and check that it holds no
/// `<prefix>-*.png` from an earlier run, so page numbers start at 0 and no earlier page is
/// mistaken for a new one.
pub fn prepare_directory(directory: &Path, prefix: &str) -> Result<(), DumpError> {
    create_directory(directory)?;
    let start = format!("{prefix}-");
    for entry in std::fs::read_dir(directory)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&start) && name.ends_with(".png") {
            return Err(DumpError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "{} already holds {name}: dump into an empty directory",
                    directory.display()
                ),
            )));
        }
    }
    Ok(())
}

/// Write one page as `<prefix>-NNNNNN.png` in `directory`, counted against `budget`.
fn write_page(
    page: &SimPage,
    directory: &Path,
    prefix: &str,
    number: usize,
    budget: &DumpBudget,
) -> Result<PathBuf, DumpError> {
    let png = page_png(page)?;
    budget.take(png.len())?;
    let path = directory.join(format!("{prefix}-{number:06}.png"));
    write_new(&path, &png)?;
    Ok(path)
}

/// Write each page as `<prefix>-NNNNNN.png` in `directory`, numbered from `first`, and return
/// the paths written. A file that already exists is an error and is left alone; the first
/// error stops the writing (the pages before it stay written).
pub fn write_pages(
    pages: &[SimPage],
    directory: &Path,
    prefix: &str,
    first: usize,
    budget: &DumpBudget,
) -> Result<Vec<PathBuf>, DumpError> {
    let mut written = Vec::with_capacity(pages.len());
    for (offset, page) in pages.iter().enumerate() {
        written.push(write_page(page, directory, prefix, first + offset, budget)?);
    }
    Ok(written)
}

/// Write the pages `device` printed since the last call as `page-NNNNNN.png`. `dumped` counts
/// the pages handled so far over the device's life, pages the device no longer keeps
/// ([`SimDevice::pages_dropped`]) included. Every page is tried once: `dumped` moves past it
/// whether it was written or not, so one page that cannot be written (too large, disk full)
/// never blocks the pages after it. On an error the pages after the failed one are tried on
/// the next call; once the budget is spent, every later page is skipped.
pub fn write_new_pages(
    device: &SimDevice,
    directory: &Path,
    dumped: &mut usize,
    budget: &DumpBudget,
) -> Result<Vec<PathBuf>, DumpError> {
    let pages = device.printed();
    let dropped = usize::try_from(device.pages_dropped()).unwrap_or(usize::MAX);
    if *dumped < dropped {
        *dumped = dropped;
    }
    let start = (*dumped - dropped).min(pages.len());
    let mut written = Vec::new();
    let mut limit = None;
    for page in &pages[start..] {
        let number = *dumped;
        *dumped += 1;
        match write_page(page, directory, "page", number, budget) {
            Ok(path) => written.push(path),
            Err(DumpError::LimitReached { first }) => {
                limit.get_or_insert(DumpError::LimitReached { first });
            }
            Err(error) => return Err(error),
        }
    }
    match limit {
        Some(error) => Err(error),
        None => Ok(written),
    }
}

/// The timeline as text, one event per line, oldest first.
pub fn timeline_text(events: &[SimEvent]) -> String {
    let mut text = String::new();
    for event in events {
        text.push_str(&format!("{event:?}\n"));
    }
    text
}

/// Replace `<directory>/timeline.log` with the device's timeline (written to a new
/// temporary file first, then renamed over the old one).
pub fn write_timeline(device: &SimDevice, directory: &Path) -> Result<PathBuf, DumpError> {
    write_timeline_events(&device.timeline(), directory, TIMELINE_FILE, None)
}

/// Replace `<directory>/<name>` with `events`, one per line. With a `budget` the file is a
/// new one that stays (the server's per-job timeline) and counts against it.
pub fn write_timeline_events(
    events: &[SimEvent],
    directory: &Path,
    name: &str,
    budget: Option<&DumpBudget>,
) -> Result<PathBuf, DumpError> {
    let text = timeline_text(events);
    if let Some(budget) = budget {
        budget.take(text.len())?;
    }
    let path = directory.join(name);
    let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temporary);
    write_new(&temporary, text.as_bytes())?;
    std::fs::rename(&temporary, &path)?;
    Ok(path)
}

/// The result of comparing two pictures dot by dot after both are reduced to black and white.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// Size of the first picture (width, height) in pixels.
    pub size_a: (u32, u32),
    /// Size of the second picture.
    pub size_b: (u32, u32),
    /// Pixels black in one picture and white in the other. Not counted when the sizes differ
    /// (then 0, and [`Comparison::equal`] is false): check [`Comparison::same_size`].
    pub differing: u64,
    /// Black pixels in the first picture.
    pub black_a: u64,
    /// Black pixels in the second picture.
    pub black_b: u64,
}

impl Comparison {
    /// Both pictures have the same width and height.
    pub fn same_size(&self) -> bool {
        self.size_a == self.size_b
    }

    /// Same size and no differing pixel.
    pub fn equal(&self) -> bool {
        self.size_a == self.size_b && self.differing == 0
    }
}

/// A decoded picture reduced to black and white: `true` is black.
struct BlackWhite {
    width: u32,
    height: u32,
    dots: Vec<bool>,
}

/// Decode a PNG of any colour type and reduce it to black and white: a pixel is black when
/// its luminance is below `threshold` (0 to 255) and it is not mostly transparent.
fn black_white(bytes: &[u8], threshold: u8) -> Result<BlackWhite, DumpError> {
    if bytes.len() > MAX_COMPARE_PNG_BYTES {
        return Err(DumpError::Png("file too large".into()));
    }
    let png_error = |e: png::DecodingError| DumpError::Png(e.to_string());
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(png_error)?;
    let (width, height) = (reader.info().width, reader.info().height);
    if (width as usize).saturating_mul(height as usize) > MAX_DUMP_PIXELS {
        return Err(DumpError::Png("picture too large".into()));
    }
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| DumpError::Png("picture too large".into()))?;
    let mut buffer = vec![0u8; size];
    let frame = reader.next_frame(&mut buffer).map_err(png_error)?;
    let channels = frame.color_type.samples();
    let stride = frame.line_size;
    let mut dots = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height as usize {
        let row = &buffer[y * stride..y * stride + width as usize * channels];
        for pixel in row.chunks_exact(channels) {
            let (luma, alpha) = match pixel {
                [g] => (u32::from(*g), 255),
                [g, a] => (u32::from(*g), *a),
                [r, g, b] => (luma(*r, *g, *b), 255),
                [r, g, b, a] => (luma(*r, *g, *b), *a),
                _ => return Err(DumpError::Png("unexpected pixel layout".into())),
            };
            dots.push(alpha >= 128 && luma < u32::from(threshold));
        }
    }
    Ok(BlackWhite {
        width,
        height,
        dots,
    })
}

/// Rec. 601 luminance, 0 to 255.
fn luma(r: u8, g: u8, b: u8) -> u32 {
    (299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b)) / 1000
}

/// Compare two PNGs dot by dot after reducing both to black and white at `threshold`
/// (128 is the middle). Used to check a printed page against `reyin render` of the same label.
pub fn compare_png(a: &[u8], b: &[u8], threshold: u8) -> Result<Comparison, DumpError> {
    let a = black_white(a, threshold)?;
    let b = black_white(b, threshold)?;
    let black = |p: &BlackWhite| p.dots.iter().filter(|&&dot| dot).count() as u64;
    let differing = if (a.width, a.height) == (b.width, b.height) {
        a.dots.iter().zip(&b.dots).filter(|(x, y)| x != y).count() as u64
    } else {
        0
    };
    Ok(Comparison {
        size_a: (a.width, a.height),
        size_b: (b.width, b.height),
        differing,
        black_a: black(&a),
        black_b: black(&b),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn page(width: u32, length: u32, raster: Vec<u8>) -> SimPage {
        SimPage {
            width,
            length,
            dpi: 203,
            raster: Arc::new(raster),
            options_seen: Arc::default(),
        }
    }

    #[test]
    fn a_page_round_trips_through_its_png() {
        // 10 x 2 dots: first row starts with one black dot, second row ends with one.
        let printed = page(10, 2, vec![0x80, 0x00, 0x00, 0x40]);
        let png = page_png(&printed).expect("encode");
        let same = compare_png(&png, &png, 128).expect("compare");
        assert!(same.equal());
        assert_eq!(same.black_a, 2);
        assert_eq!(same.size_a, (10, 2));
    }

    #[test]
    fn invalid_pages_are_refused() {
        assert!(page_png(&page(0, 1, vec![])).is_err());
        assert!(page_png(&page(8, 2, vec![0])).is_err(), "short raster");
        assert!(page_png(&page(8, 1, vec![0, 0])).is_err(), "long raster");
        assert!(
            page_png(&page(20_000, 20_000, vec![])).is_err(),
            "too large"
        );
    }

    #[test]
    fn a_difference_is_counted_and_a_size_change_is_not_equal() {
        let a = page_png(&page(8, 1, vec![0b1000_0000])).expect("a");
        let b = page_png(&page(8, 1, vec![0b1100_0000])).expect("b");
        let c = page_png(&page(16, 1, vec![0b1000_0000, 0])).expect("c");
        let ab = compare_png(&a, &b, 128).expect("ab");
        assert_eq!(ab.differing, 1);
        assert!(!ab.equal());
        let ac = compare_png(&a, &c, 128).expect("ac");
        assert!(!ac.equal(), "{ac:?}");
        assert_eq!(ac.differing, 0, "not counted across sizes");
    }

    #[test]
    fn colour_and_transparency_reduce_to_black_and_white() {
        // A 3 x 1 RGBA picture: opaque black, opaque mid grey (light), transparent black.
        let mut rgba = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut rgba, 3, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("header");
            writer
                .write_image_data(&[0, 0, 0, 255, 200, 200, 200, 255, 0, 0, 0, 0])
                .expect("data");
        }
        let gray = page_png(&page(3, 1, vec![0b1000_0000])).expect("gray");
        assert!(compare_png(&rgba, &gray, 128).expect("compare").equal());
    }

    #[test]
    fn garbage_is_an_error_not_a_match() {
        assert!(compare_png(b"not a png", b"not a png", 128).is_err());
    }

    #[test]
    fn pages_are_numbered_and_never_overwrite() {
        let directory = tempfile::tempdir().expect("tempdir");
        let pages = vec![page(8, 1, vec![0xFF]), page(8, 1, vec![0x00])];
        let budget = DumpBudget::default();
        let written = write_pages(&pages, directory.path(), "page", 4, &budget).expect("write");
        assert_eq!(
            written,
            vec![
                directory.path().join("page-000004.png"),
                directory.path().join("page-000005.png")
            ]
        );
        assert!(write_pages(&pages[..1], directory.path(), "page", 4, &budget).is_err());
        assert!(prepare_directory(directory.path(), "page").is_err());
        assert!(prepare_directory(directory.path(), "job").is_ok());
        assert!(prepare_directory(&directory.path().join("new"), "page").is_ok());
    }

    #[test]
    fn the_timeline_replaces_the_previous_one() {
        let directory = tempfile::tempdir().expect("tempdir");
        let first = [SimEvent::Received(3), SimEvent::Printed(0)];
        let path =
            write_timeline_events(&first, directory.path(), TIMELINE_FILE, None).expect("one");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "Received(3)\nPrinted(0)\n"
        );
        write_timeline_events(&[SimEvent::PaperOut], directory.path(), TIMELINE_FILE, None)
            .expect("two");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "PaperOut\n");
        assert_eq!(std::fs::read_dir(directory.path()).expect("dir").count(), 1);
    }

    #[test]
    fn the_budget_stops_writing_and_reports_once() {
        let directory = tempfile::tempdir().expect("tempdir");
        let pages = vec![page(8, 1, vec![0xFF]); 3];
        let budget = DumpBudget::new(2, u64::MAX);
        let error = write_pages(&pages, directory.path(), "page", 0, &budget).expect_err("cap");
        assert!(
            matches!(error, DumpError::LimitReached { first: true }),
            "{error:?}"
        );
        assert_eq!(std::fs::read_dir(directory.path()).expect("dir").count(), 2);
        let again = write_pages(&pages[..1], directory.path(), "next", 0, &budget);
        assert!(matches!(
            again,
            Err(DumpError::LimitReached { first: false })
        ));
        // A byte cap works the same way.
        let small = DumpBudget::new(u64::MAX, 10);
        assert!(small.take(10).is_ok());
        assert!(small.take(1).is_err());
    }

    #[test]
    fn a_page_that_fails_is_skipped_not_retried_forever() {
        use crate::{Emulator, SimProvider};
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SKIP");
        let provider = SimProvider::new();
        provider.add(device.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            use reyin_model::transport::TransportProvider as _;
            let link = provider
                .open(&device.discovered().address, &Default::default())
                .await
                .expect("open");
            for _ in 0..2 {
                link.write_all(b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,80^FS^XZ")
                    .await
                    .expect("write");
            }
        });
        let directory = tempfile::tempdir().expect("tempdir");
        // A file already at page 0 makes the first page fail.
        std::fs::write(directory.path().join("page-000000.png"), b"x").expect("plant");
        let budget = DumpBudget::default();
        let mut dumped = 0;
        assert!(write_new_pages(&device, directory.path(), &mut dumped, &budget).is_err());
        assert_eq!(dumped, 1, "the failed page is passed");
        let written =
            write_new_pages(&device, directory.path(), &mut dumped, &budget).expect("rest");
        assert_eq!(written, vec![directory.path().join("page-000001.png")]);
        assert_eq!(dumped, 2);
    }

    #[cfg(unix)]
    #[test]
    fn dump_files_are_private_to_their_owner() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("tempdir");
        let directory = root.path().join("a").join("b");
        prepare_directory(&directory, "page").expect("prepare");
        let mode =
            |path: &Path| std::fs::metadata(path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&directory), 0o700);
        assert_eq!(mode(&root.path().join("a")), 0o700);
        let budget = DumpBudget::default();
        let pages =
            write_pages(&[page(8, 1, vec![0xFF])], &directory, "page", 0, &budget).expect("page");
        assert_eq!(mode(&pages[0]), 0o600);
        let timeline = write_timeline_events(
            &[SimEvent::PaperOut],
            &directory,
            TIMELINE_FILE,
            Some(&budget),
        )
        .expect("timeline");
        assert_eq!(mode(&timeline), 0o600);
    }
}
