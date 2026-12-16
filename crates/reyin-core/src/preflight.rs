//! Per-label preflight (spec CORE-5): check one resolved label against what a
//! printer can print, without printing it.
//!
//! The check resolves the options the way submit does (printer settings,
//! loaded media, label defaults, job options), takes the same printable width
//! decision as the print path and lays the label out with the same render
//! target as the raster producer. Layout is the cheap half of rendering: it
//! shapes text, encodes barcodes and fits the QR code (width, error correction
//! and the 0.4 mm module floor), and runs on the caller's task without
//! `spawn_blocking`. A label with a QR code is also composed once in memory and
//! each symbol decoded, as printing does, because only the composed page shows
//! text or shapes that run over a symbol; a label without a QR code is never
//! composed. That composition runs on the caller's task and costs about one
//! raster of the label per row (milliseconds for a die-cut label; a label of
//! automatic length grows with its content), so a caller that checks many
//! rows should yield between windows. Nothing is sent to
//! the printer, no counter is allocated and no journal row or spool file is
//! written. The renderer is given no assets and fetches nothing (R-10): a label
//! that references an image or a QR logo is refused, as the print path refuses it.

use std::sync::OnceLock;

use std::sync::Arc;

use reyin_model::{
    Error, ErrorCode,
    driver::Driver,
    ids::PrinterId,
    label::LabelDocument,
    options::{PrintOptions, ResolvedOptions, Roll},
    units::Dots,
};
use reyin_render::{FontSet, LayoutWarning, NoAssets, Renderer};

use crate::{attempt::resolve_geometry, labels, manager::Inner, submit::Printer};

/// One renderer for every preflight: building it parses the bundled fonts, which
/// is too slow to repeat for each label of a large batch.
fn renderer() -> &'static Renderer {
    static RENDERER: OnceLock<Renderer> = OnceLock::new();
    RENDERER.get_or_init(|| Renderer::new(FontSet::bundled()))
}

/// Whether stock of `stock_dots` is wider than what the printer can print and would be
/// clipped: the printable width equals the head cap (`head_cap`) and the stock is wider.
/// A printable width below the cap comes from the driver's own media table and is
/// narrower than the stock by design.
fn stock_dots_exceed_head(stock_dots: u32, printable: u32, head_cap: u32) -> bool {
    printable >= head_cap && stock_dots > printable
}

impl Inner {
    /// The media half of the preflight: resolve the options the way submit does (printer
    /// settings from the journal, loaded media, label defaults, job options), refuse an
    /// option or media size the driver does not offer, and refuse stock wider than the head.
    /// Returns what the layout step needs: the resolved options, the printable width and the
    /// driver. It reads the journal and the catalog only; it never starts the printer's actor.
    pub(crate) async fn media_check(
        &self,
        id: &PrinterId,
        doc: &LabelDocument,
        options: &PrintOptions,
    ) -> Result<(ResolvedOptions, Dots, Arc<dyn Driver>), Error> {
        let (profile, driver) = self.profile_and_driver(id).await?;
        let row = self.shared.journal.printer_row(id).await?;
        let media = self
            .shared
            .journal
            .media(id, options.roll.unwrap_or(Roll::Main))
            .await
            .ok()
            .flatten();
        let layered = crate::actor::layered_options(
            options,
            Some(labels::defaults_of(doc)),
            media.as_ref(),
            &row.settings,
        );
        let (resolved, width) = resolve_geometry(&*driver, &profile, &layered, false)?;
        let head = width.ok_or_else(|| {
            Error::new(
                ErrorCode::EInternal,
                "label preflight has no printable width",
            )
        })?;
        // The print path caps the stock at the head and prints the rest clipped;
        // a label that does not fit is refused here instead. That only holds when
        // the printable width is the head cap. A driver with a media table
        // (Brother QL) reports a printable area narrower than the nominal stock on
        // purpose, to leave the tape margins; its stock is wider than its area for
        // every size, so comparing the two would refuse every label.
        let stock_dots = resolved.media_size.width.to_dots(resolved.resolution.x).0;
        let head_cap = driver.capabilities(&profile).max_width.0;
        if stock_dots_exceed_head(stock_dots, head.0, head_cap) {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!(
                    "label stock is {stock_dots} dots wide but the printer prints {} at {} dpi",
                    head.0, resolved.resolution.x
                ),
            ));
        }
        Ok((resolved, head, driver))
    }
}

impl Printer {
    /// Check one resolved label against this printer's effective print
    /// capabilities without printing anything.
    ///
    /// `doc` is the label document the job was built from (its media and print
    /// defaults apply), `label` is the same document with every variable
    /// resolved, and `options` are the job's own options. The result matches the
    /// print path (same options, printable width and render target), with two
    /// differences: it refuses stock wider than the head and elements past the
    /// head, which printing would clip, and it lays out at the current time
    /// rather than the job's pinned render time (see [`Self::preflight_label_at`]).
    ///
    /// Refused with:
    ///
    /// - `E_UNSUPPORTED_OPTION`: a resolution, media size, orientation or other
    ///   option the printer does not offer; a label stock wider than the print
    ///   head, or an element that would be cut off by the head (printing would
    ///   clip it silently); a raw element for another printer language.
    /// - `E_QR_DOES_NOT_FIT`: a QR code that cannot be drawn with modules of at
    ///   least 0.4 mm (there is no override) or whose payload does not fit its
    ///   frame.
    /// - `E_QR_VERIFY_FAILED`: a QR code that does not decode from the composed page,
    ///   for example because a long value runs over it (limit of the layout: the
    ///   symbol is checked on this label's own layout, so a value that only grows
    ///   later, such as a counter, can still fail at print time).
    /// - `E_DOCUMENT_TOO_LARGE`: the page or its symbol check is over the size
    ///   limits; an unknown extent is a refusal, never a pass.
    /// - `E_INTERNAL`: the renderer failed unexpectedly on this label (a panic
    ///   while laying it out or checking its symbols); only this label is refused
    ///   and later labels are checked normally.
    /// - `E_INVALID_DOCUMENT`: a structurally invalid document or label.
    /// - `E_UNSUPPORTED_FORMAT`: an image or QR logo, which the engine has no
    ///   asset source for (the renderer never fetches anything itself).
    ///
    /// It reads the journal (printer settings and loaded media) and nothing else:
    /// no bytes reach the printer, no counter moves and no job exists afterwards.
    pub async fn preflight_label(
        &self,
        doc: &LabelDocument,
        label: &LabelDocument,
        options: &PrintOptions,
    ) -> Result<(), Error> {
        self.preflight_label_at(doc, label, options, time::OffsetDateTime::now_utc())
            .await
    }

    /// [`Self::preflight_label`] with the render time given: pass the job's pinned render
    /// time so time-derived text (a date element) lays out as it will when printed, and
    /// cannot pass here yet fail the symbol check at print time, or the reverse.
    ///
    /// # Errors
    /// As [`Self::preflight_label`].
    pub async fn preflight_label_at(
        &self,
        doc: &LabelDocument,
        label: &LabelDocument,
        options: &PrintOptions,
        now: time::OffsetDateTime,
    ) -> Result<(), Error> {
        if !doc.validate().is_empty() || !label.validate().is_empty() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "invalid label structure",
            ));
        }
        labels::check_assets(&label.elements)?;

        let (resolved, head, driver) = self.inner.media_check(&self.id, doc, options).await?;

        let across = label.repeat.map(|r| r.across).unwrap_or(1);
        let target = labels::device_target(label, across, &resolved, head.0, driver.language());
        let layout = renderer()
            .layout_merge(std::slice::from_ref(label), &NoAssets, &target, now)
            .map_err(reyin_render::RenderError::into_model_error)?;
        if let Some(LayoutWarning::OutsideHead { element }) = layout
            .warnings
            .iter()
            .find(|w| matches!(w, LayoutWarning::OutsideHead { .. }))
        {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!("element {element} extends past the print head"),
            ));
        }
        // Text and shapes can run over a QR code, which the layout warnings above do
        // not see. Decode every symbol from the composed page, as printing does, so
        // the one label is refused here, before any chunk exists, and not when the
        // whole chunk job reaches the printer. Any error is a refusal (fail closed).
        renderer().verify_symbols(&layout)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{sync::Arc, time::Duration};

    use reyin_model::{ErrorCode, label::LabelDocument, options::PrintOptions};
    use reyin_sim::{Emulator, SimDevice, SimProvider};

    use super::{renderer, stock_dots_exceed_head};
    use crate::{Manager, labels};

    /// An asset source that panics, standing in for a decoder bug reached by one hostile
    /// image while the shared renderer holds its font and image locks.
    struct PanickingAssets;

    impl reyin_render::AssetSource for PanickingAssets {
        fn asset(&self, _hash: &str) -> Option<&[u8]> {
            panic!("decoder bug reached by a hostile image")
        }
    }

    fn label(elements: serde_json::Value) -> LabelDocument {
        let json = serde_json::json!({
            "schemaVersion": 1,
            "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
            "name": "Preflight",
            "media": {"size": {"width": 50_000, "length": 40_000}, "kind": "die-cut", "dpi": "use-printer"},
            "elements": elements,
            "meta": {"created": "2024-01-01T00:00:00Z", "modified": "2024-01-01T00:00:00Z", "tags": [], "template": false}
        });
        LabelDocument::from_json_slice(&serde_json::to_vec(&json).unwrap()).unwrap()
    }

    /// One label whose image panics in the shared preflight renderer must not poison it:
    /// the panicking layout is refused with `EInternal` and the next valid label still
    /// passes the full preflight.
    #[tokio::test(start_paused = true)]
    async fn a_panicking_image_does_not_poison_preflight() {
        let provider = SimProvider::new();
        provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1"));
        let dir = tempfile::tempdir().unwrap();
        let manager = Manager::builder()
            .data_dir(dir.path())
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(provider))
            .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
            .build()
            .await
            .unwrap();
        let info = manager
            .discover(Duration::from_millis(50))
            .await
            .unwrap()
            .remove(0);
        let printer = manager.printer(&info.id).await.unwrap();
        let options = PrintOptions::default();

        // Lay the hostile label out on the shared renderer, with an asset source that
        // panics (preflight itself refuses images before
        // layout, so the panic is injected here).
        let hostile = label(serde_json::json!([{
            "type": "image", "id": "img",
            "frame": {"x": 1000, "y": 1000, "w": 20_000, "h": 20_000},
            "source": "sha256:hostile", "fit": "contain"
        }]));
        let (resolved, head, driver) = printer
            .inner
            .media_check(&printer.id, &hostile, &options)
            .await
            .unwrap();
        let target = labels::device_target(&hostile, 1, &resolved, head.0, driver.language());
        let err = renderer()
            .layout_merge(
                std::slice::from_ref(&hostile),
                &PanickingAssets,
                &target,
                time::OffsetDateTime::now_utc(),
            )
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::EInternal, "{err}");

        let valid = label(serde_json::json!([{
            "type": "text", "id": "t",
            "frame": {"x": 1000, "y": 1000, "w": 30_000, "h": 8000},
            "text": "Hello", "sizePt": 12, "weight": 400
        }]));
        printer
            .preflight_label(&valid, &valid, &options)
            .await
            .unwrap();
    }

    #[test]
    fn stock_comparison_boundaries() {
        // Head-capped driver: printable is the cap.
        assert!(!stock_dots_exceed_head(832, 832, 832));
        assert!(stock_dots_exceed_head(833, 832, 832));
        // Media-table driver (Brother QL 62 mm: stock 732, printable 696, cap 720):
        // margins are not an overflow.
        assert!(!stock_dots_exceed_head(732, 696, 720));
        assert!(!stock_dots_exceed_head(697, 696, 720));
        // Stock exactly at, and one past, a cap that is also the printable width.
        assert!(!stock_dots_exceed_head(720, 720, 720));
        assert!(stock_dots_exceed_head(721, 720, 720));
    }
}
