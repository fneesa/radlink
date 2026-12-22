//! AutoTone Sync Mode A state: detected -> mapped -> applied.
//!
//! Detecting a tone is not the same as being able to change a radio. `Applied` is only reachable
//! through an explicit operator confirmation (or a verified protocol write, which does not exist
//! yet), never automatically from detection or mapping.
//!
//! Analog CTCSS/DCS only. This module must never be used for DMR parameters.

use crate::detect::{CtcssDetection, DcsDetection, DetectConfidence, NotFound, Reading};
use crate::{normalize, Tone};

/// History entries kept per radio.
pub const HISTORY_MAX: usize = 100;

/// What the target radio can do with tones (from its verified profile).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadioToneSupport {
    pub ctcss: bool,
    pub dcs: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneStatus {
    /// Nothing observed yet.
    Idle,
    Detected,
    Mapped,
    Applied,
    Unsupported,
    LowConfidence,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub status: ToneStatus,
    pub note: String,
}

#[derive(Debug, Clone)]
pub struct ToneSync {
    min_confidence: DetectConfidence,
    detected: Option<Tone>,
    mapped: Option<Tone>,
    applied: Option<Tone>,
    status: ToneStatus,
    history: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncError {
    /// The operation needs a different status first.
    WrongState(ToneStatus),
    OperatorRequired,
    /// The confirmed tone differs from the mapped tone.
    ToneMismatch,
}

impl ToneSync {
    pub fn new(min_confidence: DetectConfidence) -> Self {
        Self {
            min_confidence,
            detected: None,
            mapped: None,
            applied: None,
            status: ToneStatus::Idle,
            history: Vec::new(),
        }
    }

    pub fn status(&self) -> ToneStatus {
        self.status
    }
    /// The tone detected from the signal.
    pub fn detected_tone(&self) -> Option<Tone> {
        self.detected
    }
    /// The tone mapped onto the target radio's configuration.
    pub fn mapped_tone(&self) -> Option<Tone> {
        self.mapped
    }
    /// The tone actually applied/confirmed on the radio. Never set by detection alone.
    pub fn applied_tone(&self) -> Option<Tone> {
        self.applied
    }
    pub fn history(&self) -> &[HistoryEntry] {
        &self.history
    }

    fn set(&mut self, status: ToneStatus, note: impl Into<String>) {
        self.status = status;
        if self.history.len() == HISTORY_MAX {
            self.history.remove(0);
        }
        self.history.push(HistoryEntry { status, note: note.into() });
    }

    pub fn observe_ctcss(&mut self, d: &CtcssDetection) {
        self.mapped = None;
        self.detected = Some(d.tone);
        if d.confidence < self.min_confidence {
            self.set(ToneStatus::LowConfidence, format!("{} detected with {:?} confidence", d.tone, d.confidence));
        } else {
            self.set(ToneStatus::Detected, format!("{} detected ({:?})", d.tone, d.confidence));
        }
    }

    /// DCS can be ambiguous: several (code, polarity) pairs share the same bits on air. With more
    /// than one candidate the status is `LowConfidence` and the operator must choose via
    /// [`ToneSync::manual_override`].
    pub fn observe_dcs(&mut self, d: &DcsDetection) {
        self.mapped = None;
        match d.candidates.as_slice() {
            [only] if d.confidence >= self.min_confidence => {
                self.detected = Some(*only);
                self.set(ToneStatus::Detected, format!("{only} detected ({:?})", d.confidence));
            }
            [only] => {
                self.detected = Some(*only);
                self.set(ToneStatus::LowConfidence, format!("{only} detected with {:?} confidence", d.confidence));
            }
            many => {
                self.detected = None;
                let list: Vec<String> = many.iter().map(|t| t.to_string()).collect();
                self.set(
                    ToneStatus::LowConfidence,
                    format!("ambiguous DCS, equivalent on air: {}; operator must choose", list.join(", ")),
                );
            }
        }
    }

    /// Takes the result of [`crate::detect::detect`].
    pub fn observe(&mut self, r: &Reading) {
        match r {
            Reading::Ctcss(d) => self.observe_ctcss(d),
            Reading::Dcs(d) => self.observe_dcs(d),
            Reading::Nothing(NotFound::NoSignal) => self.observe_failure("no signal"),
            Reading::Nothing(NotFound::Weak) => self.observe_failure("no tone stands out"),
        }
    }

    /// Detection failed (e.g. too little audio).
    pub fn observe_failure(&mut self, reason: &str) {
        self.detected = None;
        self.mapped = None;
        self.set(ToneStatus::Failed, reason.to_string());
    }

    /// Maps the detected tone to the target radio, validating that the radio supports its kind.
    pub fn map_to(&mut self, support: RadioToneSupport) -> Result<(), SyncError> {
        if self.status != ToneStatus::Detected {
            return Err(SyncError::WrongState(self.status));
        }
        // A refused tone must not leave the previous mapping behind.
        self.mapped = None;
        let tone = self.detected.expect("Detected implies a tone");
        let supported = match tone {
            Tone::None => true,
            Tone::Ctcss { .. } => support.ctcss,
            Tone::Dcs { .. } => support.dcs,
        };
        if !supported {
            self.set(ToneStatus::Unsupported, format!("target radio does not support {tone}"));
            return Ok(());
        }
        match normalize(tone) {
            Ok(n) => {
                self.mapped = Some(n.tone);
                self.set(ToneStatus::Mapped, n.note.unwrap_or_else(|| format!("{} mapped", n.tone)));
            }
            Err(e) => self.set(ToneStatus::Unsupported, e.to_string()),
        }
        Ok(())
    }

    /// The operator chose a tone by hand (override or resolving an ambiguity). It goes through the
    /// same mapping step; it is not applied until [`ToneSync::confirm_applied`].
    pub fn manual_override(&mut self, operator: &str, tone: Tone, support: RadioToneSupport) -> Result<(), SyncError> {
        if operator.trim().is_empty() {
            return Err(SyncError::OperatorRequired);
        }
        self.detected = Some(tone);
        self.set(ToneStatus::Detected, format!("manual override by {}: {tone}", operator.trim()));
        self.map_to(support)
    }

    /// The operator confirms the tone is set on the radio (manual configuration step). This is the
    /// only way to reach `Applied`.
    pub fn confirm_applied(&mut self, operator: &str, confirmed: Tone) -> Result<(), SyncError> {
        if operator.trim().is_empty() {
            return Err(SyncError::OperatorRequired);
        }
        if self.status != ToneStatus::Mapped {
            return Err(SyncError::WrongState(self.status));
        }
        if self.mapped != Some(confirmed) {
            return Err(SyncError::ToneMismatch);
        }
        self.applied = Some(confirmed);
        self.set(ToneStatus::Applied, format!("confirmed on the radio by {}", operator.trim()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: RadioToneSupport = RadioToneSupport { ctcss: true, dcs: true };
    const CTCSS_ONLY: RadioToneSupport = RadioToneSupport { ctcss: true, dcs: false };

    fn ctcss(deci_hz: u16, confidence: DetectConfidence) -> CtcssDetection {
        CtcssDetection { tone: Tone::Ctcss { deci_hz }, confidence, tone_fraction: 0.9, margin_db: 20.0 }
    }

    fn dcs(candidates: Vec<Tone>, confidence: DetectConfidence) -> DcsDetection {
        DcsDetection { candidates, confidence, score: 0.9, margin: 0.4 }
    }

    #[test]
    fn detection_alone_never_applies() {
        let mut s = ToneSync::new(DetectConfidence::Medium);
        s.observe_ctcss(&ctcss(885, DetectConfidence::High));
        assert_eq!(s.status(), ToneStatus::Detected);
        s.map_to(BOTH).unwrap();
        assert_eq!(s.status(), ToneStatus::Mapped);
        assert_eq!(s.applied_tone(), None, "mapping must not apply a tone");
        assert_eq!(s.detected_tone(), s.mapped_tone());
    }

    #[test]
    fn applied_only_after_operator_confirmation_of_the_mapped_tone() {
        let mut s = ToneSync::new(DetectConfidence::Medium);
        s.observe_ctcss(&ctcss(885, DetectConfidence::High));
        assert_eq!(
            s.confirm_applied("op", Tone::Ctcss { deci_hz: 885 }),
            Err(SyncError::WrongState(ToneStatus::Detected))
        );
        s.map_to(BOTH).unwrap();
        assert_eq!(s.confirm_applied(" ", Tone::Ctcss { deci_hz: 885 }), Err(SyncError::OperatorRequired));
        assert_eq!(s.confirm_applied("op", Tone::Ctcss { deci_hz: 915 }), Err(SyncError::ToneMismatch));
        s.confirm_applied("op", Tone::Ctcss { deci_hz: 885 }).unwrap();
        assert_eq!(s.status(), ToneStatus::Applied);
        assert_eq!(s.applied_tone(), Some(Tone::Ctcss { deci_hz: 885 }));
    }

    #[test]
    fn low_confidence_blocks_mapping() {
        let mut s = ToneSync::new(DetectConfidence::Medium);
        s.observe_ctcss(&ctcss(885, DetectConfidence::Low));
        assert_eq!(s.status(), ToneStatus::LowConfidence);
        assert_eq!(s.map_to(BOTH), Err(SyncError::WrongState(ToneStatus::LowConfidence)));
    }

    #[test]
    fn unsupported_tone_kind_is_reported() {
        let mut s = ToneSync::new(DetectConfidence::Low);
        s.observe_dcs(&dcs(vec![Tone::Dcs { code: 131, inverted: false }], DetectConfidence::High));
        s.map_to(CTCSS_ONLY).unwrap();
        assert_eq!(s.status(), ToneStatus::Unsupported);
        assert_eq!(s.mapped_tone(), None);
    }

    #[test]
    fn ambiguous_dcs_needs_an_operator_choice() {
        let mut s = ToneSync::new(DetectConfidence::Low);
        let both = vec![Tone::Dcs { code: 23, inverted: false }, Tone::Dcs { code: 47, inverted: true }];
        s.observe_dcs(&dcs(both, DetectConfidence::High));
        assert_eq!(s.status(), ToneStatus::LowConfidence);
        assert_eq!(s.detected_tone(), None);
        assert!(s.history().last().unwrap().note.contains("ambiguous"));
        assert_eq!(
            s.manual_override("", Tone::Dcs { code: 23, inverted: false }, BOTH),
            Err(SyncError::OperatorRequired)
        );
        s.manual_override("op", Tone::Dcs { code: 23, inverted: false }, BOTH).unwrap();
        assert_eq!(s.status(), ToneStatus::Mapped);
        assert_eq!(s.applied_tone(), None);
    }

    #[test]
    fn failure_and_history_are_recorded() {
        let mut s = ToneSync::new(DetectConfidence::Low);
        s.observe_failure("not enough audio");
        assert_eq!(s.status(), ToneStatus::Failed);
        assert_eq!(s.history().len(), 1);
        assert_eq!(s.history()[0].status, ToneStatus::Failed);
    }

    #[test]
    fn non_standard_tone_cannot_be_mapped() {
        let mut s = ToneSync::new(DetectConfidence::Low);
        s.observe_ctcss(&ctcss(900, DetectConfidence::High)); // 90.0 Hz: not a standard tone
        s.map_to(BOTH).unwrap();
        assert_eq!(s.status(), ToneStatus::Unsupported);
    }

    #[test]
    fn a_reading_without_a_tone_is_a_failure_and_keeps_the_applied_tone() {
        let mut s = ToneSync::new(DetectConfidence::Medium);
        s.observe(&Reading::Ctcss(ctcss(885, DetectConfidence::High)));
        s.map_to(BOTH).unwrap();
        s.confirm_applied("op", Tone::Ctcss { deci_hz: 885 }).unwrap();
        s.observe(&Reading::Nothing(NotFound::NoSignal));
        assert_eq!(s.status(), ToneStatus::Failed);
        assert_eq!(s.detected_tone(), None);
        assert_eq!(s.applied_tone(), Some(Tone::Ctcss { deci_hz: 885 }), "hearing nothing changes no radio");
    }

    #[test]
    fn history_is_bounded() {
        let mut s = ToneSync::new(DetectConfidence::Low);
        for i in 0..HISTORY_MAX + 5 {
            s.observe_failure(&i.to_string());
        }
        assert_eq!(s.history().len(), HISTORY_MAX);
        assert_eq!(s.history().last().unwrap().note, (HISTORY_MAX + 4).to_string());
    }
}
