//! Persistence and zero-disk secret-management adapters for `kestrel-core`.

pub mod blob_fs;
pub mod export_fs;
pub mod migrations;
pub mod secrets;
pub mod settings_toml;
pub mod skills_fs;
pub mod sqlite;

pub use blob_fs::LocalBlobStore;
pub use export_fs::LocalExportFileStore;
pub use secrets::StrictSecretStore;
pub use settings_toml::TomlSettingsStore;
pub use skills_fs::LocalSkillStore;
pub use sqlite::SqliteStore;
