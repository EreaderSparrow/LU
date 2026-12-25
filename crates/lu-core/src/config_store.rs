use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lu_protocol::config::{CURRENT_CONFIG_SCHEMA_VERSION, LuSettings};
use lu_protocol::error::{LuError, LuErrorCode};

use crate::xdg::LuPaths;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct LoadedConfig<T> {
    pub value: T,
    pub recovered_from_backup: bool,
}

/// Crash-proof atomic configuration write contract:
/// 1. Write bytes to `<filename>.tmp.<pid>.<seq>` (`0600`) and `sync_all()` (`fsync`).
/// 2. If `<filename>` already exists, snapshot it to `<filename>.bak` + `sync_all()`.
/// 3. Atomically replace `<filename>` via `rename` and `sync_all()` on the parent directory.
pub fn atomic_write_config(path: &Path, bytes: &[u8]) -> Result<(), LuError> {
    let parent = path.parent().ok_or_else(|| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Config path {} has no parent directory", path.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed to create config parent {}: {e}", parent.display()),
        )
    })?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    write_and_fsync_file(&tmp_path, bytes)?;

    if path.is_file() {
        let bak_path = backup_path_for(path);
        let bak_tmp_path = parent.join(format!(".{file_name}.bak.tmp.{pid}.{seq}"));
        if let Ok(existing_bytes) = fs::read(path)
            && write_and_fsync_file(&bak_tmp_path, &existing_bytes).is_ok()
        {
            let _ = fs::rename(&bak_tmp_path, &bak_path);
        }
        let _ = fs::remove_file(&bak_tmp_path);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(LuError::new(
            LuErrorCode::ConfigIo,
            format!(
                "Failed atomic rename {} -> {}: {e}",
                tmp_path.display(),
                path.display()
            ),
        ));
    }

    fsync_directory(parent);
    Ok(())
}

pub fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

pub fn save_settings(paths: &LuPaths, settings: &LuSettings) -> Result<LuSettings, LuError> {
    let mut clean = settings.clone().sanitized();
    clean.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    let serialized = toml::to_string_pretty(&clean).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed to serialize settings.toml: {e}"),
        )
    })?;
    atomic_write_config(&paths.settings_toml_path(), serialized.as_bytes())?;
    Ok(clean)
}

/// Loads `settings.toml`, automatically falling back to `settings.toml.bak` if primary
/// deserialization or `schema_version` validation fails. Creates defaults if neither exists.
pub fn load_or_init_settings(paths: &LuPaths) -> Result<LoadedConfig<LuSettings>, LuError> {
    let primary_path = paths.settings_toml_path();
    let bak_path = backup_path_for(&primary_path);

    if primary_path.is_file() {
        match read_and_validate_settings(&primary_path) {
            Ok(settings) => {
                return Ok(LoadedConfig {
                    value: settings,
                    recovered_from_backup: false,
                });
            }
            Err(primary_err) => {
                if bak_path.is_file()
                    && let Ok(recovered) = read_and_validate_settings(&bak_path)
                {
                    // Heal the corrupted primary atomically from `.bak`.
                    let _ = save_settings(paths, &recovered);
                    return Ok(LoadedConfig {
                        value: recovered,
                        recovered_from_backup: true,
                    });
                }
                return Err(primary_err);
            }
        }
    }

    if bak_path.is_file()
        && let Ok(recovered) = read_and_validate_settings(&bak_path)
    {
        let _ = save_settings(paths, &recovered);
        return Ok(LoadedConfig {
            value: recovered,
            recovered_from_backup: true,
        });
    }

    let defaults = LuSettings::default();
    let saved = save_settings(paths, &defaults)?;
    Ok(LoadedConfig {
        value: saved,
        recovered_from_backup: false,
    })
}

fn read_and_validate_settings(path: &Path) -> Result<LuSettings, LuError> {
    let raw = fs::read_to_string(path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed to read {}: {e}", path.display()),
        )
    })?;
    let parsed: LuSettings = toml::from_str(&raw).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Malformed TOML in {}: {e}", path.display()),
        )
    })?;
    if parsed.schema_version != CURRENT_CONFIG_SCHEMA_VERSION {
        return Err(LuError::new(
            LuErrorCode::SchemaMismatch,
            format!(
                "Unsupported schema_version {} in {} (expected {})",
                parsed.schema_version,
                path.display(),
                CURRENT_CONFIG_SCHEMA_VERSION
            ),
        ));
    }
    Ok(parsed.sanitized())
}

fn write_and_fsync_file(path: &Path, bytes: &[u8]) -> Result<(), LuError> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed to create temp file {}: {e}", path.display()),
            )
        })?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed to write/fsync {}: {e}", path.display()),
        ));
    }
    Ok(())
}

fn fsync_directory(dir: &Path) {
    if let Ok(dir_file) = File::open(dir) {
        let _ = dir_file.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_creates_backup_and_recovers_from_corruption() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = LuPaths::from_test_root(tmp.path());
        paths.ensure_all_dirs().expect("dirs");

        let mut custom = LuSettings::default();
        custom.telemetry.sensor_poll_interval_ms = 250;
        custom.general.log_level = "debug".to_owned();
        save_settings(&paths, &custom).expect("first save");

        // Second save triggers `.bak` generation from the valid previous file.
        custom.telemetry.sensor_poll_interval_ms = 500;
        save_settings(&paths, &custom).expect("second save");
        assert!(backup_path_for(&paths.settings_toml_path()).is_file());

        // Corrupt primary settings.toml (simulating truncated write or manual syntax error).
        fs::write(paths.settings_toml_path(), b"<<<corrupt-toml").expect("corrupt write");

        let loaded = load_or_init_settings(&paths).expect("recovered from .bak");
        assert!(loaded.recovered_from_backup);
        assert_eq!(loaded.value.telemetry.sensor_poll_interval_ms, 250);
        assert_eq!(loaded.value.general.log_level, "debug");
    }
}
