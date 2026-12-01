//! Worker-process isolation: render PDFs in a short-lived child process.
//!
//! On desktop, the daemon (`reyind --pdf-worker`, wired in the daemon) runs PDF
//! rendering in a short-lived child process under the same Unix user. That is
//! crash isolation, not a sandbox or a privilege boundary: it gives address-
//! space separation and a killable process, not a reduced privilege set (a
//! known residual, listed in KNOWN-ISSUES.md). In-app on mobile, rendering stays in-process. This module provides
//! both sides:
//!
//! - [`WorkerBackend`]: a [`PdfBackend`] implementation that spawns the child
//!   and proxies [`PdfDocument`] calls over a small binary protocol on the
//!   child's stdin/stdout.
//! - [`run`]: the child side. The `reyin-pdf-worker` binary calls it; `reyind`
//!   will call it from its `--pdf-worker` flag.
//!
//! `WorkerBackend` applies safe hardening when it spawns the child: a fresh
//! process group, a minimal environment and best-effort rlimits, kills the whole
//! process group on drop (see `harden_command`), and bounds every request with
//! the per-request timeout (a stalled worker's group is killed).
//!
//! The protocol is length-prefixed and strictly bounded; the decoder is total
//! and fuzzed (see `fuzz/fuzz_targets/pdf.rs`). It is an internal wire format,
//! not a stable interface, and carries no secrets: lengths and error strings
//! only.
//!
//! ```no_run
//! use reyin_pdf::hayro::HayroWorkerBackend;
//! use reyin_pdf::worker::{WorkerBackend, run};
//!
//! // Child (inside `reyin-pdf-worker` / `reyind --pdf-worker`):
//! // run(&HayroWorkerBackend).expect("worker loop");
//!
//! // Parent: render through a spawned child instead of in-process.
//! let _backend = WorkerBackend::new(|| {
//!     let mut cmd = std::process::Command::new("reyin-pdf-worker");
//!     cmd.stdin(std::process::Stdio::piped())
//!         .stdout(std::process::Stdio::piped());
//!     cmd
//! });
//! ```

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use bytes::Bytes;
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::{MAX_PAGE_PIXELS, PdfBackend, PdfDocument};

/// Maximum request/response frame payload, bounding memory from hostile
/// lengths. PDF jobs above 256 MiB are rejected well before this layer.
pub const MAX_FRAME: u32 = 256 * 1024 * 1024;

/// Maximum band height accepted by the worker, bounding the reply allocation.
const MAX_BAND_ROWS: u32 = 100_000;

/// Maximum password length representable in the protocol's `u16` length
/// prefix; longer passwords are rejected at encode time rather than
/// truncating the prefix.
const MAX_PASSWORD: usize = u16::MAX as usize;

/// Maximum error-string length (protocol errors, not document data).
const MAX_ERR: u32 = 4096;

// Ops.
const OP_OPEN: u8 = 1;
const OP_PAGE_SIZE: u8 = 2;
const OP_RENDER_BAND: u8 = 3;
const OP_CLOSE: u8 = 4;

// Reply status.
const ST_OK: u8 = 0;
const ST_ERR: u8 = 1;

/// A decoded request frame payload (after the op byte).
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    /// Open a document from the raw PDF bytes and an optional password.
    Open {
        /// The complete PDF file.
        data: Vec<u8>,
        /// User password, if any.
        password: Option<String>,
    },
    /// Size of page `index` in points.
    PageSize {
        /// 0-based page index.
        index: u32,
    },
    /// Render a horizontal band of a page.
    RenderBand {
        /// 0-based page index.
        index: u32,
        /// Horizontal resolution.
        dpi_x: u16,
        /// Vertical resolution.
        dpi_y: u16,
        /// First row, from the page top.
        y0: u32,
        /// Rows to render.
        rows: u32,
    },
    /// Terminate the worker.
    Close,
}

/// Decode one request frame (without its length prefix). Total: any bytes
/// either decode or produce an error; never panics, never over-allocates.
pub fn decode_request(frame: &[u8]) -> Result<Request, Error> {
    let (&op, payload) = frame
        .split_first()
        .ok_or_else(|| err("empty request frame"))?;
    match op {
        OP_OPEN => {
            let (flags, rest) = take(payload, 1)?;
            let (pwd_len, rest) = take_u16(rest)?;
            let (pwd_bytes, data) = take(rest, pwd_len as usize)?;
            let password = if flags[0] & 1 != 0 {
                Some(
                    std::str::from_utf8(pwd_bytes)
                        .map_err(|_| err("password is not UTF-8"))?
                        .to_owned(),
                )
            } else {
                None
            };
            if data.len() as u32 > MAX_FRAME {
                return Err(err("document too large for the worker protocol"));
            }
            Ok(Request::Open {
                data: data.to_vec(),
                password,
            })
        }
        OP_PAGE_SIZE => {
            let (index, rest) = take_u32(payload)?;
            if !rest.is_empty() {
                return Err(err("trailing bytes in PageSize"));
            }
            Ok(Request::PageSize { index })
        }
        OP_RENDER_BAND => {
            let (index, rest) = take_u32(payload)?;
            let (dpi_x, rest) = take_u16(rest)?;
            let (dpi_y, rest) = take_u16(rest)?;
            let (y0, rest) = take_u32(rest)?;
            let (rows, rest) = take_u32(rest)?;
            if !rest.is_empty() {
                return Err(err("trailing bytes in RenderBand"));
            }
            if rows == 0 || rows > MAX_BAND_ROWS {
                return Err(err("unreasonable band height"));
            }
            Ok(Request::RenderBand {
                index,
                dpi_x,
                dpi_y,
                y0,
                rows,
            })
        }
        OP_CLOSE => {
            if !payload.is_empty() {
                return Err(err("trailing bytes in Close"));
            }
            Ok(Request::Close)
        }
        _ => Err(err("unknown op")),
    }
}

fn err(message: &str) -> Error {
    Error::new(ErrorCode::EInvalidDocument, message.to_owned())
}

fn take(buf: &[u8], n: usize) -> Result<(&[u8], &[u8]), Error> {
    if buf.len() < n {
        return Err(err("truncated frame"));
    }
    Ok(buf.split_at(n))
}

fn take_u16(buf: &[u8]) -> Result<(u16, &[u8]), Error> {
    let (b, rest) = take(buf, 2)?;
    Ok((u16::from_le_bytes([b[0], b[1]]), rest))
}

fn take_u32(buf: &[u8]) -> Result<(u32, &[u8]), Error> {
    let (b, rest) = take(buf, 4)?;
    Ok((u32::from_le_bytes([b[0], b[1], b[2], b[3]]), rest))
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn encode_request(request: &Request) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    match request {
        Request::Open { data, password } => {
            if let Some(p) = password
                && p.len() > MAX_PASSWORD
            {
                return Err(err("password too long for the worker protocol"));
            }
            out.push(OP_OPEN);
            out.push(u8::from(password.is_some()));
            push_u16(&mut out, password.as_ref().map_or(0, |p| p.len() as u16));
            if let Some(p) = password {
                out.extend_from_slice(p.as_bytes());
            }
            out.extend_from_slice(data);
        }
        Request::PageSize { index } => {
            out.push(OP_PAGE_SIZE);
            push_u32(&mut out, *index);
        }
        Request::RenderBand {
            index,
            dpi_x,
            dpi_y,
            y0,
            rows,
        } => {
            out.push(OP_RENDER_BAND);
            push_u32(&mut out, *index);
            push_u16(&mut out, *dpi_x);
            push_u16(&mut out, *dpi_y);
            push_u32(&mut out, *y0);
            push_u32(&mut out, *rows);
        }
        Request::Close => out.push(OP_CLOSE),
    }
    Ok(out)
}

/// The child side: serve [`PdfBackend`] requests from stdin until EOF or
/// `Close`, writing replies to stdout. Returns when the connection ends.
pub fn run(backend: &dyn PdfBackend) -> Result<(), Error> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    run_io(backend, &mut stdin.lock(), &mut stdout.lock())
}

/// [`run`] over explicit streams (used by tests).
pub fn run_io(
    backend: &dyn PdfBackend,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<(), Error> {
    let mut doc: Option<Box<dyn PdfDocument>> = None;
    loop {
        let frame = match read_frame(input)? {
            Some(frame) => frame,
            None => return Ok(()), // EOF
        };
        let request = match decode_request(&frame) {
            Ok(r) => r,
            Err(e) => {
                write_error(output, &e)?;
                return Ok(());
            }
        };
        match request {
            Request::Open { data, password } => {
                match backend.open(Bytes::from(data), password.as_deref()) {
                    Ok(d) => {
                        let count = d.page_count();
                        doc = Some(d);
                        let mut payload = Vec::with_capacity(4);
                        push_u32(&mut payload, count);
                        write_reply(output, ST_OK, &payload)?;
                    }
                    Err(e) => write_error(output, &e)?,
                }
            }
            Request::PageSize { index } => match doc.as_ref() {
                Some(d) => match d.page_size_pt(index) {
                    Ok((w, h)) => {
                        let mut payload = Vec::with_capacity(8);
                        payload.extend_from_slice(&w.to_le_bytes());
                        payload.extend_from_slice(&h.to_le_bytes());
                        write_reply(output, ST_OK, &payload)?;
                    }
                    Err(e) => write_error(output, &e)?,
                },
                None => write_error(output, &Error::new(ErrorCode::EInternal, "no document"))?,
            },
            Request::RenderBand {
                index,
                dpi_x,
                dpi_y,
                y0,
                rows,
            } => match doc.as_mut() {
                Some(d) => match d.page_size_pt(index) {
                    Ok((w_pt, h_pt)) => {
                        let width = (f64::from(w_pt) * f64::from(dpi_x) / 72.0).round() as u32;
                        let height = (f64::from(h_pt) * f64::from(dpi_y) / 72.0).round() as u32;
                        if y0 >= height {
                            write_error(
                                output,
                                &Error::new(ErrorCode::EInternal, "band outside page"),
                            )?;
                            continue;
                        }
                        let rows = rows.min(height - y0);
                        // `rows` is capped by MAX_BAND_ROWS, but `width` comes
                        // from the page size and the protocol-supplied dpi, so
                        // width × rows can still be enormous. Bound the child
                        // allocation with the same rule `source` applies to a
                        // whole page: reject instead of allocating.
                        let band_pixels = u64::from(width) * u64::from(rows);
                        if band_pixels == 0 || band_pixels > MAX_PAGE_PIXELS {
                            write_error(
                                output,
                                &Error::new(
                                    ErrorCode::EDocumentTooLarge,
                                    format!("band renders to {width}×{rows} px"),
                                ),
                            )?;
                            continue;
                        }
                        let mut buf = vec![255u8; band_pixels as usize];
                        match d.render_band(index, Dpi { x: dpi_x, y: dpi_y }, y0, rows, &mut buf) {
                            Ok(()) => {
                                let mut payload = Vec::with_capacity(8 + buf.len());
                                push_u32(&mut payload, width);
                                push_u32(&mut payload, rows);
                                payload.extend_from_slice(&buf);
                                write_reply(output, ST_OK, &payload)?;
                            }
                            Err(e) => write_error(output, &e)?,
                        }
                    }
                    Err(e) => write_error(output, &e)?,
                },
                None => write_error(output, &Error::new(ErrorCode::EInternal, "no document"))?,
            },
            Request::Close => {
                write_reply(output, ST_OK, &[])?;
                return Ok(());
            }
        }
    }
}

fn read_frame(input: &mut impl Read) -> Result<Option<Vec<u8>>, Error> {
    let mut len = [0u8; 4];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => {
            return Err(Error::new(
                ErrorCode::ETransportPipe,
                format!("worker read: {e}"),
            ));
        }
    }
    let len = u32::from_le_bytes(len);
    if len > MAX_FRAME {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            "worker frame too large",
        ));
    }
    let mut frame = vec![0u8; len as usize];
    input
        .read_exact(&mut frame)
        .map_err(|e| Error::new(ErrorCode::ETransportPipe, format!("worker read: {e}")))?;
    Ok(Some(frame))
}

fn write_frame(output: &mut impl Write, payload: &[u8]) -> Result<(), Error> {
    output
        .write_all(&(payload.len() as u32).to_le_bytes())
        .and_then(|()| output.write_all(payload))
        .and_then(|()| output.flush())
        .map_err(|e| Error::new(ErrorCode::ETransportPipe, format!("worker write: {e}")))
}

fn write_reply(output: &mut impl Write, status: u8, payload: &[u8]) -> Result<(), Error> {
    let mut frame = Vec::with_capacity(1 + payload.len());
    frame.push(status);
    frame.extend_from_slice(payload);
    write_frame(output, &frame)
}

fn write_error(output: &mut impl Write, error: &Error) -> Result<(), Error> {
    let mut payload = Vec::new();
    let code = error.code.as_str();
    push_u32(&mut payload, code.len() as u32);
    payload.extend_from_slice(code.as_bytes());
    let msg = error.message.as_bytes();
    push_u32(&mut payload, msg.len().min(MAX_ERR as usize) as u32);
    payload.extend_from_slice(&msg[..msg.len().min(MAX_ERR as usize)]);
    write_reply(output, ST_ERR, &payload)
}

/// Decode an error reply payload into an [`Error`].
fn decode_error(payload: &[u8]) -> Error {
    fn inner(payload: &[u8]) -> Option<Error> {
        let (code_len, rest) = take(payload, 4).ok()?;
        let code_len =
            u32::from_le_bytes([code_len[0], code_len[1], code_len[2], code_len[3]]) as usize;
        if code_len as u32 > MAX_ERR {
            return None;
        }
        let (code, rest) = take(rest, code_len).ok()?;
        let code = std::str::from_utf8(code).ok()?;
        let (msg_len, rest) = take(rest, 4).ok()?;
        let msg_len = u32::from_le_bytes([msg_len[0], msg_len[1], msg_len[2], msg_len[3]]) as usize;
        if msg_len as u32 > MAX_ERR {
            return None;
        }
        let (msg, rest) = take(rest, msg_len).ok()?;
        if !rest.is_empty() {
            return None;
        }
        Some(Error::new(
            code_from_str(code),
            String::from_utf8_lossy(msg),
        ))
    }
    inner(payload)
        .unwrap_or_else(|| Error::new(ErrorCode::EInternal, "worker sent a malformed error reply"))
}

/// Map a stable error-code string back to [`ErrorCode`].
pub fn code_from_str(code: &str) -> ErrorCode {
    use ErrorCode::*;
    [
        ("E_MEDIA_EMPTY", EMediaEmpty),
        ("E_COVER_OPEN", ECoverOpen),
        ("E_RIBBON_OUT", ERibbonOut),
        ("E_PRINTER_OFFLINE", EPrinterOffline),
        ("E_PRINTER_NOT_FOUND", EPrinterNotFound),
        ("E_JOB_NOT_FOUND", EJobNotFound),
        ("E_TRANSPORT_TIMEOUT", ETransportTimeout),
        ("E_TRANSPORT_GONE", ETransportGone),
        ("E_TRANSPORT_BUSY", ETransportBusy),
        ("E_TRANSPORT_PIPE", ETransportPipe),
        ("E_PERMISSION_REQUIRED", EPermissionRequired),
        ("E_UNSUPPORTED_OPTION", EUnsupportedOption),
        ("E_UNSUPPORTED_FORMAT", EUnsupportedFormat),
        ("E_INVALID_DOCUMENT", EInvalidDocument),
        ("E_DOCUMENT_TOO_LARGE", EDocumentTooLarge),
        ("E_QR_DOES_NOT_FIT", EQrDoesNotFit),
        ("E_QR_VERIFY_FAILED", EQrVerifyFailed),
        ("E_PROFILE_NOT_FOUND", EProfileNotFound),
        ("E_DRIVER_NOT_FOUND", EDriverNotFound),
        ("E_JOURNAL", EJournal),
        ("E_SYNC", ESync),
        ("E_AUTH", EAuth),
        ("E_INTERNAL", EInternal),
    ]
    .into_iter()
    .find_map(|(s, c)| (s == code).then_some(c))
    .unwrap_or(ErrorCode::EInternal)
}

/// How long one worker request may take before the child is killed.
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// A bidirectional connection to a worker child (or a test double).
///
/// A dedicated thread owns the pipes and performs the blocking write and read
/// for one request at a time; the caller waits for the reply with
/// [`Connection::timeout`], so a worker that stalls in either direction cannot
/// block it. A timeout kills the child's process group and returns
/// `E_TRANSPORT_TIMEOUT`.
struct Connection {
    requests: Option<std::sync::mpsc::Sender<Request>>,
    replies: std::sync::mpsc::Receiver<Result<Reply, Error>>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
    /// Set by the executor right before it exits, so Drop joins only a
    /// finished thread (never blocks on a survivor-held pipe).
    finished: std::sync::Arc<std::sync::atomic::AtomicBool>,
    child: Option<Child>,
    timeout: std::time::Duration,
    /// A timed-out request may still be answered; the connection must not
    /// consume that late reply for a later request.
    poisoned: bool,
}

impl Connection {
    fn new(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        child: Option<Child>,
        timeout: std::time::Duration,
    ) -> Self {
        let (request_tx, request_rx) = std::sync::mpsc::channel::<Request>();
        let (reply_tx, replies) = std::sync::mpsc::channel();
        let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let executor_finished = std::sync::Arc::clone(&finished);
        let spawned = std::thread::Builder::new()
            .name("reyin-pdf-worker".into())
            .spawn(move || {
                let mut reader = reader;
                let mut writer = writer;
                while let Ok(request) = request_rx.recv() {
                    let result = (|| {
                        let frame = encode_request(&request)?;
                        write_frame(&mut writer, &frame)?;
                        let reply = read_frame(&mut reader)?.ok_or_else(|| {
                            Error::new(ErrorCode::ETransportGone, "worker closed stdout")
                        })?;
                        let (&status, payload) = reply.split_first().ok_or_else(|| {
                            Error::new(ErrorCode::EInternal, "worker sent an empty reply")
                        })?;
                        match status {
                            ST_OK => Ok(Reply::Ok(payload.to_vec())),
                            ST_ERR => Ok(Reply::Err(decode_error(payload))),
                            _ => Err(Error::new(ErrorCode::EInternal, "worker sent a bad status")),
                        }
                    })();
                    if reply_tx.send(result).is_err() {
                        break;
                    }
                }
                executor_finished.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        let (requests, reader_thread) = match spawned {
            Ok(handle) => (Some(request_tx), Some(handle)),
            Err(_) => (None, None),
        };
        Self {
            requests,
            replies,
            reader_thread,
            finished,
            child,
            timeout,
            poisoned: false,
        }
    }

    fn round_trip(&mut self, request: Request) -> Result<Reply, Error> {
        if self.poisoned {
            return Err(Error::new(
                ErrorCode::ETransportTimeout,
                "worker connection was poisoned by an earlier timeout",
            ));
        }
        let Some(requests) = &self.requests else {
            return Err(Error::new(
                ErrorCode::EInternal,
                "worker reader thread is unavailable",
            ));
        };
        requests
            .send(request)
            .map_err(|_| Error::new(ErrorCode::ETransportGone, "worker is gone"))?;
        let deadline = std::time::Instant::now() + self.timeout;
        loop {
            let wait = deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(WATCH_INTERVAL);
            match self.replies.recv_timeout(wait) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::new(
                        ErrorCode::ETransportGone,
                        "worker closed stdout",
                    ));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
            let over_memory = self
                .child
                .as_ref()
                .and_then(|child| child_rss_bytes(child.id()))
                .is_some_and(|rss| rss > MEMORY_CAP_BYTES);
            let timed_out = std::time::Instant::now() >= deadline;
            if !over_memory && !timed_out {
                continue;
            }
            // A reply that raced the deadline is still a reply.
            if let Ok(result) = self.replies.try_recv() {
                return result;
            }
            // The late reply must never satisfy a later request.
            self.poisoned = true;
            if let Some(child) = &mut self.child {
                // The group kill, then the direct kill, unblocks the
                // reader thread on every platform.
                kill_group(child);
                let _ = child.kill();
            }
            return Err(if over_memory {
                // `RLIMIT_AS` cannot be set on macOS, so the parent enforces
                // the same ceiling by watching the child's resident size.
                Error::new(
                    ErrorCode::EDocumentTooLarge,
                    format!(
                        "worker exceeded the {} MiB memory limit",
                        MEMORY_CAP_BYTES / (1024 * 1024)
                    ),
                )
            } else {
                Error::new(
                    ErrorCode::ETransportTimeout,
                    format!("worker request exceeded {:?}", self.timeout),
                )
            });
        }
    }
}

/// The resident-memory ceiling for a worker child. It matches the 1 GiB
/// `RLIMIT_AS` set at spawn, and is enforced by the parent because macOS
/// ignores `RLIMIT_AS`.
const MEMORY_CAP_BYTES: u64 = 1024 * 1024 * 1024;

/// How often the parent checks the child's size while it waits for a reply.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(20);

/// The child's resident set size in bytes, or `None` when it cannot be read.
#[cfg(target_os = "linux")]
fn child_rss_bytes(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: sysconf takes a constant name and has no memory preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(pages.saturating_mul(u64::try_from(page).ok()?.max(4096)))
}

/// The child's memory footprint in bytes, or `None` when it cannot be read.
///
/// This is `ri_phys_footprint` (what Activity Monitor shows), not the resident
/// size: it also counts pages the memory compressor or swap hold, so a bomb that
/// fills compressible memory cannot hide from the limit.
#[cfg(target_os = "macos")]
fn child_rss_bytes(pid: u32) -> Option<u64> {
    // SAFETY: rusage_info_v2 is plain old data, so the all-zero pattern is valid.
    let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a live, writable rusage_info_v2, which is exactly what
    // the RUSAGE_INFO_V2 flavor writes into the buffer.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as libc::c_int,
            libc::RUSAGE_INFO_V2,
            (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>(),
        )
    };
    (rc == 0).then_some(info.ri_phys_footprint)
}

/// Other targets cannot read a child's size here; the timeout still applies.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn child_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Graceful close first (skipped after a timeout, when the link is
        // already unusable): the child may still answer and exit cleanly.
        if !self.poisoned
            && let Some(requests) = &self.requests
        {
            let _ = requests.send(Request::Close);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                match self
                    .replies
                    .recv_timeout(std::time::Duration::from_millis(10))
                {
                    Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        }
        // Stop the executor and kill the child (and its group); killing also
        // unblocks a read the child is holding.
        self.requests.take();
        if let Some(mut child) = self.child.take() {
            // Signal the group before reaping: a survivor may hold the pipes.
            kill_group(&child);
            let _ = child.kill();
            let _ = child.wait();
        }
        // Join only a finished executor. A survivor that left the group can
        // hold the pipe forever; the caller must not block on it, so an
        // unfinished reader thread is detached (bounded leak).
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while !self.finished.load(std::sync::atomic::Ordering::SeqCst)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if let Some(handle) = self.reader_thread.take()
            && self.finished.load(std::sync::atomic::Ordering::SeqCst)
        {
            let _ = handle.join();
        }
    }
}

/// Signal every process in the child's group (best effort).
#[cfg(unix)]
fn kill_group(child: &std::process::Child) {
    // SAFETY: child.id() is the group leader pid; kill(-pgid, SIGKILL) is
    // async-signal-safe.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL);
    }
}

/// Non-Unix targets have no process groups to signal.
#[cfg(not(unix))]
fn kill_group(_child: &std::process::Child) {}

enum Reply {
    Ok(Vec<u8>),
    Err(Error),
}

/// Apply worker-process hardening to a child command: a fresh process group
/// (so a forked survivor can be signalled as a group later) and a minimal
/// environment (only the PDFium path and dynamic-library search path are kept;
/// the daemon's environment and any secrets in it are not inherited). Safe: uses
/// only `std::os::unix::process::CommandExt`.
#[cfg(unix)]
pub(crate) fn harden_command(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    const KEEP: [&str; 3] = ["REYIN_PDFIUM_PATH", "DYLD_LIBRARY_PATH", "LD_LIBRARY_PATH"];
    let kept: Vec<(String, String)> = KEEP
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    command.env_clear();
    for (k, v) in kept {
        command.env(k, v);
    }
    // Bound the child's resources so a hostile PDF cannot OOM or spin the
    // host. Best-effort: a platform may not implement every limit, so a failed
    // setrlimit is ignored rather than failing the spawn; the page-pixel cap and
    // the 2 s watchdog remain as backstops.
    // SAFETY: the closure runs in the child after fork; setrlimit is
    // async-signal-safe and the closure performs no allocation or locking.
    unsafe {
        command.pre_exec(|| {
            let lim = |v: libc::rlim_t| libc::rlimit {
                rlim_cur: v,
                rlim_max: v,
            };
            // SAFETY: setrlimit is async-signal-safe; return values are ignored
            // (best-effort hardening).
            //
            // RLIMIT_NPROC is per-UID on Linux, not per-process, so it would
            // bound the user's whole session and a busy host could fail the
            // spawn; it is intentionally not set. 1 GiB leaves headroom for a
            // 64 MP RGBA band plus the decoder while still bounding the child.
            libc::setrlimit(libc::RLIMIT_AS, &lim(1024 * 1024 * 1024));
            libc::setrlimit(libc::RLIMIT_CPU, &lim(120));
            libc::setrlimit(libc::RLIMIT_NOFILE, &lim(256));
            libc::setrlimit(libc::RLIMIT_FSIZE, &lim(1024 * 1024 * 1024));
            Ok(())
        });
    }
}

/// Non-Unix targets apply no extra hardening yet (a Windows named-pipe worker
/// is not built).
#[cfg(not(unix))]
pub(crate) fn harden_command(_command: &mut Command) {}

/// A [`PdfBackend`] that isolates rendering in a spawned child process.
pub struct WorkerBackend {
    spawn: Box<dyn Fn() -> Command + Send + Sync>,
}

impl WorkerBackend {
    /// Create a backend from a command factory; called once per `open`.
    pub fn new(spawn: impl Fn() -> Command + Send + Sync + 'static) -> Self {
        Self {
            spawn: Box::new(spawn),
        }
    }
}

impl PdfBackend for WorkerBackend {
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        let mut command = (self.spawn)();
        harden_command(&mut command);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().map_err(|e| {
            // A local helper process failed to start: no printer is involved,
            // so this is an internal failure, not EPrinterOffline.
            Error::new(ErrorCode::EInternal, format!("worker spawn failed: {e}"))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "worker has no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "worker has no stdout"))?;
        let mut conn = Connection::new(
            Box::new(stdout),
            Box::new(stdin),
            Some(child),
            REQUEST_TIMEOUT,
        );
        let request = Request::Open {
            data: data.to_vec(),
            password: password.map(str::to_owned),
        };
        let reply = conn.round_trip(request)?;
        let payload = match reply {
            Reply::Err(e) => return Err(e),
            Reply::Ok(payload) => payload,
        };
        if payload.len() != 4 {
            return Err(Error::new(
                ErrorCode::EInternal,
                "worker Open reply malformed",
            ));
        }
        let page_count = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        Ok(Box::new(WorkerDocument {
            page_count,
            conn: Mutex::new(conn),
        }))
    }
}

struct WorkerDocument {
    page_count: u32,
    conn: Mutex<Connection>,
}

impl PdfDocument for WorkerDocument {
    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| Error::new(ErrorCode::EInternal, "worker connection lock poisoned"))?;
        match conn.round_trip(Request::PageSize { index })? {
            Reply::Err(e) => Err(e),
            Reply::Ok(payload) => {
                if payload.len() != 8 {
                    return Err(Error::new(ErrorCode::EInternal, "bad PageSize reply"));
                }
                let w = f32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let h = f32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                Ok((w, h))
            }
        }
    }

    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| Error::new(ErrorCode::EInternal, "worker connection lock poisoned"))?;
        match conn.round_trip(Request::RenderBand {
            index,
            dpi_x: dpi.x,
            dpi_y: dpi.y,
            y0: y0_px,
            rows,
        })? {
            Reply::Err(e) => Err(e),
            Reply::Ok(payload) => {
                let (width, rest) = take_u32(&payload)
                    .map_err(|_| Error::new(ErrorCode::EInternal, "bad reply"))?;
                let (rows, data) =
                    take_u32(rest).map_err(|_| Error::new(ErrorCode::EInternal, "bad reply"))?;
                let need = width as usize * rows as usize;
                if data.len() != need || out.len() != need {
                    return Err(Error::new(ErrorCode::EInternal, "bad RenderBand shape"));
                }
                out.copy_from_slice(data);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::sync::mpsc::{Receiver, Sender, channel};

    #[cfg(unix)]
    #[test]
    fn a_hung_child_is_killed_by_the_request_timeout() {
        // The child is a shell that forks a grandchild and waits; the pidfile
        // lets the test prove the timeout killed the *group*, not only the
        // shell. The grandchild ignores the request, so the reply never comes.
        let pidfile = std::env::temp_dir().join(format!(
            "reyin-worker-timeout-{}-{:?}.pid",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c")
            .arg("/bin/sleep 300 & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&pidfile)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        harden_command(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let mut connection = Connection::new(
            Box::new(child.stdout.take().unwrap()),
            Box::new(child.stdin.take().unwrap()),
            Some(child),
            std::time::Duration::from_millis(200),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut grandchild: Option<libc::pid_t> = None;
        while grandchild.is_none() && std::time::Instant::now() < deadline {
            grandchild = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|text| text.trim().parse().ok());
            if grandchild.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let grandchild = grandchild.expect("the test child must publish its grandchild pid");
        let started = std::time::Instant::now();
        let result = connection.round_trip(Request::Close);
        assert!(
            matches!(&result, Err(error) if error.code == ErrorCode::ETransportTimeout),
            "expected a request timeout"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // Probe before Drop: Drop also kills the group, so only the
        // pre-Drop probe isolates the timeout's own kill.
        let mut gone = false;
        for _ in 0..100 {
            // SAFETY: signal 0 only probes existence.
            let alive = unsafe { libc::kill(grandchild, 0) };
            if alive == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                gone = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            gone,
            "the timeout must kill the worker's process group (grandchild {grandchild} survived)"
        );
        drop(connection);
        let _ = std::fs::remove_file(&pidfile);
    }

    /// Channel-backed streams so `run_io` and the client can meet in one
    /// process without OS pipes.
    struct ChanWriter(Sender<Vec<u8>>);

    impl Write for ChanWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .send(buf.to_vec())
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct ChanReader {
        rx: Receiver<Vec<u8>>,
        buf: Vec<u8>,
        pos: usize,
    }

    impl Read for ChanReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.buf.len() {
                self.buf = self
                    .rx
                    .recv()
                    .map_err(|_| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"))?;
                self.pos = 0;
            }
            let n = (self.buf.len() - self.pos).min(out.len());
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn request_round_trip() {
        let cases = [
            Request::Open {
                data: b"%PDF-1.4".to_vec(),
                password: None,
            },
            Request::Open {
                data: vec![7; 100],
                password: Some("sëcret".into()),
            },
            Request::PageSize { index: 42 },
            Request::RenderBand {
                index: 1,
                dpi_x: 300,
                dpi_y: 600,
                y0: 128,
                rows: 256,
            },
            Request::Close,
        ];
        for case in cases {
            let encoded = encode_request(&case).unwrap_or_else(|e| panic!("{e}"));
            let decoded = decode_request(&encoded).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(decoded, case);
        }
    }

    #[test]
    fn open_password_length_prefix_bounded() {
        // Longer than u16::MAX: rejected at encode time instead of writing a
        // truncated length prefix that would desync the stream.
        let oversized = Request::Open {
            data: b"%PDF-1.4".to_vec(),
            password: Some("x".repeat(MAX_PASSWORD + 1)),
        };
        let error = encode_request(&oversized).expect_err("oversized password must be rejected");
        assert_eq!(error.code, ErrorCode::EInvalidDocument);

        // Exactly u16::MAX: encodes with the correct prefix and round-trips.
        let request = Request::Open {
            data: vec![1, 2, 3],
            password: Some("y".repeat(MAX_PASSWORD)),
        };
        let decoded = decode_request(&encode_request(&request).unwrap()).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn decoder_is_total_on_garbage() {
        // Exhaustive short inputs plus truncation of a valid frame: no
        // panics, no huge allocations — error or fine.
        for a in 0..=255u8 {
            for b in [0u8, 1, 2, 3, 4, 255] {
                let frame = vec![a, b, a, b, a];
                let _ = decode_request(&frame);
            }
        }
        let valid = encode_request(&Request::RenderBand {
            index: 0,
            dpi_x: 203,
            dpi_y: 203,
            y0: 0,
            rows: 10,
        })
        .unwrap();
        for cut in 0..valid.len() {
            let _ = decode_request(&valid[..cut]);
        }
        let open_truncated = [OP_OPEN, 0].to_vec();
        assert!(decode_request(&open_truncated).is_err());
        // Structurally valid but empty: decodes; the open itself will fail.
        let open_empty = [OP_OPEN, 0, 0, 0].to_vec();
        match decode_request(&open_empty) {
            Ok(Request::Open { data, password }) => {
                assert!(data.is_empty());
                assert_eq!(password, None);
            }
            other => panic!("want empty Open, got {other:?}"),
        }
    }

    #[test]
    fn error_reply_round_trip() {
        let error = Error::new(ErrorCode::EAuth, "wrong password");
        let mut payload = Vec::new();
        let code = error.code.as_str();
        push_u32(&mut payload, code.len() as u32);
        payload.extend_from_slice(code.as_bytes());
        push_u32(&mut payload, error.message.len() as u32);
        payload.extend_from_slice(error.message.as_bytes());
        let decoded = decode_error(&payload);
        assert_eq!(decoded.code, ErrorCode::EAuth);
        assert_eq!(decoded.message, "wrong password");
        assert_eq!(decode_error(&[1, 2, 3]).code, ErrorCode::EInternal);
    }

    #[test]
    fn code_string_mapping() {
        use ErrorCode::*;
        for code in [
            EMediaEmpty,
            EAuth,
            EInvalidDocument,
            EDocumentTooLarge,
            EInternal,
        ] {
            assert_eq!(code_from_str(code.as_str()), code);
        }
        assert_eq!(code_from_str("E_NOPE"), ErrorCode::EInternal);
    }

    #[test]
    fn in_memory_loopback() {
        use crate::testutil::FakeBackend;
        let backend = FakeBackend::simple();
        let (client_tx, server_rx) = channel::<Vec<u8>>();
        let (server_tx, client_rx) = channel::<Vec<u8>>();
        let server = std::thread::spawn(move || {
            run_io(
                &backend,
                &mut ChanReader {
                    rx: server_rx,
                    buf: Vec::new(),
                    pos: 0,
                },
                &mut ChanWriter(server_tx),
            )
        });
        let mut conn = Connection::new(
            Box::new(ChanReader {
                rx: client_rx,
                buf: Vec::new(),
                pos: 0,
            }),
            Box::new(ChanWriter(client_tx)),
            None,
            REQUEST_TIMEOUT,
        );
        let reply = conn
            .round_trip(Request::Open {
                data: b"%fake".to_vec(),
                password: None,
            })
            .unwrap();
        let Reply::Ok(payload) = reply else {
            panic!("want ok");
        };
        assert_eq!(payload, 1u32.to_le_bytes());
        let Reply::Ok(size) = conn.round_trip(Request::PageSize { index: 0 }).unwrap() else {
            panic!("want ok");
        };
        assert_eq!(size.len(), 8);
        let Reply::Err(e) = conn.round_trip(Request::PageSize { index: 9 }).unwrap() else {
            panic!("want err");
        };
        assert_eq!(e.code, ErrorCode::EInvalidDocument);
        let Reply::Ok(band) = conn
            .round_trip(Request::RenderBand {
                index: 0,
                dpi_x: 203,
                dpi_y: 203,
                y0: 0,
                rows: 7,
            })
            .unwrap()
        else {
            panic!("want ok");
        };
        let (width, rest) = take_u32(&band).unwrap();
        let (rows, data) = take_u32(rest).unwrap();
        // 144 pt at 203 dpi rounds to 406 px.
        assert_eq!((width, rows), (406, 7));
        assert!(data.iter().all(|&p| p == 0));
        conn.round_trip(Request::Close).unwrap();
        server.join().unwrap().unwrap();
    }

    #[test]
    fn render_band_pixels_capped() {
        // Regression guard: dpi and rows come from the
        // client, and without the MAX_PAGE_PIXELS clamp the child would try
        // to allocate width × rows bytes here (~8.6 GB for the fake 144×72 pt
        // page) before rendering. The reply must reject the band instead.
        use crate::testutil::FakeBackend;
        let backend = FakeBackend::simple();
        let (client_tx, server_rx) = channel::<Vec<u8>>();
        let (server_tx, client_rx) = channel::<Vec<u8>>();
        let server = std::thread::spawn(move || {
            run_io(
                &backend,
                &mut ChanReader {
                    rx: server_rx,
                    buf: Vec::new(),
                    pos: 0,
                },
                &mut ChanWriter(server_tx),
            )
        });
        let mut conn = Connection::new(
            Box::new(ChanReader {
                rx: client_rx,
                buf: Vec::new(),
                pos: 0,
            }),
            Box::new(ChanWriter(client_tx)),
            None,
            REQUEST_TIMEOUT,
        );
        conn.round_trip(Request::Open {
            data: b"%fake".to_vec(),
            password: None,
        })
        .unwrap();
        let reply = conn
            .round_trip(Request::RenderBand {
                index: 0,
                dpi_x: u16::MAX,
                dpi_y: u16::MAX,
                y0: 0,
                rows: MAX_BAND_ROWS,
            })
            .unwrap();
        let Reply::Err(e) = reply else {
            panic!("want err");
        };
        assert_eq!(e.code, ErrorCode::EDocumentTooLarge);
        conn.round_trip(Request::Close).unwrap();
        server.join().unwrap().unwrap();
    }

    #[test]
    fn spawn_failure_is_internal() {
        // Regression guard: failing to start the local
        // helper process is an internal failure, not a printer state.
        let backend =
            WorkerBackend::new(|| std::process::Command::new("/definitely/not/a/reyin-pdf-worker"));
        let err = match backend.open(Bytes::from_static(b"%fake"), None) {
            Ok(_) => panic!("spawn must fail"),
            Err(e) => e,
        };
        assert_eq!(err.code, ErrorCode::EInternal);
    }

    #[cfg(unix)]
    #[test]
    fn hardening_clears_environment() {
        // A variable set on the command before hardening must not reach the
        // child: `harden_command` clears the environment (whitelisting only
        // the PDFium/dynamic-library paths).
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c")
            .arg("printf '%s' \"${REYIN_TEST_X:-cleared}\"");
        cmd.env("REYIN_TEST_X", "1");
        harden_command(&mut cmd);
        let out = cmd.output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "cleared");
    }

    #[cfg(unix)]
    #[test]
    fn hardening_bounds_the_file_size_limit() {
        // `ulimit -f` reports RLIMIT_FSIZE in 512-byte blocks on Linux and in
        // 1024-byte blocks on macOS; 1 GiB is 2097152 or 1048576.
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("ulimit -f");
        harden_command(&mut cmd);
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            matches!(text.trim(), "2097152" | "1048576"),
            "file size limit: {text}"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[test]
    fn hardening_bounds_the_virtual_memory_limit() {
        // macOS cannot set RLIMIT_AS (EINVAL, ignored as best-effort); Linux can.
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("ulimit -v");
        harden_command(&mut cmd);
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.trim().contains("1048576"), "virtual memory: {text}");
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_parent_can_read_a_process_resident_size() {
        // The memory watchdog depends on this reading; a platform that cannot
        // provide it would silently lose the memory limit.
        let rss = child_rss_bytes(std::process::id()).expect("resident size readable");
        assert!(rss > 1_000_000, "implausible resident size {rss}");
        assert!(rss < MEMORY_CAP_BYTES, "the test process is under the cap");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_child_over_the_memory_cap_is_killed_with_document_too_large() {
        // macOS ignores RLIMIT_AS, so the parent's watchdog is the only limit.
        // The child fills about 1.5 GiB and then sleeps; python3 ships with
        // the developer tools, and the test is skipped where it is missing.
        let spawned = Command::new("python3")
            .args([
                "-c",
                "import time; b = bytearray(b'a') * (1536 * 1024 * 1024); time.sleep(60)",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut child) = spawned else { return };
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let started = std::time::Instant::now();
        let mut conn = Connection::new(
            Box::new(stdout),
            Box::new(stdin),
            Some(child),
            std::time::Duration::from_secs(25),
        );
        let error = conn
            .round_trip(Request::PageSize { index: 0 })
            .err()
            .expect("the memory hog never answers");
        assert_eq!(error.code, ErrorCode::EDocumentTooLarge, "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn the_shipped_request_timeout_is_thirty_seconds() {
        // Tests inject a short timeout; this pins the value production uses.
        assert_eq!(REQUEST_TIMEOUT, std::time::Duration::from_secs(30));
    }
}
