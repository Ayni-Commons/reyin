//! Android system backend (feature `system-android`, Android targets only).
//!
//! Renders through `android.graphics.pdf.PdfRenderer` (API 21+) via JNI. The
//! host app supplies a [`jni::JavaVM`] handle (obtained from
//! `ANativeActivity`/`JavaVM` on the platform thread) and a writable cache
//! directory where the document is staged — `PdfRenderer` only reads from a
//! `ParcelFileDescriptor`, not from memory.
//!
//! Limitations versus the PDFium backend (documented in the crate spec):
//! `PdfRenderer` draws page content but not annotations, and password-protected
//! PDFs cannot be unlocked through it (they fail with `E_AUTH`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use jni::objects::{GlobalRef, JObject, JValue};
use jni::{JNIEnv, JavaVM};
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::{PdfBackend, PdfDocument};

/// `ParcelFileDescriptor.MODE_READ_ONLY`.
const MODE_READ_ONLY: i32 = 0x1000_0000;

/// `PdfRenderer.Page.RENDER_MODE_FOR_PRINT`.
const RENDER_MODE_FOR_PRINT: i32 = 1;

/// Monotonic counter for staged document file names.
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

fn internal(message: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::EInternal, format!("PdfRenderer: {message}"))
}

/// Map the pending Java exception left by a failed JNI call into an [`Error`]
/// (classify, then clear — the exception stays pending on
/// `Error::JavaException`). `SecurityException` means the document is
/// password-protected or otherwise secured, which the spec maps to `EAuth`.
fn classify_pending_exception(env: &mut JNIEnv, what: &str) -> Error {
    let security = match env.exception_occurred() {
        Ok(exc) if !exc.is_null() => {
            let _ = env.exception_clear();
            env.is_instance_of(&exc, "java/lang/SecurityException")
                .unwrap_or(false)
        }
        _ => false,
    };
    open_error(what, security)
}

/// The error for a renderer that failed to open: `EAuth` when Java threw
/// `SecurityException` (a secured document), `EInternal` otherwise.
fn open_error(what: &str, security_exception: bool) -> Error {
    if security_exception {
        Error::new(
            ErrorCode::EAuth,
            format!("{what}: document is password-protected or secured"),
        )
    } else {
        Error::new(ErrorCode::EInternal, format!("{what}: Java exception"))
    }
}

/// Android system backend over `android.graphics.pdf.PdfRenderer`.
#[derive(Clone)]
pub struct AndroidBackend {
    vm: std::sync::Arc<JavaVM>,
    cache_dir: PathBuf,
}

impl AndroidBackend {
    /// Create the backend from the app's JNI handle and a writable directory
    /// for staging documents (the app cache dir).
    pub fn new(vm: JavaVM, cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            vm: std::sync::Arc::new(vm),
            cache_dir: cache_dir.into(),
        }
    }

    fn env(&self) -> Result<jni::AttachGuard<'_>, Error> {
        self.vm
            .attach_current_thread()
            .map_err(|e| internal(format!("attach: {e}")))
    }
}

impl PdfBackend for AndroidBackend {
    fn open(&self, data: Bytes, _password: Option<&str>) -> Result<Box<dyn PdfDocument>, Error> {
        let mut env = self.env()?;
        // Stage the document: PdfRenderer reads from a file descriptor.
        let id = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = self.cache_dir.join(format!("reyin-pdf-{id}.pdf"));
        std::fs::write(&path, &data)
            .map_err(|e| Error::new(ErrorCode::EInternal, format!("staging document: {e}")))?;
        let result = self.open_staged(&mut env, &path, data.len());
        match result {
            Ok(doc) => Ok(Box::new(doc)),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
        }
    }
}

impl AndroidBackend {
    fn open_staged(
        &self,
        env: &mut JNIEnv,
        path: &std::path::Path,
        data_len: usize,
    ) -> Result<AndroidDocument, Error> {
        let j_path = env
            .new_string(path.to_string_lossy())
            .map_err(|e| internal(e))?;
        let file = env
            .new_object(
                "java/io/File",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&j_path)],
            )
            .map_err(|e| internal(e))?;
        let pfd = env
            .call_static_method(
                "android/os/ParcelFileDescriptor",
                "open",
                "(Ljava/io/File;I)Landroid/os/ParcelFileDescriptor;",
                &[JValue::Object(&file), JValue::Int(MODE_READ_ONLY)],
            )
            .map_err(|e| internal(e))?
            .l()
            .map_err(|e| internal(e))?;
        if pfd.is_null() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "ParcelFileDescriptor.open returned null",
            ));
        }
        // PdfRenderer cannot unlock password-protected documents and throws
        // SecurityException for those; the spec maps that to EAuth. The
        // exception stays pending on Error::JavaException, so classify it
        // (and clear) instead of mapping everything to EInternal.
        let renderer = match env.new_object(
            "android/graphics/pdf/PdfRenderer",
            "(Landroid/os/ParcelFileDescriptor;)V",
            &[JValue::Object(&pfd)],
        ) {
            Ok(renderer) => renderer,
            Err(jni::errors::Error::JavaException) => {
                return Err(classify_pending_exception(env, "PdfRenderer constructor"));
            }
            Err(e) => return Err(internal(e)),
        };
        let count = env
            .call_method(&renderer, "getPageCount", "()I", &[])
            .map_err(|e| internal(e))?
            .i()
            .map_err(|e| internal(e))?;
        if count < 0 {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "negative page count",
            ));
        }
        let renderer = env.new_global_ref(&renderer).map_err(|e| internal(e))?;
        let _ = data_len;
        Ok(AndroidDocument {
            vm: self.vm.clone(),
            renderer,
            staged: path.to_path_buf(),
            page_count: count as u32,
        })
    }
}

struct AndroidDocument {
    vm: std::sync::Arc<JavaVM>,
    renderer: GlobalRef,
    staged: PathBuf,
    page_count: u32,
}

// SAFETY: the JNI global references are owned handles; every JNIEnv call
// happens on the attaching thread with a fresh attach, and the JVM
// synchronizes on its side. The staged file path is owned.
unsafe impl Send for AndroidDocument {}

impl AndroidDocument {
    fn open_page<'a>(&self, env: &mut JNIEnv<'a>, index: u32) -> Result<JObject<'a>, Error> {
        if index >= self.page_count {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("page {index} of {}", self.page_count),
            ));
        }
        env.call_method(
            &self.renderer,
            "openPage",
            "(I)Landroid/graphics/pdf/PdfRenderer$Page;",
            &[JValue::Int(index as i32)],
        )
        .map_err(|e| internal(e))?
        .l()
        .map_err(|e| internal(e))
    }
}

impl PdfDocument for AndroidDocument {
    fn page_count(&self) -> u32 {
        self.page_count
    }

    fn page_size_pt(&self, index: u32) -> Result<(f32, f32), Error> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|e| internal(format!("attach: {e}")))?;
        let page = self.open_page(&mut env, index)?;
        let w = env
            .call_method(&page, "getWidth", "()I", &[])
            .map_err(|e| internal(e))?
            .i()
            .map_err(|e| internal(e))?;
        let h = env
            .call_method(&page, "getHeight", "()I", &[])
            .map_err(|e| internal(e))?
            .i()
            .map_err(|e| internal(e))?;
        env.call_method(&page, "close", "()V", &[])
            .map_err(|e| internal(e))?;
        Ok((w as f32, h as f32))
    }

    fn render_band(
        &mut self,
        index: u32,
        dpi: Dpi,
        y0_px: u32,
        rows: u32,
        out: &mut [u8],
    ) -> Result<(), Error> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|e| internal(format!("attach: {e}")))?;
        let (w_pt, h_pt) = self.page_size_pt(index)?;
        let width_px = (f64::from(w_pt) * f64::from(dpi.x) / 72.0).round() as u32;
        let height_px = (f64::from(h_pt) * f64::from(dpi.y) / 72.0).round() as u32;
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

        let page = self.open_page(&mut env, index)?;
        let result = render_band_jni(&mut env, &page, width_px, rows, y0_px, dpi, out);
        env.call_method(&page, "close", "()V", &[])
            .map_err(|e| internal(e))?;
        result?;
        debug_assert_eq!(out.len(), need);
        Ok(())
    }
}

/// Render one band into an `ARGB_8888` bitmap and convert to grey.
///
/// The page maps 1 pt → 1/72 in; the transform scales pt to device pixels and
/// translates the band to the bitmap origin; `destClip` (an integer `Rect`)
/// clips to the bitmap.
fn render_band_jni(
    env: &mut JNIEnv<'_>,
    page: &JObject<'_>,
    width_px: u32,
    rows: u32,
    y0_px: u32,
    dpi: Dpi,
    out: &mut [u8],
) -> Result<(), Error> {
    let config_class = env
        .find_class("android/graphics/Bitmap$Config")
        .map_err(|e| internal(e))?;
    let config = env
        .get_static_field(
            &config_class,
            "ARGB_8888",
            "Landroid/graphics/Bitmap$Config;",
        )
        .map_err(|e| internal(e))?;
    let bitmap = env
        .call_static_method(
            "android/graphics/Bitmap",
            "createBitmap",
            "(IILandroid/graphics/Bitmap$Config;)Landroid/graphics/Bitmap;",
            &[
                JValue::Int(width_px as i32),
                JValue::Int(rows as i32),
                config.borrow(),
            ],
        )
        .map_err(|e| internal(e))?
        .l()
        .map_err(|e| internal(e))?;
    // Page points → device pixels; translate the band rows to the bitmap top.
    let sx = f64::from(dpi.x) / 72.0;
    let sy = f64::from(dpi.y) / 72.0;
    let matrix = env
        .new_object("android/graphics/Matrix", "()V", &[])
        .map_err(|e| internal(e))?;
    env.call_method(
        &matrix,
        "setScale",
        "(FF)Z",
        &[JValue::Float(sx as f32), JValue::Float(sy as f32)],
    )
    .map_err(|e| internal(e))?;
    env.call_method(
        &matrix,
        "postTranslate",
        "(FF)Z",
        &[JValue::Float(0.0), JValue::Float(-(y0_px as f32))],
    )
    .map_err(|e| internal(e))?;
    let clip = env
        .new_object(
            "android/graphics/Rect",
            "(IIII)V",
            &[
                JValue::Int(0),
                JValue::Int(0),
                JValue::Int(width_px as i32),
                JValue::Int(rows as i32),
            ],
        )
        .map_err(|e| internal(e))?;
    env.call_method(
        page,
        "render",
        "(Landroid/graphics/Bitmap;Landroid/graphics/Rect;Landroid/graphics/Matrix;I)V",
        &[
            JValue::Object(&bitmap),
            JValue::Object(&clip),
            JValue::Object(&matrix),
            JValue::Int(RENDER_MODE_FOR_PRINT),
        ],
    )
    .map_err(|e| internal(e))?;

    let pixels = env
        .new_int_array(width_px as i32 * rows as i32)
        .map_err(|e| internal(e))?;
    env.call_method(
        &bitmap,
        "getPixels",
        "([IIIIIII)V",
        &[
            JValue::Object(&pixels),
            JValue::Int(0),
            JValue::Int(width_px as i32),
            JValue::Int(0),
            JValue::Int(0),
            JValue::Int(width_px as i32),
            JValue::Int(rows as i32),
        ],
    )
    .map_err(|e| internal(e))?;
    let mut argb = vec![0i32; width_px as usize * rows as usize];
    env.get_int_array_region(&pixels, 0, &mut argb)
        .map_err(|e| internal(e))?;
    for (dst, px) in out.iter_mut().zip(argb) {
        let r = ((px >> 16) & 0xFF) as u32;
        let g = ((px >> 8) & 0xFF) as u32;
        let b = (px & 0xFF) as u32;
        // ITU-R 601 luma, matching the other backends' grey output.
        *dst = ((299 * r + 587 * g + 114 * b) / 1000) as u8;
    }
    Ok(())
}

impl Drop for AndroidDocument {
    fn drop(&mut self) {
        if let Ok(mut env) = self.vm.attach_current_thread() {
            let _ = env.call_method(&self.renderer, "close", "()V", &[]);
        }
        let _ = std::fs::remove_file(&self.staged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_exception_maps_security_to_eauth() {
        // Regression guard for the independent review: a SecurityException
        // from the PdfRenderer constructor (password-protected PDF) must
        // surface as EAuth per the crate spec, not EInternal. The JNI path
        // itself runs on device; this pins the mapping policy on the host
        // cross-check too (`cargo check --target aarch64-linux-android`).
        let auth = open_error("PdfRenderer constructor", true);
        assert_eq!(auth.code, ErrorCode::EAuth);
        let other = open_error("PdfRenderer constructor", false);
        assert_eq!(other.code, ErrorCode::EInternal);
    }
}
