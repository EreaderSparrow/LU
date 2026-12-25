use std::sync::atomic::Ordering;

use lu_protocol::audio::AudioSpectrumFrame;

use crate::audio::biquad::{BiquadCoeffs, BiquadState};
use crate::audio::param_block::AudioMeterAtomics;
use crate::now_unix_ms;

/// 32 logarithmically spaced analyzer center frequencies (`25 Hz` -> `18 kHz`).
const SPECTRUM_32_HZ: [f64; 32] = [
    25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0,
    630.0, 800.0, 1_000.0, 1_250.0, 1_600.0, 2_000.0, 2_500.0, 3_150.0, 4_000.0, 5_000.0, 6_300.0,
    8_000.0, 10_000.0, 11_500.0, 13_000.0, 14_500.0, 16_000.0, 18_000.0,
];

/// Zero-allocation 32-band IIR resonator spectrum analyzer.
/// Runs **only** when `observer_count > 0` so unobserved audio uses zero analyzer CPU.
pub struct RealtimeSpectrumAnalyzer {
    coeffs: [BiquadCoeffs; 32],
    states: [BiquadState; 32],
    envelopes: [f32; 32],
    decay: f32,
}

impl RealtimeSpectrumAnalyzer {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(16_000);
        let coeffs = std::array::from_fn(|i| BiquadCoeffs::band_pass(sr, SPECTRUM_32_HZ[i], 3.2));
        #[allow(clippy::cast_precision_loss)]
        let tau = (sr as f32 * 0.045).max(1.0);
        Self {
            coeffs,
            states: [BiquadState::default(); 32],
            envelopes: [0.0; 32],
            decay: (-1.0_f32 / tau).exp(),
        }
    }

    /// Feeds interleaved stereo samples into the 32-band filter bank (`0` allocations).
    /// Decimates inner analysis by `2x` on dense blocks while tracking exact band peaks.
    pub fn ingest_interleaved_stereo(&mut self, samples: &[f32]) {
        for (idx, frame) in samples.chunks_exact(2).enumerate() {
            let mono = f32::midpoint(frame[0], frame[1]);
            if !mono.is_finite() {
                continue;
            }
            if idx & 1 == 0 {
                for b in 0..32 {
                    let y = self.states[b].process(mono, &self.coeffs[b]).abs();
                    let next_env = y.max(self.envelopes[b] * self.decay);
                    self.envelopes[b] = if next_env < 1e-12 { 0.0 } else { next_env };
                }
            }
        }
    }

    #[must_use]
    pub fn snapshot_db(&self) -> [f32; 32] {
        std::array::from_fn(|i| linear_to_dbfs(self.envelopes[i]))
    }
}

#[inline]
#[must_use]
pub fn linear_to_dbfs(amp: f32) -> f32 {
    if !amp.is_finite() || amp <= 1.584_9e-5 {
        -96.0
    } else {
        (20.0 * amp.log10()).clamp(-96.0, 12.0)
    }
}

#[must_use]
pub fn build_spectrum_frame(
    meters: &AudioMeterAtomics,
    speaker_bins_db: [f32; 32],
    mic_bins_db: [f32; 32],
) -> AudioSpectrumFrame {
    AudioSpectrumFrame {
        timestamp_unix_ms: now_unix_ms(),
        speaker_peak_l_dbfs: linear_to_dbfs(meters.speaker_peak_l.load(Ordering::Relaxed)),
        speaker_peak_r_dbfs: linear_to_dbfs(meters.speaker_peak_r.load(Ordering::Relaxed)),
        mic_input_peak_dbfs: linear_to_dbfs(meters.mic_input_peak.load(Ordering::Relaxed)),
        mic_output_peak_dbfs: linear_to_dbfs(meters.mic_output_peak.load(Ordering::Relaxed)),
        mic_rms_dbfs: linear_to_dbfs(meters.mic_rms.load(Ordering::Relaxed)),
        gate_attenuation_db: meters.gate_attenuation_db.load(Ordering::Relaxed),
        compressor_gain_reduction_db: meters.compressor_gr_db.load(Ordering::Relaxed),
        detected_pitch_hz: meters.detected_pitch_hz.load(Ordering::Relaxed),
        auto_tune_shift_semitones: meters.auto_tune_shift_st.load(Ordering::Relaxed),
        xlr_mono_channel_centered: meters.xlr_centered_channel.load(Ordering::Relaxed),
        speaker_spectrum_32_db: speaker_bins_db,
        mic_spectrum_32_db: mic_bins_db,
    }
}
