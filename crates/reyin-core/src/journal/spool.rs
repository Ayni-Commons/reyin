//! The spool directory: `<data_dir>/spool/<job_id>/document.bin`.
//!
//! Writes go to a temporary file, are fsynced, renamed into place and the
//! namespace is committed with Unix parent-directory sync or Windows write-through
//! replacement, so a crash never leaves a torn document at the
//! original path. Documents larger than [`MAX_SPOOL_BYTES`] are rejected
//! rather than filling the disk.
//!
//! Batches have their own directories, `<data_dir>/spool/batch-<id>/`, holding
//! the template snapshot and the records file. They hold personal data, so on
//! Unix the directory is `0700` and its files `0600`.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use reyin_model::Error;
use reyin_model::ids::JobId;

/// Hard cap on one spooled document (256 MiB).
pub(crate) const MAX_SPOOL_BYTES: u64 = 256 * 1024 * 1024;

/// Prefix of a batch's spool directory name.
const BATCH_DIR_PREFIX: &str = "batch-";

/// Spool storage for job documents.
#[derive(Clone, Debug)]
pub(crate) struct Spool {
    root: PathBuf,
}

impl Spool {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("spool"),
        }
    }

    fn job_dir(&self, job: JobId) -> PathBuf {
        self.root.join(job.0.to_string())
    }

    fn document_path(&self, job: JobId) -> PathBuf {
        self.job_dir(job).join("document.bin")
    }

    /// Write `data` durably; returns the spool path recorded in the job row.
    pub(crate) async fn write_document(&self, job: JobId, data: &[u8]) -> Result<PathBuf, Error> {
        if data.len() as u64 > MAX_SPOOL_BYTES {
            return Err(crate::error::too_large(format!(
                "document is {} bytes, spool limit is {MAX_SPOOL_BYTES}",
                data.len()
            )));
        }
        let dir = self.job_dir(job);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| crate::error::from_io("create spool dir", e))?;
        #[cfg(unix)]
        {
            // File replacement syncs `dir`, but newly created ancestors also
            // need their parent entries synced before a job can be committed.
            let root = self.root.clone();
            let job_dir = dir.clone();
            tokio::task::spawn_blocking(move || {
                for path in [&job_dir, &root] {
                    if let Some(parent) = path.parent() {
                        std::fs::File::open(parent)?.sync_all()?;
                    }
                }
                Ok::<_, std::io::Error>(())
            })
            .await
            .map_err(|_| crate::error::internal("spool directory sync worker failed"))?
            .map_err(|e| crate::error::from_io("sync spool ancestors", e))?;
        }
        let tmp = dir.join("document.tmp");
        write_fsync(&tmp, data).await?;
        #[cfg(all(test, feature = "formats"))]
        crate::crash_tests::checkpoint("spool-before-publish");
        let path = self.document_path(job);
        let committed_path = path.clone();
        tokio::task::spawn_blocking(move || atomicwrites::replace_atomic(&tmp, &committed_path))
            .await
            .map_err(|_| crate::error::internal("spool publication worker failed"))?
            .map_err(|e| crate::error::from_io("commit spool file", e))?;
        #[cfg(all(test, feature = "formats"))]
        crate::crash_tests::checkpoint("spool-published");
        Ok(path)
    }

    /// Read the spooled document back (resume after a restart).
    pub(crate) async fn read_document(&self, job: JobId) -> Result<Bytes, Error> {
        let path = self.document_path(job);
        let data = tokio::fs::read(&path)
            .await
            .map_err(|e| crate::error::from_io("read spool document", e))?;
        Ok(Bytes::from(data))
    }

    /// Whether this job has a spooled document.
    #[cfg(test)]
    pub(crate) async fn has_document(&self, job: JobId) -> bool {
        tokio::fs::metadata(self.document_path(job)).await.is_ok()
    }

    // ---- batch directories ------------------------------------------------

    /// `<spool>/batch-<id>`; `id` is a canonical ULID checked by the caller.
    pub(crate) fn batch_dir(&self, id: &str) -> PathBuf {
        self.root.join(format!("{BATCH_DIR_PREFIX}{id}"))
    }

    /// Create the batch directory, failing if it already exists so a second
    /// create can never touch the files of an earlier batch.
    pub(crate) async fn create_batch_dir(&self, id: &str) -> Result<(), Error> {
        let dir = self.batch_dir(id);
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            // The spool root lists the batch ids, so a root created here is private too. A
            // recursive create gives every missing parent of the root (inside the data
            // directory) the same `0700` mode; an existing parent keeps its own.
            builder.recursive(true).create(&root)?;
            // A root that job spooling created earlier may be wider: tighten it.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
            }
            builder.recursive(false).create(&dir)?;
            // Persist the new directory entries: the batch row is committed
            // only after its files are durable (RR-03).
            #[cfg(unix)]
            for path in [&root, &dir] {
                std::fs::File::open(path)?.sync_all()?;
            }
            #[cfg(unix)]
            if let Some(parent) = root.parent() {
                std::fs::File::open(parent)?.sync_all()?;
            }
            Ok::<_, std::io::Error>(())
        })
        .await
        .map_err(|_| crate::error::internal("batch directory worker failed"))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                Error::new(
                    reyin_model::ErrorCode::EBatchState,
                    "the batch spool directory already exists",
                )
            } else {
                crate::error::from_io("create batch spool directory", e)
            }
        })
    }

    /// Write `<batch dir>/<name>`: temporary file, fsync, atomic rename.
    pub(crate) async fn write_batch_file(
        &self,
        id: &str,
        name: &'static str,
        data: bytes::Bytes,
    ) -> Result<(), Error> {
        let dir = self.batch_dir(id);
        tokio::task::spawn_blocking(move || {
            use std::io::Write as _;
            let tmp = dir.join(format!("{name}.tmp"));
            let mut options = std::fs::OpenOptions::new();
            // `create_new` (O_EXCL) never follows a link planted at the path;
            // the directory is new, so the file cannot exist.
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp)?;
            file.write_all(&data)?;
            file.sync_all()?;
            drop(file);
            // Kill barrier: the temporary file is durable, the final name is not yet there.
            crate::batch_log::crash_point("batch-file-synced");
            atomicwrites::replace_atomic(&tmp, &dir.join(name))
        })
        .await
        .map_err(|_| crate::error::internal("batch file worker failed"))?
        .map_err(|e| crate::error::from_io("write batch spool file", e))
    }

    /// Read `<batch dir>/<name>`, refusing a file larger than `max` bytes.
    ///
    /// Nothing is followed: the batch directory and the file must be real (a symbolic link
    /// planted in their place is refused, not read), and the opened file must be the one that
    /// was checked. `name` is one of this crate's file names, never caller text.
    pub(crate) async fn read_batch_file(
        &self,
        id: &str,
        name: &'static str,
        max: usize,
    ) -> Result<Vec<u8>, crate::batch_log::StoredFileFault> {
        use crate::batch_log::StoredFileFault as Fault;
        let dir = self.batch_dir(id);
        let path = dir.join(name);
        tokio::task::spawn_blocking(move || {
            use std::io::Read as _;
            // `InvalidData` marks what is proven wrong with the file; every other kind of
            // error (permissions, descriptors, a failing disk) may pass.
            let refuse =
                |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, why.to_owned());
            if !std::fs::symlink_metadata(&dir)?.is_dir() {
                return Err(refuse("batch spool directory is not a real directory"));
            }
            let before = std::fs::symlink_metadata(&path)?;
            if !before.is_file() {
                return Err(refuse("batch spool file is not a regular file"));
            }
            let file = std::fs::File::open(&path)?;
            let after = file.metadata()?;
            if !after.is_file() || !same_file(&before, &after) {
                return Err(refuse("batch spool file changed while it was opened"));
            }
            let mut data = Vec::new();
            file.take(max as u64 + 1).read_to_end(&mut data)?;
            if data.len() > max {
                return Err(refuse("batch spool file exceeds its limit"));
            }
            Ok(data)
        })
        .await
        .map_err(|_| Fault::Unavailable(crate::error::internal("batch file worker failed")))?
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData => {
                Fault::Integrity(format!("batch {name} is unreadable: {e}"))
            }
            _ => Fault::Unavailable(crate::error::retryable_journal(format!(
                "batch {name} could not be read: {e}"
            ))),
        })
    }

    /// Delete a batch directory (idempotent).
    pub(crate) async fn remove_batch_dir(&self, id: &str) {
        let _ = tokio::fs::remove_dir_all(self.batch_dir(id)).await;
    }

    /// Batch directories on disk as `(canonical id, last change)`. Entries
    /// that are not real directories named `batch-<ULID>` are ignored, so a
    /// symlink or a stray file is never followed or deleted.
    pub(crate) async fn list_batch_dirs(
        &self,
    ) -> Result<Vec<(String, std::time::SystemTime)>, Error> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let entries = match std::fs::read_dir(&root) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(e),
            };
            let mut found = Vec::new();
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                let Some(id) = name.strip_prefix(BATCH_DIR_PREFIX) else {
                    continue;
                };
                let canonical = id.parse::<ulid::Ulid>().is_ok_and(|u| u.to_string() == id);
                if !canonical {
                    continue;
                }
                let meta = std::fs::symlink_metadata(entry.path())?;
                if meta.is_dir() {
                    found.push((id.to_owned(), meta.modified()?));
                }
            }
            Ok(found)
        })
        .await
        .map_err(|_| crate::error::internal("batch directory worker failed"))?
        .map_err(|e| crate::error::from_io("list batch spool directories", e))
    }

    /// Delete the job's spool directory (idempotent).
    pub(crate) async fn remove(&self, job: JobId) {
        let _ = tokio::fs::remove_dir_all(self.job_dir(job)).await;
    }
}

/// Whether two metadata records name the same file (device and inode on Unix).
#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Without device and inode numbers the check is the file's size.
#[cfg(not(unix))]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.len() == b.len()
}

/// Write `data` to `path` and fsync the file.
async fn write_fsync(path: &Path, data: &[u8]) -> Result<(), Error> {
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::File::create(path)
        .await
        .map_err(|e| crate::error::from_io("create spool file", e))?;
    file.write_all(data)
        .await
        .map_err(|e| crate::error::from_io("write spool file", e))?;
    file.sync_all()
        .await
        .map_err(|e| crate::error::from_io("fsync spool file", e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::unwrap_used)]
    async fn write_read_remove_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let spool = Spool::new(dir.path());
        let job = JobId::new();
        spool.write_document(job, b"payload").await.unwrap();
        assert!(spool.has_document(job).await);
        assert_eq!(&*spool.read_document(job).await.unwrap(), b"payload");
        spool.write_document(job, b"replacement").await.unwrap();
        assert_eq!(&*spool.read_document(job).await.unwrap(), b"replacement");
        assert!(!spool.job_dir(job).join("document.tmp").exists());
        spool.remove(job).await;
        assert!(!spool.has_document(job).await);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::unwrap_used)]
    async fn oversize_document_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let spool = Spool::new(dir.path());
        let job = JobId::new();
        spool.write_document(job, &[0u8; 1024]).await.unwrap();
        let big = vec![0u8; (MAX_SPOOL_BYTES + 1) as usize];
        let err = spool.write_document(job, &big).await.expect_err("oversize");
        assert_eq!(err.code, reyin_model::ErrorCode::EDocumentTooLarge);
        assert_eq!(&*spool.read_document(job).await.unwrap(), &[0u8; 1024]);
    }
}

#[cfg(test)]
#[tokio::test]
#[allow(clippy::unwrap_used)]
async fn publication_failure_is_typed_and_does_not_replace_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let spool = Spool::new(dir.path());
    let job = JobId::new();
    tokio::fs::create_dir_all(spool.document_path(job))
        .await
        .unwrap();
    let err = spool.write_document(job, b"new data").await.unwrap_err();
    assert_eq!(err.code, reyin_model::ErrorCode::EJournal);
    assert!(spool.document_path(job).is_dir());
    spool.remove(job).await;
    spool.remove(job).await;
    assert_eq!(
        spool.read_document(job).await.unwrap_err().code,
        reyin_model::ErrorCode::EJournal
    );
}
