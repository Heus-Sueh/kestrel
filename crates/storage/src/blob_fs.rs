//! Content-addressed local image blob store (`blobs/<sha256>`) with atomic writes and
//! strict path-traversal rejection.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use kestrel_core::domain::{MAX_IMAGE_ATTACHMENT_BYTES, StoredBlob, validate_image_bytes};
use kestrel_core::error::StorageError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::BlobStore;
use sha2::{Digest, Sha256};

/// Content-addressed filesystem implementation of [`BlobStore`].
#[derive(Debug, Clone)]
pub struct LocalBlobStore {
    blobs_dir: PathBuf,
}

impl LocalBlobStore {
    /// Creates a [`LocalBlobStore`] storing deduplicated blobs inside `blobs_dir`.
    #[must_use]
    pub const fn new(blobs_dir: PathBuf) -> Self {
        Self { blobs_dir }
    }

    /// Returns the root directory where content-addressed blobs are written.
    #[must_use]
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }
}

impl BlobStore for LocalBlobStore {
    fn store_image_bytes(&self, bytes: Vec<u8>) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        let blobs_dir = self.blobs_dir.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || store_image_sync(&blobs_dir, &bytes))
                .await
                .map_err(|err| StorageError::Io(format!("blob writer task failed: {err}")))?
        })
    }

    fn read_blob<'a>(&'a self, rel_path: &'a str) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        let blobs_dir = self.blobs_dir.clone();
        let rel_path = rel_path.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || read_blob_sync(&blobs_dir, &rel_path))
                .await
                .map_err(|err| StorageError::Io(format!("blob reader task failed: {err}")))?
        })
    }

    fn read_file_bounded<'a>(
        &'a self,
        path: &'a Path,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>, StorageError>> {
        let path = path.to_path_buf();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || read_file_bounded_sync(&path, max_bytes))
                .await
                .map_err(|err| StorageError::Io(format!("image reader task failed: {err}")))?
        })
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn validate_blob_rel_path(rel_path: &str) -> Result<&str, StorageError> {
    let Some(hex) = rel_path.strip_prefix("blobs/") else {
        return Err(StorageError::InvalidConfig(format!(
            "invalid blob relative path '{rel_path}': must start with 'blobs/'"
        )));
    };
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(StorageError::InvalidConfig(format!(
            "invalid blob relative path '{rel_path}': expected 64 lowercase hex characters"
        )));
    }
    Ok(hex)
}

fn store_image_sync(blobs_dir: &Path, bytes: &[u8]) -> Result<StoredBlob, StorageError> {
    let mime =
        validate_image_bytes(bytes).map_err(|err| StorageError::InvalidConfig(err.to_string()))?;
    let sha256 = sha256_hex(bytes);
    let rel_path = format!("blobs/{sha256}");
    let target_path = blobs_dir.join(&sha256);

    if let Ok(meta) = std::fs::metadata(&target_path)
        && meta.is_file()
    {
        return Ok(StoredBlob {
            sha256,
            rel_path,
            mime_type: mime.to_owned(),
            size_bytes: bytes.len() as u64,
        });
    }

    std::fs::create_dir_all(blobs_dir).map_err(|err| {
        StorageError::Io(format!(
            "failed to create blobs directory '{}': {err}",
            blobs_dir.display()
        ))
    })?;

    let tmp_path = blobs_dir.join(format!(
        ".{sha256}.{}.tmp",
        kestrel_core::domain::new_ulid()
    ));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(StorageError::Io(format!(
            "failed to write blob '{}': {err}",
            target_path.display()
        )));
    }

    std::fs::rename(&tmp_path, &target_path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        StorageError::Io(format!(
            "failed to finalize blob '{}': {err}",
            target_path.display()
        ))
    })?;

    Ok(StoredBlob {
        sha256,
        rel_path,
        mime_type: mime.to_owned(),
        size_bytes: bytes.len() as u64,
    })
}

fn read_blob_sync(blobs_dir: &Path, rel_path: &str) -> Result<Vec<u8>, StorageError> {
    let hex = validate_blob_rel_path(rel_path)?;
    let target_path = blobs_dir.join(hex);
    read_file_bounded_sync(&target_path, MAX_IMAGE_ATTACHMENT_BYTES)
}

fn read_file_bounded_sync(path: &Path, max_bytes: usize) -> Result<Vec<u8>, StorageError> {
    let meta = std::fs::metadata(path).map_err(|err| {
        StorageError::Io(format!(
            "failed to access image file '{}': {err}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(StorageError::InvalidConfig(format!(
            "path '{}' is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(StorageError::InvalidConfig(format!(
            "image file '{}' ({} bytes) exceeds maximum supported size ({max_bytes} bytes)",
            path.display(),
            meta.len()
        )));
    }

    let file = std::fs::File::open(path).map_err(|err| {
        StorageError::Io(format!(
            "failed to open image file '{}': {err}",
            path.display()
        ))
    })?;
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| {
            StorageError::Io(format!(
                "failed to read image file '{}': {err}",
                path.display()
            ))
        })?;
    if buf.len() > max_bytes {
        return Err(StorageError::InvalidConfig(format!(
            "image file '{}' exceeds maximum supported size ({max_bytes} bytes)",
            path.display()
        )));
    }
    Ok(buf)
}
