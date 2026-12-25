use lu_protocol::audio::RvcStreamingMethod;
use rtrb::{Consumer, Producer};

use crate::audio::biquad::{BiquadCoeffs, BiquadState};

pub const RT_RING_CAPACITY_SAMPLES: usize = 32_768;
const RVC_SR_48K: usize = 48_000;
pub const HOP_SAMPLES_48K: usize = 1_920; // 40 ms streaming hop @ 48 kHz
pub const WIN_SAMPLES_48K: usize = 3_840; // 80 ms synthesis window @ 48 kHz
const LOOKAHEAD_B_48K: usize = 2_400; // 50 ms Method B lookahead @ 48 kHz
const CONTEXT_16K_LEN: usize = 15_360; // 960 ms ContentVec 16 kHz feature context ring
const SOLA_OVERLAP_48K: usize = 960; // 20 ms SOLA crossfade overlap
const SOLA_SEARCH_48K: usize = 480; // +-10 ms pitch-period cross-correlation search

/// Lock-free endpoint owned exclusively by the `PipeWire` real-time audio callback (`lud-pw`).
pub struct RvcRtEndpoint {
    pub(crate) to_worker_tx: Producer<f32>,
    pub(crate) from_worker_rx: Consumer<f32>,
    pub(crate) wet_mix: f32,
}

impl RvcRtEndpoint {
    /// Exchanges audio with `lud-rvc` over wait-free `rtrb` SPSC rings.
    /// Hard RT-safe: **0 allocations, 0 locks, 0 syscalls**.
    pub fn process_rt_stereo_inplace(&mut self, samples: &mut [f32], rvc_active: bool) {
        if !rvc_active {
            let stale = self.from_worker_rx.slots();
            if stale > 0
                && let Ok(chunk) = self.from_worker_rx.read_chunk(stale)
            {
                chunk.commit_all();
            }
            if self.wet_mix > 0.0 {
                for frame in samples.chunks_exact_mut(2) {
                    self.wet_mix = (self.wet_mix - (1.0 / 64.0)).max(0.0);
                    let dry_scale = 1.0 - self.wet_mix * 0.1;
                    frame[0] *= dry_scale;
                    frame[1] *= dry_scale;
                }
            }
            return;
        }

        for frame in samples.chunks_exact(2) {
            let mono = f32::midpoint(frame[0], frame[1]);
            let _ = self.to_worker_tx.push(mono);
        }

        let frames_needed = samples.len() / 2;
        if self.from_worker_rx.slots() >= frames_needed {
            for frame in samples.chunks_exact_mut(2) {
                let rvc_s = self.from_worker_rx.pop().unwrap_or(0.0);
                self.wet_mix = (self.wet_mix + (1.0 / 64.0)).min(1.0);
                let dry_l = frame[0];
                let dry_r = frame[1];
                frame[0] = dry_l * (1.0 - self.wet_mix) + rvc_s * self.wet_mix;
                frame[1] = dry_r * (1.0 - self.wet_mix) + rvc_s * self.wet_mix;
            }
        }
    }
}

/// Pluggable neural synthesis backend (supports live `ort::Session` ONNX graphs and deterministic CI test backends).
pub trait RvcNeuralBackend: Send {
    fn provider_label(&self) -> &str;

    /// Converts a `16 kHz` `ContentVec` context slice + `48 kHz` target window (`WIN_SAMPLES_48K`) and F0 contour (`Hz`)
    /// into `WIN_SAMPLES_48K` synthesized `48 kHz` vocal samples.
    fn infer_window_48k(
        &mut self,
        context_16k: &[f32],
        input_win_48k: &[f32],
        f0_hz: f32,
        pitch_shift_semitones: f32,
        out_48k: &mut [f32],
    ) -> Result<(), String>;
}

/// Core 3-Mode Streaming RVC DSP Processor (Methods A, B, and C).
pub struct RvcStreamDspProcessor {
    method: RvcStreamingMethod,
    pitch_shift_st: f32,
    sibilant_mix: f32,

    input_staging_48k: Vec<f32>,
    context_ring_16k: Vec<f32>,
    agc_win_48k: Vec<f32>,
    synth_win_48k: Vec<f32>,
    sola_prev_tail_48k: Vec<f32>,
    clean_aligned_48k: Vec<f32>,
    hf_scratch_48k: Vec<f32>,
    hop_out_48k: Vec<f32>,
    has_sola_tail: bool,

    agc_gain: f32,
    hangover_hops_left: u32,
    last_voiced_f0_hz: f32,
    unvoiced_gap_hops: u32,

    sibilant_hp1: BiquadState,
    sibilant_hp2: BiquadState,
    sibilant_hp_coeffs: BiquadCoeffs,
    expander_env: f32,
}

impl RvcStreamDspProcessor {
    #[must_use]
    pub fn new(
        method: RvcStreamingMethod,
        pitch_shift_st: f32,
        sibilant_high_freq_mix_pct: f32,
    ) -> Self {
        Self {
            method,
            pitch_shift_st: pitch_shift_st.clamp(-12.0, 12.0),
            sibilant_mix: (sibilant_high_freq_mix_pct / 100.0).clamp(0.0, 1.0),
            input_staging_48k: Vec::with_capacity(
                WIN_SAMPLES_48K + LOOKAHEAD_B_48K + HOP_SAMPLES_48K,
            ),
            context_ring_16k: vec![0.0; CONTEXT_16K_LEN],
            agc_win_48k: vec![0.0; WIN_SAMPLES_48K],
            synth_win_48k: vec![0.0; WIN_SAMPLES_48K],
            sola_prev_tail_48k: vec![0.0; SOLA_OVERLAP_48K + SOLA_SEARCH_48K],
            clean_aligned_48k: vec![0.0; HOP_SAMPLES_48K],
            hf_scratch_48k: vec![0.0; HOP_SAMPLES_48K],
            hop_out_48k: vec![0.0; HOP_SAMPLES_48K],
            has_sola_tail: false,
            agc_gain: 1.0,
            hangover_hops_left: 0,
            last_voiced_f0_hz: 0.0,
            unvoiced_gap_hops: 0,
            sibilant_hp1: BiquadState::default(),
            sibilant_hp2: BiquadState::default(),
            sibilant_hp_coeffs: BiquadCoeffs::high_pass(
                u32::try_from(RVC_SR_48K).unwrap_or(48_000),
                3_200.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ),
            expander_env: 0.0,
        }
    }

    pub fn push_and_process(
        &mut self,
        backend: &mut dyn RvcNeuralBackend,
        incoming_48k: &[f32],
        out_pcm_48k: &mut Vec<f32>,
    ) -> Result<usize, String> {
        self.input_staging_48k.extend_from_slice(incoming_48k);
        let required = match self.method {
            RvcStreamingMethod::MethodBLookaheadHd => WIN_SAMPLES_48K + LOOKAHEAD_B_48K,
            RvcStreamingMethod::MethodAFastCausalSola
            | RvcStreamingMethod::MethodCConsonantPreserving => WIN_SAMPLES_48K,
        };

        let mut hops_run = 0_usize;
        while self.input_staging_48k.len() >= required {
            self.process_single_hop(backend, out_pcm_48k)?;
            self.input_staging_48k.drain(..HOP_SAMPLES_48K);
            hops_run += 1;
        }
        Ok(hops_run)
    }

    fn process_single_hop(
        &mut self,
        backend: &mut dyn RvcNeuralBackend,
        out_pcm_48k: &mut Vec<f32>,
    ) -> Result<(), String> {
        let active_slice = &self.input_staging_48k[..WIN_SAMPLES_48K];
        let rms = compute_rms(active_slice);
        let speech_active = if rms > 0.007 {
            self.hangover_hops_left = 8;
            true
        } else if self.hangover_hops_left > 0 {
            self.hangover_hops_left -= 1;
            true
        } else {
            false
        };

        if rms > 0.012 {
            let target_agc = (0.16 / rms).clamp(0.5, 3.2);
            self.agc_gain += 0.22 * (target_agc - self.agc_gain);
        }

        let context_feed_len = if self.method == RvcStreamingMethod::MethodBLookaheadHd {
            HOP_SAMPLES_48K + LOOKAHEAD_B_48K
        } else {
            HOP_SAMPLES_48K
        };
        let decimated_new = decimate_48k_to_16k(&self.input_staging_48k[..context_feed_len]);
        let keep = self
            .context_ring_16k
            .len()
            .saturating_sub(decimated_new.len());
        self.context_ring_16k.copy_within(decimated_new.len().., 0);
        self.context_ring_16k[keep..].copy_from_slice(&decimated_new);

        let raw_f0 = estimate_autocorr_f0_48k(&self.input_staging_48k[..WIN_SAMPLES_48K]);
        let effective_f0 = if raw_f0 > 55.0 {
            self.last_voiced_f0_hz = raw_f0;
            self.unvoiced_gap_hops = 0;
            raw_f0
        } else if self.method == RvcStreamingMethod::MethodBLookaheadHd
            && self.last_voiced_f0_hz > 55.0
            && self.unvoiced_gap_hops < 2
        {
            self.unvoiced_gap_hops += 1;
            self.last_voiced_f0_hz
        } else {
            0.0
        };

        if speech_active {
            for (dst, &src) in self
                .agc_win_48k
                .iter_mut()
                .zip(&self.input_staging_48k[..WIN_SAMPLES_48K])
            {
                *dst = (src * self.agc_gain).clamp(-1.0, 1.0);
            }
            backend.infer_window_48k(
                &self.context_ring_16k,
                &self.agc_win_48k,
                effective_f0,
                self.pitch_shift_st,
                &mut self.synth_win_48k,
            )?;
            let inv_agc = (1.0 / self.agc_gain).clamp(0.35, 1.6);
            for s in &mut self.synth_win_48k {
                *s *= inv_agc;
            }
        } else {
            self.synth_win_48k.fill(0.0);
        }

        let aligned_start = self.apply_sola_overlap_into_hop(speech_active);

        if self.method == RvcStreamingMethod::MethodCConsonantPreserving {
            self.clean_aligned_48k.copy_from_slice(
                &self.input_staging_48k[aligned_start..aligned_start + HOP_SAMPLES_48K],
            );
            self.apply_method_c_sibilant_and_expander();
        }

        out_pcm_48k.extend_from_slice(&self.hop_out_48k);
        Ok(())
    }

    fn apply_sola_overlap_into_hop(&mut self, speech_active: bool) -> usize {
        let hop_start_base = WIN_SAMPLES_48K - HOP_SAMPLES_48K - SOLA_OVERLAP_48K;
        let best_offset = if self.has_sola_tail && speech_active {
            find_sola_best_offset(
                &self.sola_prev_tail_48k[..SOLA_OVERLAP_48K],
                &self.synth_win_48k[hop_start_base.saturating_sub(SOLA_SEARCH_48K / 2)..],
                SOLA_OVERLAP_48K,
                SOLA_SEARCH_48K,
            )
        } else {
            SOLA_SEARCH_48K / 2
        };

        let aligned_start = hop_start_base
            .saturating_sub(SOLA_SEARCH_48K / 2)
            .saturating_add(best_offset)
            .min(WIN_SAMPLES_48K - HOP_SAMPLES_48K - SOLA_OVERLAP_48K);

        if self.has_sola_tail {
            for i in 0..SOLA_OVERLAP_48K {
                #[allow(clippy::cast_precision_loss)]
                let fade_in = 0.5
                    * (1.0 - (std::f32::consts::PI * (i as f32 / SOLA_OVERLAP_48K as f32)).cos());
                let fade_out = 1.0 - fade_in;
                self.hop_out_48k[i] = self.sola_prev_tail_48k[i] * fade_out
                    + self.synth_win_48k[aligned_start + i] * fade_in;
            }
            let rem = HOP_SAMPLES_48K - SOLA_OVERLAP_48K;
            self.hop_out_48k[SOLA_OVERLAP_48K..].copy_from_slice(
                &self.synth_win_48k
                    [aligned_start + SOLA_OVERLAP_48K..aligned_start + SOLA_OVERLAP_48K + rem],
            );
        } else {
            self.hop_out_48k.copy_from_slice(
                &self.synth_win_48k[aligned_start..aligned_start + HOP_SAMPLES_48K],
            );
            self.has_sola_tail = true;
        }

        let next_tail_start = aligned_start + HOP_SAMPLES_48K;
        let avail_tail = (WIN_SAMPLES_48K - next_tail_start).min(SOLA_OVERLAP_48K);
        self.sola_prev_tail_48k.fill(0.0);
        self.sola_prev_tail_48k[..avail_tail]
            .copy_from_slice(&self.synth_win_48k[next_tail_start..next_tail_start + avail_tail]);
        aligned_start
    }

    fn apply_method_c_sibilant_and_expander(&mut self) {
        const EXPANDER_THRESH: f32 = 0.012;
        let mut hf_sq = 0.0_f32;
        let mut full_sq = 0.0_f32;

        for i in 0..HOP_SAMPLES_48K {
            let c = self.clean_aligned_48k[i];
            let s1 = self.sibilant_hp1.process(c, &self.sibilant_hp_coeffs);
            let s2 = self.sibilant_hp2.process(s1, &self.sibilant_hp_coeffs);
            self.hf_scratch_48k[i] = s2;
            hf_sq += s2 * s2;
            full_sq += c * c;
        }

        let hf_ratio = if full_sq > 1e-7 {
            (hf_sq / full_sq).sqrt().clamp(0.0, 1.0)
        } else {
            0.0
        };
        let consonant_gate = ((hf_ratio - 0.22) * 2.4).clamp(0.15, 1.0) * self.sibilant_mix;

        for i in 0..HOP_SAMPLES_48K {
            let mixed = self.hop_out_48k[i] + self.hf_scratch_48k[i] * consonant_gate;
            let abs_m = mixed.abs();
            let alpha = if abs_m > self.expander_env {
                0.03
            } else {
                0.0008
            };
            self.expander_env += alpha * (abs_m - self.expander_env);

            let exp_gain = if self.expander_env >= EXPANDER_THRESH {
                1.0
            } else {
                let ratio = (self.expander_env / EXPANDER_THRESH).max(1e-4);
                ratio.powi(2).max(0.04)
            };
            self.hop_out_48k[i] = (mixed * exp_gain).clamp(-0.95, 0.95);
        }
    }
}

fn find_sola_best_offset(
    prev_tail: &[f32],
    cand_region: &[f32],
    overlap_len: usize,
    search_len: usize,
) -> usize {
    let max_off = cand_region
        .len()
        .saturating_sub(overlap_len)
        .min(search_len);
    if max_off == 0 {
        return 0;
    }

    let mut tail_e = 0.0_f32;
    for &v in &prev_tail[..overlap_len.min(prev_tail.len())] {
        tail_e += v * v;
    }
    if tail_e < 1e-8 {
        return max_off / 2;
    }

    let mut best_off = max_off / 2;
    let mut best_corr = f32::MIN;
    for off in (0..=max_off).step_by(2) {
        let mut dot = 0.0_f32;
        let mut cand_e = 0.0_f32;
        for i in (0..overlap_len).step_by(2) {
            let a = prev_tail[i];
            let b = cand_region[off + i];
            dot += a * b;
            cand_e += b * b;
        }
        let norm = (tail_e * cand_e).sqrt().max(1e-7);
        let corr = dot / norm;
        if corr > best_corr {
            best_corr = corr;
            best_off = off;
        }
    }
    best_off
}

fn decimate_48k_to_16k(samples_48k: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(samples_48k.len() / 3);
    for tri in samples_48k.chunks_exact(3) {
        out.push((tri[0] + tri[1] * 2.0 + tri[2]) * 0.25);
    }
    out
}

fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    #[allow(clippy::cast_precision_loss)]
    (sum_sq / samples.len() as f32).sqrt()
}

fn estimate_autocorr_f0_48k(win_48k: &[f32]) -> f32 {
    let mut dec = [0.0_f32; 512];
    let usable = (win_48k.len() / 4).min(dec.len());
    let mut energy = 0.0_f32;
    for (i, slot) in dec.iter_mut().take(usable).enumerate() {
        let b = i * 4;
        let s = (win_48k[b] + win_48k[b + 1] + win_48k[b + 2] + win_48k[b + 3]) * 0.25;
        *slot = s;
        energy += s * s;
    }
    if energy < 1e-4 || usable < 260 {
        return 0.0;
    }
    let mut best_lag = 0_usize;
    let mut best_score = 0.35_f32;
    for lag in 28..=150 {
        let mut dot = 0.0_f32;
        let mut e0 = 0.0_f32;
        let mut e1 = 0.0_f32;
        for i in 0..110 {
            let a = dec[i];
            let b = dec[i + lag];
            dot += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let score = dot / (e0 * e1).sqrt().max(1e-7);
        if score > best_score {
            best_score = score;
            best_lag = lag;
        }
    }
    if best_lag == 0 {
        0.0
    } else {
        #[allow(clippy::cast_precision_loss)]
        {
            12_000.0 / best_lag as f32
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHarmonicRvcBackend;

    impl RvcNeuralBackend for MockHarmonicRvcBackend {
        fn provider_label(&self) -> &'static str {
            "MockCPU"
        }

        fn infer_window_48k(
            &mut self,
            _context_16k: &[f32],
            input_win_48k: &[f32],
            _f0_hz: f32,
            _pitch_shift_semitones: f32,
            out_48k: &mut [f32],
        ) -> Result<(), String> {
            let mut lp = 0.0_f32;
            for (dst, &src) in out_48k.iter_mut().zip(input_win_48k) {
                lp += 0.18 * (src - lp);
                *dst = lp;
            }
            Ok(())
        }
    }

    #[test]
    fn rvc_streaming_methods_a_b_and_c_preserve_continuity_and_method_c_injects_sibilants() {
        let mut backend = MockHarmonicRvcBackend;
        let total = 48_000 * 4 / 10;
        let mut input = Vec::with_capacity(total);
        for i in 0..total {
            #[allow(clippy::cast_precision_loss)]
            let t = i as f32 / 48_000.0;
            let vowel = (2.0 * std::f32::consts::PI * 200.0 * t).sin() * 0.20;
            let sibilant = (2.0 * std::f32::consts::PI * 6_500.0 * t).sin() * 0.22;
            input.push(vowel + sibilant);
        }

        let mut dsp_a =
            RvcStreamDspProcessor::new(RvcStreamingMethod::MethodAFastCausalSola, 0.0, 0.0);
        let mut out_a = Vec::new();
        dsp_a
            .push_and_process(&mut backend, &input, &mut out_a)
            .expect("method A");
        assert!(out_a.len() >= HOP_SAMPLES_48K);

        let mut dsp_b =
            RvcStreamDspProcessor::new(RvcStreamingMethod::MethodBLookaheadHd, 2.0, 0.0);
        let mut out_b = Vec::new();
        dsp_b
            .push_and_process(&mut backend, &input, &mut out_b)
            .expect("method B");
        assert!(out_b.len() >= HOP_SAMPLES_48K);

        let mut dsp_c =
            RvcStreamDspProcessor::new(RvcStreamingMethod::MethodCConsonantPreserving, 0.0, 65.0);
        let mut out_c = Vec::new();
        dsp_c
            .push_and_process(&mut backend, &input, &mut out_c)
            .expect("method C");
        assert_eq!(out_c.len(), out_a.len());

        let hp = BiquadCoeffs::high_pass(48_000, 3_500.0, 0.707);
        let mut st_a = BiquadState::default();
        let mut st_c = BiquadState::default();
        let hf_energy_a: f32 = out_a
            .iter()
            .map(|&s| {
                let y = st_a.process(s, &hp);
                y * y
            })
            .sum();
        let hf_energy_c: f32 = out_c
            .iter()
            .map(|&s| {
                let y = st_c.process(s, &hp);
                y * y
            })
            .sum();
        assert!(
            hf_energy_c > hf_energy_a * 2.5,
            "Method C sibilant injection did not boost >3.2 kHz consonants ({hf_energy_c} vs {hf_energy_a})"
        );
    }
}
