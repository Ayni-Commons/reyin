//! Resolve once at submit; journal counter allocations and persist the exact output.
use crate::{error, journal::Journal};
use bytes::Bytes;
use reyin_model::{Error, document::Document, label::LabelDocument};
use std::io::Write as _;
use time::OffsetDateTime;
const MAX_LABELS: usize = 1000;
const MAX_INPUT: usize = 8 * 1024 * 1024;
const MAX_OUTPUT: usize = 64 * 1024 * 1024;

/// A serializer sink that rejects growth before allocation.
///
/// Pre-sized to limit at construction so writes never reallocate: peak
/// capacity is exactly limit, not the 2x transient of an amortized grower.
/// Tradeoff: the full limit is reserved eagerly (allocation failure aborts the
/// process), and Bytes::from(Vec) may retain that capacity after conversion.
struct Bounded {
    bytes: Vec<u8>,
    limit: usize,
}
impl Bounded {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit),
            limit,
        }
    }
}
impl Drop for Bounded {
    /// The buffer can hold resolved secret values (and records with them); wipe
    /// what is still owned. A buffer moved out with `take` is the caller's.
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.bytes[..]);
    }
}
impl std::io::Write for Bounded {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other("label byte limit"));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn append(out: &mut Bounded, value: &impl serde::Serialize) -> Result<(), Error> {
    serde_json::to_writer(out, value)
        .map_err(|_| error::too_large("label serialization exceeds byte limit"))
}

pub(crate) fn defaults(
    document: &Document,
    bytes: &Bytes,
) -> Result<reyin_model::options::PrintOptions, Error> {
    let owned;
    let doc = match document {
        Document::Label { doc, .. } => doc.as_ref(),
        _ => {
            if bytes.len() > MAX_INPUT {
                return Err(error::too_large("label input exceeds 8 MiB"));
            }
            owned = LabelDocument::from_json_slice(bytes)
                .map_err(|_| error::invalid("invalid label JSON"))?;
            &owned
        }
    };
    Ok(defaults_of(doc))
}

/// The print options a label document carries: its `print_defaults`, completed
/// with its own media size and fixed resolution. Shared by submit and preflight.
pub(crate) fn defaults_of(doc: &LabelDocument) -> reyin_model::options::PrintOptions {
    let mut options = doc.print_defaults.clone();
    if options.media_size.is_none() {
        options.media_size = Some(doc.media.size);
    }
    if options.resolution.is_none()
        && let reyin_model::media::DpiChoice::Fixed(dpi) = doc.media.dpi
    {
        options.resolution = Some(dpi);
    }
    options
}

/// The render target for one page of a label job: the same construction the
/// producer uses, so a preflight lays a label out the way printing does.
pub(crate) fn device_target(
    doc: &LabelDocument,
    across: u8,
    options: &reyin_model::options::ResolvedOptions,
    printable_width: u32,
    language: reyin_model::document::Language,
) -> reyin_render::DeviceTarget {
    use reyin_model::{
        ids::ProfileId,
        media::{DpiChoice, MediaProfile},
        units::Dots,
    };
    let media = MediaProfile {
        schema_version: 1,
        id: ProfileId("job-label".into()),
        name: "Job label".into(),
        kind: doc.media.kind,
        size: options.media_size,
        gap_or_mark: None,
        labels_across: across,
        column_gap: doc.repeat.map(|r| r.column_gap).unwrap_or_default(),
        corner_radius: Default::default(),
        margins: doc.margins,
        dpi: DpiChoice::UsePrinter,
        options: Default::default(),
        pinned_printer: None,
        vendor_code: None,
    };
    reyin_render::DeviceTarget {
        dpi: options.resolution,
        head_width: Dots(printable_width),
        feed_rotation: options.orientation,
        media,
        language,
        options: options.clone(),
    }
}

pub(crate) fn check_assets(elements: &[reyin_model::label::Element]) -> Result<(), Error> {
    use reyin_model::label::Element;
    for el in elements {
        if el.common().hidden || el.common().print_if.as_deref() == Some("false") {
            continue;
        }
        match el {
            Element::Image(_)
            | Element::Qr(reyin_model::label::QrElement { logo: Some(_), .. }) => {
                return Err(error::unsupported_format(
                    "asset-backed engine labels require an asset input contract; use Renderer with AssetSource",
                ));
            }
            Element::Group(g) => check_assets(&g.children)?,
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(feature = "templates"))]
fn check_static(doc: &LabelDocument) -> Result<(), Error> {
    fn counters(elements: &[reyin_model::label::Element]) -> bool {
        elements.iter().any(|el| {
            if el
                .common()
                .print_if
                .as_deref()
                .is_some_and(|s| s != "true" && s != "false")
            {
                return true;
            }
            match el {
                reyin_model::label::Element::Counter(_) => true,
                reyin_model::label::Element::Group(g) => counters(&g.children),
                _ => false,
            }
        })
    }
    let mut serialized = Bounded::new(MAX_INPUT);
    append(&mut serialized, doc)?;
    if !doc.variables.is_empty()
        || counters(&doc.elements)
        || serialized.bytes.windows(2).any(|w| w == b"{{")
    {
        return Err(error::unsupported_format(
            "unresolved labels require templates",
        ));
    }
    check_assets(&doc.elements)
}

/// Refuse raw printer-command elements anywhere in a label whose values come from an
/// untrusted source (hidden and conditional elements included). Raw data reaches the
/// printer as bytes, so no untrusted job may carry it (MD-16, CUR-01).
fn refuse_raw_elements(elements: &[reyin_model::label::Element]) -> Result<(), Error> {
    use reyin_model::label::Element;
    for el in elements {
        match el {
            Element::RawPassthrough(_) => {
                return Err(Error::new(
                    reyin_model::ErrorCode::EUnsupportedOption,
                    "raw printer-command elements cannot be printed when values come from an untrusted source",
                ));
            }
            Element::Group(g) => refuse_raw_elements(&g.children)?,
            _ => {}
        }
    }
    Ok(())
}

/// What a label's raw printer-command elements are checked against before the job exists
/// (spec DRV-10): the printer's language and its driver's allow-list.
#[derive(Clone)]
pub(crate) struct RawPolicy {
    pub(crate) language: reyin_model::document::Language,
    pub(crate) filter: Option<reyin_model::driver::RawFilter>,
}

impl RawPolicy {
    /// The policy of one driver for one printer profile.
    pub(crate) fn of(
        driver: &dyn reyin_model::driver::Driver,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Self {
        Self {
            language: driver.language(),
            filter: driver.raw_filter(profile),
        }
    }
}

/// Run the driver's allow-list over every raw element in the printer's language (hidden
/// and conditional elements included), numbering raw elements in document order from 1.
/// A refusal names the element number, the kind and the byte offset, never a byte. Another
/// language's raw element never reaches this printer (layout fails it), so it is not
/// this check's to judge.
fn check_raw_elements(
    elements: &[reyin_model::label::Element],
    policy: &RawPolicy,
    index: &mut u32,
) -> Result<(), Error> {
    use reyin_model::label::Element;
    for el in elements {
        match el {
            Element::RawPassthrough(raw) => {
                *index += 1;
                if raw.language != policy.language {
                    continue;
                }
                let Some(filter) = policy.filter else {
                    return Err(Error::new(
                        reyin_model::ErrorCode::EUnsupportedOption,
                        format!(
                            "raw payload refused: raw printer commands are not supported by this printer (raw element {index})"
                        ),
                    ));
                };
                filter(reyin_model::driver::RawScope::Element, raw.data.as_bytes())
                    .map_err(|refusal| refusal.into_error(Some(*index)))?;
            }
            Element::Group(g) => check_raw_elements(&g.children, policy, index)?,
            _ => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare(
    document: &Document,
    bytes: &Bytes,
    copies: u32,
    now: OffsetDateTime,
    timezone: &'static reyin_templates::Tz,
    untrusted_values: bool,
    raw: &RawPolicy,
    journal: &Journal,
) -> Result<(Bytes, bool), Error> {
    let (doc, records) = match document {
        Document::Label { doc, data } => {
            if !doc.validate().is_empty() {
                return Err(error::invalid("invalid label structure"));
            }
            data.len()
                .max(1)
                .checked_mul(copies as usize)
                .filter(|&n| n <= MAX_LABELS)
                .ok_or_else(|| error::too_large("label expansion exceeds 1000 records"))?;
            let mut nodes = 0usize;
            let mut stack = Vec::new();
            for record in data {
                if record.len() > 65536 {
                    return Err(error::too_large("label record too large"));
                }
                stack.extend(record.values().map(|v| (v, 1usize)));
                while let Some((value, depth)) = stack.pop() {
                    nodes += 1;
                    if depth > reyin_model::label::MAX_JSON_DEPTH || nodes > 65536 {
                        return Err(error::too_large("label records exceed structural limits"));
                    }
                    match value {
                        serde_json::Value::Array(values) => {
                            if values.len() > 65536 {
                                return Err(error::too_large("label record array too large"));
                            }
                            stack.extend(values.iter().map(|v| (v, depth + 1)));
                        }
                        serde_json::Value::Object(values) => {
                            if values.len() > 65536 {
                                return Err(error::too_large("label record object too large"));
                            }
                            stack.extend(values.values().map(|v| (v, depth + 1)));
                        }
                        _ => {}
                    }
                }
            }
            let mut checked = Bounded::new(MAX_INPUT);
            append(&mut checked, &(doc, data))?;
            ((**doc).clone(), data.clone())
        }
        _ => {
            if bytes.len() > MAX_INPUT {
                return Err(error::too_large("label input exceeds 8 MiB"));
            }
            (
                LabelDocument::from_json_slice(bytes)
                    .map_err(|_| error::invalid("invalid label JSON"))?,
                Vec::new(),
            )
        }
    };
    if untrusted_values {
        // Before any counter, spool file or journal row exists for the job.
        refuse_raw_elements(&doc.elements)?;
    }
    // Trusted raw elements are checked against the driver's allow-list here too, so a
    // refused element fails before the counters, spool and journal are touched. The
    // policy is required: a check that a caller can skip by passing nothing is not a
    // check (a policy without a filter refuses every raw element of the printer's language).
    check_raw_elements(&doc.elements, raw, &mut 0)?;
    let records = if records.is_empty() {
        vec![serde_json::Map::new()]
    } else {
        records
    };
    records
        .len()
        .checked_mul(copies as usize)
        .filter(|&n| n > 0 && n <= MAX_LABELS)
        .ok_or_else(|| error::too_large("label expansion must be 1..=1000 records"))?;
    #[cfg(feature = "templates")]
    {
        use rusqlite::OptionalExtension as _;
        journal.call(move |conn| {
            let tx = conn.unchecked_transaction().map_err(error::from_sqlite)?;
            let namespace = doc.id.to_string();
            let stored: Option<String> = tx.query_row("SELECT next_json FROM label_counters WHERE template_id=?1", [&namespace], |r| r.get(0))
                .optional().map_err(error::from_sqlite)?;
            let mut counters: std::collections::BTreeMap<String, i64> = stored.as_deref().map(serde_json::from_str)
                .transpose().map_err(|_| error::journal("invalid counter state"))?.unwrap_or_default();
            let mut ctx = reyin_templates::RenderContext {
                now,
                // The shared zone the editor's DateClock and the batch preview use, so a
                // preview and the printed label agree on "today".
                timezone,
                locale: "en".parse().expect("`en` is a valid locale"),
                counters: Default::default(),
                untrusted_values,
            };
            let engine = reyin_templates::Engine::new();
            let mut output = Bounded::new(MAX_OUTPUT);
            output.write_all(b"[").map_err(|_| error::too_large("resolved labels exceed 64 MiB"))?;
            let mut first = true;
            let mut secrets = false;
            for record in &records { for _ in 0..copies {
                ctx.counters = reyin_templates::CounterSource::Local(counters.clone());
                let outcome = engine.resolve(&doc, std::slice::from_ref(record), &mut ctx)
                    .map_err(|e| match e {
                        // These two name only the template's own element id, never a
                        // value, and tell the author what to fix.
                        e @ (reyin_templates::TemplateError::RawElementVariables { .. }
                            | reyin_templates::TemplateError::RawElementUntrusted { .. }) => Error::from(e),
                        _ => error::invalid("label template resolution failed"),
                    })?;
                counters.extend(outcome.counters_next);
                secrets |= outcome.contains_secrets;
                for resolved in outcome.labels {
                    check_assets(&resolved.document.elements)?;
                    if !first { output.write_all(b",").map_err(|_| error::too_large("resolved labels exceed 64 MiB"))?; } first = false;
                    append(&mut output, &resolved.document)?;
                }
            }}
            output.write_all(b"]").map_err(|_| error::too_large("resolved labels exceed 64 MiB"))?;
            if !counters.is_empty() {
                let mut counter_bytes = Bounded::new(MAX_INPUT);
                append(&mut counter_bytes, &counters)?;
                let json = String::from_utf8(std::mem::take(&mut counter_bytes.bytes)).map_err(|_| error::internal("serialize counters"))?;
                tx.execute("INSERT INTO label_counters(template_id,next_json) VALUES(?1,?2) ON CONFLICT(template_id) DO UPDATE SET next_json=excluded.next_json",
                    rusqlite::params![namespace, json]).map_err(error::from_sqlite)?;
            }
            tx.commit().map_err(error::from_sqlite)?;
            Ok((std::mem::take(&mut output.bytes).into(), secrets))
        }).await
    }
    #[cfg(not(feature = "templates"))]
    {
        let _ = (journal, now, untrusted_values);
        check_static(&doc)?;
        let mut output = Bounded::new(MAX_OUTPUT);
        output
            .write_all(b"[")
            .map_err(|_| error::too_large("resolved labels exceed 64 MiB"))?;
        for i in 0..records.len() * copies as usize {
            if i > 0 {
                output
                    .write_all(b",")
                    .map_err(|_| error::too_large("resolved labels exceed 64 MiB"))?;
            }
            append(&mut output, &doc)?;
        }
        output
            .write_all(b"]")
            .map_err(|_| error::too_large("resolved labels exceed 64 MiB"))?;
        Ok((std::mem::take(&mut output.bytes).into(), false))
    }
}

pub(crate) fn produce(
    plan: &crate::pipeline::ProducerPlan,
    tx: &tokio::sync::mpsc::Sender<crate::pipeline::SourceEvent>,
) -> Result<(), Error> {
    use crate::pipeline::SourceEvent;
    let printable_width = plan.raster_width()?;
    let docs: Vec<LabelDocument> = serde_json::from_slice(&plan.data)
        .map_err(|_| error::invalid("invalid resolved-label spool"))?;
    if docs.is_empty() || docs.len() > MAX_LABELS {
        return Err(error::invalid("invalid resolved-label count"));
    }
    let across = usize::from(docs[0].repeat.map(|r| r.across).unwrap_or(1));
    if across == 0 {
        return Err(error::invalid("repeat.across must be positive"));
    }
    let pages = docs.len().div_ceil(across);
    let emit = |event| {
        tx.blocking_send(event)
            .map_err(|_| error::internal("label producer canceled"))
    };
    emit(SourceEvent::Begin {
        pages: Some(pages as u32),
    })?;
    let renderer = reyin_render::Renderer::new(reyin_render::FontSet::bundled());
    for (index, chunk) in docs.chunks(across).enumerate() {
        if index < plan.start_label as usize {
            continue;
        }
        if tx.is_closed() {
            break;
        }
        let doc = &chunk[0];
        let target = device_target(
            doc,
            across as u8,
            &plan.options,
            printable_width,
            plan.language.clone(),
        );
        let mut layout = renderer
            .layout_merge(chunk, &reyin_render::NoAssets, &target, plan.render_time)
            .map_err(|_| error::invalid("resolved label cannot be rendered"))?;
        layout.page.index = index as u32;
        layout.page.last = index + 1 == pages;
        emit(SourceEvent::Page {
            setup: layout.page.clone(),
        })?;
        for raw in &layout.raw {
            emit(SourceEvent::ElementRaw {
                data: Bytes::copy_from_slice(raw.data.as_bytes()),
            })?;
        }
        renderer.rasterize(&layout, 128, &mut |band| {
            emit(SourceEvent::Band {
                y: band.y,
                rows: band.rows,
                width: band.width,
                data: band.data.to_vec().into_boxed_slice(),
            })
        })?;
        emit(SourceEvent::PageEnd)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A policy for documents with no raw element: a filter-less policy refuses every raw
    /// element of its language, so it can not hide a skipped check.
    fn no_filter_policy() -> RawPolicy {
        RawPolicy {
            language: reyin_model::document::Language::Zpl,
            filter: None,
        }
    }

    #[test]
    fn bounded_writer_is_presized_and_never_overgrows() {
        let mut b = Bounded::new(64);
        // Pre-sizing proof: capacity is exactly the limit from construction,
        // so writes below the limit never reallocate (no 2x transient).
        assert_eq!(b.bytes.capacity(), b.limit);
        let chunk = [0u8; 8];
        for _ in 0..8 {
            b.write_all(&chunk).unwrap();
        }
        assert_eq!(b.bytes.len(), 64);
        assert!(b.bytes.capacity() <= b.limit);
        assert!(b.write_all(&[0u8; 1]).is_err());
    }

    #[cfg(not(feature = "templates"))]
    #[tokio::test]
    async fn render_only_rejects_counter_without_variable_declarations() {
        let mut doc = LabelDocument::from_json_slice(include_bytes!(
            "../../reyin-templates/templates/asset-tag.rytemplate"
        ))
        .unwrap();
        doc.variables.clear();
        doc.elements
            .retain(|e| matches!(e, reyin_model::label::Element::Counter(_)));
        let dir = tempfile::tempdir().unwrap();
        let (journal, _) = Journal::open(dir.path()).unwrap();
        let document = Document::Label {
            doc: Box::new(doc),
            data: Vec::new(),
        };
        let err = prepare(
            &document,
            &Bytes::new(),
            2,
            OffsetDateTime::UNIX_EPOCH,
            reyin_templates::local_timezone(),
            false,
            &no_filter_policy(),
            &journal,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, reyin_model::ErrorCode::EUnsupportedFormat);
    }

    #[cfg(feature = "templates")]
    #[tokio::test]
    async fn missing_assets_fail_before_counter_allocation_commits() {
        use reyin_model::label::{Element, ImageElement, ImageFit};
        let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
        let mut common = doc.elements[0].common().clone();
        common.id = "missing-image".into();
        doc.elements.push(Element::Image(ImageElement {
            common,
            source: "sha256:missing".into(),
            fit: ImageFit::Contain,
            dither: None,
            threshold: None,
        }));
        let document = Document::Label {
            doc: Box::new(doc),
            data: vec![reyin_templates::builtin::sample("builtin:asset-tag").unwrap()],
        };
        let dir = tempfile::tempdir().unwrap();
        let (journal, _) = Journal::open(dir.path()).unwrap();
        let err = prepare(
            &document,
            &Bytes::new(),
            1,
            OffsetDateTime::UNIX_EPOCH,
            reyin_templates::local_timezone(),
            false,
            &no_filter_policy(),
            &journal,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, reyin_model::ErrorCode::EUnsupportedFormat);
        let count: i64 = journal
            .call(|c| {
                c.query_row("SELECT COUNT(*) FROM label_counters", [], |r| r.get(0))
                    .map_err(error::from_sqlite)
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[cfg(not(feature = "templates"))]
    #[test]
    fn render_only_rejects_group_conditions_without_template_markers() {
        let mut doc = LabelDocument::from_json_slice(include_bytes!(
            "../../reyin-templates/templates/samples/hello.json"
        ))
        .unwrap();
        doc.variables.clear();
        let mut common = doc.elements[0].common().clone();
        common.id = "conditional-group".into();
        common.print_if = Some("enabled".into());
        doc.elements = vec![reyin_model::label::Element::Group(
            reyin_model::label::GroupElement {
                common,
                children: Vec::new(),
            },
        )];
        assert_eq!(
            check_static(&doc).unwrap_err().code,
            reyin_model::ErrorCode::EUnsupportedFormat
        );
    }

    #[cfg(feature = "templates")]
    #[tokio::test]
    async fn the_printed_date_matches_the_editor_near_midnight() {
        use reyin_model::label::Element;
        use reyin_templates::RenderContext;
        use time::macros::datetime;
        // 01:30 UTC is still the previous day in the Americas; the printed date must be the
        // local one the editor previews, not UTC's. Both sides get the zone explicitly, so
        // the test fails on a UTC host too.
        let now = datetime!(2026-03-04 01:30:00 UTC);
        let sao_paulo = RenderContext::timezone("America/Sao_Paulo").expect("zone");
        let utc = reyin_templates::utc_timezone();
        let doc: LabelDocument = serde_json::from_value(serde_json::json!({
            "schemaVersion": 1,
            "id": "01J8PK2R0V0A1B2C3D4E5FGH6J",
            "name": "dated",
            "media": {"size": {"width": 40000, "length": 40000}, "kind": "die-cut", "dpi": "use-printer"},
            "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"},
            "elements": [{
                "type": "date", "id": "stamp", "format": "yyyy-MM-dd",
                "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 6000}
            }]
        }))
        .unwrap();
        let editor = reyin_editor_core::Editor::new(doc.clone())
            .with_date_clock(reyin_editor_core::DateClock::fixed(now, sao_paulo));
        let from_editor = editor
            .resolve(&serde_json::Map::new())
            .unwrap()
            .text_of("stamp")
            .unwrap()
            .to_owned();

        let dir = tempfile::tempdir().unwrap();
        let (journal, _) = Journal::open(dir.path()).unwrap();
        let utc_doc = doc.clone();
        let document = Document::Label {
            doc: Box::new(doc),
            data: Vec::new(),
        };
        let (bytes, _) = prepare(
            &document,
            &Bytes::new(),
            1,
            now,
            sao_paulo,
            false,
            &no_filter_policy(),
            &journal,
        )
        .await
        .unwrap();
        let printed: Vec<LabelDocument> = serde_json::from_slice(&bytes).unwrap();
        let from_print = printed[0]
            .elements
            .iter()
            .find_map(|e| match e {
                Element::Text(t) if t.common.id == "stamp" => Some(t.text.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(from_print, from_editor, "preview and print agree");
        assert_eq!(from_print, "2026-03-03", "the local date, not UTC's");
        // The same instant in UTC is 4 March: the test is not host-zone dependent.
        let from_utc = reyin_editor_core::Editor::new(utc_doc)
            .with_date_clock(reyin_editor_core::DateClock::fixed(now, utc))
            .resolve(&serde_json::Map::new())
            .unwrap()
            .text_of("stamp")
            .unwrap()
            .to_owned();
        assert_eq!(from_utc, "2026-03-04");
    }

    #[tokio::test]
    async fn expansion_and_record_depth_are_bounded_at_submit() {
        let doc = LabelDocument::from_json_slice(include_bytes!(
            "../../reyin-templates/templates/samples/hello.json"
        ))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (journal, _) = Journal::open(dir.path()).unwrap();
        let mut document = Document::Label {
            doc: Box::new(doc),
            data: Vec::new(),
        };
        let err = prepare(
            &document,
            &Bytes::new(),
            1001,
            OffsetDateTime::UNIX_EPOCH,
            reyin_templates::local_timezone(),
            false,
            &no_filter_policy(),
            &journal,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, reyin_model::ErrorCode::EDocumentTooLarge);
        let mut value = serde_json::Value::Null;
        for _ in 0..50 {
            value = serde_json::json!([value]);
        }
        if let Document::Label { data, .. } = &mut document {
            data.push(serde_json::Map::from_iter([("name".into(), value)]));
        }
        let err = prepare(
            &document,
            &Bytes::new(),
            1,
            OffsetDateTime::UNIX_EPOCH,
            reyin_templates::local_timezone(),
            false,
            &no_filter_policy(),
            &journal,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, reyin_model::ErrorCode::EDocumentTooLarge);
    }
}
