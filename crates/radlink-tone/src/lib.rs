//! AutoTone Sync Mode A: normalisasi dan pembandingan nada CTCSS/DCS dari data konfigurasi.
//!
//! Logika murni, tanpa I/O. Tidak pernah "menebak" nada: nilai yang bukan nada standar
//! ditandai `Unverifiable`, kecuali selisihnya hanya pembulatan 0,1 Hz.
//!
//! CATATAN: tabel di bawah adalah tabel referensi umum (EIA CTCSS, kode DCS standar) dan
//! perlu diverifikasi terhadap dokumentasi tiap model radio sebelum dipakai untuk menulis.

use std::fmt;

use serde::Serialize;

/// Nada CTCSS standar dalam satuan 0,1 Hz.
pub const CTCSS_TABLE: &[u16] = &[
    670, 693, 719, 744, 770, 797, 825, 854, 885, 915, 948, 974, 1000, 1035, 1072, 1109, 1148,
    1188, 1230, 1273, 1318, 1365, 1413, 1462, 1514, 1567, 1598, 1622, 1655, 1679, 1713, 1738,
    1773, 1799, 1835, 1862, 1899, 1928, 1966, 1995, 2035, 2065, 2107, 2181, 2257, 2291, 2336,
    2418, 2503, 2541,
];

/// Kode DCS (tiga digit oktal, ditulis sebagai angka desimal dari digitnya, mis. 023 -> 23).
pub const DCS_TABLE: &[u16] = &[
    23, 25, 26, 31, 32, 36, 43, 47, 51, 53, 54, 65, 71, 72, 73, 74, 114, 115, 116, 122, 125,
    131, 132, 134, 143, 145, 152, 155, 156, 162, 165, 172, 174, 205, 212, 223, 225, 226, 243,
    244, 245, 246, 251, 252, 255, 261, 263, 265, 266, 271, 274, 306, 311, 315, 325, 331, 332,
    343, 346, 351, 356, 364, 365, 371, 411, 412, 413, 423, 431, 432, 445, 446, 452, 454, 455,
    462, 464, 465, 466, 503, 506, 516, 523, 526, 532, 546, 565, 606, 612, 624, 627, 631, 632,
    654, 662, 664, 703, 712, 723, 731, 732, 734, 743, 754,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Tone {
    None,
    /// Frekuensi dalam 0,1 Hz (88,5 Hz = 885).
    Ctcss { deci_hz: u16 },
    Dcs { code: u16, inverted: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToneError {
    Invalid(String),
    NotStandard(String),
}

impl fmt::Display for ToneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) => write!(f, "format nada tidak valid: {s}"),
            Self::NotStandard(s) => write!(f, "bukan nada standar: {s}"),
        }
    }
}

impl fmt::Display for Tone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "Off"),
            Self::Ctcss { deci_hz } => write!(f, "{}.{} Hz", deci_hz / 10, deci_hz % 10),
            Self::Dcs { code, inverted } => {
                write!(f, "D{code:03}{}", if *inverted { 'I' } else { 'N' })
            }
        }
    }
}

/// Mem-parse teks konfigurasi: `""`/`off`, `88.5`/`88.5Hz`, `D023N`/`023I`/`DCS 023N`.
pub fn parse(input: &str) -> Result<Tone, ToneError> {
    let s = input.trim();
    let lower = s.to_ascii_lowercase();
    if lower.is_empty() || lower == "off" || lower == "none" {
        return Ok(Tone::None);
    }
    let bad = || ToneError::Invalid(input.to_string());

    let t = lower.strip_prefix("dcs").map(str::trim).unwrap_or(&lower);
    let dcs_text = t.strip_prefix('d').unwrap_or(t);
    // DCS: tiga digit oktal diikuti N/I.
    let is_dcs_shape = dcs_text.len() == 4
        && dcs_text[..3].bytes().all(|b| b.is_ascii_digit())
        && matches!(dcs_text.as_bytes()[3], b'n' | b'i');
    if is_dcs_shape && !lower.contains('.') {
        let digits = &dcs_text[..3];
        if digits.bytes().any(|b| b > b'7') {
            return Err(bad());
        }
        let code: u16 = digits.parse().map_err(|_| bad())?;
        return Ok(Tone::Dcs {
            code,
            inverted: dcs_text.as_bytes()[3] == b'i',
        });
    }

    let num = lower.strip_suffix("hz").map(str::trim).unwrap_or(&lower);
    let (whole, frac) = match num.split_once('.') {
        Some((w, f)) => (w, f),
        None => (num, "0"),
    };
    if whole.is_empty()
        || frac.len() != 1
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let w: u16 = whole.parse().map_err(|_| bad())?;
    let f: u16 = frac.parse().map_err(|_| bad())?;
    let deci_hz = w.checked_mul(10).and_then(|v| v.checked_add(f)).ok_or_else(bad)?;
    Ok(Tone::Ctcss { deci_hz })
}

/// Hasil normalisasi: nada standar plus catatan bila nilai dibulatkan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Normalized {
    pub tone: Tone,
    pub note: Option<String>,
}

/// Menormalkan ke nada standar. CTCSS hanya dibulatkan bila selisihnya <= 0,1 Hz.
pub fn normalize(tone: Tone) -> Result<Normalized, ToneError> {
    match tone {
        Tone::None => Ok(Normalized { tone, note: None }),
        Tone::Ctcss { deci_hz } => {
            if CTCSS_TABLE.contains(&deci_hz) {
                return Ok(Normalized { tone, note: None });
            }
            let near = CTCSS_TABLE
                .iter()
                .copied()
                .find(|t| t.abs_diff(deci_hz) <= 1);
            match near {
                Some(t) => Ok(Normalized {
                    tone: Tone::Ctcss { deci_hz: t },
                    note: Some(format!("{tone} dibulatkan ke {}", Tone::Ctcss { deci_hz: t })),
                }),
                None => Err(ToneError::NotStandard(tone.to_string())),
            }
        }
        Tone::Dcs { code, .. } => {
            if DCS_TABLE.contains(&code) {
                Ok(Normalized { tone, note: None })
            } else {
                Err(ToneError::NotStandard(tone.to_string()))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum SyncOutcome {
    InSync { note: Option<String> },
    OutOfSync { reason: String },
    /// Salah satu sisi tidak dapat dinormalkan; tidak dinyatakan sinkron maupun tidak.
    Unverifiable { reason: String },
}

/// Mode A: membandingkan nada dua sisi (mis. TX radio A vs RX radio B) setelah normalisasi.
pub fn sync_mode_a(a: Tone, b: Tone) -> SyncOutcome {
    let na = match normalize(a) {
        Ok(n) => n,
        Err(e) => return SyncOutcome::Unverifiable { reason: format!("sisi A: {e}") },
    };
    let nb = match normalize(b) {
        Ok(n) => n,
        Err(e) => return SyncOutcome::Unverifiable { reason: format!("sisi B: {e}") },
    };
    if na.tone == nb.tone {
        let note = match (na.note, nb.note) {
            (None, None) => None,
            (x, y) => Some([x, y].into_iter().flatten().collect::<Vec<_>>().join("; ")),
        };
        SyncOutcome::InSync { note }
    } else {
        SyncOutcome::OutOfSync {
            reason: format!("{} tidak sama dengan {}", na.tone, nb.tone),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_and_unique() {
        for t in [CTCSS_TABLE, DCS_TABLE] {
            assert!(t.windows(2).all(|w| w[0] < w[1]));
        }
        assert!(DCS_TABLE.iter().all(|c| c.to_string().bytes().all(|b| b <= b'7')));
    }

    #[test]
    fn parses_common_forms() {
        assert_eq!(parse("").unwrap(), Tone::None);
        assert_eq!(parse("Off").unwrap(), Tone::None);
        assert_eq!(parse("88.5").unwrap(), Tone::Ctcss { deci_hz: 885 });
        assert_eq!(parse("100 Hz").unwrap(), Tone::Ctcss { deci_hz: 1000 });
        assert_eq!(parse("D023N").unwrap(), Tone::Dcs { code: 23, inverted: false });
        assert_eq!(parse("754i").unwrap(), Tone::Dcs { code: 754, inverted: true });
        assert_eq!(parse("DCS 023N").unwrap(), Tone::Dcs { code: 23, inverted: false });
    }

    #[test]
    fn rejects_garbage_and_non_octal() {
        for s in ["abc", "88.55", "D089N", "-5", "1.2.3", "D02N"] {
            assert!(parse(s).is_err(), "{s} harusnya ditolak");
        }
    }

    #[test]
    fn normalize_snaps_only_within_tenth_hz() {
        let n = normalize(Tone::Ctcss { deci_hz: 884 }).unwrap();
        assert_eq!(n.tone, Tone::Ctcss { deci_hz: 885 });
        assert!(n.note.is_some());
        assert!(normalize(Tone::Ctcss { deci_hz: 880 }).is_err());
        assert!(normalize(Tone::Dcs { code: 24, inverted: false }).is_err());
    }

    #[test]
    fn sync_outcomes() {
        let a = parse("88.5").unwrap();
        assert!(matches!(sync_mode_a(a, parse("88.5Hz").unwrap()), SyncOutcome::InSync { note: None }));
        assert!(matches!(sync_mode_a(a, parse("91.5").unwrap()), SyncOutcome::OutOfSync { .. }));
        assert!(matches!(sync_mode_a(a, parse("D023N").unwrap()), SyncOutcome::OutOfSync { .. }));
        assert!(matches!(sync_mode_a(Tone::None, Tone::None), SyncOutcome::InSync { .. }));
        assert!(matches!(sync_mode_a(a, parse("90.0").unwrap()), SyncOutcome::Unverifiable { .. }));
    }

    #[test]
    fn dcs_polarity_matters() {
        let n = parse("D023N").unwrap();
        let i = parse("D023I").unwrap();
        assert!(matches!(sync_mode_a(n, i), SyncOutcome::OutOfSync { .. }));
    }
}
