//! Bounded incomplete-upload state for Create-Job/Send-Document/Close-Job.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// client-error-not-found.
pub const STATUS_NOT_FOUND: u16 = 0x0406;
/// client-error-request-entity-too-large.
pub const STATUS_TOO_LARGE: u16 = 0x0409;
/// client-error-bad-request.
pub const STATUS_BAD_REQUEST: u16 = 0x0400;
/// server-error-busy.
pub const STATUS_BUSY: u16 = 0x0507;
/// server-error-multiple-document-jobs-not-supported.
pub const STATUS_MULTIPLE_DOCUMENTS: u16 = 0x0509;

/// Upload admission bounds.
#[derive(Clone, Copy, Debug)]
pub struct UploadLimits {
    /// Maximum bytes per upload (64MiB default).
    pub max_upload_bytes: usize,
    /// Maximum concurrently open uploads.
    pub max_uploads: usize,
    /// Idle uploads are purged after this long.
    pub max_idle: Duration,
}
impl Default for UploadLimits {
    fn default() -> Self {
        Self {
            max_upload_bytes: 64 * 1024 * 1024,
            max_uploads: 32,
            max_idle: Duration::from_secs(120),
        }
    }
}

/// Upload rejection, mapped to an IPP status by the operation layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadError {
    /// No such visible upload.
    NotFound,
    /// Too many concurrently open uploads.
    Busy,
    /// The upload exceeds its byte quota.
    TooLarge,
    /// The upload is not in a state that accepts the operation.
    BadState,
    /// A second document was sent for a single-document job.
    MultipleDocuments,
}
impl UploadError {
    /// The IPP status code for this rejection.
    pub fn status(self) -> u16 {
        match self {
            Self::NotFound => STATUS_NOT_FOUND,
            Self::Busy => STATUS_BUSY,
            Self::TooLarge => STATUS_TOO_LARGE,
            Self::BadState => STATUS_BAD_REQUEST,
            Self::MultipleDocuments => STATUS_MULTIPLE_DOCUMENTS,
        }
    }
}

/// The job-template values a Create-Job carries through Send-Document/Close.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TemplateValues {
    /// Requested copies.
    pub copies: Option<u32>,
    /// Requested orientation (IPP 3..=6).
    pub orientation: Option<u32>,
    /// Requested media stock.
    pub media: Option<crate::jobs::MediaStock>,
    /// Requested print quality (3 draft, 4 normal, 5 high).
    pub quality: Option<u32>,
    /// Requested print scaling.
    pub scaling: Option<crate::jobs::PrintScaling>,
}

struct Upload {
    format: Option<String>,
    name: String,
    owner: Option<String>,
    template: TemplateValues,
    bytes: Vec<u8>,
    documents: u32,
    last_activity: Instant,
}

/// A completed upload ready to be submitted atomically.
#[derive(Debug, PartialEq, Eq)]
pub struct CompletedJob {
    /// Assigned IPP job id (the id reserved at Create-Job).
    pub job_id: u32,
    /// Document format (from the Send-Document that carried the data).
    pub format: String,
    /// Job name (from the create request).
    pub name: String,
    /// Authenticated owner, when the job was created with credentials.
    pub owner: Option<String>,
    /// The Create-Job template values.
    pub template: TemplateValues,
    /// Full document bytes.
    pub bytes: Vec<u8>,
}

/// The bounded incomplete-upload table (IPP-layer buffered shim).
///
/// Ids are assigned by the server's single IPP job-id space, so a Create-Job id
/// and a submitted job id can never collide. An upload is never durable across
/// a restart, and the id space is in-memory only until the core journal owns
/// IPP id persistence.
pub struct UploadTable {
    uploads: BTreeMap<u32, Upload>,
    limits: UploadLimits,
}

impl UploadTable {
    /// Create an empty table with the given bounds.
    pub fn new(limits: UploadLimits) -> Self {
        Self {
            uploads: BTreeMap::new(),
            limits,
        }
    }

    /// Number of open uploads.
    pub fn len(&self) -> usize {
        self.uploads.len()
    }

    /// Whether no upload is open.
    pub fn is_empty(&self) -> bool {
        self.uploads.is_empty()
    }

    /// Open a new upload under a server-assigned IPP job id.
    pub fn create(
        &mut self,
        id: u32,
        format: Option<String>,
        name: String,
        owner: Option<String>,
        template: TemplateValues,
    ) -> Result<(), UploadError> {
        if self.uploads.len() >= self.limits.max_uploads || self.uploads.contains_key(&id) {
            return Err(UploadError::Busy);
        }
        self.uploads.insert(
            id,
            Upload {
                format,
                name,
                owner,
                template,
                bytes: Vec::new(),
                documents: 0,
                last_activity: Instant::now(),
            },
        );
        Ok(())
    }

    fn visible(upload: &Upload, caller: Option<&str>) -> bool {
        match (&upload.owner, caller) {
            (None, _) => true,
            (Some(owner), Some(caller)) => owner == caller,
            (Some(_), None) => false,
        }
    }

    /// Set (or confirm) the document format for the upload.
    pub fn set_format(
        &mut self,
        id: u32,
        format: &str,
        caller: Option<&str>,
    ) -> Result<(), UploadError> {
        let upload = self.uploads.get_mut(&id).ok_or(UploadError::NotFound)?;
        if !Self::visible(upload, caller) {
            return Err(UploadError::NotFound);
        }
        match &upload.format {
            Some(existing) if !existing.eq_ignore_ascii_case(format) => Err(UploadError::BadState),
            Some(_) => Ok(()),
            None => {
                upload.format = Some(format.to_string());
                Ok(())
            }
        }
    }

    /// Append one document's bytes, enforcing the byte quota and the
    /// single-document rule (a second data document is rejected).
    pub fn append(
        &mut self,
        id: u32,
        chunk: &[u8],
        caller: Option<&str>,
    ) -> Result<(), UploadError> {
        let upload = self.uploads.get_mut(&id).ok_or(UploadError::NotFound)?;
        if !Self::visible(upload, caller) {
            return Err(UploadError::NotFound);
        }
        if upload.documents >= 1 {
            return Err(UploadError::MultipleDocuments);
        }
        let total = upload
            .bytes
            .len()
            .checked_add(chunk.len())
            .filter(|total| *total <= self.limits.max_upload_bytes)
            .ok_or(UploadError::TooLarge)?;
        upload.bytes.extend_from_slice(chunk);
        debug_assert_eq!(upload.bytes.len(), total);
        upload.documents = 1;
        upload.last_activity = Instant::now();
        Ok(())
    }

    /// Close the upload and return the complete document for submission.
    pub fn close(&mut self, id: u32, caller: Option<&str>) -> Result<CompletedJob, UploadError> {
        let upload = self.uploads.remove(&id).ok_or(UploadError::NotFound)?;
        if !Self::visible(&upload, caller) {
            self.uploads.insert(id, upload);
            return Err(UploadError::NotFound);
        }
        Ok(CompletedJob {
            job_id: id,
            format: upload.format.unwrap_or_default(),
            name: upload.name,
            owner: upload.owner,
            template: upload.template,
            bytes: upload.bytes,
        })
    }

    /// Discard an upload.
    pub fn abort(&mut self, id: u32, caller: Option<&str>) -> Result<(), UploadError> {
        let Some(upload) = self.uploads.get(&id) else {
            return Err(UploadError::NotFound);
        };
        if !Self::visible(upload, caller) {
            return Err(UploadError::NotFound);
        }
        self.uploads.remove(&id);
        Ok(())
    }

    /// Drop uploads idle for longer than the limit; returns how many were purged.
    pub fn purge_idle(&mut self, now: Instant) -> usize {
        let before = self.uploads.len();
        self.uploads
            .retain(|_, upload| now.duration_since(upload.last_activity) <= self.limits.max_idle);
        before - self.uploads.len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn table() -> UploadTable {
        UploadTable::new(UploadLimits {
            max_upload_bytes: 8,
            max_uploads: 2,
            max_idle: Duration::from_secs(60),
        })
    }

    fn create(table: &mut UploadTable, id: u32, owner: Option<&str>) {
        table
            .create(
                id,
                None,
                format!("job {id}"),
                owner.map(str::to_string),
                TemplateValues::default(),
            )
            .unwrap();
    }

    #[test]
    fn create_append_close_returns_the_document() {
        let mut table = table();
        create(&mut table, 10, None);
        table
            .set_format(10, "application/octet-stream", None)
            .unwrap();
        table.append(10, b"abcdef", None).unwrap();
        let job = table.close(10, None).unwrap();
        assert_eq!(job.job_id, 10);
        assert_eq!(job.bytes, b"abcdef");
        assert_eq!(job.name, "job 10");
        assert_eq!(job.format, "application/octet-stream");
        assert!(table.is_empty());
        assert_eq!(table.close(10, None), Err(UploadError::NotFound));
    }

    #[test]
    fn byte_quota_count_and_single_document_are_enforced() {
        let mut table = table();
        create(&mut table, 1, None);
        assert_eq!(
            table.append(1, b"123456789", None),
            Err(UploadError::TooLarge)
        );
        assert_eq!(table.append(1, b"12345678", None), Ok(()));
        assert_eq!(
            table.append(1, b"9", None),
            Err(UploadError::MultipleDocuments)
        );

        create(&mut table, 2, None);
        assert_eq!(
            table.create(3, None, "n".into(), None, TemplateValues::default()),
            Err(UploadError::Busy)
        );
        assert_eq!(
            table.create(1, None, "n".into(), None, TemplateValues::default()),
            Err(UploadError::Busy)
        );
        table.abort(2, None).unwrap();
        table.abort(1, None).unwrap();
        assert!(table.is_empty());
    }

    #[test]
    fn owner_scoping_hides_other_users_uploads() {
        let mut table = table();
        create(&mut table, 4, Some("alice"));
        assert_eq!(
            table.append(4, b"x", Some("bob")),
            Err(UploadError::NotFound)
        );
        assert_eq!(table.abort(4, Some("bob")), Err(UploadError::NotFound));
        assert_eq!(table.close(4, Some("bob")), Err(UploadError::NotFound));
        assert_eq!(table.append(4, b"x", Some("alice")), Ok(()));
        assert_eq!(table.close(4, Some("alice")).unwrap().job_id, 4);
    }

    #[test]
    fn format_is_set_once_and_must_match() {
        let mut table = table();
        create(&mut table, 5, None);
        table.set_format(5, "image/png", None).unwrap();
        table.set_format(5, "image/png", None).unwrap();
        assert_eq!(
            table.set_format(5, "image/jpeg", None),
            Err(UploadError::BadState)
        );
    }

    #[test]
    fn missing_uploads_and_idle_purge() {
        let mut table = table();
        assert_eq!(table.append(99, b"x", None), Err(UploadError::NotFound));
        assert_eq!(table.close(99, None), Err(UploadError::NotFound));

        create(&mut table, 7, None);
        let later = Instant::now() + Duration::from_secs(120);
        assert_eq!(table.purge_idle(later), 1);
        assert_eq!(table.close(7, None), Err(UploadError::NotFound));
    }
}
