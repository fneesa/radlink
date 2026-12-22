//! Pure signal analysis (no device): level, clipping, silence, buffer, synthetic source.

/// dBFS floor for a zero signal (avoids -inf).
pub const FLOOR_DBFS: f32 = -120.0;

pub fn to_dbfs(linear: f32) -> f32 {
    if linear <= 0.0 {
        FLOOR_DBFS
    } else {
        (20.0 * linear.log10()).max(FLOOR_DBFS)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelReading {
    pub peak_dbfs: f32,
    pub rms_dbfs: f32,
    pub clipped: bool,
}

/// Clipping threshold: samples near full scale.
pub const CLIP_THRESHOLD: f32 = 0.999;

pub fn analyze(samples: &[f32]) -> LevelReading {
    if samples.is_empty() {
        return LevelReading { peak_dbfs: FLOOR_DBFS, rms_dbfs: FLOOR_DBFS, clipped: false };
    }
    let mut peak = 0f32;
    let mut sum_sq = 0f64;
    for &s in samples {
        // Broken samples count as full scale, so they show up as clipping.
        let s = if s.is_finite() { s } else { 1.0 };
        peak = peak.max(s.abs());
        sum_sq += (s as f64) * (s as f64);
    }
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    LevelReading { peak_dbfs: to_dbfs(peak), rms_dbfs: to_dbfs(rms), clipped: peak >= CLIP_THRESHOLD }
}

/// Detects silence: RMS below the threshold for `hold_ms` consecutive milliseconds.
#[derive(Debug, Clone)]
pub struct SilenceDetector {
    threshold_dbfs: f32,
    hold_ms: u32,
    quiet_ms: u32,
}

impl SilenceDetector {
    pub fn new(threshold_dbfs: f32, hold_ms: u32) -> Self {
        Self { threshold_dbfs, hold_ms, quiet_ms: 0 }
    }

    /// `block_ms`: duration of the block that produced `reading`. Returns true while silent.
    pub fn feed(&mut self, reading: &LevelReading, block_ms: u32) -> bool {
        if reading.rms_dbfs < self.threshold_dbfs {
            self.quiet_ms = self.quiet_ms.saturating_add(block_ms);
        } else {
            self.quiet_ms = 0;
        }
        self.quiet_ms >= self.hold_ms
    }
}

/// Synthetic sine source for tests (not a radio signal).
#[derive(Debug, Clone)]
pub struct SineSource {
    phase: f32,
    step: f32,
    amplitude: f32,
}

impl SineSource {
    pub fn new(freq_hz: f32, sample_rate: u32, amplitude: f32) -> Self {
        Self { phase: 0.0, step: std::f32::consts::TAU * freq_hz / sample_rate as f32, amplitude }
    }

    pub fn fill(&mut self, out: &mut [f32]) {
        for o in out.iter_mut() {
            *o = (self.phase.sin() * self.amplitude).clamp(-1.0, 1.0);
            self.phase = (self.phase + self.step) % std::f32::consts::TAU;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(amp: f32, n: usize) -> Vec<f32> {
        let mut v = vec![0.0; n];
        SineSource::new(1000.0, SR, amp).fill(&mut v);
        v
    }

    #[test]
    fn half_scale_sine_reads_about_minus_six_dbfs_peak() {
        let r = analyze(&sine(0.5, SR as usize / 10));
        assert!((r.peak_dbfs + 6.02).abs() < 0.2, "{r:?}");
        // Sine RMS = peak / sqrt(2): about -9 dBFS.
        assert!((r.rms_dbfs + 9.03).abs() < 0.3, "{r:?}");
        assert!(!r.clipped);
    }

    #[test]
    fn full_scale_is_flagged_as_clipping() {
        assert!(analyze(&sine(1.0, 4800)).clipped);
        assert!(analyze(&[0.0, 1.0, -1.0]).clipped);
    }

    #[test]
    fn silence_reads_floor_and_empty_is_safe() {
        assert_eq!(analyze(&[0.0; 100]).rms_dbfs, FLOOR_DBFS);
        assert_eq!(analyze(&[]).peak_dbfs, FLOOR_DBFS);
    }

    #[test]
    fn silence_detector_needs_hold_time_and_resets_on_signal() {
        let quiet = analyze(&[0.0; 480]);
        let loud = analyze(&sine(0.5, 480));
        let mut d = SilenceDetector::new(-60.0, 1000);
        for _ in 0..9 {
            assert!(!d.feed(&quiet, 100));
        }
        assert!(d.feed(&quiet, 100));
        assert!(!d.feed(&loud, 100), "a signal must reset it");
        assert!(!d.feed(&quiet, 100));
    }

    #[test]
    fn a_non_finite_sample_reads_as_clipping_not_as_silence() {
        for bad in [f32::NAN, f32::INFINITY] {
            let r = analyze(&[0.0, bad, 0.0]);
            assert!(r.clipped && r.rms_dbfs > -10.0 && r.peak_dbfs == 0.0, "{r:?}");
        }
    }
}
