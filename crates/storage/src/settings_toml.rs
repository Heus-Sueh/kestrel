//! Atomic, schema-versioned TOML persistence for [`AppSettings`].

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use kestrel_core::domain::AppSettings;
use kestrel_core::error::StorageError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::SettingsStore;

/// Atomic TOML adapter implementing [`SettingsStore`].
#[derive(Debug, Clone)]
pub struct TomlSettingsStore {
    path: PathBuf,
    write_lock: Arc<Mutex<()>>,
}

impl TomlSettingsStore {
    /// Creates a [`TomlSettingsStore`] targeting `path` (typically `<config_dir>/settings.toml`).
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Returns the managed `settings.toml` path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl SettingsStore for TomlSettingsStore {
    fn load(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async move {
            let path = self.path.clone();
            tokio::task::spawn_blocking(move || load_sync(&path))
                .await
                .map_err(|err| StorageError::Io(err.to_string()))?
        })
    }

    fn save<'a>(&'a self, settings: &'a AppSettings) -> BoxFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            settings.validate()?;
            let path = self.path.clone();
            let lock = Arc::clone(&self.write_lock);
            let settings = settings.clone();
            tokio::task::spawn_blocking(move || save_sync(&path, &lock, &settings))
                .await
                .map_err(|err| StorageError::Io(err.to_string()))?
        })
    }

    fn reset(&self) -> BoxFuture<'_, Result<AppSettings, StorageError>> {
        Box::pin(async move {
            let path = self.path.clone();
            let lock = Arc::clone(&self.write_lock);
            tokio::task::spawn_blocking(move || {
                let defaults = AppSettings::default();
                save_sync(&path, &lock, &defaults)?;
                Ok(defaults)
            })
            .await
            .map_err(|err| StorageError::Io(err.to_string()))?
        })
    }
}

fn load_sync(path: &Path) -> Result<AppSettings, StorageError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AppSettings::default());
        }
        Err(err) => return Err(StorageError::Io(err.to_string())),
    };

    // Inspect schema_version before full deserialization so future schema fields
    // yield UnsupportedSchemaVersion instead of a generic parse error.
    let parsed: toml::Value =
        toml::from_str(&raw).map_err(|err| StorageError::InvalidConfig(err.to_string()))?;

    let version_raw = parsed
        .as_table()
        .and_then(|table| table.get("schema_version"))
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| {
            StorageError::InvalidConfig(
                "settings.toml must contain an integer 'schema_version'".to_owned(),
            )
        })?;

    let found_version = u32::try_from(version_raw).map_err(|_| {
        StorageError::InvalidConfig(format!("invalid 'schema_version': {version_raw}"))
    })?;

    if found_version != AppSettings::CURRENT_SCHEMA_VERSION {
        return Err(StorageError::UnsupportedSchemaVersion {
            found: found_version,
            supported: AppSettings::CURRENT_SCHEMA_VERSION,
        });
    }

    let settings: AppSettings =
        toml::from_str(&raw).map_err(|err| StorageError::InvalidConfig(err.to_string()))?;
    settings.validate()?;
    Ok(settings)
}

fn save_sync(path: &Path, lock: &Mutex<()>, settings: &AppSettings) -> Result<(), StorageError> {
    settings.validate()?;
    let serialized = toml::to_string_pretty(settings)
        .map_err(|err| StorageError::Serialization(err.to_string()))?;

    let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_path = tmp_sibling_path(path);
    let write_res = (|| -> Result<(), std::io::Error> {
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp_path, path)?;
        sync_parent_dir_best_effort(path);
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(StorageError::Io(err.to_string()));
    }

    Ok(())
}

fn tmp_sibling_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

#[cfg(unix)]
fn sync_parent_dir_best_effort(path: &Path) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir_best_effort(_path: &Path) {}
