//! Atomic filesystem export writer and size-bounded UTF-8 backup reader.

use std::io::Write;
use std::path::Path;

use kestrel_core::error::StorageError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::ExportFileStore;

/// Filesystem-backed implementation of [`ExportFileStore`] using atomic temp-file writes
/// and size-bounded UTF-8 reads on `tokio::task::spawn_blocking`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalExportFileStore;

impl LocalExportFileStore {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl ExportFileStore for LocalExportFileStore {
    fn write_utf8_atomic<'a>(
        &'a self,
        path: &'a Path,
        contents: &'a str,
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let path = path.to_path_buf();
        let bytes = contents.as_bytes().to_vec();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || write_atomic_bytes_sync(&path, &bytes))
                .await
                .map_err(|err| StorageError::Io(format!("export writer task failed: {err}")))?
        })
    }

    fn write_bytes_atomic<'a>(
        &'a self,
        path: &'a Path,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<(), StorageError>> {
        let path = path.to_path_buf();
        let bytes = bytes.to_vec();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || write_atomic_bytes_sync(&path, &bytes))
                .await
                .map_err(|err| StorageError::Io(format!("export writer task failed: {err}")))?
        })
    }

    fn read_utf8_bounded<'a>(
        &'a self,
        path: &'a Path,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<String, StorageError>> {
        let path = path.to_path_buf();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || read_bounded_sync(&path, max_bytes))
                .await
                .map_err(|err| StorageError::Io(format!("import reader task failed: {err}")))?
        })
    }
}

fn write_atomic_bytes_sync(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| {
            StorageError::Io(format!(
                "failed to create export directory '{}': {err}",
                parent.display()
            ))
        })?;
    }

    let parent_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        StorageError::InvalidConfig(format!("invalid export path: {}", path.display()))
    })?;
    let tmp_path = parent_dir.join(format!(
        ".{file_name}.{}.tmp",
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
            "failed to write export file '{}': {err}",
            path.display()
        )));
    }

    std::fs::rename(&tmp_path, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        StorageError::Io(format!(
            "failed to finalize export file '{}': {err}",
            path.display()
        ))
    })?;
    Ok(())
}

fn read_bounded_sync(path: &Path, max_bytes: usize) -> Result<String, StorageError> {
    let meta = std::fs::metadata(path).map_err(|err| {
        StorageError::Io(format!(
            "failed to access backup file '{}': {err}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(StorageError::InvalidConfig(format!(
            "backup path '{}' is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(StorageError::InvalidConfig(format!(
            "backup file '{}' ({} bytes) exceeds maximum supported size ({max_bytes} bytes)",
            path.display(),
            meta.len()
        )));
    }
    let bytes = std::fs::read(path).map_err(|err| {
        StorageError::Io(format!(
            "failed to read backup file '{}': {err}",
            path.display()
        ))
    })?;
    if bytes.len() > max_bytes {
        return Err(StorageError::InvalidConfig(format!(
            "backup file '{}' exceeds maximum supported size ({max_bytes} bytes)",
            path.display()
        )));
    }
    String::from_utf8(bytes).map_err(|err| {
        StorageError::Serialization(format!(
            "backup file '{}' is not valid UTF-8: {err}",
            path.display()
        ))
    })
}
