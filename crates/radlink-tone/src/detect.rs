//! Tone detection from audio samples (gateway use): CTCSS (Goertzel) and DCS (matched filter).
//!
//! Pure signal processing, no I/O. Tested only with synthetic signals; it has NOT been validated
//! against real radio audio (squelch tail, speech overlap, discriminator polarity). Treat results
//! as evidence with a confidence level, never as certainty.
//!
//! Assumptions that need real-audio verification:
//! - CTCSS sits below ~300 Hz, so the input is low-passed before analysis.
//! - DCS bit rate is 134.4 bit/s; bit value 1 maps to a positive signal level. If the audio path
//!   inverts the signal, the reported polarity (N/I) flips. See [`detect_dcs`].

use crate::{Tone, CTCSS_TABLE, DCS_TABLE};

const DCS_BAUD: f64 = 134.4;
const DCS_BITS: usize = 23;
/// Samples per bit after resampling to `DCS_BAUD * DCS_OSR` Hz.
const DCS_OSR: usize = 8;
const DCS_PERIOD: usize = DCS_BITS * DCS_OSR;
/// Golay (23,12) generator polynomial x^11+x^10+x^6+x^5+x^4+x^2+1 (0xC75). Verified against the
/// published code word for D023N (see the `dcs_word_matches_published_values` test). Its bit-reversal
/// 0xAE3 is the same code in the other bit order and does NOT match this word layout.
const GOLAY_POLY: u32 = 0xC75;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DetectConfidence {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectError {
    InvalidSampleRate(u32),
    InsufficientData {
        needed_ms: u32,
        got_ms: u32,
    },
    /// Not finite or far outside full scale, e.g. a device that reports the wrong format.
    InvalidSamples,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFound {
    /// The signal is below the silence floor.
    NoSignal,
    /// There is a signal but nothing stands out as a tone.
    Weak,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Detection<T> {
    Found(T),
    NotFound(NotFound),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CtcssDetection {
    pub tone: Tone,
    pub confidence: DetectConfidence,
    /// Share of the low-passed signal power carried by the tone (0..=1).
    pub tone_fraction: f32,
    /// Power margin over the strongest tone at least 4 Hz away, in dB.
    pub margin_db: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DcsDetection {
    /// Every (code, polarity) that produces the same bit pattern on air. More than one entry is
    /// normal: e.g. 023N and 047I are the same bits shifted in time.
    pub candidates: Vec<Tone>,
    pub confidence: DetectConfidence,
    /// Normalised correlation of the best match (0..=1).
    pub score: f32,
    /// Score gap to the best non-equivalent code.
    pub margin: f32,
}

/// Silence floor in mean-square terms (about -80 dBFS RMS).
const SILENCE_MS: f64 = 1e-8;

// ---------------------------------------------------------------- filtering

struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    /// 2nd-order Butterworth low-pass (RBJ cookbook), Q = 1/sqrt(2).
    fn lowpass(fc: f64, fs: f64) -> Self {
        let w0 = std::f64::consts::TAU * fc / fs;
        let alpha = w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let c = w0.cos();
        let a0 = 1.0 + alpha;
        Self {
            b: [(1.0 - c) / 2.0 / a0, (1.0 - c) / a0, (1.0 - c) / 2.0 / a0],
            a: [-2.0 * c / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }
    fn step(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// 4th-order low-pass (two cascaded biquads), DC removed, start-up transient skipped.
fn prepare(samples: &[f32], fs: f64, cutoff: f64) -> Vec<f64> {
    let mut f1 = Biquad::lowpass(cutoff, fs);
    let mut f2 = Biquad::lowpass(cutoff, fs);
    let mut out: Vec<f64> = samples.iter().map(|&s| f2.step(f1.step(s as f64))).collect();
    let skip = ((0.03 * fs) as usize).min(out.len() / 4);
    out.drain(..skip);
    let mean = out.iter().sum::<f64>() / out.len().max(1) as f64;
    out.iter_mut().for_each(|v| *v -= mean);
    out
}

/// Full scale is 1.0; some headroom for float devices.
const MAX_SAMPLE: f32 = 8.0;

fn check(samples: &[f32], fs: u32, min_ms: u32) -> Result<(), DetectError> {
    if !(4_000..=192_000).contains(&fs) {
        return Err(DetectError::InvalidSampleRate(fs));
    }
    let got_ms = (samples.len() as u64 * 1000 / fs as u64) as u32;
    if got_ms < min_ms {
        return Err(DetectError::InsufficientData { needed_ms: min_ms, got_ms });
    }
    // NaN fails every comparison, so it would otherwise pass the silence and confidence limits.
    if !samples.iter().all(|s| s.abs() <= MAX_SAMPLE) {
        return Err(DetectError::InvalidSamples);
    }
    Ok(())
}

// -------------------------------------------------------------------- CTCSS

/// Detects a CTCSS tone. Needs at least 500 ms; 1 s or more is recommended (with less than 1 s the
/// confidence is capped at `Low` because neighbouring tones are only 2.3–3 Hz apart).
pub fn detect_ctcss(samples: &[f32], sample_rate: u32) -> Result<Detection<CtcssDetection>, DetectError> {
    check(samples, sample_rate, 500)?;
    let fs = sample_rate as f64;
    // Use at most the last 2 s.
    let tail = &samples[samples.len().saturating_sub(sample_rate as usize * 2)..];
    let x = prepare(tail, fs, 300.0);
    let n = x.len();
    let ms = x.iter().map(|v| v * v).sum::<f64>() / n as f64;
    if ms < SILENCE_MS {
        return Ok(Detection::NotFound(NotFound::NoSignal));
    }

    // Hann window.
    let w: Vec<f64> = (0..n).map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (n as f64 - 1.0)).cos()).collect();
    let wsum: f64 = w.iter().sum();
    let xw: Vec<f64> = x.iter().zip(&w).map(|(a, b)| a * b).collect();

    let powers: Vec<f64> = CTCSS_TABLE.iter().map(|&t| goertzel_power(&xw, t as f64 / 10.0, fs)).collect();
    let (best_i, &best_p) = powers
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        .expect("table is not empty");
    let best_hz = CTCSS_TABLE[best_i] as f64 / 10.0;
    let second_p = CTCSS_TABLE
        .iter()
        .zip(&powers)
        .filter(|(&t, _)| (t as f64 / 10.0 - best_hz).abs() >= 4.0)
        .map(|(_, &p)| p)
        .fold(0.0_f64, f64::max);

    let amp = 2.0 * best_p.sqrt() / wsum;
    let fraction = ((amp * amp / 2.0) / ms).min(1.0) as f32;
    let margin_db = if second_p > 0.0 { (10.0 * (best_p / second_p).log10()) as f32 } else { 60.0 };

    let mut confidence = if fraction >= 0.5 && margin_db >= 10.0 {
        Some(DetectConfidence::High)
    } else if fraction >= 0.2 && margin_db >= 6.0 {
        Some(DetectConfidence::Medium)
    } else if fraction >= 0.08 && margin_db >= 3.0 {
        Some(DetectConfidence::Low)
    } else {
        None
    };
    if tail.len() < sample_rate as usize {
        confidence = confidence.map(|_| DetectConfidence::Low);
    }
    Ok(match confidence {
        Some(confidence) => Detection::Found(CtcssDetection {
            tone: Tone::Ctcss { deci_hz: CTCSS_TABLE[best_i] },
            confidence,
            tone_fraction: fraction,
            margin_db,
        }),
        None => Detection::NotFound(NotFound::Weak),
    })
}

fn goertzel_power(x: &[f64], freq: f64, fs: f64) -> f64 {
    let coeff = 2.0 * (std::f64::consts::TAU * freq / fs).cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for &v in x {
        let s0 = v + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

// ---------------------------------------------------------------------- DCS

/// 23-bit DCS code word for a code (3 octal digits written as decimal digits, e.g. 23 for 023).
/// Layout (bit 0 is transmitted first): 9 code bits LSB first, the fixed bits `0 0 1`, then 11 Golay
/// parity bits. Returns `None` if a digit is not octal.
pub fn dcs_word(code: u16) -> Option<u32> {
    let (d2, d1, d0) = ((code / 100) % 10, (code / 10) % 10, code % 10);
    if code > 777 || d2 > 7 || d1 > 7 || d0 > 7 {
        return None;
    }
    let octal = (d2 as u32) << 6 | (d1 as u32) << 3 | d0 as u32;
    let data = octal | (0b100 << 9);
    let mut rem = data << 11;
    for bit in (11..23).rev() {
        if rem & (1 << bit) != 0 {
            rem ^= GOLAY_POLY << (bit - 11);
        }
    }
    Some((rem << 12) | data)
}

fn bit_pattern(word: u32, inverted: bool) -> u32 {
    if inverted {
        !word & 0x7F_FFFF
    } else {
        word
    }
}

fn rotate23(w: u32, k: usize) -> u32 {
    let k = k % DCS_BITS;
    ((w >> k) | (w << (DCS_BITS - k))) & 0x7F_FFFF
}

fn same_pattern(a: u32, b: u32) -> bool {
    (0..DCS_BITS).any(|k| rotate23(a, k) == b)
}

/// Detects a DCS code. Needs at least 700 ms.
///
/// Polarity convention (UNVERIFIED on real audio): bit 1 = positive level. The result lists every
/// equivalent `(code, polarity)` pair because different codes share the same on-air bits.
pub fn detect_dcs(samples: &[f32], sample_rate: u32) -> Result<Detection<DcsDetection>, DetectError> {
    check(samples, sample_rate, 700)?;
    let fs = sample_rate as f64;
    let tail = &samples[samples.len().saturating_sub(sample_rate as usize * 2)..];
    let x = prepare(tail, fs, 200.0);
    let ms = x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64;
    if ms < SILENCE_MS {
        return Ok(Detection::NotFound(NotFound::NoSignal));
    }

    // Resample to 8 samples per bit (linear interpolation; the low-pass removed anything above 200 Hz).
    let dr = DCS_BAUD * DCS_OSR as f64;
    let m = ((x.len() as f64 - 1.0) * dr / fs) as usize;
    let y: Vec<f64> = (0..m)
        .map(|j| {
            let pos = j as f64 * fs / dr;
            let i = pos as usize;
            let frac = pos - i as f64;
            x[i] * (1.0 - frac) + x[(i + 1).min(x.len() - 1)] * frac
        })
        .collect();
    let energy: f64 = y.iter().map(|v| v * v).sum();
    if energy <= 0.0 {
        return Ok(Detection::NotFound(NotFound::NoSignal));
    }
    // Fold by the word period so each template needs DCS_PERIOD x DCS_PERIOD operations.
    let mut folded = vec![0.0; DCS_PERIOD];
    for (n, v) in y.iter().enumerate() {
        folded[n % DCS_PERIOD] += v;
    }
    let norm = (energy * y.len() as f64).sqrt();

    // Best signed score per code.
    let mut per_code: Vec<(u16, f64)> = Vec::with_capacity(DCS_TABLE.len());
    for &code in DCS_TABLE {
        let word = dcs_word(code).expect("table codes are octal");
        let mut best = 0.0_f64;
        for o in 0..DCS_PERIOD {
            let mut acc = 0.0;
            for (mi, f) in folded.iter().enumerate() {
                let bit = ((mi + o) % DCS_PERIOD) / DCS_OSR;
                acc += if word >> bit & 1 == 1 { *f } else { -*f };
            }
            if acc.abs() > best.abs() {
                best = acc;
            }
        }
        per_code.push((code, best / norm));
    }
    let &(best_code, best_signed) = per_code
        .iter()
        .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap_or(std::cmp::Ordering::Equal))
        .expect("table is not empty");
    let score = best_signed.abs();
    let seen = bit_pattern(dcs_word(best_code).expect("octal"), best_signed < 0.0);

    let mut candidates = Vec::new();
    for &code in DCS_TABLE {
        let w = dcs_word(code).expect("octal");
        for inverted in [false, true] {
            if same_pattern(bit_pattern(w, inverted), seen) {
                candidates.push(Tone::Dcs { code, inverted });
            }
        }
    }
    let equivalent_codes: Vec<u16> =
        candidates.iter().filter_map(|t| if let Tone::Dcs { code, .. } = t { Some(*code) } else { None }).collect();
    let runner_up =
        per_code.iter().filter(|(c, _)| !equivalent_codes.contains(c)).map(|(_, s)| s.abs()).fold(0.0_f64, f64::max);
    let margin = (score - runner_up) as f32;
    let score = score as f32;

    let confidence = if score >= 0.8 && margin >= 0.2 {
        Some(DetectConfidence::High)
    } else if score >= 0.6 && margin >= 0.12 {
        Some(DetectConfidence::Medium)
    } else if score >= 0.45 && margin >= 0.06 {
        Some(DetectConfidence::Low)
    } else {
        None
    };
    Ok(match confidence {
        Some(confidence) => Detection::Found(DcsDetection { candidates, confidence, score, margin }),
        None => Detection::NotFound(NotFound::Weak),
    })
}

// ----------------------------------------------------------------- combined

#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    Ctcss(CtcssDetection),
    Dcs(DcsDetection),
    Nothing(NotFound),
}

/// Runs both detectors on the same audio; needs at least 700 ms. DCS wins a tie: its bit pattern
/// has spectral lines in the CTCSS band, while a CTCSS tone never matches a DCS word.
pub fn detect(samples: &[f32], sample_rate: u32) -> Result<Reading, DetectError> {
    let dcs = detect_dcs(samples, sample_rate)?;
    let ctcss = detect_ctcss(samples, sample_rate)?;
    Ok(match (ctcss, dcs) {
        (Detection::Found(c), Detection::Found(d)) if c.confidence > d.confidence => Reading::Ctcss(c),
        (_, Detection::Found(d)) => Reading::Dcs(d),
        (Detection::Found(c), Detection::NotFound(_)) => Reading::Ctcss(c),
        (Detection::NotFound(n), Detection::NotFound(_)) => Reading::Nothing(n),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic noise in -1..1 (LCG) so tests are reproducible.
    struct Noise(u64);
    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f32 / (1u64 << 30) as f32) - 1.0
        }
    }

    fn ctcss_signal(deci_hz: u16, fs: u32, secs: f32, tone_amp: f32, noise_amp: f32, voice_amp: f32) -> Vec<f32> {
        let n = (fs as f32 * secs) as usize;
        let mut noise = Noise(7);
        (0..n)
            .map(|i| {
                let t = i as f32 / fs as f32;
                let tone = tone_amp * (std::f32::consts::TAU * deci_hz as f32 / 10.0 * t).sin();
                // Speech-band energy well above the CTCSS band.
                let voice = voice_amp
                    * ((std::f32::consts::TAU * 800.0 * t).sin() + (std::f32::consts::TAU * 1700.0 * t).sin() * 0.7);
                tone + voice + noise_amp * noise.next()
            })
            .collect()
    }

    fn dcs_signal(
        code: u16,
        inverted: bool,
        fs: u32,
        secs: f32,
        amp: f32,
        noise_amp: f32,
        start_bits: f32,
    ) -> Vec<f32> {
        let word = bit_pattern(dcs_word(code).unwrap(), inverted);
        let n = (fs as f32 * secs) as usize;
        let mut noise = Noise(11);
        (0..n)
            .map(|i| {
                let t = i as f64 / fs as f64 + start_bits as f64 / DCS_BAUD;
                let bit = ((t * DCS_BAUD) as usize) % DCS_BITS;
                let level = if word >> bit & 1 == 1 { 1.0 } else { -1.0 };
                amp * level + noise_amp * noise.next()
            })
            .collect()
    }

    #[test]
    fn dcs_word_matches_published_values() {
        // Published: D023N = 0x763813 and its inverted form = 0x09C7EC
        // (GopherTrunk post "Rebuilt From the Air, Part 3"; dsd-neo PR #586).
        assert_eq!(dcs_word(23), Some(0x763813));
        assert_eq!(bit_pattern(dcs_word(23).unwrap(), true), 0x09C7EC);
    }

    #[test]
    fn every_table_code_is_a_valid_golay_codeword() {
        for &code in DCS_TABLE {
            let w = dcs_word(code).expect("octal");
            let mut rem = w;
            for bit in (11..23).rev() {
                if rem & (1 << bit) != 0 {
                    rem ^= GOLAY_POLY << (bit - 11);
                }
            }
            assert_eq!(rem, 0, "code {code:03}");
            assert_eq!(w >> 9 & 0b111, 0b100, "fixed bits for {code:03}");
        }
        assert_eq!(dcs_word(89), None);
    }

    #[test]
    fn dcs_equivalence_023n_and_047i_share_on_air_bits() {
        let a = bit_pattern(dcs_word(23).unwrap(), false);
        let b = bit_pattern(dcs_word(47).unwrap(), true);
        assert!(same_pattern(a, b), "documented: 023N == 047I up to a time shift");
    }

    #[test]
    fn detects_every_standard_ctcss_tone_with_noise() {
        for &t in CTCSS_TABLE {
            let s = ctcss_signal(t, 16_000, 2.0, 0.1, 0.05, 0.3);
            match detect_ctcss(&s, 16_000).unwrap() {
                Detection::Found(d) => {
                    assert_eq!(d.tone, Tone::Ctcss { deci_hz: t }, "tone {t}");
                    assert!(d.confidence >= DetectConfidence::Low);
                }
                other => panic!("tone {t}: {other:?}"),
            }
        }
    }

    #[test]
    fn clean_tone_is_high_confidence_at_all_common_rates() {
        for fs in [8_000, 16_000, 44_100, 48_000] {
            let s = ctcss_signal(885, fs, 1.5, 0.1, 0.0, 0.0);
            match detect_ctcss(&s, fs).unwrap() {
                Detection::Found(d) => {
                    assert_eq!(d.tone, Tone::Ctcss { deci_hz: 885 });
                    assert_eq!(d.confidence, DetectConfidence::High, "fs {fs}: {d:?}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn silence_and_noise_do_not_yield_a_tone() {
        assert_eq!(detect_ctcss(&vec![0.0; 16_000], 16_000).unwrap(), Detection::NotFound(NotFound::NoSignal));
        let noise = ctcss_signal(1000, 16_000, 2.0, 0.0, 0.3, 0.0);
        assert!(matches!(detect_ctcss(&noise, 16_000).unwrap(), Detection::NotFound(NotFound::Weak)));
    }

    #[test]
    fn off_grid_frequency_is_not_reported_with_high_confidence() {
        let s = ctcss_signal(900, 16_000, 2.0, 0.1, 0.0, 0.0); // 90.0 Hz is not a standard tone
        match detect_ctcss(&s, 16_000).unwrap() {
            Detection::Found(d) => assert_ne!(d.confidence, DetectConfidence::High, "{d:?}"),
            Detection::NotFound(_) => {}
        }
    }

    #[test]
    fn short_input_is_an_error_and_under_one_second_caps_confidence() {
        assert!(matches!(
            detect_ctcss(&vec![0.0; 1000], 16_000),
            Err(DetectError::InsufficientData { needed_ms: 500, .. })
        ));
        assert!(matches!(detect_ctcss(&[0.0; 10], 100), Err(DetectError::InvalidSampleRate(100))));
        let s = ctcss_signal(1000, 16_000, 0.7, 0.1, 0.0, 0.0);
        if let Detection::Found(d) = detect_ctcss(&s, 16_000).unwrap() {
            assert_eq!(d.confidence, DetectConfidence::Low);
        }
    }

    #[test]
    fn detects_dcs_normal_and_inverted_with_time_offsets() {
        for &(code, inverted, offset) in
            &[(23u16, false, 0.0f32), (23, false, 5.3), (131, true, 11.7), (754, false, 19.9)]
        {
            let s = dcs_signal(code, inverted, 16_000, 1.5, 0.2, 0.1, offset);
            match detect_dcs(&s, 16_000).unwrap() {
                Detection::Found(d) => {
                    assert!(
                        d.candidates.contains(&Tone::Dcs { code, inverted }),
                        "{code:03} inv={inverted} off={offset}: {d:?}"
                    );
                    assert!(d.confidence >= DetectConfidence::Medium, "{d:?}");
                }
                other => panic!("{code:03}: {other:?}"),
            }
        }
    }

    #[test]
    fn dcs_023n_reports_the_equivalent_047i_candidate() {
        let s = dcs_signal(23, false, 16_000, 1.5, 0.2, 0.05, 0.0);
        let Detection::Found(d) = detect_dcs(&s, 16_000).unwrap() else { panic!("not found") };
        assert!(d.candidates.contains(&Tone::Dcs { code: 23, inverted: false }));
        assert!(d.candidates.contains(&Tone::Dcs { code: 47, inverted: true }));
    }

    #[test]
    fn dcs_rejects_noise_a_ctcss_tone_and_short_input() {
        let noise = ctcss_signal(1000, 16_000, 2.0, 0.0, 0.3, 0.0);
        assert!(matches!(detect_dcs(&noise, 16_000).unwrap(), Detection::NotFound(_)));
        let ctcss = ctcss_signal(885, 16_000, 2.0, 0.2, 0.0, 0.0);
        assert!(matches!(detect_dcs(&ctcss, 16_000).unwrap(), Detection::NotFound(_)));
        assert!(matches!(detect_dcs(&vec![0.1; 5000], 16_000), Err(DetectError::InsufficientData { .. })));
    }

    #[test]
    fn combined_detection_finds_every_ctcss_tone() {
        for &t in CTCSS_TABLE {
            let s = ctcss_signal(t, 8_000, 2.0, 0.1, 0.02, 0.2);
            let r = detect(&s, 8_000).unwrap();
            assert!(matches!(&r, Reading::Ctcss(d) if d.tone == Tone::Ctcss { deci_hz: t }), "{t}: {r:?}");
        }
        assert_eq!(detect(&vec![0.0; 16_000], 8_000).unwrap(), Reading::Nothing(NotFound::NoSignal));
        assert!(detect(&[0.0; 800], 8_000).is_err());
    }

    #[test]
    fn combined_detection_finds_every_dcs_code_and_does_not_call_it_ctcss() {
        for &code in DCS_TABLE {
            let s = dcs_signal(code, false, 8_000, 1.0, 0.1, 0.02, 3.3);
            let r = detect(&s, 8_000).unwrap();
            assert!(
                matches!(&r, Reading::Dcs(d) if d.candidates.contains(&Tone::Dcs { code, inverted: false })),
                "{code:03}: {r:?}"
            );
        }
    }

    #[test]
    fn samples_that_are_not_audio_are_an_error_and_never_a_tone() {
        for bad in [f32::NAN, f32::INFINITY, 1e30] {
            let mut s = ctcss_signal(885, 8_000, 2.0, 0.1, 0.0, 0.0);
            s[9_000] = bad;
            assert_eq!(detect(&s, 8_000), Err(DetectError::InvalidSamples), "{bad}");
        }
    }
}
