use std::io;
use std::path::PathBuf;

/// Resolved filesystem paths shared between `kestrel-desktop` and `kestrel-cli`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub settings_path: PathBuf,
    pub logs_dir: PathBuf,
    pub blobs_dir: PathBuf,
    pub skills_dir: PathBuf,
}

impl AppPaths {
    /// Resolves application directories, isolating all state under `data_dir_override` when set.
    pub fn resolve(data_dir_override: Option<PathBuf>) -> io::Result<Self> {
        let data_base = dirs::data_local_dir().or_else(dirs::data_dir);
        Self::resolve_with_bases(data_dir_override, dirs::config_dir(), data_base)
    }

    pub(crate) fn resolve_with_bases(
        data_dir_override: Option<PathBuf>,
        config_base: Option<PathBuf>,
        data_base: Option<PathBuf>,
    ) -> io::Result<Self> {
        let (config_dir, data_dir) = match data_dir_override {
            Some(dir) => {
                if dir.as_os_str().is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "data directory override cannot be empty",
                    ));
                }
                (dir.clone(), dir)
            }
            None => {
                let config_root = config_base.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "unable to resolve OS config directory; pass --data-dir <PATH>",
                    )
                })?;
                let data_root = data_base.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "unable to resolve OS data directory; pass --data-dir <PATH>",
                    )
                })?;
                (config_root.join("kestrel"), data_root.join("kestrel"))
            }
        };

        let db_path = data_dir.join("kestrel.db");
        let settings_path = config_dir.join("settings.toml");
        let logs_dir = data_dir.join("logs");
        let blobs_dir = data_dir.join("blobs");
        let skills_dir = data_dir.join("skills");

        std::fs::create_dir_all(&config_dir)?;
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&logs_dir)?;
        std::fs::create_dir_all(&blobs_dir)?;
        std::fs::create_dir_all(&skills_dir)?;

        Ok(Self {
            data_dir,
            db_path,
            settings_path,
            logs_dir,
            blobs_dir,
            skills_dir,
        })
    }
}
