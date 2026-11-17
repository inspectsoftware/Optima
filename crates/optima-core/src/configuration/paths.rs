//! Well-known storage locations (AppPaths.cs). Every name here is part of the 0.8.8 data contract.

use std::io;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub profiles_file: PathBuf,
    pub detection_file: PathBuf,
    pub sessions_database: PathBuf,
    pub logs_directory: PathBuf,
    pub recovery_directory: PathBuf,
    pub pending_snapshot_file: PathBuf,
    pub backups_directory: PathBuf,
    pub tweaks_backup_file: PathBuf,
    pub crashes_directory: PathBuf,
    /// How the last run ended, and what went wrong in it.
    pub health_directory: PathBuf,
    /// The issues the user said to ignore.
    pub issues_file: PathBuf,
    /// Left by a session that edited the virtual display's settings file; names the backup to put back.
    pub vdd_restore_marker_file: PathBuf,
}

impl AppPaths {
    /// `%LOCALAPPDATA%\Optima`, unless `OPTIMA_DATA_DIR` names another folder (a build under test
    /// then runs against a copy).
    pub fn from_environment() -> Self {
        let root = match std::env::var_os("OPTIMA_DATA_DIR") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Optima"),
        };
        Self::new(root)
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root: PathBuf = root.into();
        let recovery = root.join("recovery");
        let backups = root.join("backups");
        let health = root.join("health");
        Self {
            config_file: root.join("config.json"),
            profiles_file: root.join("profiles.json"),
            detection_file: root.join("detection.json"),
            sessions_database: root.join("sessions.db"),
            logs_directory: root.join("logs"),
            pending_snapshot_file: recovery.join("pending-session.json"),
            recovery_directory: recovery,
            tweaks_backup_file: backups.join("tweaks-original-values.json"),
            vdd_restore_marker_file: backups.join("vdd-settings.pending"),
            backups_directory: backups,
            crashes_directory: root.join("crashes"),
            issues_file: health.join("issues.json"),
            health_directory: health,
            root,
        }
    }

    pub fn ensure_created(&self) -> io::Result<()> {
        for dir in [
            &self.root,
            &self.logs_directory,
            &self.recovery_directory,
            &self.backups_directory,
            &self.crashes_directory,
            &self.health_directory,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
