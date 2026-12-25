use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use lu_protocol::config::{CURRENT_CONFIG_SCHEMA_VERSION, ConfigBundleSummary};
use lu_protocol::error::{LuError, LuErrorCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config_store::atomic_write_config;
use crate::now_unix_ms;
pub use crate::waom_import::import_waom_config;
use crate::xdg::LuPaths;

const MANIFEST_ENTRY_NAME: &str = "__lu_bundle_manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BundleManifest {
    schema_version: u32,
    created_unix_ms: u64,
    files: BTreeMap<String, BundleFileDigest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BundleFileDigest {
    size_bytes: u64,
    blake3_hex: String,
    sha256_hex: String,
}

/// Exports all configuration files inside `$XDG_CONFIG_HOME/lu/` into a Zstd-compressed,
/// Blake3 + SHA-256 checksummed `.lucfg.zst` archive.
pub fn export_config_bundle(
    paths: &LuPaths,
    dest_path: &Path,
) -> Result<ConfigBundleSummary, LuError> {
    paths.ensure_all_dirs()?;
    let entries = collect_config_files(&paths.config_dir)?;

    let mut manifest_files = BTreeMap::new();
    let mut uncompressed_bytes = 0_u64;
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::with_capacity(entries.len());

    for (rel_name, full_path) in entries {
        let bytes = fs::read(&full_path).map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed reading {}: {e}", full_path.display()),
            )
        })?;
        let size_bytes = u64::try_from(bytes.len()).unwrap_or(0);
        uncompressed_bytes = uncompressed_bytes.saturating_add(size_bytes);
        manifest_files.insert(
            rel_name.clone(),
            BundleFileDigest {
                size_bytes,
                blake3_hex: blake3::hash(&bytes).to_hex().to_string(),
                sha256_hex: hex_sha256(&bytes),
            },
        );
        payloads.push((rel_name, bytes));
    }

    let manifest = BundleManifest {
        schema_version: CURRENT_CONFIG_SCHEMA_VERSION,
        created_unix_ms: now_unix_ms(),
        files: manifest_files,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed encoding bundle manifest: {e}"),
        )
    })?;

    let mut tar_buf = Vec::new();
    {
        let mut tar_builder = tar::Builder::new(&mut tar_buf);
        append_tar_bytes(&mut tar_builder, MANIFEST_ENTRY_NAME, &manifest_bytes)?;
        for (rel_name, bytes) in &payloads {
            append_tar_bytes(&mut tar_builder, rel_name, bytes)?;
        }
        tar_builder.finish().map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed finalizing tar archive: {e}"),
            )
        })?;
    }

    let compressed = zstd::encode_all(tar_buf.as_slice(), 3).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed compressing .lucfg.zst bundle: {e}"),
        )
    })?;

    atomic_write_config(dest_path, &compressed)?;

    Ok(ConfigBundleSummary {
        archive_path: dest_path.display().to_string(),
        files_count: payloads.len(),
        blake3_hex: blake3::hash(&compressed).to_hex().to_string(),
        sha256_hex: hex_sha256(&compressed),
        uncompressed_bytes,
        compressed_bytes: u64::try_from(compressed.len()).unwrap_or(0),
    })
}

/// Restores a `.lucfg.zst` archive after verifying all Blake3 + SHA-256 checksums and
/// creating an automatic pre-restore snapshot in `$XDG_STATE_HOME/lu/config_backups/`.
pub fn import_config_bundle(
    paths: &LuPaths,
    src_path: &Path,
) -> Result<(ConfigBundleSummary, Option<String>), LuError> {
    paths.ensure_all_dirs()?;
    let compressed = fs::read(src_path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading bundle {}: {e}", src_path.display()),
        )
    })?;
    let archive_blake3 = blake3::hash(&compressed).to_hex().to_string();
    let archive_sha256 = hex_sha256(&compressed);

    let unpacked = unpack_and_verify_bundle_bytes(&compressed, src_path)?;

    // Create pre-restore snapshot if config_dir currently has files.
    let existing = collect_config_files(&paths.config_dir)?;
    let backup_snapshot_path = if existing.is_empty() {
        None
    } else {
        let snap = paths
            .config_backups_dir()
            .join(format!("pre-restore-{}.lucfg.zst", now_unix_ms()));
        export_config_bundle(paths, &snap)?;
        Some(snap.display().to_string())
    };

    for rel_key in unpacked.manifest.files.keys() {
        if let Some(bytes) = unpacked.extracted.get(rel_key) {
            let target = paths.config_dir.join(rel_key);
            atomic_write_config(&target, bytes)?;
        }
    }

    Ok((
        ConfigBundleSummary {
            archive_path: src_path.display().to_string(),
            files_count: unpacked.manifest.files.len(),
            blake3_hex: archive_blake3,
            sha256_hex: archive_sha256,
            uncompressed_bytes: unpacked.uncompressed_bytes,
            compressed_bytes: u64::try_from(compressed.len()).unwrap_or(0),
        },
        backup_snapshot_path,
    ))
}

struct UnpackedBundle {
    manifest: BundleManifest,
    extracted: BTreeMap<String, Vec<u8>>,
    uncompressed_bytes: u64,
}

fn unpack_and_verify_bundle_bytes(
    compressed: &[u8],
    src_path: &Path,
) -> Result<UnpackedBundle, LuError> {
    let decompressed = zstd::decode_all(compressed).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Invalid Zstd stream in {}: {e}", src_path.display()),
        )
    })?;

    let mut archive = tar::Archive::new(decompressed.as_slice());
    let mut extracted: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let entries = archive.entries().map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Malformed tar archive {}: {e}", src_path.display()),
        )
    })?;

    for entry_res in entries {
        let mut entry = entry_res
            .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("Corrupt tar entry: {e}")))?;
        let raw_path = entry
            .path()
            .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("Invalid tar path: {e}")))?
            .into_owned();
        validate_safe_relative_path(&raw_path)?;
        let rel_key = raw_path.to_string_lossy().into_owned();
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf).map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed reading tar entry {rel_key}: {e}"),
            )
        })?;
        extracted.insert(rel_key, buf);
    }

    let manifest_bytes = extracted.remove(MANIFEST_ENTRY_NAME).ok_or_else(|| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            "Bundle is missing __lu_bundle_manifest.json",
        )
    })?;
    let manifest: BundleManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            format!("Invalid bundle manifest JSON: {e}"),
        )
    })?;
    if manifest.schema_version != CURRENT_CONFIG_SCHEMA_VERSION {
        return Err(LuError::new(
            LuErrorCode::SchemaMismatch,
            format!(
                "Unsupported bundle schema_version {} (expected {})",
                manifest.schema_version, CURRENT_CONFIG_SCHEMA_VERSION
            ),
        ));
    }

    let mut uncompressed_bytes = 0_u64;
    for (rel_key, expected) in &manifest.files {
        let bytes = extracted.get(rel_key).ok_or_else(|| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Manifest file {rel_key} missing from archive"),
            )
        })?;
        if blake3::hash(bytes).to_hex().as_str() != expected.blake3_hex
            || hex_sha256(bytes) != expected.sha256_hex
        {
            return Err(LuError::new(
                LuErrorCode::ConfigIo,
                format!("Checksum mismatch on {rel_key} in bundle"),
            ));
        }
        uncompressed_bytes = uncompressed_bytes.saturating_add(expected.size_bytes);
    }
    Ok(UnpackedBundle {
        manifest,
        extracted,
        uncompressed_bytes,
    })
}

fn collect_config_files(config_dir: &Path) -> Result<Vec<(String, PathBuf)>, LuError> {
    if !config_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let dir = fs::read_dir(config_dir).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed listing {}: {e}", config_dir.display()),
        )
    })?;
    for entry_res in dir {
        let entry = entry_res
            .map_err(|e| LuError::new(LuErrorCode::ConfigIo, format!("Dir entry error: {e}")))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.')
            || Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("bak"))
        {
            continue;
        }
        out.push((name.to_owned(), path));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn append_tar_bytes(
    builder: &mut tar::Builder<&mut Vec<u8>>,
    rel_name: &str,
    bytes: &[u8],
) -> Result<(), LuError> {
    let mut header = tar::Header::new_gnu();
    header.set_size(u64::try_from(bytes.len()).unwrap_or(0));
    header.set_mode(0o600);
    header.set_cksum();
    builder
        .append_data(&mut header, rel_name, bytes)
        .map_err(|e| {
            LuError::new(
                LuErrorCode::ConfigIo,
                format!("Failed adding {rel_name} to bundle: {e}"),
            )
        })
}

fn validate_safe_relative_path(path: &Path) -> Result<(), LuError> {
    if path.is_absolute() {
        return Err(LuError::new(
            LuErrorCode::UnauthorizedPeer,
            format!("Rejected absolute archive path {}", path.display()),
        ));
    }
    for comp in path.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(LuError::new(
                LuErrorCode::UnauthorizedPeer,
                format!("Rejected unsafe archive path {}", path.display()),
            ));
        }
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::{load_or_init_settings, save_settings};
    use lu_protocol::config::LuSettings;

    #[test]
    fn bundle_export_and_import_roundtrip_with_backup_snapshot() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = LuPaths::from_test_root(tmp.path());
        paths.ensure_all_dirs().expect("dirs");

        let mut s = LuSettings::default();
        s.telemetry.sensor_poll_interval_ms = 333;
        save_settings(&paths, &s).expect("save");

        let bundle_file = tmp.path().join("test.lucfg.zst");
        let exported = export_config_bundle(&paths, &bundle_file).expect("export");
        assert_eq!(exported.files_count, 1);

        // Mutate live settings before importing bundle back.
        s.telemetry.sensor_poll_interval_ms = 999;
        save_settings(&paths, &s).expect("mutate");

        let (imported, backup_snap) = import_config_bundle(&paths, &bundle_file).expect("import");
        assert_eq!(imported.blake3_hex, exported.blake3_hex);
        assert!(backup_snap.is_some());

        let restored = load_or_init_settings(&paths).expect("reload");
        assert_eq!(restored.value.telemetry.sensor_poll_interval_ms, 333);
    }

    #[test]
    fn waom_json_with_utf8_bom_imports_cleanly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = LuPaths::from_test_root(tmp.path());
        let waom_path = tmp.path().join("preset.waomcfg.json");
        fs::write(
            &waom_path,
            "\u{feff}{\"version\":\"2.7.1\",\"eqPresets\":[{\"name\":\"Studio\"}],\"lcdWidgets\":[{\"type\":\"CpuTemp\"},{\"type\":\"GpuTemp\"}]}",
        )
        .expect("write waom");

        let summary = import_waom_config(&paths, &waom_path).expect("import waom");
        assert_eq!(summary.source_version.as_deref(), Some("2.7.1"));
        assert_eq!(summary.imported_eq_presets, 1);
        assert_eq!(summary.imported_lcd_widgets, 2);
        assert_eq!(summary.warnings, Vec::<String>::new());
    }
}
