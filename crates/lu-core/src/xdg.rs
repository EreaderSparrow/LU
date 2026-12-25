use std::env;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use lu_protocol::error::{LuError, LuErrorCode};

const APP_DIR_NAME: &str = "lu";

/// Resolved XDG Base Directory paths for LU.
#[derive(Debug, Clone)]
pub struct LuPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl LuPaths {
    /// Resolves XDG paths from environment variables with strict Freedesktop spec compliance
    /// (relative paths in `XDG_*` variables are ignored per specification).
    pub fn resolve() -> Result<Self, LuError> {
        // SAFETY: `geteuid` has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let home = env_abs_path("HOME").ok_or_else(|| {
            LuError::new(
                LuErrorCode::ConfigIo,
                "HOME environment variable is unset or not an absolute path",
            )
        })?;

        let config_base = env_abs_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let data_base =
            env_abs_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"));
        let state_base =
            env_abs_path("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local").join("state"));
        let cache_base = env_abs_path("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
        let runtime_base = env_abs_path("XDG_RUNTIME_DIR")
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));

        Ok(Self {
            config_dir: config_base.join(APP_DIR_NAME),
            data_dir: data_base.join(APP_DIR_NAME),
            state_dir: state_base.join(APP_DIR_NAME),
            cache_dir: cache_base.join(APP_DIR_NAME),
            runtime_dir: runtime_base.join(APP_DIR_NAME),
        })
    }

    /// Constructs isolated XDG paths rooted inside `base` (used for unit and integration tests).
    pub fn from_test_root(base: &Path) -> Self {
        Self {
            config_dir: base.join("config").join(APP_DIR_NAME),
            data_dir: base.join("data").join(APP_DIR_NAME),
            state_dir: base.join("state").join(APP_DIR_NAME),
            cache_dir: base.join("cache").join(APP_DIR_NAME),
            runtime_dir: base.join("runtime").join(APP_DIR_NAME),
        }
    }

    pub fn ensure_all_dirs(&self) -> Result<(), LuError> {
        create_dir_mode(&self.config_dir, 0o700)?;
        create_dir_mode(&self.data_dir, 0o700)?;
        create_dir_mode(&self.rvc_models_dir(), 0o700)?;
        create_dir_mode(&self.state_dir, 0o700)?;
        create_dir_mode(&self.logs_dir(), 0o700)?;
        create_dir_mode(&self.diagnostics_dir(), 0o700)?;
        create_dir_mode(&self.crash_reports_dir(), 0o700)?;
        create_dir_mode(&self.config_backups_dir(), 0o700)?;
        create_dir_mode(&self.cache_dir, 0o700)?;
        create_dir_mode(&self.onnx_cache_dir(), 0o700)?;
        self.ensure_runtime_dir()
    }

    /// Ensures `$XDG_RUNTIME_DIR/lu` exists, is owned by the current effective UID, and has `0700` permissions.
    pub fn ensure_runtime_dir(&self) -> Result<(), LuError> {
        create_dir_mode(&self.runtime_dir, 0o700)?;
        let meta = fs::symlink_metadata(&self.runtime_dir).map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!(
                    "Failed to stat runtime dir {}: {e}",
                    self.runtime_dir.display()
                ),
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(LuError::new(
                LuErrorCode::UnauthorizedPeer,
                format!(
                    "Runtime path {} must be a real directory, not a symlink",
                    self.runtime_dir.display()
                ),
            ));
        }
        // SAFETY: `geteuid` has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if meta.uid() != uid {
            return Err(LuError::new(
                LuErrorCode::UnauthorizedPeer,
                format!(
                    "Runtime directory {} is owned by UID {}, expected {}",
                    self.runtime_dir.display(),
                    meta.uid(),
                    uid
                ),
            ));
        }
        fs::set_permissions(&self.runtime_dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!(
                    "Failed to enforce 0700 permissions on {}: {e}",
                    self.runtime_dir.display()
                ),
            )
        })?;
        Ok(())
    }

    pub fn daemon_socket_path(&self) -> PathBuf {
        self.runtime_dir.join("lud.sock")
    }

    pub fn daemon_pid_path(&self) -> PathBuf {
        self.runtime_dir.join("lud.pid")
    }

    pub fn settings_toml_path(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    pub fn lcd_presets_json_path(&self) -> PathBuf {
        self.config_dir.join("aio_lcd_presets.json")
    }

    pub fn rgb_profiles_json_path(&self) -> PathBuf {
        self.config_dir.join("rgb_profiles.json")
    }

    pub fn rgb_hardware_json_path(&self) -> PathBuf {
        self.config_dir.join("rgb_hardware.json")
    }

    pub fn keyboard_rgb_json_path(&self) -> PathBuf {
        self.config_dir.join("keyboard_rgb.json")
    }

    pub fn cooling_profiles_json_path(&self) -> PathBuf {
        self.config_dir.join("cooling_profiles.json")
    }

    pub fn audio_profiles_json_path(&self) -> PathBuf {
        self.config_dir.join("audio_profiles.json")
    }

    pub fn camera_studio_json_path(&self) -> PathBuf {
        self.config_dir.join("camera_studio.json")
    }

    pub fn rvc_models_dir(&self) -> PathBuf {
        self.data_dir.join("models").join("rvc")
    }

    pub fn onnx_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("onnx_cache")
    }

    pub fn lcd_frame_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("lcd_frames")
    }

    pub fn waom_import_json_path(&self) -> PathBuf {
        self.config_dir.join("waom_imported_presets.json")
    }

    pub fn tweak_undo_ledger_path(&self) -> PathBuf {
        self.state_dir.join("tweak_undo_ledger.json")
    }

    pub fn config_backups_dir(&self) -> PathBuf {
        self.state_dir.join("config_backups")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    pub fn daemon_log_path(&self) -> PathBuf {
        self.logs_dir().join("lud.log")
    }

    pub fn diagnostics_dir(&self) -> PathBuf {
        self.state_dir.join("diagnostics")
    }

    pub fn crash_reports_dir(&self) -> PathBuf {
        self.diagnostics_dir().join("crash_reports")
    }

    pub fn flight_recorder_jsonl_path(&self) -> PathBuf {
        self.diagnostics_dir().join("flight_recorder.jsonl")
    }

    pub fn ai_debug_report_path(&self) -> PathBuf {
        self.diagnostics_dir().join("ai_debug_report_latest.txt")
    }
}

fn env_abs_path(key: &str) -> Option<PathBuf> {
    let val = env::var_os(key)?;
    if val.is_empty() {
        return None;
    }
    let path = PathBuf::from(val);
    path.is_absolute().then_some(path)
}

fn create_dir_mode(path: &Path, mode: u32) -> Result<(), LuError> {
    if !path.exists() {
        fs::create_dir_all(path).map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed to create directory {}: {e}", path.display()),
            )
        })?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_test_paths_enforce_0700_runtime_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = LuPaths::from_test_root(tmp.path());
        paths.ensure_all_dirs().expect("ensure dirs");

        let meta = fs::metadata(&paths.runtime_dir).expect("runtime metadata");
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        assert!(paths.logs_dir().is_dir());
        assert!(paths.config_backups_dir().is_dir());
    }
}
