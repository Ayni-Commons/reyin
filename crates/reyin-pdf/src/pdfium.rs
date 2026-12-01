//! PDFium backend (feature `pdfium`, default).
//!
//! Google PDFium is loaded dynamically at runtime from, in order:
//!
//! 1. an explicit path given to [`PdfiumBackend::at_path`];
//! 2. `$REYIN_PDFIUM_PATH`;
//! 3. the binary fetched at build time per `build/pdfium.lock`;
//! 4. the platform's library search path (`libpdfium` placed next to the
//!    executable or shipped by the OS).
//!
//! The crate binds the small subset of `fpdfview.h` it needs directly (this
//! crate is allowlisted for `unsafe` for exactly this FFI). One library
//! instance is kept per resolved path for the lifetime of the process, and
//! every call into it is serialized with an internal mutex because the
//! instance is shared by all documents. Rendering draws into a caller-owned
//! 8-bit grey buffer through `FPDF_RenderPageBitmapWithMatrix`, so a band
//! costs `width × rows` bytes no matter how long the page is (see the crate
//! spec, "Banding").

use std::collections::BTreeMap;
use std::ffi::{c_char, c_float, c_int, c_ulong, c_void};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use bytes::Bytes;
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::{PdfBackend, PdfDocument};

/// Page rendering flags (`fpdfview.h`).
const FPDF_ANNOT: c_int = 0x01;
const FPDF_GRAYSCALE: c_int = 0x08;
const FPDF_PRINTING: c_int = 0x800;

/// `FPDF_GetLastError` codes (`fpdfview.h`).
const FPDF_ERR_PASSWORD: c_ulong = 4;

/// `FPDFBitmap_Gray`: one byte per pixel.
const FPDF_BITMAP_GRAY: c_int = 1;

#[allow(non_camel_case_types)]
mod ffi {
    use super::*;

    pub type FPDF_DOCUMENT = *mut c_void;
    pub type FPDF_PAGE = *mut c_void;
    pub type FPDF_BITMAP = *mut c_void;
    pub type FPDF_BYTESTRING = *const c_char;

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct FS_MATRIX {
        pub a: c_float,
        pub b: c_float,
        pub c: c_float,
        pub d: c_float,
        pub e: c_float,
        pub f: c_float,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    pub struct FS_RECTF {
        pub left: c_float,
        pub top: c_float,
        pub right: c_float,
        pub bottom: c_float,
    }

    pub type InitLibrary = unsafe extern "C" fn();
    pub type LoadMemDocument64 =
        unsafe extern "C" fn(*const c_void, usize, FPDF_BYTESTRING) -> FPDF_DOCUMENT;
    pub type GetLastError = unsafe extern "C" fn() -> c_ulong;
    pub type CloseDocument = unsafe extern "C" fn(FPDF_DOCUMENT);
    pub type GetPageCount = unsafe extern "C" fn(FPDF_DOCUMENT) -> c_int;
    pub type LoadPage = unsafe extern "C" fn(FPDF_DOCUMENT, c_int) -> FPDF_PAGE;
    pub type ClosePage = unsafe extern "C" fn(FPDF_PAGE);
    pub type GetPageWidthF = unsafe extern "C" fn(FPDF_PAGE) -> c_float;
    pub type GetPageHeightF = unsafe extern "C" fn(FPDF_PAGE) -> c_float;
    pub type BitmapCreateEx =
        unsafe extern "C" fn(c_int, c_int, c_int, *mut c_void, c_int) -> FPDF_BITMAP;
    pub type BitmapDestroy = unsafe extern "C" fn(FPDF_BITMAP);
    pub type RenderPageBitmapWithMatrix =
        unsafe extern "C" fn(FPDF_BITMAP, FPDF_PAGE, *const FS_MATRIX, *const FS_RECTF, c_int);
}

/// Function pointers resolved from the library.
struct Fns {
    init_library: ffi::InitLibrary,
    load_mem_document64: ffi::LoadMemDocument64,
    get_last_error: ffi::GetLastError,
    close_document: ffi::CloseDocument,
    get_page_count: ffi::GetPageCount,
    load_page: ffi::LoadPage,
    close_page: ffi::ClosePage,
    get_page_width_f: ffi::GetPageWidthF,
    get_page_height_f: ffi::GetPageHeightF,
    bitmap_create_ex: ffi::BitmapCreateEx,
    bitmap_destroy: ffi::BitmapDestroy,
    render_page_bitmap_with_matrix: ffi::RenderPageBitmapWithMatrix,
}

impl Fns {
    /// Resolve every symbol the backend needs from a freshly loaded library.
    ///
    /// # Safety
    /// `lib` must be a handle to a PDFium library (or ABI-compatible).
    unsafe fn load(lib: &libloading::Library) -> Result<Self, Error> {
        macro_rules! get {
            ($name:literal, $t:ty) => {{
                // SAFETY: the library handle is valid and lives for the
                // process. Symbols come straight from fpdfview.h; a missing
                // symbol is an error, never a guess. Casting the symbol to
                // the matching C function-pointer signature is sound.
                let sym = unsafe {
                    *lib.get::<*mut c_void>(concat!($name, "\0").as_bytes())
                        .map_err(|e| Error::new(ErrorCode::EUnsupportedFormat, e.to_string()))?
                };
                unsafe { std::mem::transmute::<*mut c_void, $t>(sym) }
            }};
        }
        Ok(Fns {
            init_library: get!("FPDF_InitLibrary", ffi::InitLibrary),
            load_mem_document64: get!("FPDF_LoadMemDocument64", ffi::LoadMemDocument64),
            get_last_error: get!("FPDF_GetLastError", ffi::GetLastError),
            close_document: get!("FPDF_CloseDocument", ffi::CloseDocument),
            get_page_count: get!("FPDF_GetPageCount", ffi::GetPageCount),
            load_page: get!("FPDF_LoadPage", ffi::LoadPage),
            close_page: get!("FPDF_ClosePage", ffi::ClosePage),
            get_page_width_f: get!("FPDF_GetPageWidthF", ffi::GetPageWidthF),
            get_page_height_f: get!("FPDF_GetPageHeightF", ffi::GetPageHeightF),
            bitmap_create_ex: get!("FPDFBitmap_CreateEx", ffi::BitmapCreateEx),
            bitmap_destroy: get!("FPDFBitmap_Destroy", ffi::BitmapDestroy),
            render_page_bitmap_with_matrix: get!(
                "FPDF_RenderPageBitmapWithMatrix",
                ffi::RenderPageBitmapWithMatrix
            ),
        })
    }
}

/// One loaded PDFium library. Instances are process-lifetime (leaked on
/// purpose; see [`PdfiumBackend::instance`]).
struct Instance {
    #[expect(
        dead_code,
        reason = "the handle must stay open for the process lifetime"
    )]
    lib: libloading::Library,
    fns: Fns,
    /// Serializes every call into this instance: PDFium objects created
    /// through one library instance are not thread-safe, and all documents
    /// share it.
    mutex: Mutex<()>,
}

impl Instance {
    fn open(path: Option<&std::path::Path>) -> Result<Self, Error> {
        let lib = unsafe {
            // SAFETY: loading a library by path is safe; failures come back as
            // errors. The handle is kept alive for the process lifetime so
            // function pointers stay valid.
            match path {
                Some(p) => libloading::Library::new(p),
                None => libloading::Library::new(libloading::library_filename("pdfium")),
            }
        }
        .map_err(|e| {
            Error::new(
                ErrorCode::EUnsupportedFormat,
                format!("PDFium library not loadable: {e}"),
            )
        })?;
        // SAFETY: `lib` is a freshly loaded PDFium library.
        let fns = unsafe { Fns::load(&lib) }?;
        // SAFETY: called once per instance, before any other PDFium call, on
        // a library resolved from the symbols above.
        unsafe { (fns.init_library)() };
        Ok(Instance {
            lib,
            fns,
            mutex: Mutex::new(()),
        })
    }

    /// Lock the instance for a sequence of FFI calls.
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ()>, Error> {
        self.mutex.lock().map_err(|e| {
            Error::new(
                ErrorCode::EInternal,
                format!("PDFium instance lock poisoned: {e}"),
            )
        })
    }
}

/// Process-wide PDFium instances, one per resolved library path. Documents
/// hold an `Arc`, so the map is bounded by the number of distinct paths used
/// in the process (one in practice).
static INSTANCES: OnceLock<Mutex<BTreeMap<Option<PathBuf>, Arc<Instance>>>> = OnceLock::new();

/// The PDFium build version this crate pinned (see `build/pdfium.lock`); the
/// empty string when no binary was fetched at build time.
pub const PINNED_VERSION: &str = match option_env!("REYIN_PDFIUM_BUNDLED_VERSION") {
    Some(v) => v,
    None => "",
};

/// PDFium backend over a dynamically loaded `libpdfium`.
#[derive(Clone, Debug, Default)]
pub struct PdfiumBackend {
    path: Option<PathBuf>,
}

impl PdfiumBackend {
    /// Load PDFium from the default locations (see the module docs).
    pub fn new() -> Self {
        Self::default()
    }

    /// Load PDFium from an explicit library path.
    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
        }
    }

    /// The library path this backend will use, if a concrete file was found.
    pub fn resolved_path(&self) -> Option<PathBuf> {
        if let Some(p) = &self.path {
            return Some(p.clone());
        }
        if let Ok(p) = std::env::var("REYIN_PDFIUM_PATH") {
            let p = PathBuf::from(p);
            if p.exists() {
                return Some(p);
            }
        }
        if let Some(p) = option_env!("REYIN_PDFIUM_BUNDLED_PATH") {
            let p = PathBuf::from(p);
            if p.exists() {
                return Some(p);
            }
        }
        None
    }

    /// Whether a PDFium library file was found at any configured location
    /// (not probing the system search path).
    pub fn has_library(&self) -> bool {
        self.resolved_path().is_some()
    }

    /// Whether PDFium can be loaded (including the system search path).
    pub fn is_available(&self) -> bool {
        self.instance().is_ok()
    }

    /// The shared instance for this backend's resolved path, loading it on
    /// first use.
    fn instance(&self) -> Result<Arc<Instance>, Error> {
        let key = self.resolved_path();
        let map = INSTANCES.get_or_init(|| Mutex::new(BTreeMap::new()));
        let mut guard = map.lock().map_err(|e| {
            Error::new(
                ErrorCode::EInternal,
                format!("PDFium instance map poisoned: {e}"),
            )
        })?;
        if let Some(p) = guard.get(&key) {
            return Ok(Arc::clone(p));
        }
        let instance = Arc::new(Instance::open(key.as_deref())?);
        guard.insert(key, Arc::clone(&instance));
        Ok(instance)
    }
}

impl PdfBackend for PdfiumBackend {
    fn open(&self, data: Bytes, password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        let instance = self.instance()?;
        // FPDF_LoadMemDocument64 requires the buffer to outlive the document;
        // keep an owned copy next to the handle.
        let data_vec = data.to_vec();
        let c_password = match password {
            Some(p) => Some(
                std::ffi::CString::new(p.as_bytes())
                    .map_err(|_| Error::new(ErrorCode::EAuth, "password contains NUL"))?,
            ),
            None => None,
        };
        let _guard = instance.lock()?;
        // SAFETY: `data_vec` outlives the document (moved into the struct
        // below), and the password pointer is valid for the call.
        let doc = unsafe {
            (instance.fns.load_mem_document64)(
                data_vec.as_ptr() as *const c_void,
                data_vec.len(),
                c_password.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            )
        };
        if doc.is_null() {
            // SAFETY: called under the instance lock immediately after the
            // failing call, per `fpdfview.h`.
            let code = unsafe { (instance.fns.get_last_error)() };
            let ecode = match code {
                FPDF_ERR_PASSWORD => ErrorCode::EAuth,
                _ => ErrorCode::EInvalidDocument,
            };
            return Err(Error::new(
                ecode,
                format!("PDFium could not load the document (error {code})"),
            ));
        }
        // SAFETY: `doc` is a valid handle from a successful load.
        let page_count = unsafe { (instance.fns.get_page_count)(doc) };
        if page_count < 0 {
            // SAFETY: `doc` is a valid handle.
            unsafe { (instance.fns.close_document)(doc) };
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "PDFium reports a negative page count",
            ));
        }
        drop(_guard);
        Ok(Box::new(PdfiumDocument {
            instance,
            doc,
            // The buffer must not move or shrink; wrap it whole.
            _data: data_vec,
            page_count: page_count as u32,
        }))
    }
}

struct PdfiumDocument {
    instance: Arc<Instance>,
    doc: ffi::FPDF_DOCUMENT,
    /// Keeps the memory PDFium reads from alive for the document's lifetime.
    _data: Vec<u8>,
    page_count: u32,
}

// SAFETY: every call through `doc` is serialized by `instance.mutex`, which
// is held from handle creation to `close_document` (including in `Drop`).
// PDFium document handles may therefore move between threads with the
// document; only concurrent use would be unsound, and the mutex rules it out.
unsafe impl Send for PdfiumDocument {}

impl PdfiumDocument {
    fn check_index(&self, index: u32) -> Result<(), Error> {
        if index >= self.page_count {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} of {}", self.page_count),
            ));
        }
        Ok(())
    }

    /// Load a page. The caller must hold the instance lock and must close the
    /// page (the returned guard does that on drop).
    fn page_locked(&self, index: u32) -> Result<RawPage<'_>, Error> {
        // SAFETY: `doc` is valid and the caller holds the lock; `index` was
        // bounds-checked by the caller.
        let page = unsafe { (self.instance.fns.load_page)(self.doc, index as c_int) };
        if page.is_null() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} could not be loaded"),
            ));
        }
        Ok(RawPage {
            instance: &self.instance,
            page,
        })
    }
}

impl PdfDocument for PdfiumDocument {
    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        self.check_index(index)?;
        let _guard = self.instance.lock()?;
        let page = self.page_locked(index)?;
        // SAFETY: `page` is a valid handle; per fpdfview.h the returned size
        // accounts for the page's rotation.
        let w = unsafe { (self.instance.fns.get_page_width_f)(page.page) };
        let h = unsafe { (self.instance.fns.get_page_height_f)(page.page) };
        Ok((w, h))
    }

    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error> {
        self.check_index(index)?;
        let mut buf = vec![255u8; out.len()];
        let _guard = self.instance.lock()?;
        let page = self.page_locked(index)?;
        // SAFETY: valid handle.
        let w_pt = unsafe { (self.instance.fns.get_page_width_f)(page.page) };
        // SAFETY: valid handle.
        let h_pt = unsafe { (self.instance.fns.get_page_height_f)(page.page) };
        let width_px = pixels(w_pt, dpi.x);
        let height_px = pixels(h_pt, dpi.y);
        let need = width_px as usize * rows as usize;
        if rows == 0 || out.len() != need {
            return Err(Error::new(
                ErrorCode::EInternal,
                format!(
                    "render_band: got {} bytes, want {width_px}×{rows}",
                    out.len()
                ),
            ));
        }
        if y0_px >= height_px {
            out.fill(255);
            return Ok(());
        }
        let rows = rows.min(height_px - y0_px);
        let need = width_px as usize * rows as usize;

        let bitmap = unsafe {
            // SAFETY: `buf` is `width × rows` bytes (stride = width), alive
            // until `bitmap_destroy` below.
            (self.instance.fns.bitmap_create_ex)(
                width_px as c_int,
                rows as c_int,
                FPDF_BITMAP_GRAY,
                buf.as_mut_ptr() as *mut c_void,
                width_px as c_int,
            )
        };
        if bitmap.is_null() {
            return Err(Error::new(
                ErrorCode::EInternal,
                "FPDFBitmap_CreateEx failed",
            ));
        }
        let sx = scale_factor(w_pt, dpi.x);
        let sy = scale_factor(h_pt, dpi.y);
        let matrix = ffi::FS_MATRIX {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            // Device space is y-down from the page top: shift the band to the
            // bitmap origin.
            f: -(y0_px as f32),
        };
        let clip = ffi::FS_RECTF {
            left: 0.0,
            top: 0.0,
            right: width_px as f32,
            bottom: rows as f32,
        };
        // SAFETY: all handles valid; matrix invertible (sx, sy > 0); `buf`
        // outlives the call; flags per fpdfview.h. FPDF_PRINTING makes PDFium
        // honour annotation print flags (spec: annotations with appearance
        // streams, print flag honoured).
        unsafe {
            (self.instance.fns.render_page_bitmap_with_matrix)(
                bitmap,
                page.page,
                &matrix,
                &clip,
                FPDF_ANNOT | FPDF_GRAYSCALE | FPDF_PRINTING,
            )
        };
        // SAFETY: `bitmap` was created above and is not used afterwards.
        unsafe { (self.instance.fns.bitmap_destroy)(bitmap) };
        out[..need].copy_from_slice(&buf[..need]);
        Ok(())
    }
}

impl Drop for PdfiumDocument {
    fn drop(&mut self) {
        if let Ok(_guard) = self.instance.lock() {
            // SAFETY: `doc` is a valid, unclosed document handle.
            unsafe { (self.instance.fns.close_document)(self.doc) };
        }
    }
}

/// A loaded page that closes itself on drop. The caller holds the instance
/// lock for the page's lifetime.
struct RawPage<'a> {
    instance: &'a Instance,
    page: ffi::FPDF_PAGE,
}

impl Drop for RawPage<'_> {
    fn drop(&mut self) {
        // SAFETY: `page` is a valid, unclosed page handle and the instance
        // lock is held by the caller.
        unsafe { (self.instance.fns.close_page)(self.page) };
    }
}

/// `round(pt * dpi / 72)` as a pixel count, saturating.
fn pixels(pt: f32, dpi: u16) -> u32 {
    let v = (f64::from(pt) * f64::from(dpi) / 72.0).round();
    if v <= 0.0 {
        0
    } else if v >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        v as u32
    }
}

/// Scale factor from points to pixels at `dpi`, mapping the page onto its
/// rounded pixel size exactly.
fn scale_factor(pt: f32, dpi: u16) -> f32 {
    if pt <= 0.0 {
        return 1.0;
    }
    pixels(pt, dpi) as f32 / pt
}
