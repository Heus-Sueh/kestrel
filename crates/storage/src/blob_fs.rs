//! Content-addressed local image blob store (`blobs/<sha256>`) with atomic writes and
//! strict path-traversal rejection.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use kestrel_core::domain::{
    MAX_EXTRACTED_DOCUMENT_CHARS, MAX_IMAGE_ATTACHMENT_BYTES, StoredBlob,
    classify_attachment_bytes, truncate_document_text, validate_image_bytes,
};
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

    fn store_attachment_bytes(
        &self,
        filename: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<StoredBlob, StorageError>> {
        let blobs_dir = self.blobs_dir.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                store_attachment_sync(&blobs_dir, &filename, &bytes)
            })
            .await
            .map_err(|err| StorageError::Io(format!("blob writer task failed: {err}")))?
        })
    }

    fn extract_document_text(
        &self,
        mime_type: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, Result<String, StorageError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || extract_document_text_sync(&mime_type, &bytes))
                .await
                .map_err(|err| StorageError::Io(format!("document extract task failed: {err}")))?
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
    write_blob_atomic_sync(blobs_dir, mime, bytes)
}

fn store_attachment_sync(
    blobs_dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<StoredBlob, StorageError> {
    let (_, mime) = classify_attachment_bytes(filename, bytes)?;
    write_blob_atomic_sync(blobs_dir, mime, bytes)
}

fn write_blob_atomic_sync(
    blobs_dir: &Path,
    mime: &str,
    bytes: &[u8],
) -> Result<StoredBlob, StorageError> {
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

fn extract_document_text_sync(mime_type: &str, bytes: &[u8]) -> Result<String, StorageError> {
    if mime_type == "application/pdf" {
        return extract_pdf_text_sync(bytes);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        StorageError::InvalidConfig("document attachment is not valid UTF-8".to_owned())
    })?;
    Ok(truncate_document_text(text))
}

fn extract_pdf_text_sync(bytes: &[u8]) -> Result<String, StorageError> {
    let mut child = Command::new("pdftotext")
        .args(["-layout", "-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                StorageError::InvalidConfig(
                    "PDF text extraction requires 'pdftotext' (install poppler)".to_owned(),
                )
            } else {
                StorageError::Io(format!("failed to start pdftotext: {err}"))
            }
        })?;

    let mut stdin = child.stdin.take();
    let pdf_data = bytes.to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(mut pipe) = stdin.take() {
            let _ = pipe.write_all(&pdf_data);
        }
    });

    let max_read_bytes = MAX_EXTRACTED_DOCUMENT_CHARS
        .saturating_mul(4)
        .saturating_add(4096);
    let mut stdout_buf = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout
            .take(max_read_bytes as u64)
            .read_to_end(&mut stdout_buf)
            .map_err(|err| StorageError::Io(format!("failed reading pdftotext output: {err}")))?;
    }

    let mut stderr_buf = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr.take(4096).read_to_end(&mut stderr_buf);
    }

    let _ = writer.join();
    let status = child
        .wait()
        .map_err(|err| StorageError::Io(format!("failed waiting for pdftotext: {err}")))?;

    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr_buf).trim().to_owned();
        return Err(StorageError::InvalidConfig(if detail.is_empty() {
            "pdftotext failed to extract text from PDF".to_owned()
        } else {
            format!("pdftotext failed: {detail}")
        }));
    }

    let text = String::from_utf8_lossy(&stdout_buf);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidConfig(
            "PDF contains no extractable text (scanned image PDFs need a screenshot/image)"
                .to_owned(),
        ));
    }
    Ok(truncate_document_text(trimmed))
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
