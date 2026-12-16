//! The data store of the host: reads the picked file, holds one table at a time and pages its rows.
//!
//! The screens never see a path or a table. `read_data` takes a [`FileHandle`] that only the
//! picker could make ([`super::pick`]), opens the file itself, detects the format from its first
//! bytes and name, reads it with the limits of the engine and a [`CancelToken`], and keeps the
//! engine table here (in a type only the exposure gate can open). A new read releases the old table first. The summary that goes back is made of
//! counts, names and the first rows, all of it as `DisplayText`.
//!
//! The read runs on `spawn_blocking`: it is file I/O and parsing of up to 64 MiB. This store keeps
//! no mask of its own: a page of rows is asked for with the columns a secret variable reads *now*
//! (the adapter takes them from the committed mapping on every call), so there is no copy of that
//! set that could go stale. The table never leaves the host.

use super::exposure::{self, Guarded};
use super::pick::{PickedEntry, PickedFiles};
use reyin::data::{
    Budget, CancelToken, DETECT_BYTES, DataError, Detection, Format, HeaderMode, Limits,
    ReadOptions, Source, detect, read,
};
use reyin_editor_core::screens::batch::data_step::known_code;
use reyin_editor_core::screens::batch::data_step::{
    DataSummary, DelimiterChoice, EncodingChoice, FormatChoice, HeaderChoice, ReadChoices, RowView,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, Cursor, DATA_PAGE_CAP, FileHandle, Page, PageRequest, TableHandle,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

/// How long a read may take before it stops (a 64 MiB file reads in a few seconds).
const READ_TIME: Duration = Duration::from_secs(60);

/// The table the host holds.
struct Held {
    id: u64,
    /// The picked file it was read from (its entry goes when the table is released).
    file: u64,
    table: Guarded,
}

/// The reader side of the host.
#[derive(Default)]
pub struct DataHost {
    held: RefCell<Option<Held>>,
    next: Cell<u64>,
    cancel: RefCell<Option<CancelToken>>,
}

/// What the blocking read gives back.
struct ReadOutcome {
    table: Guarded,
    explicit_delimiter: Option<DelimiterChoice>,
}

fn format_of(choice: FormatChoice) -> Format {
    match choice {
        FormatChoice::Csv => Format::Csv,
        FormatChoice::Tsv => Format::Tsv,
        FormatChoice::Json => Format::Json,
        FormatChoice::Ndjson => Format::Ndjson,
    }
}

pub(super) fn choice_of(format: Format) -> Option<FormatChoice> {
    match format {
        Format::Csv => Some(FormatChoice::Csv),
        Format::Tsv => Some(FormatChoice::Tsv),
        Format::Json => Some(FormatChoice::Json),
        Format::Ndjson => Some(FormatChoice::Ndjson),
        _ => None,
    }
}

fn encoding_label(choice: EncodingChoice) -> &'static str {
    match choice {
        EncodingChoice::Utf8 => "utf-8",
        EncodingChoice::Windows1252 => "windows-1252",
        EncodingChoice::Utf16Le => "utf-16le",
        EncodingChoice::Utf16Be => "utf-16be",
    }
}

fn delimiter_byte(choice: DelimiterChoice) -> u8 {
    match choice {
        DelimiterChoice::Comma => b',',
        DelimiterChoice::Semicolon => b';',
        DelimiterChoice::Tab => b'\t',
        DelimiterChoice::Pipe => b'|',
    }
}

/// An engine error as the screens get it: a kind, the fixed sentence of the kind, a code from the
/// short list of the view-model and the row number. Never the engine's message.
#[must_use]
pub fn map_data_error(error: &DataError) -> ApiError {
    let kind = match error {
        DataError::TooLarge { .. } => ApiErrorKind::Limit,
        DataError::Unsupported { .. } => ApiErrorKind::Unavailable,
        DataError::Timeout => ApiErrorKind::Busy,
        _ => ApiErrorKind::Refused,
    };
    let mut mapped = ApiError::new(kind);
    mapped.code = known_code(error.code());
    mapped.row_no = match error {
        DataError::Format { row_no, .. } | DataError::TooLarge { row_no, .. } => *row_no,
        _ => None,
    };
    mapped
}

/// Read up to `buf.len()` bytes.
fn read_head(file: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    Ok(filled)
}

/// Open `path`, detect and read it. Runs on a blocking thread, or in a test directly.
fn read_file(
    path: &Path,
    name: &str,
    choices: ReadChoices,
    cancel: CancelToken,
) -> Result<ReadOutcome, DataError> {
    // Only a regular file is opened: a device or a pipe would block or never end.
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(DataError::Io("not a regular file".to_owned()));
    }
    read_source(std::fs::File::open(path)?, name, choices, cancel)
}

/// Detect and read an opened file or bundled sample.
fn read_source<R: Read + Seek + 'static>(
    mut file: R,
    name: &str,
    choices: ReadChoices,
    cancel: CancelToken,
) -> Result<ReadOutcome, DataError> {
    let mut head = vec![0u8; DETECT_BYTES];
    let got = read_head(&mut file, &mut head)?;
    head.truncate(got);
    file.seek(SeekFrom::Start(0))?;
    let detection: Detection = detect(&head, Some(name));
    let format = match choices.format {
        Some(chosen) => format_of(chosen),
        // Nothing found in an empty or unreadable head reads as plain text; an archive or a
        // legacy container has no text format: it is not read.
        None => detection.format.unwrap_or(Format::Csv),
    };
    if choices.format.is_none()
        && detection.format.is_none()
        && detection.reasons.iter().any(|r| r.starts_with("cfb"))
    {
        return Err(DataError::Unsupported {
            what: "legacy workbook".to_owned(),
        });
    }
    if choice_of(format).is_none() {
        // A workbook: this build reads none.
        return Err(DataError::Unsupported {
            what: format.as_str().to_owned(),
        });
    }
    let mut options = ReadOptions::for_format(format);
    options.name = Some(name.to_owned());
    options.encoding = choices
        .encoding
        .map(|e| reyin::data::EncodingLabel(encoding_label(e).to_owned()));
    options.delimiter = choices.delimiter.map(delimiter_byte);
    options.header = match choices.header {
        HeaderChoice::Present => HeaderMode::Present,
        HeaderChoice::Auto => HeaderMode::Auto,
        HeaderChoice::Absent => HeaderMode::Absent,
    };
    options.limits = Limits::default();
    let mut budget = Budget::default();
    budget.cancel = Some(cancel);
    budget.wall_time = READ_TIME;
    options.budget = budget;
    let table = Guarded::new(read(Source::reader(file), &options)?);
    Ok(ReadOutcome {
        table,
        explicit_delimiter: choices.delimiter,
    })
}

impl DataHost {
    /// A store that holds nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Read the file of `file` with `choices` and hold the table.
    ///
    /// # Errors
    /// `NotFound` for a handle the picker did not make; the engine's error, mapped, otherwise.
    pub async fn read_data(
        &self,
        files: &PickedFiles,
        file: FileHandle,
        choices: ReadChoices,
    ) -> Result<DataSummary, ApiError> {
        let entry = files
            .entry(file)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        // One table at a time: the old one goes before the new one is read.
        self.held.borrow_mut().take();
        let token = CancelToken::new();
        *self.cancel.borrow_mut() = Some(token.clone());
        // What the file is now is what a later check compares with.
        files.refresh(file).await;
        let name = match &entry {
            PickedEntry::File(file) => file
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            PickedEntry::Sample { name, .. } => name.clone(),
        };
        let task_name = name.clone();
        let done = tokio::task::spawn_blocking(move || match entry {
            PickedEntry::File(file) => read_file(&file.path, &task_name, choices, token),
            PickedEntry::Sample { bytes, .. } => {
                read_source(std::io::Cursor::new(bytes), &task_name, choices, token)
            }
        })
        .await
        .map_err(|_| ApiError::new(ApiErrorKind::Refused))?;
        *self.cancel.borrow_mut() = None;
        let read = done.map_err(|e| map_data_error(&e))?;
        let id = self.next.get() + 1;
        self.next.set(id);
        let summary = exposure::summarize(
            TableHandle::issue(id),
            &name,
            &read.table,
            read.explicit_delimiter,
        );
        *self.held.borrow_mut() = Some(Held {
            id,
            file: file.id(),
            table: read.table,
        });
        Ok(summary)
    }

    /// Stop a read that runs. Safe when none does.
    pub fn cancel_read(&self) {
        if let Some(token) = self.cancel.borrow().as_ref() {
            token.cancel();
        }
    }

    /// A page of rows of the held table. Never longer than [`DATA_PAGE_CAP`]. The cells of the
    /// columns in `secret` (the columns a secret variable reads in the committed mapping, asked for
    /// by the caller in the same step) come back masked.
    ///
    /// # Errors
    /// `NotFound` when `table` is not the held table.
    pub fn data_rows(
        &self,
        table: TableHandle,
        from_row: u64,
        page: PageRequest,
        secret: &BTreeSet<usize>,
    ) -> Result<Page<RowView>, ApiError> {
        let held = self.held.borrow();
        let held = held
            .as_ref()
            .filter(|h| h.id == table.id())
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let limit = page.limit().min(DATA_PAGE_CAP) as usize;
        let start = usize::try_from(from_row).unwrap_or(usize::MAX);
        let (items, total) = exposure::rows_page(&held.table, start, limit, secret);
        let start = start.min(total);
        let end = start + items.len();
        let next = (end < total).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items,
            PageRequest::data(page.limit()),
            next,
            Some(total as u64),
        ))
    }

    /// The held table, for ranking (a shared handle, so a blocking task can use it).
    ///
    /// # Errors
    /// `NotFound` when `table` is not the held table.
    pub(super) fn table(&self, table: TableHandle) -> Result<Guarded, ApiError> {
        self.held
            .borrow()
            .as_ref()
            .filter(|h| h.id == table.id())
            .map(|h| h.table.clone())
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    /// Let go of the held table. Returns the id of the file it was read from, so the caller can
    /// forget the path as well.
    pub fn release_data(&self, table: TableHandle) -> Option<u64> {
        let mut held = self.held.borrow_mut();
        if held.as_ref().is_some_and(|h| h.id == table.id()) {
            return held.take().map(|h| h.file);
        }
        None
    }

    /// Whether the table with this id is the one held.
    #[must_use]
    pub fn is_held(&self, table_id: u64) -> bool {
        self.held
            .borrow()
            .as_ref()
            .is_some_and(|h| h.id == table_id)
    }

    /// Whether a table is held (tests).
    #[cfg(test)]
    fn holds(&self) -> Option<u64> {
        self.held.borrow().as_ref().map(|h| h.id)
    }
}

/// Is the file still the one that was read: same size, same modified time.
///
/// # Errors
/// An error with the code `file_changed` when it differs, `NotFound` when it is gone or not a
/// regular file any more, `NotFound` for a handle the picker did not make.
pub async fn check_unchanged(files: &PickedFiles, file: FileHandle) -> Result<(), ApiError> {
    let entry = files
        .entry(file)
        .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
    let PickedEntry::File(entry) = entry else {
        // A bundled sample lives in memory: nothing on disk can change it.
        return Ok(());
    };
    let Some((len, modified)) = super::pick::stat_blocking(&entry.path).await else {
        return Err(ApiError::new(ApiErrorKind::NotFound).with_code("E-IO"));
    };
    if len == entry.len && modified == entry.modified {
        Ok(())
    } else {
        Err(ApiError::new(ApiErrorKind::Refused).with_code(ApiError::CODE_FILE_CHANGED))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::pick::{PickedFiles, TestPicker};
    use reyin_editor_core::screens::batch::data_step::{
        CODE_TABLE, DataLimits, NoteKind, READER_CODES, Unsure,
    };
    use std::future::Future;
    use std::path::PathBuf;

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    struct Rig {
        dir: tempfile::TempDir,
        files: PickedFiles,
        data: DataHost,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().expect("dir"),
                files: PickedFiles::new(),
                data: DataHost::new(),
            }
        }

        fn file(&self, name: &str, bytes: &[u8]) -> FileHandle {
            let path = self.dir.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            self.pick(&path)
        }

        fn pick(&self, path: &Path) -> FileHandle {
            run(self.files.pick(&TestPicker::choosing(path), None))
                .expect("ok")
                .expect("a file")
                .handle
        }

        fn read(&self, handle: FileHandle, choices: ReadChoices) -> Result<DataSummary, ApiError> {
            run(self.data.read_data(&self.files, handle, choices))
        }
    }

    #[test]
    fn read_data_reads_csv_tsv_json_ndjson() {
        let rig = Rig::new();
        let cases: [(&str, &[u8], FormatChoice); 4] = [
            (
                "a.csv",
                b"name;qty\nWidget;4\nGadget;2\n",
                FormatChoice::Csv,
            ),
            (
                "b.tsv",
                b"name\tqty\nWidget\t4\nGadget\t2\n",
                FormatChoice::Tsv,
            ),
            (
                "c.json",
                br#"[{"name":"Widget","qty":"4"},{"name":"Gadget","qty":"2"}]"#,
                FormatChoice::Json,
            ),
            (
                "d.ndjson",
                b"{\"name\":\"Widget\",\"qty\":\"4\"}\n{\"name\":\"Gadget\",\"qty\":\"2\"}\n",
                FormatChoice::Ndjson,
            ),
        ];
        for (name, bytes, format) in cases {
            let summary = rig
                .read(rig.file(name, bytes), ReadChoices::default())
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(summary.format, format, "{name}");
            assert_eq!(summary.rows, 2, "{name}");
            assert_eq!(summary.columns.len(), 2, "{name}");
            assert_eq!(summary.columns[0].as_str(), "name", "{name}");
            assert_eq!(summary.first_rows.len(), 2);
            assert_eq!(summary.first_rows[0].cells[0].as_str(), "Widget");
            assert_eq!(summary.first_rows[0].row_no, 1);
            assert_eq!(summary.header, HeaderChoice::Present);
            assert!(!summary.header_needs_confirmation);
            assert_eq!(summary.file_name.as_str(), name);
        }
    }

    #[test]
    fn reading_follows_the_choices_and_notes_what_it_found() {
        let rig = Rig::new();
        // An explicit encoding and separator are used and reported.
        let bytes = "name;city\nJos\u{e9};Z\u{fc}rich\n".encode_utf16_bytes();
        let handle = rig.file("latin.csv", &bytes);
        let choices = ReadChoices {
            encoding: Some(EncodingChoice::Utf16Le),
            delimiter: Some(DelimiterChoice::Semicolon),
            ..ReadChoices::default()
        };
        let summary = rig.read(handle, choices).expect("read");
        assert_eq!(summary.rows, 1);
        assert_eq!(summary.delimiter, Some(DelimiterChoice::Semicolon));
        assert_eq!(summary.first_rows[0].cells[0].as_str(), "Jos\u{e9}");
        // Windows-1252 bytes without a choice are guessed: the reader is unsure and says so.
        let handle = rig.file("w.csv", b"name;city\nJos\xe9;Z\xfcrich\n");
        let summary = rig.read(handle, ReadChoices::default()).expect("read");
        assert_eq!(summary.unsure, Some(Unsure::Encoding));
        // Everything in one column of a CSV: the separator may be wrong.
        let handle = rig.file("one.csv", b"alpha\nbeta\n");
        let summary = rig.read(handle, ReadChoices::default()).expect("read");
        assert_eq!(summary.unsure, Some(Unsure::Separator));
        // Rows with too few cells, blank lines and an automatic header are noted.
        let handle = rig.file("n.csv", b"a,b,c\n1,2,3\n\n4,5\n6,7,8\n");
        let summary = rig.read(handle, ReadChoices::default()).expect("read");
        let kinds: Vec<NoteKind> = summary.notes.iter().map(|n| n.kind).collect();
        assert!(kinds.contains(&NoteKind::RowsOffShape), "{kinds:?}");
        assert!(kinds.contains(&NoteKind::BlankRowsDropped), "{kinds:?}");
        let ragged = summary
            .notes
            .iter()
            .find(|n| n.kind == NoteKind::RowsOffShape)
            .expect("note");
        assert_eq!(ragged.count, 1);
        // Row numbers count the dropped blank row: the short row is row 3.
        assert_eq!(ragged.rows, [3]);
        let handle = rig.file("h.csv", b"12,5\n7,8\n9,1\n");
        let summary = rig
            .read(
                handle,
                ReadChoices {
                    header: HeaderChoice::Auto,
                    ..ReadChoices::default()
                },
            )
            .expect("read");
        assert_eq!(summary.header, HeaderChoice::Absent);
        assert!(
            summary.header_needs_confirmation,
            "an automatic decision needs the person"
        );
    }

    trait Utf16 {
        fn encode_utf16_bytes(&self) -> Vec<u8>;
    }
    impl Utf16 for str {
        fn encode_utf16_bytes(&self) -> Vec<u8> {
            self.encode_utf16().flat_map(u16::to_le_bytes).collect()
        }
    }

    #[test]
    fn read_data_honours_limits_and_cancel() {
        let rig = Rig::new();
        let code = |r: Result<DataSummary, ApiError>| r.expect_err("a refusal").code;
        // One row over the row limit.
        let mut rows = String::from("a\n");
        for _ in 0..=DataLimits::MAX_ROWS {
            rows.push_str("1\n");
        }
        let handle = rig.file("rows.csv", rows.as_bytes());
        let error = rig
            .read(handle, ReadChoices::default())
            .expect_err("too many rows");
        assert_eq!(error.kind, ApiErrorKind::Limit);
        assert_eq!(error.code, Some("E-LIMIT-ROWS"));
        // One column over the column limit.
        let header: Vec<String> = (0..=DataLimits::MAX_COLUMNS)
            .map(|n| format!("c{n}"))
            .collect();
        let handle = rig.file("cols.csv", format!("{}\n1\n", header.join(",")).as_bytes());
        assert_eq!(
            code(rig.read(handle, ReadChoices::default())),
            Some("E-LIMIT-COLUMNS")
        );
        // One byte over the input limit (a sparse file: zeros, refused before parsing).
        let path = rig.dir.path().join("big.csv");
        let file = std::fs::File::create(&path).expect("create");
        file.set_len(DataLimits::MAX_INPUT_BYTES + 1)
            .expect("sparse");
        drop(file);
        let handle = rig.pick(&path);
        assert_eq!(
            code(rig.read(handle, ReadChoices::default())),
            Some("E-LIMIT-INPUT")
        );
        // A file at the limit's edge in rows is fine.
        let mut rows = String::from("a\n");
        for _ in 0..DataLimits::MAX_ROWS {
            rows.push_str("1\n");
        }
        let handle = rig.file("edge.csv", rows.as_bytes());
        let summary = rig.read(handle, ReadChoices::default()).expect("edge");
        assert_eq!(summary.rows, u64::from(DataLimits::MAX_ROWS));
        assert!(summary.is_large());
        // A token that is cancelled stops the read with the cancel code, and no table is kept.
        let token = CancelToken::new();
        token.cancel();
        let path = rig.dir.path().join("edge.csv");
        let error = match read_file(&path, "edge.csv", ReadChoices::default(), token) {
            Err(e) => map_data_error(&e),
            Ok(_) => panic!("a cancelled read must not succeed"),
        };
        assert_eq!(error.code, Some("E-CANCELLED"));
        // `cancel_read` flips the token of the read that runs, and does nothing when none does.
        let host = DataHost::new();
        host.cancel_read();
        let token = CancelToken::new();
        *host.cancel.borrow_mut() = Some(token.clone());
        host.cancel_read();
        assert!(token.is_cancelled());
        // The limits told to the person are the limits in force in the engine.
        let limits = Limits::default();
        assert_eq!(DataLimits::MAX_ROWS, limits.max_rows);
        assert_eq!(DataLimits::MAX_COLUMNS, limits.max_columns);
        assert_eq!(DataLimits::MAX_INPUT_BYTES, limits.max_input_bytes);
        assert_eq!(DataLimits::MAX_CELL_BYTES, limits.max_cell_bytes);
        assert_eq!(DataLimits::MAX_CELLS, limits.max_cells);
        assert_eq!(DataLimits::MAX_DECODED_BYTES, limits.max_decoded_bytes);
        assert_eq!(DataLimits::MAX_LINE_BYTES, limits.max_line_bytes);
    }

    #[test]
    fn a_second_read_releases_the_first_table() {
        let rig = Rig::new();
        let first = rig.file("1.csv", b"a,b\n1,2\n");
        let one = rig.read(first, ReadChoices::default()).expect("first");
        // A file is picked one at a time: choosing the second one forgets the first one's path.
        let second = rig.file("2.csv", b"c,d\n3,4\n5,6\n");
        assert!(rig.files.entry(first).is_none());
        assert_eq!(rig.data.holds(), Some(one.table.id()));
        assert!(
            rig.data
                .data_rows(one.table, 0, PageRequest::data(10), &BTreeSet::new())
                .is_ok()
        );
        let two = rig.read(second, ReadChoices::default()).expect("second");
        assert_ne!(one.table, two.table);
        // The first table is gone, the second is held.
        assert_eq!(
            rig.data
                .data_rows(one.table, 0, PageRequest::data(10), &BTreeSet::new())
                .expect_err("released")
                .kind,
            ApiErrorKind::NotFound
        );
        assert_eq!(
            rig.data
                .data_rows(two.table, 0, PageRequest::data(10), &BTreeSet::new())
                .expect("held")
                .items()
                .len(),
            2
        );
        // A failed read also leaves nothing held (the old table was released first).
        let bad = rig.file("bad.json", b"{\"a\": [1,2");
        assert!(rig.read(bad, ReadChoices::default()).is_err());
        assert_eq!(rig.data.holds(), None);
        // Releasing twice is safe.
        rig.data.release_data(two.table);
        rig.data.release_data(two.table);
        // A handle the picker did not make is refused without touching anything.
        assert_eq!(
            run(rig
                .data
                .read_data(&rig.files, FileHandle::issue(99), ReadChoices::default()))
            .expect_err("unknown")
            .kind,
            ApiErrorKind::NotFound
        );
    }

    #[test]
    fn data_rows_pages_never_exceed_the_cap() {
        let rig = Rig::new();
        let mut text = String::from("n\n");
        for n in 1..=250 {
            text.push_str(&format!("{n}\n"));
        }
        let summary = rig
            .read(rig.file("p.csv", text.as_bytes()), ReadChoices::default())
            .expect("read");
        for asked in [0, 1, 100, 101, u32::MAX] {
            let page = rig
                .data
                .data_rows(
                    summary.table,
                    0,
                    PageRequest::new(asked, u32::MAX),
                    &BTreeSet::new(),
                )
                .expect("page");
            assert!(page.items().len() <= DATA_PAGE_CAP as usize);
        }
        let last = rig
            .data
            .data_rows(summary.table, 200, PageRequest::data(100), &BTreeSet::new())
            .expect("page");
        assert_eq!(last.items().len(), 50);
        assert_eq!(last.items()[0].row_no, 201);
        assert!(last.next.is_none());
        assert_eq!(last.total, Some(250));
    }

    #[test]
    fn check_unchanged_detects_a_changed_file() {
        let rig = Rig::new();
        let path: PathBuf = rig.dir.path().join("w.csv");
        std::fs::write(&path, "a,b\n1,2\n").expect("write");
        let handle = rig.pick(&path);
        rig.read(handle, ReadChoices::default()).expect("read");
        assert!(run(check_unchanged(&rig.files, handle)).is_ok());
        // Saved again with another size: changed.
        std::fs::write(&path, "a,b\n1,2\n3,4\n").expect("write");
        let error = run(check_unchanged(&rig.files, handle)).expect_err("changed");
        assert_eq!(error.code, Some(ApiError::CODE_FILE_CHANGED));
        // Reloading takes the new file as the baseline.
        rig.read(handle, ReadChoices::default()).expect("reload");
        assert!(run(check_unchanged(&rig.files, handle)).is_ok());
        // Gone: not found, not "changed".
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(
            run(check_unchanged(&rig.files, handle))
                .expect_err("gone")
                .kind,
            ApiErrorKind::NotFound
        );
        assert_eq!(
            run(check_unchanged(&rig.files, FileHandle::issue(99)))
                .expect_err("unknown")
                .kind,
            ApiErrorKind::NotFound
        );
    }

    #[test]
    fn unreadable_kinds_of_file_are_explained_by_code() {
        let rig = Rig::new();
        let code_of = |name: &str, bytes: &[u8]| {
            rig.read(rig.file(name, bytes), ReadChoices::default())
                .expect_err(name)
                .code
        };
        // A workbook, a zip, an old Excel file: not read in this build.
        assert_eq!(
            code_of("a.xlsx", b"PK\x03\x04rest of an archive"),
            Some("E-UNSUPPORTED")
        );
        assert_eq!(
            code_of(
                "old.xls",
                &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0]
            ),
            Some("E-UNSUPPORTED")
        );
        // An archive named like a CSV is still an archive: the bytes decide.
        assert_eq!(
            code_of("fake.csv", b"PK\x03\x04rest of an archive"),
            Some("E-UNSUPPORTED")
        );
        assert_eq!(
            code_of("q.csv", b"a,b\n\"1,2\n"),
            Some("E-CSV-UNTERMINATED")
        );
        assert_eq!(code_of("j.json", b"{\"a\": [1,2"), Some("E-JSON-SYNTAX"));
        // An empty file reads as a table with no rows: the screen says "empty".
        let summary = rig
            .read(rig.file("e.csv", b""), ReadChoices::default())
            .expect("empty");
        assert_eq!(summary.rows, 0);
        // A folder is not a file.
        let error = run(rig.data.read_data(
            &rig.files,
            // A handle only the picker makes: pick a regular file, then replace it with a folder.
            {
                let path = rig.dir.path().join("swap");
                std::fs::write(&path, "x").expect("write");
                let handle = rig.pick(&path);
                std::fs::remove_file(&path).expect("remove");
                std::fs::create_dir(&path).expect("dir");
                handle
            },
            ReadChoices::default(),
        ))
        .expect_err("a folder");
        assert_eq!(error.code, Some("E-IO"));
        // Engine text never reaches the error: the message is the fixed sentence of the kind.
        assert_eq!(error.message.as_str(), error.kind.sentence());
    }

    #[test]
    fn every_reader_code_has_text_and_the_table_names_real_engine_codes() {
        use reyin::data::codes;
        let engine = [
            codes::FORMAT_REQUIRED,
            codes::FORMAT_MISMATCH,
            codes::ENC_INVALID,
            codes::ENC_UNSUPPORTED,
            codes::ENC_BOM_MISMATCH,
            codes::NUL,
            codes::TIMEOUT,
            codes::CANCELLED,
            codes::UNSUPPORTED,
            codes::IO,
            codes::CSV_STRAY_QUOTE,
            codes::CSV_UNTERMINATED,
            codes::OPT_DELIMITER,
            codes::JSON_SHAPE,
            codes::JSON_NESTED,
            codes::JSON_DUPLICATE_KEY,
            codes::JSON_SYNTAX,
            codes::FORMAT_UNSUPPORTED,
            reyin::data::LimitKind::Input.code(),
            reyin::data::LimitKind::Rows.code(),
            reyin::data::LimitKind::Columns.code(),
            reyin::data::LimitKind::Cell.code(),
            reyin::data::LimitKind::Cells.code(),
            reyin::data::LimitKind::Decoded.code(),
            reyin::data::LimitKind::Line.code(),
        ];
        // Every code the engine can fail a text read with has its plain-words text...
        for code in engine {
            assert!(known_code(code).is_some(), "{code} has no text");
            assert!(
                READER_CODES.contains(&code),
                "{code} is not in the reader list"
            );
        }
        // ...and the table holds nothing else (a renamed code would leave a dead entry).
        assert_eq!(CODE_TABLE.len(), engine.len());
        for entry in CODE_TABLE {
            assert!(
                engine.contains(&entry.code),
                "{} is not an engine code",
                entry.code
            );
        }
    }

    #[test]
    fn engine_errors_map_to_fixed_sentences_and_short_codes() {
        let hostile = DataError::format(
            reyin::data::codes::CSV_STRAY_QUOTE,
            "bad quote",
            Some("<img src=x onerror=alert(1)>"),
            Some(7),
        );
        let mapped = map_data_error(&hostile);
        assert_eq!(mapped.message.as_str(), ApiErrorKind::Refused.sentence());
        assert_eq!(mapped.code, Some("E-CSV-STRAY-QUOTE"));
        assert_eq!(mapped.row_no, Some(7));
        // A code the view-model does not know carries no code (the generic wording is used).
        assert_eq!(
            map_data_error(&DataError::Mapping(reyin::data::MappingError::Column)).code,
            None
        );
        assert_eq!(map_data_error(&DataError::Timeout).kind, ApiErrorKind::Busy);
    }
}
