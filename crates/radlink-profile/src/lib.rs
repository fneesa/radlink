//! Radio profile: the hand-off from Programming to Gateway (decision G-04).
//!
//! A profile describes the radio itself (model, band, verified tones, compatibility evidence). It
//! deliberately contains NO PTT wiring, audio device selectors, frequencies or electrical levels:
//! those depend on the installation and are unverified, so the gateway operator supplies them.
//! Converting a profile never selects a PTT method, so the radio stays unable to transmit.

use radlink_config::{AudioSelector, PttMethod, RadioConfig, ToneSupport};
pub use radlink_config::{Band, CompatStatus};
use radlink_tone::{normalize, Tone};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
const MAX_NAME: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadioProfile {
    pub schema_version: u32,
    pub name: String,
    pub model: String,
    pub band: Band,
    #[serde(default = "unverified")]
    pub compat_status: CompatStatus,
    /// Reference to the test evidence behind `compat_status` (required from `partial` upwards).
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default = "no_tone")]
    pub rx_tone: Tone,
    #[serde(default = "no_tone")]
    pub tx_tone: Tone,
    /// Operator who confirmed the tones on the radio (required when a tone is set).
    #[serde(default)]
    pub tone_confirmed_by: Option<String>,
}

fn unverified() -> CompatStatus {
    CompatStatus::Unverified
}
fn no_tone() -> Tone {
    Tone::None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub field: &'static str,
    pub message: String,
}

#[derive(Debug)]
pub enum ProfileError {
    Parse(String),
    Invalid(Vec<Issue>),
}

impl RadioProfile {
    pub fn validate(&self) -> Vec<Issue> {
        let mut v = Vec::new();
        let mut bad = |field, message: &str| v.push(Issue { field, message: message.to_string() });
        if self.schema_version != SCHEMA_VERSION {
            bad("schema_version", &format!("unsupported version {} (expected {SCHEMA_VERSION})", self.schema_version));
        }
        if self.name.trim().is_empty() || self.name.chars().count() > MAX_NAME {
            bad("name", "must be 1..=32 characters");
        }
        if self.model.trim().is_empty() {
            bad("model", "must not be empty");
        }
        if self.compat_status >= CompatStatus::Partial && self.evidence.as_deref().is_none_or(|e| e.trim().is_empty()) {
            bad("evidence", "required when compat_status is partial or supported");
        }
        for (field, tone) in [("rx_tone", self.rx_tone), ("tx_tone", self.tx_tone)] {
            // A non-standard value is an error: it is never rounded to a nearby standard tone here.
            match normalize(tone) {
                Ok(n) if n.tone != tone => bad(field, "not an exact standard tone"),
                Ok(_) => {}
                Err(e) => bad(field, &e.to_string()),
            }
        }
        let has_tone = self.rx_tone != Tone::None || self.tx_tone != Tone::None;
        if has_tone && self.tone_confirmed_by.as_deref().is_none_or(|o| o.trim().is_empty()) {
            bad("tone_confirmed_by", "tones need an operator confirmation");
        }
        v
    }

    /// Gateway entry for this radio. The tone values stay in the profile; a confirmed tone only shows
    /// that the radio can be set to that kind. PTT stays `Unverified` and the status is carried over as is.
    pub fn to_radio_config(&self, id: u8, audio_in: AudioSelector, audio_out: AudioSelector) -> RadioConfig {
        RadioConfig {
            id,
            name: self.name.clone(),
            band: self.band,
            model: self.model.clone(),
            compat_status: self.compat_status,
            audio_in,
            audio_out,
            ptt: PttMethod::Unverified,
            max_tx_secs: 60,
            tones: ToneSupport {
                ctcss: [self.rx_tone, self.tx_tone].iter().any(|t| matches!(t, Tone::Ctcss { .. })),
                dcs: [self.rx_tone, self.tx_tone].iter().any(|t| matches!(t, Tone::Dcs { .. })),
            },
        }
    }
}

pub fn to_toml(p: &RadioProfile) -> Result<String, String> {
    toml::to_string_pretty(p).map_err(|e| e.to_string())
}

pub fn parse(text: &str) -> Result<RadioProfile, ProfileError> {
    let p: RadioProfile = toml::from_str(text).map_err(|e| ProfileError::Parse(e.to_string()))?;
    let issues = p.validate();
    if issues.is_empty() {
        Ok(p)
    } else {
        Err(ProfileError::Invalid(issues))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> RadioProfile {
        RadioProfile {
            schema_version: 1,
            name: "Radio VHF".into(),
            model: "SCOM FC10 PRO".into(),
            band: Band::Vhf,
            compat_status: CompatStatus::Unverified,
            evidence: None,
            rx_tone: Tone::None,
            tx_tone: Tone::None,
            tone_confirmed_by: None,
        }
    }

    fn fields(p: &RadioProfile) -> Vec<&'static str> {
        p.validate().into_iter().map(|i| i.field).collect()
    }

    #[test]
    fn minimal_profile_is_valid_and_round_trips() {
        let p = base();
        assert!(p.validate().is_empty());
        let back = parse(&to_toml(&p).unwrap()).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn tones_need_a_standard_value_and_operator_confirmation() {
        let mut p = base();
        p.tx_tone = Tone::Ctcss { deci_hz: 885 };
        assert_eq!(fields(&p), vec!["tone_confirmed_by"]);
        p.tone_confirmed_by = Some("op".into());
        assert!(p.validate().is_empty());
        let mut round = parse(&to_toml(&p).unwrap()).unwrap();
        assert_eq!(round.tx_tone, Tone::Ctcss { deci_hz: 885 });
        round.rx_tone = Tone::Ctcss { deci_hz: 900 }; // 90.0 Hz is not standard
        assert_eq!(fields(&round), vec!["rx_tone"]);
        round.rx_tone = Tone::Dcs { code: 23, inverted: true };
        assert!(round.validate().is_empty());
    }

    #[test]
    fn trusted_status_requires_evidence() {
        let mut p = base();
        p.compat_status = CompatStatus::Partial;
        assert_eq!(fields(&p), vec!["evidence"]);
        p.evidence = Some("test-2026-12-07-run1".into());
        assert!(p.validate().is_empty());
        p.compat_status = CompatStatus::Experimental;
        p.evidence = None;
        assert!(p.validate().is_empty(), "experimental needs no evidence but is not trusted");
    }

    #[test]
    fn rejects_bad_input() {
        let mut p = base();
        p.schema_version = 2;
        p.name = " ".into();
        p.model.clear();
        assert_eq!(fields(&p), vec!["schema_version", "name", "model"]);
        assert!(matches!(parse("name = 'x'"), Err(ProfileError::Parse(_))));
        let unknown = format!("ptt = 'serial'\n{}", to_toml(&base()).unwrap());
        assert!(matches!(parse(&unknown), Err(ProfileError::Parse(_))), "unknown fields (e.g. PTT) are rejected");
        let mut long = base();
        long.name = "x".repeat(33);
        assert_eq!(fields(&long), vec!["name"]);
    }

    #[test]
    fn conversion_never_enables_ptt_and_fits_a_valid_gateway_config() {
        let sel = |n: &str| AudioSelector { name_contains: Some(n.into()), ..Default::default() };
        let mut p = base();
        p.compat_status = CompatStatus::Partial;
        p.evidence = Some("ev-1".into());
        let rc = p.to_radio_config(3, sel("VHF-card"), sel("VHF-card"));
        assert_eq!(rc.ptt, PttMethod::Unverified);
        assert_eq!((rc.id, rc.band, rc.compat_status), (3, Band::Vhf, CompatStatus::Partial));

        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        cfg.radios.clear();
        cfg.bridges.clear();
        cfg.radios.push(rc);
        let text = toml_for(&cfg);
        assert!(radlink_config::parse(&text).is_ok(), "{text}");
    }

    fn toml_for(cfg: &radlink_config::GatewayConfig) -> String {
        toml::to_string(cfg).unwrap()
    }
}
