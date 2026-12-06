//! Persistence and zero-disk secret-management adapters for `kestrel-core`.

pub mod export_fs;
pub mod migrations;
pub mod secrets;
pub mod settings_toml;
pub mod sqlite;

pub use export_fs::LocalExportFileStore;
pub use secrets::StrictSecretStore;
pub use settings_toml::TomlSettingsStore;
pub use sqlite::SqliteStore;
