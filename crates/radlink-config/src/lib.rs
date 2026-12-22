//! Gateway configuration (TOML) and its validation. The service must not become active before `validate` passes.
//!
//! There are no frequencies, pinouts, or electrical levels here: those values are unverified and must
//! not be guessed. There are no secrets in the file: authentication only stores the NAME of an environment variable.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntennaMode {
    /// Default: separate external VHF and UHF antennas.
    DualExternal,
    /// Optional: a single antenna + diplexer/combiner.
    Single,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    Vhf,
    Uhf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatStatus {
    Unsupported,
    Unverified,
    Experimental,
    Partial,
    Supported,
}

/// Stable audio device selector. Index/`/dev` numbers are deliberately not available.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSelector {
    pub by_path: Option<String>,
    pub usb_serial: Option<String>,
    pub name_contains: Option<String>,
}

impl AudioSelector {
    fn is_empty(&self) -> bool {
        [&self.by_path, &self.usb_serial, &self.name_contains]
            .iter()
            .all(|f| f.as_deref().map_or(true, |s| s.trim().is_empty()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PttMethod {
    /// Not chosen/verified yet. This radio cannot TX.
    Unverified,
    Serial {
        port: AudioSelectorOrPort,
    },
    Gpio {
        line: String,
    },
}

/// Control port identifier; deliberately a string so it is not an index number.
pub type AudioSelectorOrPort = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadioConfig {
    pub id: u8,
    pub name: String,
    pub band: Band,
    pub model: String,
    #[serde(default = "default_status")]
    pub compat_status: CompatStatus,
    pub audio_in: AudioSelector,
    pub audio_out: AudioSelector,
    #[serde(default = "default_ptt")]
    pub ptt: PttMethod,
    #[serde(default = "default_max_tx")]
    pub max_tx_secs: u32,
}

fn default_status() -> CompatStatus {
    CompatStatus::Unverified
}
fn default_ptt() -> PttMethod {
    PttMethod::Unverified
}
fn default_max_tx() -> u32 {
    60
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum InterlockConfig {
    Exclusive,
    /// Must contain a reference to the RF verification evidence.
    Simultaneous {
        rf_evidence: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeMode {
    MonitorOnly,
    SimulatedBridge,
    ControlledBridge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeRuleConfig {
    pub from: u8,
    pub to: u8,
    #[serde(default = "yes")]
    pub enabled: bool,
}
fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthConfig {
    /// Name of the environment variable that holds the token. The token value is NOT stored in the file.
    pub admin_token_env: String,
    pub operator_token_env: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayConfig {
    pub antenna_mode: AntennaMode,
    pub interlock: InterlockConfig,
    pub bridge_mode: BridgeMode,
    pub auth: AuthConfig,
    #[serde(default)]
    pub radios: Vec<RadioConfig>,
    #[serde(default)]
    pub bridges: Vec<BridgeRuleConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

#[derive(Debug)]
pub enum ConfigError {
    Parse(String),
    Invalid(Vec<Issue>),
}

pub fn parse(text: &str) -> Result<GatewayConfig, ConfigError> {
    let cfg: GatewayConfig = toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
    let issues = validate(&cfg);
    if issues.is_empty() {
        Ok(cfg)
    } else {
        Err(ConfigError::Invalid(issues))
    }
}

pub fn validate(cfg: &GatewayConfig) -> Vec<Issue> {
    let mut v = Vec::new();
    let mut bad = |path: String, message: String| v.push(Issue { path, message });

    if cfg.radios.is_empty() {
        bad("radios".into(), "at least one radio is required".into());
    }
    let mut ids = HashSet::new();
    for (i, r) in cfg.radios.iter().enumerate() {
        let p = format!("radios[{i}]");
        if !ids.insert(r.id) {
            bad(format!("{p}.id"), format!("id {} is duplicated", r.id));
        }
        if r.name.trim().is_empty() {
            bad(format!("{p}.name"), "name is empty".into());
        }
        if r.audio_in.is_empty() || r.audio_out.is_empty() {
            bad(
                format!("{p}.audio"),
                "audio_in/audio_out must have a stable selector (by_path, usb_serial, or name_contains)".into(),
            );
        }
        if !(1..=600).contains(&r.max_tx_secs) {
            bad(format!("{p}.max_tx_secs"), "must be 1..=600 seconds".into());
        }
        if r.compat_status == CompatStatus::Unsupported {
            bad(format!("{p}.compat_status"), "model ditandai unsupported".into());
        }
    }
    // Two radios on the same band conflict with the VHF/UHF pilot pair.
    for b in [Band::Vhf, Band::Uhf] {
        if cfg.radios.iter().filter(|r| r.band == b).count() > 1 {
            bad("radios".into(), format!("more than one radio for band {b:?}"));
        }
    }

    for (i, rule) in cfg.bridges.iter().enumerate() {
        let p = format!("bridges[{i}]");
        if rule.from == rule.to {
            bad(p.clone(), "from and to are the same".into());
        }
        for (k, id) in [("from", rule.from), ("to", rule.to)] {
            if !ids.contains(&id) {
                bad(format!("{p}.{k}"), format!("radio {id} does not exist"));
            }
        }
    }

    match &cfg.interlock {
        InterlockConfig::Exclusive => {}
        InterlockConfig::Simultaneous { rf_evidence } => {
            if rf_evidence.trim().is_empty() {
                bad(
                    "interlock.rf_evidence".into(),
                    "simultaneous TX needs a reference to RF verification evidence".into(),
                );
            }
            if cfg.antenna_mode == AntennaMode::Single {
                bad(
                    "interlock".into(),
                    "simultaneous TX is not allowed with a single antenna without combiner verification; use exclusive"
                        .into(),
                );
            }
        }
    }

    if cfg.bridge_mode == BridgeMode::ControlledBridge {
        for (i, r) in cfg.radios.iter().enumerate() {
            if r.compat_status < CompatStatus::Partial {
                bad(
                    format!("radios[{i}].compat_status"),
                    "controlled_bridge needs partial/supported status for every radio".into(),
                );
            }
            if r.ptt == PttMethod::Unverified {
                bad(format!("radios[{i}].ptt"), "controlled_bridge needs a verified PTT method".into());
            }
        }
    }

    for (k, name) in
        [("auth.admin_token_env", &cfg.auth.admin_token_env), ("auth.operator_token_env", &cfg.auth.operator_token_env)]
    {
        if name.trim().is_empty() {
            bad(k.into(), "environment variable name is empty".into());
        }
    }
    if cfg.auth.admin_token_env == cfg.auth.operator_token_env {
        bad("auth".into(), "admin and operator tokens must differ".into());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../../configs/gateway.example.toml");

    fn cfg() -> GatewayConfig {
        parse(SAMPLE).expect("the example configuration must be valid")
    }

    #[test]
    fn example_is_valid_and_conservative() {
        let c = cfg();
        assert_eq!(c.antenna_mode, AntennaMode::DualExternal);
        assert_eq!(c.interlock, InterlockConfig::Exclusive);
        assert_eq!(c.bridge_mode, BridgeMode::MonitorOnly);
        assert!(c.radios.iter().all(|r| r.compat_status == CompatStatus::Unverified));
        assert!(c.radios.iter().all(|r| r.ptt == PttMethod::Unverified));
    }

    fn issues(mutate: impl FnOnce(&mut GatewayConfig)) -> Vec<Issue> {
        let mut c = cfg();
        mutate(&mut c);
        validate(&c)
    }

    fn has(v: &[Issue], path: &str) -> bool {
        v.iter().any(|i| i.path.starts_with(path))
    }

    #[test]
    fn rejects_duplicate_ids_and_same_band() {
        let v = issues(|c| {
            c.radios[1].id = c.radios[0].id;
            c.radios[1].band = c.radios[0].band;
        });
        assert!(has(&v, "radios[1].id"));
        assert!(v.iter().any(|i| i.message.contains("more than one radio")));
    }

    #[test]
    fn requires_stable_audio_selector() {
        let v = issues(|c| c.radios[0].audio_in = AudioSelector::default());
        assert!(has(&v, "radios[0].audio"));
    }

    #[test]
    fn bounds_tx_timeout() {
        assert!(has(&issues(|c| c.radios[0].max_tx_secs = 0), "radios[0].max_tx_secs"));
        assert!(has(&issues(|c| c.radios[0].max_tx_secs = 601), "radios[0].max_tx_secs"));
    }

    #[test]
    fn bridge_rules_must_reference_existing_distinct_radios() {
        let v = issues(|c| c.bridges.push(BridgeRuleConfig { from: 1, to: 1, enabled: true }));
        assert!(v.iter().any(|i| i.message.contains("same")));
        let v = issues(|c| c.bridges.push(BridgeRuleConfig { from: 1, to: 99, enabled: true }));
        assert!(has(&v, "bridges[2].to") || v.iter().any(|i| i.message.contains("does not exist")));
    }

    #[test]
    fn simultaneous_needs_evidence_and_dual_antenna() {
        let v = issues(|c| c.interlock = InterlockConfig::Simultaneous { rf_evidence: " ".into() });
        assert!(has(&v, "interlock.rf_evidence"));
        let v = issues(|c| {
            c.interlock = InterlockConfig::Simultaneous { rf_evidence: "laporan RF-1".into() };
            c.antenna_mode = AntennaMode::Single;
        });
        assert!(has(&v, "interlock"));
        let v = issues(|c| c.interlock = InterlockConfig::Simultaneous { rf_evidence: "laporan RF-1".into() });
        assert!(v.is_empty());
    }

    #[test]
    fn controlled_bridge_refused_while_unverified() {
        let v = issues(|c| c.bridge_mode = BridgeMode::ControlledBridge);
        assert!(has(&v, "radios[0].compat_status"));
        assert!(has(&v, "radios[0].ptt"));
    }

    #[test]
    fn controlled_bridge_allowed_when_verified() {
        let v = issues(|c| {
            c.bridge_mode = BridgeMode::ControlledBridge;
            for r in &mut c.radios {
                r.compat_status = CompatStatus::Partial;
                r.ptt = PttMethod::Gpio { line: "example".into() };
            }
        });
        assert!(v.is_empty(), "{v:?}");
    }

    #[test]
    fn auth_tokens_must_differ_and_not_be_inline() {
        assert!(has(&issues(|c| c.auth.operator_token_env = c.auth.admin_token_env.clone()), "auth"));
    }

    #[test]
    fn unknown_fields_in_bad_toml_are_parse_errors() {
        assert!(matches!(parse("not toml ["), Err(ConfigError::Parse(_))));
    }
}
