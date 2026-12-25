pub mod biquad;
pub mod mic_dsp;
pub mod param_block;
pub mod pipewire_graph;
pub mod pipewire_streams;
pub mod rvc_dsp;
pub mod rvc_engine;
pub mod spectrum;
pub mod yin_pitch;

use std::fs;
use std::path::Path;

use lu_protocol::audio::{AudioDeviceInfo, AudioProfilesDoc, SpeakerEqProfile, StudioMicProfile};
use lu_protocol::config::CURRENT_CONFIG_SCHEMA_VERSION;
use lu_protocol::error::{LuError, LuErrorCode};

use crate::config_store::{atomic_write_config, backup_path_for};
use crate::xdg::LuPaths;

/// Loads `$XDG_CONFIG_HOME/lu/audio_profiles.json` with automatic `.bak` self-healing,
/// or initializes clean defaults on first boot.
pub fn load_or_init_audio_profiles(paths: &LuPaths) -> Result<AudioProfilesDoc, LuError> {
    paths.ensure_all_dirs()?;
    let primary = paths.audio_profiles_json_path();
    let bak = backup_path_for(&primary);

    let mut doc = if primary.is_file() {
        match read_audio_profiles_file(&primary) {
            Ok(d) => d,
            Err(_) if bak.is_file() => {
                if let Ok(recovered) = read_audio_profiles_file(&bak) {
                    let _ = save_audio_profiles(paths, &recovered);
                    recovered
                } else {
                    AudioProfilesDoc::default()
                }
            }
            Err(e) => return Err(e),
        }
    } else if bak.is_file()
        && let Ok(recovered) = read_audio_profiles_file(&bak)
    {
        let _ = save_audio_profiles(paths, &recovered);
        recovered
    } else {
        let d = AudioProfilesDoc::default();
        save_audio_profiles(paths, &d)?;
        return Ok(d);
    };

    doc.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    for spk in &mut doc.speaker_profiles {
        *spk = spk.clone().clamped();
    }
    for mic in &mut doc.mic_profiles {
        *mic = mic.clone().clamped();
    }
    Ok(doc)
}

fn read_audio_profiles_file(path: &Path) -> Result<AudioProfilesDoc, LuError> {
    let bytes = fs::read(path).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed reading {}: {e}", path.display()),
        )
    })?;
    serde_json::from_slice::<AudioProfilesDoc>(&bytes).map_err(|e| {
        LuError::new(
            LuErrorCode::SchemaMismatch,
            format!("Malformed JSON in {}: {e}", path.display()),
        )
    })
}

/// Atomically writes `audio_profiles.json` via `.tmp` -> `fsync` -> `.bak` -> `rename`.
pub fn save_audio_profiles(paths: &LuPaths, doc: &AudioProfilesDoc) -> Result<(), LuError> {
    paths.ensure_all_dirs()?;
    let mut normalized = doc.clone();
    normalized.schema_version = CURRENT_CONFIG_SCHEMA_VERSION;
    for spk in &mut normalized.speaker_profiles {
        *spk = spk.clone().clamped();
    }
    for mic in &mut normalized.mic_profiles {
        *mic = mic.clone().clamped();
    }

    let encoded = serde_json::to_vec_pretty(&normalized).map_err(|e| {
        LuError::new(
            LuErrorCode::ConfigIo,
            format!("Failed serializing audio_profiles.json: {e}"),
        )
    })?;
    atomic_write_config(&paths.audio_profiles_json_path(), &encoded)
}

/// Normalizes USB/Windows/`PipeWire` audio endpoint names (stripping Windows dynamic `(2- MiniFuse 1)`
/// prefixes) so WAOM imported presets and Linux hotplugged devices match seamlessly.
#[must_use]
pub fn normalize_audio_device_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(open_idx) = trimmed.find('(') {
        let after_paren = &trimmed[open_idx + 1..];
        let after_ws = after_paren.trim_start();
        let digits_len = after_ws.chars().take_while(char::is_ascii_digit).count();
        if digits_len > 0 {
            let after_digits = after_ws[digits_len..].trim_start();
            if let Some(rest) = after_digits.strip_prefix('-') {
                let clean_rest = rest.trim_start();
                if !clean_rest.is_empty() {
                    return format!("{}({clean_rest}", &trimmed[..open_idx]).to_ascii_lowercase();
                }
            }
        }
    }
    trimmed.to_ascii_lowercase()
}

/// Finds or creates the matching `SpeakerEqProfile` for a `PipeWire` sink.
#[must_use]
pub fn resolve_speaker_profile(
    doc: &AudioProfilesDoc,
    sink: Option<&AudioDeviceInfo>,
) -> SpeakerEqProfile {
    let Some(dev) = sink else {
        return doc
            .speaker_profiles
            .first()
            .cloned()
            .unwrap_or_else(|| SpeakerEqProfile::flat("default_sink", "Default Speaker"));
    };
    let norm_dev = normalize_audio_device_name(&dev.friendly_name);
    doc.speaker_profiles
        .iter()
        .find(|p| {
            p.device_match_key.eq_ignore_ascii_case(&dev.node_name)
                || (!norm_dev.is_empty() && normalize_audio_device_name(&p.device_name) == norm_dev)
                || (!norm_dev.is_empty()
                    && norm_dev.contains(&normalize_audio_device_name(&p.device_name)))
        })
        .cloned()
        .unwrap_or_else(|| SpeakerEqProfile::flat(&dev.node_name, &dev.friendly_name))
}

/// Finds or creates the matching `StudioMicProfile` for a `PipeWire` microphone source.
#[must_use]
pub fn resolve_mic_profile(
    doc: &AudioProfilesDoc,
    source: Option<&AudioDeviceInfo>,
) -> StudioMicProfile {
    let Some(dev) = source else {
        return doc
            .mic_profiles
            .first()
            .cloned()
            .unwrap_or_else(|| StudioMicProfile::default_for("default_mic", "Default Microphone"));
    };
    let norm_dev = normalize_audio_device_name(&dev.friendly_name);
    doc.mic_profiles
        .iter()
        .find(|p| {
            p.device_match_key.eq_ignore_ascii_case(&dev.node_name)
                || (!norm_dev.is_empty() && normalize_audio_device_name(&p.device_name) == norm_dev)
        })
        .cloned()
        .unwrap_or_else(|| StudioMicProfile::default_for(&dev.node_name, &dev.friendly_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_usb_audio_prefix_normalization_matches_clean_device_names() {
        assert_eq!(
            normalize_audio_device_name("Speakers (2- MiniFuse 1)"),
            normalize_audio_device_name("Speakers (MiniFuse 1)")
        );
        assert_eq!(
            normalize_audio_device_name("Input 1 (3 - MiniFuse 1)"),
            normalize_audio_device_name("Input 1 (MiniFuse 1)")
        );
    }

    #[test]
    fn legacy_audio_profiles_json_loads_cleanly_with_custom_saved_presets() {
        let legacy_json = r#"{
            "schema_version": 1,
            "speaker_eq_master_enabled": true,
            "auto_switch_speaker_on_hotplug": true,
            "virtual_mic_enabled": true,
            "mic_sidetone_monitor_enabled": false,
            "selected_sink_key": null,
            "selected_source_key": null,
            "speaker_profiles": [],
            "mic_profiles": [],
            "rvc": {
                "enabled": false,
                "model_id": null,
                "method": "MethodCConsonantPreserving",
                "pitch_shift_semitones": 0.0,
                "sibilant_high_freq_mix_pct": 35.0,
                "preferred_provider": "Auto"
            }
        }"#;
        let parsed: AudioProfilesDoc =
            serde_json::from_str(legacy_json).expect("legacy audio_profiles.json must deserialize");
        assert_eq!(parsed.saved_speaker_presets.len(), 0);
        assert_eq!(parsed.saved_mic_presets.len(), 0);
    }
}
