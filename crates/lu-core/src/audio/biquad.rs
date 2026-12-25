use std::f64::consts::PI;

use lu_protocol::audio::STANDARD_EQ_FREQUENCIES_HZ;

/// Number of samples across which live EQ slider and preamp changes linearly interpolate (`~2.67 ms` @ `48 kHz`).
pub const SMOOTH_INTERP_SAMPLES: u32 = 128;

/// Total cascaded stereo RBJ biquad stages in a 10-band Studio/Speaker bank:
/// `[0]` `BassBoost` Low-Shelf (`85 Hz`), `[1..=10]` 10 ISO Peaking Bands, `[11]` `Clarity` High-Shelf (`6.5 kHz`).
pub const EQ_BANK_STAGES: usize = 12;

/// Normalized 64-bit internal RBJ `Audio-EQ-Cookbook` biquad coefficients (`a0 = 1.0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

impl BiquadCoeffs {
    pub const BYPASS: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    #[must_use]
    pub fn peaking(sample_rate: u32, freq_hz: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 0.02 {
            return Self::BYPASS;
        }
        let sr = f64::from(sample_rate.max(8_000));
        let f = freq_hz.clamp(20.0, sr * 0.46);
        let a = 10.0_f64.powf(gain_db.clamp(-18.0, 18.0) / 40.0);
        let w0 = 2.0 * PI * f / sr;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.15));

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha / a;
        Self::normalized(b0, b1, b2, a0, a1, a2)
    }

    #[must_use]
    pub fn low_shelf(sample_rate: u32, freq_hz: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 0.02 {
            return Self::BYPASS;
        }
        let sr = f64::from(sample_rate.max(8_000));
        let f = freq_hz.clamp(20.0, sr * 0.45);
        let a = 10.0_f64.powf(gain_db.clamp(-18.0, 18.0) / 40.0);
        let w0 = 2.0 * PI * f / sr;
        let cos_w = w0.cos();
        let two_sqrt_a_alpha =
            2.0 * a.sqrt() * (w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2));

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha;
        Self::normalized(b0, b1, b2, a0, a1, a2)
    }

    #[must_use]
    pub fn high_shelf(sample_rate: u32, freq_hz: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 0.02 {
            return Self::BYPASS;
        }
        let sr = f64::from(sample_rate.max(8_000));
        let f = freq_hz.clamp(400.0, sr * 0.46);
        let a = 10.0_f64.powf(gain_db.clamp(-18.0, 18.0) / 40.0);
        let w0 = 2.0 * PI * f / sr;
        let cos_w = w0.cos();
        let two_sqrt_a_alpha =
            2.0 * a.sqrt() * (w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2));

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha;
        Self::normalized(b0, b1, b2, a0, a1, a2)
    }

    #[must_use]
    pub fn high_pass(sample_rate: u32, freq_hz: f64, q: f64) -> Self {
        let sr = f64::from(sample_rate.max(8_000));
        let f = freq_hz.clamp(15.0, sr * 0.45);
        let w0 = 2.0 * PI * f / sr;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.15));

        let b0 = f64::midpoint(1.0, cos_w);
        let b1 = -(1.0 + cos_w);
        let b2 = f64::midpoint(1.0, cos_w);
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha;
        Self::normalized(b0, b1, b2, a0, a1, a2)
    }

    #[must_use]
    pub fn band_pass(sample_rate: u32, freq_hz: f64, q: f64) -> Self {
        let sr = f64::from(sample_rate.max(8_000));
        let f = freq_hz.clamp(40.0, sr * 0.45);
        let w0 = 2.0 * PI * f / sr;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.2));

        let b0 = alpha;
        let b1 = 0.0;
        let b2 = -alpha;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha;
        Self::normalized(b0, b1, b2, a0, a1, a2)
    }

    fn normalized(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        if !a0.is_finite() || a0.abs() < 1e-12 {
            return Self::BYPASS;
        }
        let inv = 1.0 / a0;
        Self {
            b0: b0 * inv,
            b1: b1 * inv,
            b2: b2 * inv,
            a1: a1 * inv,
            a2: a2 * inv,
        }
    }

    #[inline]
    fn step_toward(&mut self, delta: &Self) {
        self.b0 += delta.b0;
        self.b1 += delta.b1;
        self.b2 += delta.b2;
        self.a1 += delta.a1;
        self.a2 += delta.a2;
    }

    #[inline]
    fn delta_to(self, target: Self, inv_steps: f64) -> Self {
        Self {
            b0: (target.b0 - self.b0) * inv_steps,
            b1: (target.b1 - self.b1) * inv_steps,
            b2: (target.b2 - self.b2) * inv_steps,
            a1: (target.a1 - self.a1) * inv_steps,
            a2: (target.a2 - self.a2) * inv_steps,
        }
    }
}

/// Transposed Direct Form II biquad delay registers (`f64` precision prevents limit cycles & modulation clicks).
#[derive(Debug, Clone, Copy, Default)]
pub struct BiquadState {
    pub z1: f64,
    pub z2: f64,
}

impl BiquadState {
    #[inline]
    pub fn process(&mut self, x_f32: f32, c: &BiquadCoeffs) -> f32 {
        let x = if x_f32.is_finite() {
            f64::from(x_f32)
        } else {
            0.0
        };
        let y = c.b0 * x + self.z1;
        let mut next_z1 = c.b1 * x - c.a1 * y + self.z2;
        let mut next_z2 = c.b2 * x - c.a2 * y;
        if !y.is_finite() {
            self.z1 = 0.0;
            self.z2 = 0.0;
            return 0.0;
        }
        // CRITICAL x86_64 RT AUDIO GUARD: Flush tiny decaying tails (`< 1e-20`) to exact `0.0`
        // before they cross `f64::MIN_POSITIVE` (`2.225e-308`) into IEEE-754 subnormals,
        // preventing ~150-cycle Intel/AMD microcode denormal traps during silent streams!
        if next_z1.abs() < 1e-20 {
            next_z1 = 0.0;
        }
        if next_z2.abs() < 1e-20 {
            next_z2 = 0.0;
        }
        self.z1 = next_z1;
        self.z2 = next_z2;
        #[allow(clippy::cast_possible_truncation)]
        let out = if y.abs() < 1e-20 { 0.0 } else { y as f32 };
        out
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Allocation-free stereo 10-band parametric EQ + `BassBoost` + `Clarity` + Preamp + True-Peak Soft Limiter
/// with **128-sample clickless linear coefficient interpolation**.
pub struct SmoothedStereoEqBank {
    sample_rate: u32,
    enabled: bool,
    soft_limiter: bool,
    current_preamp: f64,
    target_preamp: f64,
    preamp_delta: f64,
    current: [BiquadCoeffs; EQ_BANK_STAGES],
    target: [BiquadCoeffs; EQ_BANK_STAGES],
    deltas: [BiquadCoeffs; EQ_BANK_STAGES],
    states: [[BiquadState; EQ_BANK_STAGES]; 2],
    interp_remaining: u32,
}

impl SmoothedStereoEqBank {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(8_000),
            enabled: false,
            soft_limiter: true,
            current_preamp: 1.0,
            target_preamp: 1.0,
            preamp_delta: 0.0,
            current: [BiquadCoeffs::BYPASS; EQ_BANK_STAGES],
            target: [BiquadCoeffs::BYPASS; EQ_BANK_STAGES],
            deltas: [BiquadCoeffs::BYPASS; EQ_BANK_STAGES],
            states: [[BiquadState::default(); EQ_BANK_STAGES]; 2],
            interp_remaining: 0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let clamped = sample_rate.max(8_000);
        if self.sample_rate != clamped {
            self.sample_rate = clamped;
            for ch in &mut self.states {
                for st in ch {
                    st.reset();
                }
            }
        }
    }

    /// Computes new target RBJ biquad coefficients and schedules a 128-sample linear ramp.
    /// Zero heap allocations.
    pub fn update_targets(
        &mut self,
        enabled: bool,
        preamp_db: f32,
        bass_boost_db: f32,
        clarity_db: f32,
        bands_10_db: &[f32; 10],
        soft_limiter: bool,
    ) {
        self.enabled = enabled;
        self.soft_limiter = soft_limiter;

        if enabled {
            self.target_preamp = 10.0_f64.powf(f64::from(preamp_db.clamp(-18.0, 12.0)) / 20.0);
            self.target[0] =
                BiquadCoeffs::low_shelf(self.sample_rate, 85.0, f64::from(bass_boost_db));
            for (i, &freq) in STANDARD_EQ_FREQUENCIES_HZ.iter().enumerate() {
                self.target[i + 1] = BiquadCoeffs::peaking(
                    self.sample_rate,
                    f64::from(freq),
                    std::f64::consts::SQRT_2,
                    f64::from(bands_10_db[i]),
                );
            }
            self.target[11] =
                BiquadCoeffs::high_shelf(self.sample_rate, 6_500.0, f64::from(clarity_db));
        } else {
            self.target_preamp = 1.0;
            self.target = [BiquadCoeffs::BYPASS; EQ_BANK_STAGES];
        }

        let inv = 1.0 / f64::from(SMOOTH_INTERP_SAMPLES);
        self.preamp_delta = (self.target_preamp - self.current_preamp) * inv;
        for idx in 0..EQ_BANK_STAGES {
            self.deltas[idx] = self.current[idx].delta_to(self.target[idx], inv);
        }
        self.interp_remaining = SMOOTH_INTERP_SAMPLES;
    }

    /// Processes interleaved `[L0, R0, L1, R1, ...]` stereo `f32` audio in-place.
    /// Hard RT-safe: 0 allocations, 0 locks, 0 syscalls.
    pub fn process_interleaved_stereo(&mut self, samples: &mut [f32]) -> (f32, f32) {
        if !self.enabled && self.interp_remaining == 0 {
            let mut peak_l = 0.0_f32;
            let mut peak_r = 0.0_f32;
            for frame in samples.chunks_exact_mut(2) {
                let l = if frame[0].is_finite() { frame[0] } else { 0.0 };
                let r = if frame[1].is_finite() { frame[1] } else { 0.0 };
                frame[0] = l;
                frame[1] = r;
                peak_l = peak_l.max(l.abs());
                peak_r = peak_r.max(r.abs());
            }
            return (peak_l, peak_r);
        }

        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;

        for frame in samples.chunks_exact_mut(2) {
            if self.interp_remaining > 0 {
                self.current_preamp += self.preamp_delta;
                for i in 0..EQ_BANK_STAGES {
                    self.current[i].step_toward(&self.deltas[i]);
                }
                self.interp_remaining -= 1;
                if self.interp_remaining == 0 {
                    self.current_preamp = self.target_preamp;
                    self.current = self.target;
                }
            }

            #[allow(clippy::cast_possible_truncation)]
            let preamp = self.current_preamp as f32;

            for (ch, sample_ref) in frame.iter_mut().enumerate() {
                let raw = if sample_ref.is_finite() {
                    *sample_ref
                } else {
                    0.0
                };
                let mut y = raw * preamp;
                let ch_states = &mut self.states[ch];
                for stg in 0..EQ_BANK_STAGES {
                    y = ch_states[stg].process(y, &self.current[stg]);
                }
                if self.soft_limiter {
                    y = soft_limit_true_peak(y);
                }
                *sample_ref = y;
                if ch == 0 {
                    peak_l = peak_l.max(y.abs());
                } else {
                    peak_r = peak_r.max(y.abs());
                }
            }
        }

        (peak_l, peak_r)
    }
}

/// Transparent soft-knee true-peak safety ceiling (`linear` up to `-3 dBFS`, asymptotic to `-0.3 dBFS` / `0.966`).
#[inline]
#[must_use]
pub fn soft_limit_true_peak(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let abs_x = x.abs();
    if abs_x <= 0.707 {
        return x;
    }
    let excess = abs_x - 0.707;
    let compressed = 0.707 + 0.259 * (excess / (0.259 + excess));
    x.signum() * compressed.min(0.966)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rbj_peaking_1khz_boost_matches_target_db() {
        let sr = 48_000_u32;
        let mut bank = SmoothedStereoEqBank::new(sr);
        let mut bands = [0.0_f32; 10];
        bands[5] = 6.0; // 1 kHz +6.0 dB
        bank.update_targets(true, 0.0, 0.0, 0.0, &bands, false);

        let frames = 4_800_usize;
        let mut buf = vec![0.0_f32; frames * 2];
        for f in 0..frames {
            #[allow(clippy::cast_precision_loss)]
            let t = f as f32 / sr as f32;
            let s = (2.0 * std::f32::consts::PI * 1_000.0 * t).sin() * 0.25;
            buf[f * 2] = s;
            buf[f * 2 + 1] = s;
        }
        bank.process_interleaved_stereo(&mut buf);

        // Measure steady-state peak after settling.
        let steady_peak = buf[2_400..]
            .iter()
            .fold(0.0_f32, |acc, &v| acc.max(v.abs()));
        let expected = 0.25_f32 * 10.0_f32.powf(6.0 / 20.0);
        assert!(
            (steady_peak - expected).abs() < 0.025,
            "expected ~{expected:.4}, got {steady_peak:.4}"
        );
    }

    #[test]
    fn live_128_sample_slider_jump_produces_zero_discontinuity_click() {
        let sr = 48_000_u32;
        let mut bank = SmoothedStereoEqBank::new(sr);
        bank.update_targets(true, 0.0, 0.0, 0.0, &[0.0; 10], true);

        let mut buf = vec![0.0_f32; 512 * 2];
        for f in 0..512 {
            #[allow(clippy::cast_precision_loss)]
            let t = f as f32 / sr as f32;
            let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.4;
            buf[f * 2] = s;
            buf[f * 2 + 1] = s;
        }

        // Process first half flat, then abruptly slam +12 dB across mid bands at frame 256.
        bank.process_interleaved_stereo(&mut buf[..512]);
        let mut hot = [0.0_f32; 10];
        hot[3] = 12.0;
        hot[4] = 12.0;
        hot[5] = 12.0;
        bank.update_targets(true, -3.0, 4.0, 3.0, &hot, true);
        bank.process_interleaved_stereo(&mut buf[512..]);

        // Verify adjacent left-channel samples around boundary frame 255->256 have smooth derivative.
        let mut max_step = 0.0_f32;
        for f in 240..400 {
            let diff = (buf[(f + 1) * 2] - buf[f * 2]).abs();
            max_step = max_step.max(diff);
        }
        assert!(
            max_step < 0.09,
            "detected click discontinuity step {max_step:.4}"
        );
    }

    #[test]
    fn silent_tail_flushes_subnormals_to_exact_zero() {
        let sr = 48_000_u32;
        let mut bank = SmoothedStereoEqBank::new(sr);
        let bands = [6.0, 5.0, 3.0, -2.0, 1.5, 4.0, 2.5, -3.0, 5.0, 4.0];
        bank.update_targets(true, -2.0, 4.5, 3.0, &bands, true);

        let mut impulse = vec![0.0_f32; 256];
        impulse[0] = 0.5;
        impulse[1] = 0.5;
        bank.process_interleaved_stereo(&mut impulse);

        // Run 2 seconds of silence and assert every internal delay register flushed cleanly to 0.0 (zero subnormals).
        let mut silence = vec![0.0_f32; 96_000 * 2];
        bank.process_interleaved_stereo(&mut silence);
        for ch in &bank.states {
            for st in ch {
                assert_eq!(st.z1.to_bits() & 0x7fff_ffff_ffff_ffff, 0);
                assert_eq!(st.z2.to_bits() & 0x7fff_ffff_ffff_ffff, 0);
            }
        }
    }
}
