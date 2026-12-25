use std::f64::consts::PI;
use std::sync::atomic::Ordering;

use lu_protocol::audio::VoiceEffectKind;
use nnnoiseless::DenoiseState;

use crate::audio::biquad::{BiquadCoeffs, BiquadState, SmoothedStereoEqBank};
use crate::audio::param_block::{AudioMeterAtomics, MicParamBlock};
use crate::audio::yin_pitch::{PITCH_BUF_LEN, PITCH_BUF_MASK, YinPitchTracker, read_hermite};

const ECHO_MAX_LEN: usize = 24_000;
const FORMANT_STAGES: usize = 5;
const RNNOISE_FRAME: usize = DenoiseState::FRAME_SIZE; // 480 samples (10 ms @ 48 kHz)

/// 100% pre-allocated, lock-free, `NaN`-proof Real-Time Studio Microphone DSP,
/// Single-Channel XLR Centerer, `RNNoise` Denoiser, YIN Auto-Tune & Formant Voice Sculptor.
pub struct RtStudioMicDsp {
    sample_rate: u32,
    applied_generation: u64,

    xlr_env_decay: f32,
    left_peak_env: f32,
    right_peak_env: f32,

    hpf_80_coeffs: BiquadCoeffs,
    hpf_80_state: [BiquadState; 2],

    gate_env: f32,
    gate_gain: f32,

    rnnoise_state: Box<DenoiseState<'static>>,
    rnnoise_in_fifo: [f32; RNNOISE_FRAME * 2],
    rnnoise_out_fifo: [f32; RNNOISE_FRAME * 2],
    rnnoise_in_frame: [f32; RNNOISE_FRAME],
    rnnoise_out_frame: [f32; RNNOISE_FRAME],
    rnnoise_in_len: usize,
    rnnoise_out_read: usize,
    rnnoise_out_avail: usize,

    eq_bank: SmoothedStereoEqBank,
    de_esser_detect_coeffs: BiquadCoeffs,
    de_esser_detect_state: BiquadState,
    de_esser_shelf_coeffs: BiquadCoeffs,
    de_esser_shelf_state: [BiquadState; 2],
    de_esser_env: f32,

    comp_rms_sq: f32,
    comp_gain: f32,

    yin: YinPitchTracker,
    pitch_buf: Box<[[f32; PITCH_BUF_LEN]]>,
    echo_buf: Vec<[f32; 2]>,
    write_pos: usize,
    echo_pos: usize,
    grain_phase: f64,
    ring_phase: f64,
    vib_phase: f64,
    hold_counter: i32,
    hold_sample: [f32; 2],
    air_hp_prev_in: [f32; 2],
    air_hp_prev_out: [f32; 2],
    uw_lp_prev_out: [f32; 2],

    formant_coeffs: [BiquadCoeffs; FORMANT_STAGES],
    formant_states: [[BiquadState; FORMANT_STAGES]; 2],
}

impl RtStudioMicDsp {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(16_000);
        #[allow(clippy::cast_precision_loss)]
        let xlr_env_decay = (-1.0_f32 / (sr as f32)).exp();
        Self {
            sample_rate: sr,
            applied_generation: 0,
            xlr_env_decay,
            left_peak_env: 0.0,
            right_peak_env: 0.0,
            hpf_80_coeffs: BiquadCoeffs::high_pass(sr, 80.0, std::f64::consts::FRAC_1_SQRT_2),
            hpf_80_state: [BiquadState::default(); 2],
            gate_env: 0.0,
            gate_gain: 1.0,
            rnnoise_state: DenoiseState::new(),
            rnnoise_in_fifo: [0.0; RNNOISE_FRAME * 2],
            rnnoise_out_fifo: [0.0; RNNOISE_FRAME * 2],
            rnnoise_in_frame: [0.0; RNNOISE_FRAME],
            rnnoise_out_frame: [0.0; RNNOISE_FRAME],
            rnnoise_in_len: 0,
            rnnoise_out_read: 0,
            rnnoise_out_avail: 0,
            eq_bank: SmoothedStereoEqBank::new(sr),
            de_esser_detect_coeffs: BiquadCoeffs::band_pass(sr, 6_200.0, 2.0),
            de_esser_detect_state: BiquadState::default(),
            de_esser_shelf_coeffs: BiquadCoeffs::high_shelf(sr, 5_500.0, -6.0),
            de_esser_shelf_state: [BiquadState::default(); 2],
            de_esser_env: 0.0,
            comp_rms_sq: 0.0,
            comp_gain: 1.0,
            yin: YinPitchTracker::new(sr),
            pitch_buf: vec![[0.0; PITCH_BUF_LEN]; 2].into_boxed_slice(),
            echo_buf: vec![[0.0; 2]; ECHO_MAX_LEN],
            write_pos: 0,
            echo_pos: 0,
            grain_phase: 0.0,
            ring_phase: 0.0,
            vib_phase: 0.0,
            hold_counter: 0,
            hold_sample: [0.0; 2],
            air_hp_prev_in: [0.0; 2],
            air_hp_prev_out: [0.0; 2],
            uw_lp_prev_out: [0.0; 2],
            formant_coeffs: [BiquadCoeffs::BYPASS; FORMANT_STAGES],
            formant_states: [[BiquadState::default(); FORMANT_STAGES]; 2],
        }
    }

    fn sync_params_if_changed(&mut self, params: &MicParamBlock) {
        let current_gen = params.generation.load(Ordering::Acquire);
        if current_gen == self.applied_generation {
            return;
        }
        self.applied_generation = current_gen;

        let active = params.profile_enabled.load(Ordering::Relaxed);
        let bands = params.snapshot_bands();
        self.eq_bank
            .update_targets(active, 0.0, 0.0, 0.0, &bands, false);

        let effect = params.voice_effect();
        let warmth = f64::from(params.warmth_db.load(Ordering::Relaxed));
        let de_mud = f64::from(params.de_mud_db.load(Ordering::Relaxed));
        let presence = f64::from(params.presence_db.load(Ordering::Relaxed));
        let air = f64::from(params.air_db.load(Ordering::Relaxed));
        self.rebuild_formant_bank(effect, warmth, de_mud, presence, air);
    }

    fn rebuild_formant_bank(
        &mut self,
        kind: VoiceEffectKind,
        warmth: f64,
        de_mud: f64,
        presence: f64,
        air: f64,
    ) {
        let sr = self.sample_rate;
        self.formant_coeffs = match kind {
            VoiceEffectKind::SultryFeminine => [
                BiquadCoeffs::high_pass(sr, 165.0, 0.75),
                BiquadCoeffs::peaking(sr, 560.0, 1.0, 2.4 + warmth * 0.5),
                BiquadCoeffs::peaking(sr, 1_350.0, 1.25, -2.6 + de_mud * 0.4),
                BiquadCoeffs::peaking(sr, 2_750.0, 0.90, 3.8 + presence * 0.5),
                BiquadCoeffs::high_shelf(sr, 6_400.0, 4.8 + air * 0.5),
            ],
            VoiceEffectKind::FemaleAnime | VoiceEffectKind::AnimeSmol => [
                BiquadCoeffs::high_pass(sr, 190.0, 0.78),
                BiquadCoeffs::peaking(sr, 1_300.0, 1.35, -3.6 + de_mud * 0.4),
                BiquadCoeffs::peaking(sr, 2_250.0, 1.10, 1.8),
                BiquadCoeffs::peaking(sr, 3_450.0, 0.95, 4.4 + presence * 0.5),
                BiquadCoeffs::high_shelf(sr, 8_200.0, 3.8 + air * 0.5),
            ],
            VoiceEffectKind::AfroBaritone => [
                BiquadCoeffs::high_pass(sr, 68.0, 0.71),
                BiquadCoeffs::peaking(sr, 128.0, 0.85, 4.8 + warmth * 0.5),
                BiquadCoeffs::peaking(sr, 315.0, 1.25, -3.4 + de_mud * 0.5),
                BiquadCoeffs::peaking(sr, 3_100.0, 0.85, 4.2 + presence * 0.5),
                BiquadCoeffs::high_shelf(sr, 6_500.0, 2.6 + air * 0.5),
            ],
            VoiceEffectKind::HardAutoTune => [
                BiquadCoeffs::high_pass(sr, 115.0, 0.71),
                BiquadCoeffs::peaking(sr, 165.0, 0.90, warmth * 0.6),
                BiquadCoeffs::peaking(sr, 285.0, 1.15, -2.2 + de_mud * 0.5),
                BiquadCoeffs::peaking(sr, 3_600.0, 0.90, 3.6 + presence * 0.5),
                BiquadCoeffs::high_shelf(sr, 8_800.0, 3.2 + air * 0.5),
            ],
            _ => [
                BiquadCoeffs::BYPASS,
                BiquadCoeffs::peaking(sr, 155.0, 0.85, warmth),
                BiquadCoeffs::peaking(sr, 330.0, 1.20, de_mud),
                BiquadCoeffs::peaking(sr, 3_200.0, 0.90, presence),
                BiquadCoeffs::high_shelf(sr, 7_500.0, air),
            ],
        };
    }

    #[allow(clippy::too_many_lines)]
    pub fn process_interleaved_stereo(
        &mut self,
        samples: &mut [f32],
        params: &MicParamBlock,
        meters: &AudioMeterAtomics,
    ) {
        self.sync_params_if_changed(params);

        let mut in_peak = 0.0_f32;
        let mut xlr_mode = 0_u8;

        for frame in samples.chunks_exact_mut(2) {
            let mut l = if frame[0].is_finite() { frame[0] } else { 0.0 };
            let mut r = if frame[1].is_finite() { frame[1] } else { 0.0 };
            let abs_l = l.abs();
            let abs_r = r.abs();

            self.left_peak_env = abs_l.max(self.left_peak_env * self.xlr_env_decay);
            self.right_peak_env = abs_r.max(self.right_peak_env * self.xlr_env_decay);
            if self.left_peak_env < 1e-6 {
                self.left_peak_env = 0.0;
            }
            if self.right_peak_env < 1e-6 {
                self.right_peak_env = 0.0;
            }

            if self.left_peak_env > 0.0003
                && (self.right_peak_env < 0.00015
                    || (self.left_peak_env > self.right_peak_env * 10.0
                        && self.right_peak_env < 0.005))
            {
                r = l;
                xlr_mode = 1;
            } else if self.right_peak_env > 0.0003
                && (self.left_peak_env < 0.00015
                    || (self.right_peak_env > self.left_peak_env * 10.0
                        && self.left_peak_env < 0.005))
            {
                l = r;
                xlr_mode = 2;
            }

            in_peak = in_peak.max(l.abs()).max(r.abs());
            frame[0] = l;
            frame[1] = r;
        }
        meters.mic_input_peak.store(in_peak, Ordering::Relaxed);
        meters
            .xlr_centered_channel
            .store(xlr_mode, Ordering::Relaxed);

        if !params.profile_enabled.load(Ordering::Relaxed) {
            meters.mic_output_peak.store(in_peak, Ordering::Relaxed);
            return;
        }

        let gain_lin = 10.0_f32.powf(params.mic_gain_db.load(Ordering::Relaxed) / 20.0);
        let hpf_on = params.high_pass_80hz.load(Ordering::Relaxed);
        let gate_on = params.noise_gate_enabled.load(Ordering::Relaxed);
        let gate_thresh =
            10.0_f32.powf(params.noise_gate_threshold_db.load(Ordering::Relaxed) / 20.0);
        let rnnoise_on = params.rnnoise_enabled.load(Ordering::Relaxed);

        let mut min_gate_gain = 1.0_f32;
        for frame in samples.chunks_exact_mut(2) {
            let mut l = frame[0] * gain_lin;
            let mut r = frame[1] * gain_lin;
            if hpf_on {
                l = self.hpf_80_state[0].process(l, &self.hpf_80_coeffs);
                r = self.hpf_80_state[1].process(r, &self.hpf_80_coeffs);
            }
            if gate_on {
                let peak = l.abs().max(r.abs());
                let coeff = if peak > self.gate_env { 0.02 } else { 0.0004 };
                self.gate_env += coeff * (peak - self.gate_env);
                if self.gate_env < 1e-12 {
                    self.gate_env = 0.0;
                }
                let target_g = if self.gate_env >= gate_thresh {
                    1.0
                } else {
                    (self.gate_env / gate_thresh.max(1e-6)).powi(2).max(0.03)
                };
                self.gate_gain += 0.004 * (target_g - self.gate_gain);
                min_gate_gain = min_gate_gain.min(self.gate_gain);
                l *= self.gate_gain;
                r *= self.gate_gain;
            }
            frame[0] = l;
            frame[1] = r;
        }
        let gate_att_db = -20.0 * min_gate_gain.max(1e-4).log10();
        meters
            .gate_attenuation_db
            .store(gate_att_db, Ordering::Relaxed);

        if rnnoise_on {
            self.process_rnnoise_stereo_inplace(samples);
        } else {
            self.rnnoise_in_len = 0;
            self.rnnoise_out_avail = 0;
            self.rnnoise_out_read = 0;
        }

        self.eq_bank.process_interleaved_stereo(samples);
        self.process_voice_and_dynamics(samples, params, meters);
    }

    fn process_rnnoise_stereo_inplace(&mut self, samples: &mut [f32]) {
        for frame in samples.chunks_exact_mut(2) {
            let mono = f32::midpoint(frame[0], frame[1]).clamp(-1.0, 1.0) * 32_767.0;
            if self.rnnoise_in_len < self.rnnoise_in_fifo.len() {
                self.rnnoise_in_fifo[self.rnnoise_in_len] = mono;
                self.rnnoise_in_len += 1;
            }

            if self.rnnoise_in_len >= RNNOISE_FRAME {
                self.rnnoise_in_frame
                    .copy_from_slice(&self.rnnoise_in_fifo[..RNNOISE_FRAME]);
                self.rnnoise_in_fifo
                    .copy_within(RNNOISE_FRAME..self.rnnoise_in_len, 0);
                self.rnnoise_in_len -= RNNOISE_FRAME;

                self.rnnoise_state
                    .process_frame(&mut self.rnnoise_out_frame, &self.rnnoise_in_frame);

                for &s in &self.rnnoise_out_frame {
                    if self.rnnoise_out_avail < self.rnnoise_out_fifo.len() {
                        let write_idx = (self.rnnoise_out_read + self.rnnoise_out_avail)
                            % self.rnnoise_out_fifo.len();
                        self.rnnoise_out_fifo[write_idx] = (s / 32_767.0).clamp(-1.2, 1.2);
                        self.rnnoise_out_avail += 1;
                    }
                }
            }

            if self.rnnoise_out_avail > 0 {
                let clean = self.rnnoise_out_fifo[self.rnnoise_out_read];
                self.rnnoise_out_read = (self.rnnoise_out_read + 1) % self.rnnoise_out_fifo.len();
                self.rnnoise_out_avail -= 1;
                frame[0] = clean;
                frame[1] = clean;
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn process_voice_and_dynamics(
        &mut self,
        samples: &mut [f32],
        params: &MicParamBlock,
        meters: &AudioMeterAtomics,
    ) {
        let kind = params.voice_effect();
        let base_st = params.pitch_semitones.load(Ordering::Relaxed);
        let autotune_amt =
            (params.auto_tune_amount_pct.load(Ordering::Relaxed) / 100.0).clamp(0.0, 1.0);
        let chromatic = params.auto_tune_chromatic.load(Ordering::Relaxed);
        let ring_mix = (params.robot_ring_mod_pct.load(Ordering::Relaxed) / 100.0).clamp(0.0, 1.0);
        let vib_depth = (params.alien_vibrato_pct.load(Ordering::Relaxed) / 100.0).clamp(0.0, 1.0);
        let crush_amt = (params.radio_crush_pct.load(Ordering::Relaxed) / 100.0).clamp(0.0, 1.0);
        let echo_mix = (params.cave_echo_pct.load(Ordering::Relaxed) / 100.0).clamp(0.0, 1.0);
        let de_ess_amt =
            (params.de_esser_amount_pct.load(Ordering::Relaxed) / 100.0).clamp(0.0, 1.0);
        let comp_on = params.compressor_enabled.load(Ordering::Relaxed);

        let sr_f = f64::from(self.sample_rate);
        let active_grain_len = if autotune_amt > 0.05 {
            1_024.0
        } else {
            1_720.0
        };
        #[allow(clippy::cast_possible_wrap)]
        let pitch_hop = (self.sample_rate / 120).max(192) as i32;
        let ring_inc = (2.0 * PI * 70.0) / sr_f;
        let vib_inc = (2.0 * PI * 6.0) / sr_f;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let echo_delay = ((sr_f
            * if kind == VoiceEffectKind::HardAutoTune {
                0.075
            } else {
                0.125
            }) as usize)
            .clamp(1, ECHO_MAX_LEN - 1);
        #[allow(clippy::cast_possible_truncation)]
        let decimate_factor = 1 + (crush_amt * 9.0) as i32;
        let quant_steps = if crush_amt > 0.01 {
            2.0_f32.powf(12.0 - crush_amt * 8.0)
        } else {
            0.0
        };
        #[allow(clippy::cast_possible_truncation)]
        let air_hp_alpha = (1.0 / (1.0 + (2.0 * PI * 4_800.0 / sr_f))) as f32;
        #[allow(clippy::cast_possible_truncation)]
        let uw_alpha = ((2.0 * PI * 330.0 / sr_f) / (1.0 + (2.0 * PI * 330.0 / sr_f))) as f32;

        let mut out_peak = 0.0_f32;
        let mut energy_acc = 0.0_f32;
        let mut max_comp_gr_db = 0.0_f32;
        let frame_count = (samples.len() / 2).max(1);
        let observed = meters.observer_count.load(Ordering::Relaxed) > 0;

        for frame in samples.chunks_exact_mut(2) {
            let mono_in = f32::midpoint(frame[0], frame[1]);
            let auto_shift =
                self.yin
                    .step_sample(mono_in, autotune_amt, chromatic, pitch_hop, observed);

            let sib_energy = self
                .de_esser_detect_state
                .process(mono_in, &self.de_esser_detect_coeffs)
                .abs();
            self.de_esser_env += 0.02 * (sib_energy - self.de_esser_env);
            if self.de_esser_env < 1e-12 {
                self.de_esser_env = 0.0;
            }
            let de_ess_wet = ((self.de_esser_env - 0.04) * 6.0 * de_ess_amt).clamp(0.0, 1.0);

            let total_st = (base_st + auto_shift).clamp(-14.0, 14.0);
            let use_pitch = total_st.abs() > 0.04 || autotune_amt > 0.01;
            let pitch_ratio = if use_pitch {
                2.0_f64.powf(f64::from(total_st) / 12.0)
            } else {
                1.0
            };
            let grain_rate = (1.0 - pitch_ratio) / active_grain_len;

            let mut vib_offset = 0.0;
            if vib_depth > 0.005 {
                vib_offset =
                    f64::midpoint(1.0, self.vib_phase.sin()) * f64::from(vib_depth * 200.0);
                self.vib_phase += vib_inc;
                if self.vib_phase > 2.0 * PI {
                    self.vib_phase -= 2.0 * PI;
                }
            }

            let mut carrier = 1.0_f32;
            if ring_mix > 0.005 {
                #[allow(clippy::cast_possible_truncation)]
                {
                    carrier = self.ring_phase.sin() as f32;
                }
                self.ring_phase += ring_inc;
                if self.ring_phase > 2.0 * PI {
                    self.ring_phase -= 2.0 * PI;
                }
            }

            let mut update_crush = false;
            if crush_amt > 0.01 {
                if self.hold_counter <= 0 {
                    update_crush = true;
                    self.hold_counter = decimate_factor;
                }
                self.hold_counter -= 1;
            }

            let ph_a = self.grain_phase;
            let mut ph_b = ph_a + 0.5;
            if ph_b >= 1.0 {
                ph_b -= 1.0;
            }
            #[allow(clippy::cast_possible_truncation)]
            let win_a = (0.5 * (1.0 - (2.0 * PI * ph_a).cos())) as f32;
            #[allow(clippy::cast_possible_truncation)]
            let win_b = (0.5 * (1.0 - (2.0 * PI * ph_b).cos())) as f32;
            #[allow(clippy::cast_precision_loss)]
            let wp = self.write_pos as f64;
            let read_a = wp - (ph_a * active_grain_len + vib_offset + 2.0);
            let read_b = wp - (ph_b * active_grain_len + vib_offset + 2.0);
            let read_echo_idx = (self.echo_pos + ECHO_MAX_LEN - echo_delay) % ECHO_MAX_LEN;

            for (ch, sample_ref) in frame.iter_mut().enumerate() {
                let mut s = *sample_ref;
                if de_ess_wet > 0.001 {
                    let tamed =
                        self.de_esser_shelf_state[ch].process(s, &self.de_esser_shelf_coeffs);
                    s = s * (1.0 - de_ess_wet) + tamed * de_ess_wet;
                }

                self.pitch_buf[ch][self.write_pos] = s.clamp(-1.5, 1.5);
                let mut y = if use_pitch || vib_depth > 0.005 {
                    let s_a = read_hermite(&self.pitch_buf[ch], read_a);
                    let s_b = read_hermite(&self.pitch_buf[ch], read_b);
                    s_a * win_a + s_b * win_b
                } else {
                    s
                };

                for stg in 0..FORMANT_STAGES {
                    y = self.formant_states[ch][stg].process(y, &self.formant_coeffs[stg]);
                }

                match kind {
                    VoiceEffectKind::SultryFeminine => {
                        let mut air =
                            air_hp_alpha * (self.air_hp_prev_out[ch] + y - self.air_hp_prev_in[ch]);
                        if air.abs() < 1e-12 {
                            air = 0.0;
                        }
                        self.air_hp_prev_in[ch] = y;
                        self.air_hp_prev_out[ch] = air;
                        y = y * 1.06 + (air * 2.4).tanh() * 0.22;
                    }
                    VoiceEffectKind::FemaleAnime | VoiceEffectKind::AnimeSmol => {
                        let mut air =
                            air_hp_alpha * (self.air_hp_prev_out[ch] + y - self.air_hp_prev_in[ch]);
                        if air.abs() < 1e-12 {
                            air = 0.0;
                        }
                        self.air_hp_prev_in[ch] = y;
                        self.air_hp_prev_out[ch] = air;
                        y = y * 1.05 + (air * 1.8).tanh() * 0.14;
                    }
                    VoiceEffectKind::AfroBaritone => {
                        let wd = y * 1.22;
                        y = wd - 0.12 * wd * wd.abs() + 0.04 * wd * wd;
                    }
                    VoiceEffectKind::UnderwaterWall => {
                        self.uw_lp_prev_out[ch] += uw_alpha * (y - self.uw_lp_prev_out[ch]);
                        if self.uw_lp_prev_out[ch].abs() < 1e-12 {
                            self.uw_lp_prev_out[ch] = 0.0;
                        }
                        y = self.uw_lp_prev_out[ch] * 1.8;
                    }
                    _ => {}
                }

                if ring_mix > 0.005 {
                    let mod_s = y * carrier * 1.3;
                    y = y * (1.0 - ring_mix) + mod_s * ring_mix;
                }
                if crush_amt > 0.01 {
                    if update_crush {
                        let mut driven = y * (1.0 + crush_amt * 3.2);
                        driven /= 1.0 + driven.abs();
                        if quant_steps > 1.0 {
                            driven = (driven * quant_steps).round() / quant_steps;
                        }
                        self.hold_sample[ch] = driven;
                    }
                    y = self.hold_sample[ch];
                }
                if echo_mix > 0.005 {
                    let delayed = self.echo_buf[read_echo_idx][ch];
                    let fb = if kind == VoiceEffectKind::HardAutoTune {
                        0.24
                    } else {
                        0.42
                    };
                    let mixed = y + delayed * echo_mix * 0.68;
                    self.echo_buf[self.echo_pos][ch] = (y + delayed * fb).clamp(-1.0, 1.0);
                    y = mixed;
                }

                *sample_ref = y;
            }

            let linked_sq = f32::midpoint(frame[0] * frame[0], frame[1] * frame[1]);
            self.comp_rms_sq += 0.002 * (linked_sq - self.comp_rms_sq);
            if self.comp_rms_sq < 1e-15 {
                self.comp_rms_sq = 0.0;
            }
            if comp_on {
                let rms = self.comp_rms_sq.max(0.0).sqrt();
                let thresh = 0.14_f32;
                let target_cg = if rms > thresh {
                    let over_db = 20.0 * (rms / thresh).log10();
                    let gr_db = over_db * 0.66;
                    max_comp_gr_db = max_comp_gr_db.max(gr_db);
                    10.0_f32.powf(-gr_db / 20.0) * 1.18
                } else {
                    1.18
                };
                let c_alpha = if target_cg < self.comp_gain {
                    0.004
                } else {
                    0.0005
                };
                self.comp_gain += c_alpha * (target_cg - self.comp_gain);
                frame[0] *= self.comp_gain;
                frame[1] *= self.comp_gain;
            }

            for sample_ref in frame.iter_mut() {
                let y = brickwall_limit_minus_0_5_dbfs(*sample_ref);
                *sample_ref = y;
                out_peak = out_peak.max(y.abs());
                energy_acc += y * y;
            }

            if use_pitch || vib_depth > 0.005 {
                self.grain_phase += grain_rate;
                self.grain_phase = self.grain_phase.rem_euclid(1.0);
            }
            self.write_pos = (self.write_pos + 1) & PITCH_BUF_MASK;
            if echo_mix > 0.005 {
                self.echo_pos = (self.echo_pos + 1) % ECHO_MAX_LEN;
            }
        }

        #[allow(clippy::cast_precision_loss)]
        let rms_out = (energy_acc / (frame_count * 2) as f32).sqrt();
        meters.mic_output_peak.store(out_peak, Ordering::Relaxed);
        meters.mic_rms.store(rms_out, Ordering::Relaxed);
        meters
            .compressor_gr_db
            .store(max_comp_gr_db, Ordering::Relaxed);
        meters
            .detected_pitch_hz
            .store(self.yin.last_detected_f0_hz, Ordering::Relaxed);
        meters
            .auto_tune_shift_st
            .store(self.yin.smoothed_autotune_st, Ordering::Relaxed);
    }
}

#[inline]
fn brickwall_limit_minus_0_5_dbfs(x: f32) -> f32 {
    const CEIL: f32 = 0.944_06;
    if !x.is_finite() {
        return 0.0;
    }
    let abs_x = x.abs();
    if abs_x <= 0.78 {
        return x;
    }
    let knee = 0.78 + 0.164_06 * ((abs_x - 0.78) / (0.164_06 + (abs_x - 0.78)));
    x.signum() * knee.min(CEIL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lu_protocol::audio::StudioMicProfile;

    #[test]
    fn single_channel_minifuse_left_xlr_centers_to_full_amplitude_dual_mono() {
        let mut dsp = RtStudioMicDsp::new(48_000);
        let params = MicParamBlock::default();
        let mut prof = StudioMicProfile::default_for("minifuse", "MiniFuse 1");
        prof.enabled = false;
        params.apply_profile(true, false, &prof);
        let meters = AudioMeterAtomics::default();

        let mut buf = vec![0.0_f32; 512 * 2];
        for f in 0..512 {
            #[allow(clippy::cast_precision_loss)]
            let s = (2.0 * std::f32::consts::PI * 200.0 * (f as f32 / 48_000.0)).sin() * 0.5;
            buf[f * 2] = s;
            buf[f * 2 + 1] = 0.0;
        }
        dsp.process_interleaved_stereo(&mut buf, &params, &meters);

        assert_eq!(meters.xlr_centered_channel.load(Ordering::Relaxed), 1);
        for f in 16..512 {
            assert!(
                (buf[f * 2] - buf[f * 2 + 1]).abs() < 1e-6,
                "Right channel was not centered at frame {f}"
            );
        }
    }

    #[test]
    fn yin_autotune_detects_220hz_and_brickwall_limiter_clamps_hot_peaks() {
        let mut dsp = RtStudioMicDsp::new(48_000);
        let params = MicParamBlock::default();
        let mut prof = StudioMicProfile::default_for("mic", "Studio Mic");
        prof.apply_voice_effect_preset(VoiceEffectKind::HardAutoTune);
        prof.mic_gain_db = 18.0;
        params.apply_profile(true, false, &prof);
        let meters = AudioMeterAtomics::default();

        let frames = 4_800_usize;
        let mut buf = vec![0.0_f32; frames * 2];
        for f in 0..frames {
            #[allow(clippy::cast_precision_loss)]
            let t = f as f32 / 48_000.0;
            let s = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 0.6;
            buf[f * 2] = s;
            buf[f * 2 + 1] = s;
        }
        dsp.process_interleaved_stereo(&mut buf, &params, &meters);

        let f0 = meters.detected_pitch_hz.load(Ordering::Relaxed);
        assert!(
            (f0 - 220.0).abs() < 6.0,
            "expected YIN F0 ~220 Hz, got {f0:.2} Hz"
        );
        let max_abs = buf.iter().fold(0.0_f32, |a, &v| a.max(v.abs()));
        assert!(
            max_abs <= 0.945,
            "brickwall -0.5 dBFS ceiling exceeded: {max_abs}"
        );
    }
}
