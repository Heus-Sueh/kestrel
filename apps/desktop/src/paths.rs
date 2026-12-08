use std::io;
use std::path::PathBuf;

/// Resolved filesystem paths for SQLite database, settings, blobs, and logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub settings_path: PathBuf,
    pub logs_dir: PathBuf,
    pub blobs_dir: PathBuf,
    pub skills_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub workspaces_dir: PathBuf,
}

impl AppPaths {
    /// Resolves application directories, isolating all state under `data_dir_override` when set.
    pub fn resolve(data_dir_override: Option<PathBuf>) -> io::Result<Self> {
        let data_base = dirs::data_local_dir().or_else(dirs::data_dir);
        Self::resolve_with_bases(data_dir_override, dirs::config_dir(), data_base)
    }

    fn resolve_with_bases(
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
        let runtime_dir = data_dir.join("runtime");
        let workspaces_dir = data_dir.join("workspaces");

        std::fs::create_dir_all(&config_dir)?;
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&logs_dir)?;
        std::fs::create_dir_all(&blobs_dir)?;
        std::fs::create_dir_all(&skills_dir)?;
        std::fs::create_dir_all(&runtime_dir)?;
        std::fs::create_dir_all(&workspaces_dir)?;

        Ok(Self {
            data_dir,
            db_path,
            settings_path,
            logs_dir,
            blobs_dir,
            skills_dir,
            runtime_dir,
            workspaces_dir,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::AppPaths;

    #[test]
    fn cli_data_dir_override_isolates_db_settings_and_logs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::resolve(Some(dir.path().to_path_buf())).unwrap();
        assert_eq!(paths.data_dir, dir.path());
        assert_eq!(paths.db_path, dir.path().join("kestrel.db"));
        assert_eq!(paths.settings_path, dir.path().join("settings.toml"));
        assert_eq!(paths.logs_dir, dir.path().join("logs"));
        assert_eq!(paths.blobs_dir, dir.path().join("blobs"));
        assert!(paths.data_dir.is_dir());
        assert!(paths.logs_dir.is_dir());
        assert!(paths.blobs_dir.is_dir());
    }

    #[test]
    fn default_os_paths_separate_config_and_data_directories() {
        let root = tempfile::tempdir().unwrap();
        let cfg_base = root.path().join("cfg");
        let data_base = root.path().join("data");

        let paths =
            AppPaths::resolve_with_bases(None, Some(cfg_base.clone()), Some(data_base.clone()))
                .unwrap();

        assert_eq!(paths.settings_path, cfg_base.join("kestrel/settings.toml"));
        assert_eq!(paths.data_dir, data_base.join("kestrel"));
        assert_eq!(paths.db_path, data_base.join("kestrel/kestrel.db"));
        assert_eq!(paths.logs_dir, data_base.join("kestrel/logs"));
        assert_eq!(paths.blobs_dir, data_base.join("kestrel/blobs"));
        assert!(cfg_base.join("kestrel").is_dir());
        assert!(paths.logs_dir.is_dir());
        assert!(paths.blobs_dir.is_dir());
    }

    #[test]
    fn missing_os_directories_return_not_found_error() {
        let err = AppPaths::resolve_with_bases(None, None, Some(PathBuf::from("/tmp/unused")))
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        let err = AppPaths::resolve_with_bases(None, Some(PathBuf::from("/tmp/unused")), None)
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn empty_data_dir_override_is_rejected() {
        let err = AppPaths::resolve(Some(PathBuf::new())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}
