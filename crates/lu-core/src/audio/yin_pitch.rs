pub const PITCH_BUF_LEN: usize = 4_096;
pub const PITCH_BUF_MASK: usize = PITCH_BUF_LEN - 1;
const DETECT_RING_LEN: usize = 2_048;
const DETECT_RING_MASK: usize = DETECT_RING_LEN - 1;
const YIN_DECIMATED_LEN: usize = 640;
const YIN_INTEGRATION_WIN: usize = 288;
const YIN_MAX_LAG: usize = 330;

/// C Natural Minor / Eb Major modern vocal scale mask (`C, D, Eb, F, G, Ab, Bb`).
const C_MINOR_SCALE_MASK: [bool; 12] = [
    true, false, true, true, false, true, false, true, true, false, true, false,
];

/// Allocation-free YIN Cumulative Mean Normalized Difference monophonic vocal pitch tracker
/// + C-Minor / Chromatic scale quantizer.
pub struct YinPitchTracker {
    sample_rate: u32,
    mono_detect_ring: [f32; DETECT_RING_LEN],
    yin_decimated: [f32; YIN_DECIMATED_LEN],
    yin_cmnd: [f32; YIN_MAX_LAG + 2],
    detect_ring_pos: usize,
    samples_until_pitch_detect: i32,
    pub last_detected_f0_hz: f32,
    pub target_autotune_st: f32,
    pub smoothed_autotune_st: f32,
}

impl YinPitchTracker {
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(16_000),
            mono_detect_ring: [0.0; DETECT_RING_LEN],
            yin_decimated: [0.0; YIN_DECIMATED_LEN],
            yin_cmnd: [1.0; YIN_MAX_LAG + 2],
            detect_ring_pos: 0,
            samples_until_pitch_detect: 0,
            last_detected_f0_hz: 0.0,
            target_autotune_st: 0.0,
            smoothed_autotune_st: 0.0,
        }
    }

    #[inline]
    pub fn step_sample(
        &mut self,
        mono_in: f32,
        autotune_amt: f32,
        chromatic: bool,
        pitch_hop: i32,
        force_detect_for_observer: bool,
    ) -> f32 {
        self.mono_detect_ring[self.detect_ring_pos] = mono_in;
        self.detect_ring_pos = (self.detect_ring_pos + 1) & DETECT_RING_MASK;

        if autotune_amt > 0.01 || force_detect_for_observer {
            self.samples_until_pitch_detect -= 1;
            if self.samples_until_pitch_detect <= 0 {
                self.samples_until_pitch_detect = pitch_hop;
                self.target_autotune_st =
                    self.compute_yin_autotune_shift_st(autotune_amt, chromatic);
            }
        }
        if autotune_amt > 0.01 {
            self.smoothed_autotune_st +=
                0.0085 * (self.target_autotune_st - self.smoothed_autotune_st);
        } else {
            self.smoothed_autotune_st = 0.0;
        }
        self.smoothed_autotune_st
    }

    fn compute_yin_autotune_shift_st(&mut self, strength: f32, chromatic: bool) -> f32 {
        let start =
            (self.detect_ring_pos + DETECT_RING_LEN - YIN_DECIMATED_LEN * 2) & DETECT_RING_MASK;
        let mut energy = 0.0_f32;
        for i in 0..YIN_DECIMATED_LEN {
            let idx0 = (start + i * 2) & DETECT_RING_MASK;
            let idx1 = (idx0 + 1) & DETECT_RING_MASK;
            let s = f32::midpoint(self.mono_detect_ring[idx0], self.mono_detect_ring[idx1]);
            self.yin_decimated[i] = s;
            energy += s * s;
        }
        #[allow(clippy::cast_precision_loss)]
        let rms = (energy / YIN_DECIMATED_LEN as f32).sqrt();
        if rms < 0.0045 {
            self.last_detected_f0_hz = 0.0;
            return self.target_autotune_st * 0.65;
        }

        let dec_sr = f64::from(self.sample_rate) * 0.5;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let min_lag = ((dec_sr / 460.0) as usize).max(4);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let max_lag = ((dec_sr / 75.0) as usize).min(YIN_MAX_LAG);
        if max_lag <= min_lag + 2 {
            return 0.0;
        }

        self.yin_cmnd[0] = 1.0;
        let mut running_sum = 0.0_f32;
        for tau in 1..=max_lag {
            let mut sum = 0.0_f32;
            for j in 0..YIN_INTEGRATION_WIN {
                let d = self.yin_decimated[j] - self.yin_decimated[j + tau];
                sum += d * d;
            }
            running_sum += sum;
            #[allow(clippy::cast_precision_loss)]
            {
                self.yin_cmnd[tau] = if running_sum > 1e-9 {
                    (sum * tau as f32) / running_sum
                } else {
                    1.0
                };
            }
        }

        let mut best_tau = None;
        let mut tau = min_lag;
        while tau < max_lag {
            if self.yin_cmnd[tau] < 0.22 {
                while tau + 1 < max_lag && self.yin_cmnd[tau + 1] < self.yin_cmnd[tau] {
                    tau += 1;
                }
                best_tau = Some(tau);
                break;
            }
            tau += 1;
        }

        let chosen_tau = if let Some(t) = best_tau {
            t
        } else {
            let mut min_val = 1.0_f32;
            let mut arg_min = min_lag;
            for (t, &val) in self.yin_cmnd.iter().enumerate().take(max_lag).skip(min_lag) {
                if val < min_val {
                    min_val = val;
                    arg_min = t;
                }
            }
            if min_val > 0.34 {
                return self.target_autotune_st * 0.75;
            }
            arg_min
        };

        #[allow(clippy::cast_precision_loss)]
        let mut exact_tau = chosen_tau as f64;
        if chosen_tau > 1 && chosen_tau < max_lag {
            let y0 = f64::from(self.yin_cmnd[chosen_tau - 1]);
            let y1 = f64::from(self.yin_cmnd[chosen_tau]);
            let y2 = f64::from(self.yin_cmnd[chosen_tau + 1]);
            let denom = 2.0 * (2.0 * y1 - y2 - y0);
            if denom.abs() > 1e-6 {
                exact_tau += ((y2 - y0) / denom).clamp(-0.5, 0.5);
            }
        }

        let f0 = dec_sr / exact_tau;
        if !(70.0..=500.0).contains(&f0) {
            self.last_detected_f0_hz = 0.0;
            return 0.0;
        }
        #[allow(clippy::cast_possible_truncation)]
        {
            self.last_detected_f0_hz = f0 as f32;
        }

        let raw_midi = 69.0 + 12.0 * (f0 / 440.0).log2();
        let snapped = find_nearest_scale_note(raw_midi, chromatic);
        #[allow(clippy::cast_possible_truncation)]
        let delta = ((f64::from(snapped) - raw_midi) * f64::from(strength)).clamp(-6.0, 6.0) as f32;
        delta
    }
}

fn find_nearest_scale_note(raw_midi: f64, chromatic: bool) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    let center = raw_midi.round() as i32;
    if chromatic {
        return center;
    }
    let mut best_note = center;
    let mut best_dist = f64::MAX;
    for cand in (center - 3)..=(center + 3) {
        let pc = usize::try_from(cand.rem_euclid(12)).unwrap_or(0);
        if !C_MINOR_SCALE_MASK[pc] {
            continue;
        }
        let dist = (f64::from(cand) - raw_midi).abs();
        if dist < best_dist {
            best_dist = dist;
            best_note = cand;
        }
    }
    best_note
}

#[inline]
#[must_use]
pub fn read_hermite(buf: &[f32; PITCH_BUF_LEN], mut pos: f64) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    while pos < 0.0 {
        pos += PITCH_BUF_LEN as f64;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let base = pos.floor() as usize;
    let i1 = base & PITCH_BUF_MASK;
    let i0 = i1.wrapping_sub(1) & PITCH_BUF_MASK;
    let i2 = (i1 + 1) & PITCH_BUF_MASK;
    let i3 = (i1 + 2) & PITCH_BUF_MASK;
    #[allow(clippy::cast_possible_truncation)]
    let frac = (pos - pos.floor()) as f32;

    let (y0, y1, y2, y3) = (buf[i0], buf[i1], buf[i2], buf[i3]);
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * frac + c2) * frac + c1) * frac + c0
}
