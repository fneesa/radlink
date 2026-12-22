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
#[serde(deny_unknown_fields)]
pub struct AudioSelector {
    /// Use the only real sound card of this computer. If there are several, nothing is chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Where the card is connected, as shown by `radlink-gateway --list-audio`, or part of its ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usb_serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_contains: Option<String>,
    /// One side of a stereo card, so that two radios can share it. Without it: the whole card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<Channel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Left,
    Right,
}

impl Channel {
    pub fn index(self) -> usize {
        self as usize
    }

    /// Whether two radios with these settings would hear the same thing on one card.
    pub fn overlap(a: Option<Self>, b: Option<Self>) -> bool {
        a.is_none() || b.is_none() || a == b
    }
}

impl AudioSelector {
    fn names_a_card(&self) -> bool {
        [&self.by_path, &self.usb_serial, &self.name_contains]
            .iter()
            .any(|f| f.as_deref().is_some_and(|s| !s.trim().is_empty()))
    }

    fn is_empty(&self) -> bool {
        !self.auto && !self.names_a_card()
    }

    fn collides(&self, o: &Self) -> bool {
        // Several `auto` radios are allowed: the gateway asks for a choice instead of guessing.
        self.names_a_card()
            && Channel::overlap(self.channel, o.channel)
            && Self { channel: None, ..self.clone() } == Self { channel: None, ..o.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PttMethod {
    /// Not chosen/verified yet. This radio cannot TX.
    Unverified,
    /// The RTS or DTR line of a USB serial adapter with a PTT switch.
    Serial {
        /// A name that stays with the adapter, see `radlink-gateway --list-serial`.
        port: String,
        /// From the manual of the adapter. Never guessed, so there is no default.
        line: SerialLine,
        /// Time from the PTT to the first sound: a radio needs a moment until it transmits.
        #[serde(default = "default_lead")]
        lead_ms: u32,
    },
    Gpio {
        line: String,
    },
}

impl PttMethod {
    pub fn is_physical(&self) -> bool {
        *self != Self::Unverified
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialLine {
    Rts,
    Dtr,
}

fn default_lead() -> u32 {
    200
}

/// `/dev/ttyUSB0` can be another adapter, and so another radio, after the next start.
fn is_lasting_port(port: &str) -> bool {
    let linux = ["/dev/serial/by-id/", "/dev/serial/by-path/"].iter().find_map(|dir| port.strip_prefix(dir));
    let windows = port.get(..3).filter(|c| c.eq_ignore_ascii_case("COM")).map(|_| &port[3..]);
    linux.is_some_and(|n| !n.is_empty() && !n.contains('/'))
        || windows.is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    #[serde(default)]
    pub tones: ToneSupport,
}

/// Which tones the operator knows this radio can be set to. Nothing is assumed from the model name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToneSupport {
    #[serde(default)]
    pub ctcss: bool,
    #[serde(default)]
    pub dcs: bool,
}

fn default_gateway_id() -> String {
    "gateway".into()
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
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    /// Name of the environment variable that holds the token. The token value is NOT stored in the file.
    pub admin_token_env: String,
    pub operator_token_env: String,
    /// Optional file with one named credential per line (`<role> <name> <sha256 of the token>`).
    /// It is re-read while running, so tokens can be rotated or revoked without a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_file: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAccess {
    /// Only loopback addresses may be bound.
    #[default]
    Disabled,
    /// The operator states that a TLS reverse proxy is in front of the gateway.
    BehindTlsProxy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    #[serde(default)]
    pub remote_access: RemoteAccess,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioConfig {
    /// Opens capture streams to measure levels. Needed for `[voice]`, which also plays to radios.
    #[serde(default)]
    pub capture: bool,
}

/// Copies the audit log to a central PostgreSQL. The gateway works without it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveConfig {
    /// File with the connection URL. It holds a password, so it is not part of this file.
    pub url_file: String,
    /// PEM file with the CA of the database server; without it the system's CAs are used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
}

/// Tells people about problems by calling a web address (a "webhook").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertsConfig {
    /// File with the address. Whoever knows it can send messages, so it is not part of this file.
    pub url_file: String,
    #[serde(default)]
    pub format: AlertFormat,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertFormat {
    /// `{"text": "...", "content": "...", "source": "..."}`
    #[default]
    Json,
    /// Only the message.
    Text,
}

/// Radios as members of voice groups, together with phones and PoC radios.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceConfig {
    /// Address of the voice server (`radlink-voice`). Without it an administrator can join one on
    /// the dashboard, and this section only has settings for the radios.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// The only server that can be joined on the dashboard. A radio that transmits for its group
    /// needs one of the two: a stolen token for the dashboard must not let strangers transmit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_server: Option<String>,
    #[serde(default)]
    pub radios: Vec<VoiceRadio>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceRadio {
    pub radio: u8,
    /// Also transmits what the group says. Without it the group only hears this radio.
    #[serde(default)]
    pub transmit: bool,
    /// Sound above this level counts as a received signal.
    #[serde(default = "default_open")]
    pub open_dbfs: i32,
    /// The signal counts for so long after the last sound, because speech has pauses.
    #[serde(default = "default_hang")]
    pub hang_ms: u32,
}

impl VoiceRadio {
    /// With the default settings.
    pub fn new(radio: u8) -> Self {
        Self { radio, transmit: false, open_dbfs: default_open(), hang_ms: default_hang() }
    }
}

fn default_open() -> i32 {
    -45
}

fn default_hang() -> u32 {
    600
}

/// `secure` (such as `https://`), or `plain` for a server without encryption that is given by a
/// local IP address.
pub fn check_url(url: &str, secure: &str, plain: &str) -> Result<(), String> {
    // People decide by the address they see, and `https://a.example@b.example` leads to b.example.
    if url.contains(|c: char| c.is_whitespace() || c.is_control() || "@\\?#".contains(c)) {
        return Err("must not contain spaces or any of @ \\ ? #".into());
    }
    if url.strip_prefix(secure).is_some_and(|rest| !rest.is_empty()) {
        return Ok(());
    }
    let host = url.strip_prefix(plain).map(|r| r.split([':', '/']).next().unwrap_or(""));
    if host.and_then(|h| h.parse::<std::net::Ipv4Addr>().ok()).is_some_and(|a| a.is_loopback() || a.is_private()) {
        return Ok(());
    }
    Err(format!("must start with {secure}"))
}

/// The central overview of several gateways (`radlink-gateway --central`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CentralConfig {
    pub database: ArchiveConfig,
    /// Same format as a gateway's token file, but with tokens of its own.
    pub tokens_file: String,
    /// A gateway reports every 15 seconds.
    #[serde(default = "default_offline")]
    pub offline_after_secs: u32,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub alerts: Option<AlertsConfig>,
}

fn default_offline() -> u32 {
    90
}

pub fn parse_central(text: &str) -> Result<CentralConfig, String> {
    let c: CentralConfig = toml::from_str(text).map_err(|e| e.to_string())?;
    if !(30..=86_400).contains(&c.offline_after_secs) {
        return Err("offline_after_secs must be 30..=86400".into());
    }
    Ok(c)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    /// Written to every audit record so logs from several gateways can be told apart.
    #[serde(default = "default_gateway_id")]
    pub gateway_id: String,
    pub antenna_mode: AntennaMode,
    pub interlock: InterlockConfig,
    pub bridge_mode: BridgeMode,
    pub auth: AuthConfig,
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub audio: AudioConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<ArchiveConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alerts: Option<AlertsConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceConfig>,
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

    let id = &cfg.gateway_id;
    if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        bad("gateway_id".into(), "must be 1..=64 letters, digits, '-', '_' or '.'".into());
    }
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
                "audio_in/audio_out must be auto or have a stable selector (by_path, usb_serial, or name_contains)"
                    .into(),
            );
        }
        for (name, s) in [("audio_in", &r.audio_in), ("audio_out", &r.audio_out)] {
            if s.auto && s.names_a_card() {
                bad(format!("{p}.{name}"), "auto cannot be combined with by_path, usb_serial or name_contains".into());
            }
        }
        if !(1..=600).contains(&r.max_tx_secs) {
            bad(format!("{p}.max_tx_secs"), "must be 1..=600 seconds".into());
        }
        if let PttMethod::Serial { port, lead_ms, .. } = &r.ptt {
            if !is_lasting_port(port) {
                let how = "must be COM<n>, or a name in /dev/serial/by-id or /dev/serial/by-path (see --list-serial)";
                bad(format!("{p}.ptt.port"), how.into());
            }
            let same =
                |o: &RadioConfig| matches!(&o.ptt, PttMethod::Serial { port: p, .. } if p.eq_ignore_ascii_case(port));
            if let Some(o) = cfg.radios[..i].iter().find(|o| same(o)) {
                bad(format!("{p}.ptt.port"), format!("same port as radio {}", o.id));
            }
            if *lead_ms > 1_000 {
                bad(format!("{p}.ptt.lead_ms"), "must be 0..=1000".into());
            }
        }
        if r.compat_status == CompatStatus::Unsupported {
            bad(format!("{p}.compat_status"), "the model is marked unsupported".into());
        }
    }
    // One soundcard feeding two radios would put one radio's audio on the other.
    for (i, r) in cfg.radios.iter().enumerate() {
        for o in &cfg.radios[..i] {
            if r.audio_in.collides(&o.audio_in) {
                bad(format!("radios[{i}].audio_in"), format!("same selector as radio {}", o.id));
            }
            if r.audio_out.collides(&o.audio_out) {
                bad(format!("radios[{i}].audio_out"), format!("same selector as radio {}", o.id));
            }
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

    if let Some(voice) = &cfg.voice {
        if let Some(Err(e)) = voice.server.as_ref().map(|s| check_url(s, "https://", "http://")) {
            bad("voice.server".into(), e);
        }
        // Otherwise nothing that a radio receives would ever reach the group. Without a server here
        // the dashboard says so when somebody wants to join.
        if voice.server.is_some() && !cfg.audio.capture {
            bad("audio.capture".into(), "must be true for [voice]".into());
        }
        let allowed = voice.allowed_server.as_ref();
        if let Some(Err(e)) = allowed.map(|s| check_url(s, "https://", "http://")) {
            bad("voice.allowed_server".into(), e);
        } else if voice.server.is_some() && allowed.is_some() {
            bad("voice.allowed_server".into(), "has no effect together with voice.server; remove one of them".into());
        } else if voice.server.is_none() && allowed.is_none() && voice.radios.iter().any(|r| r.transmit) {
            let text = "a radio with transmit = true needs the address of the voice server that may use it";
            bad("voice.allowed_server".into(), text.into());
        }
        if voice.server.is_some() && voice.radios.is_empty() {
            bad("voice.radios".into(), "at least one radio is required".into());
        }
        for (i, r) in voice.radios.iter().enumerate() {
            let p = format!("voice.radios[{i}]");
            if !ids.contains(&r.radio) {
                bad(format!("{p}.radio"), format!("radio {} does not exist", r.radio));
            }
            if voice.radios[..i].iter().any(|o| o.radio == r.radio) {
                bad(format!("{p}.radio"), format!("radio {} is listed twice", r.radio));
            }
            if !(-90..=0).contains(&r.open_dbfs) {
                bad(format!("{p}.open_dbfs"), "must be -90..=0".into());
            }
            if !(200..=3_000).contains(&r.hang_ms) {
                bad(format!("{p}.hang_ms"), "must be 200..=3000".into());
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

    const VOICE: &str = "[voice]\nserver = \"https://voice.example.org\"\n[[voice.radios]]\nradio = 1\n";

    fn with_voice() -> String {
        format!("{SAMPLE}\n{VOICE}").replace("capture = false", "capture = true")
    }

    #[test]
    fn a_radio_in_a_voice_group_only_listens_unless_told_otherwise() {
        assert!(parse(&format!("{SAMPLE}\n{VOICE}")).is_err(), "nobody would hear it without capture");
        let c = parse(&with_voice()).unwrap();
        let v = c.voice.unwrap();
        assert_eq!(v.radios, [VoiceRadio { radio: 1, transmit: false, open_dbfs: -45, hang_ms: 600 }]);
        assert!(cfg().voice.is_none());
    }

    #[test]
    fn a_serial_ptt_needs_a_lasting_port_and_an_explicit_line() {
        let radio = |ptt: &str| SAMPLE.replacen("max_tx_secs = 60", &format!("max_tx_secs = 60\nptt = {ptt}"), 1);
        let good = |port: &str| radio(&format!("{{ kind = \"serial\", port = {port:?}, line = \"dtr\" }}"));
        assert!(parse(&radio("{ kind = \"serial\", port = \"COM3\" }")).is_err(), "the line is never guessed");
        assert!(!cfg().radios[0].ptt.is_physical());
        for port in ["/dev/serial/by-id/usb-x-if00", "/dev/serial/by-path/pci-0-port0", "COM3", "com12"] {
            let c = parse(&good(port)).unwrap_or_else(|e| panic!("{port}: {e:?}"));
            let expected = PttMethod::Serial { port: port.into(), line: SerialLine::Dtr, lead_ms: 200 };
            assert_eq!(c.radios[0].ptt, expected);
            assert!(c.radios[0].ptt.is_physical());
        }
        let paths = |ptt: [PttMethod; 2]| {
            let mut c = cfg();
            for (r, p) in c.radios.iter_mut().zip(ptt) {
                r.ptt = p;
            }
            validate(&c).into_iter().map(|i| i.path).collect::<Vec<_>>()
        };
        let serial = |port: &str, lead_ms| PttMethod::Serial { port: port.into(), line: SerialLine::Rts, lead_ms };
        for port in
            ["", "/dev/ttyUSB0", "ttyUSB0", "COM", "COMx", "/dev/serial/by-id/", "/dev/serial/by-id/../../ttyS0"]
        {
            assert_eq!(paths([serial(port, 0), PttMethod::Unverified]), ["radios[0].ptt.port"], "{port}");
        }
        assert_eq!(paths([serial("COM3", 1_000), serial("COM4", 0)]), [""; 0]);
        assert_eq!(paths([serial("COM3", 1_001), PttMethod::Unverified]), ["radios[0].ptt.lead_ms"]);
        assert_eq!(paths([serial("COM3", 0), serial("com3", 0)]), ["radios[1].ptt.port"]);
    }

    #[test]
    fn settings_for_voice_need_no_server_because_the_dashboard_can_join_one() {
        let mut c = parse(&with_voice().replace("server = \"https://voice.example.org\"\n", "")).unwrap();
        let v = c.voice.as_mut().unwrap();
        assert_eq!((&v.server, &v.radios), (&None, &vec![VoiceRadio::new(1)]));
        assert_eq!(VoiceRadio::new(1), VoiceRadio { radio: 1, transmit: false, open_dbfs: -45, hang_ms: 600 });
        v.radios[0].transmit = true;
        v.allowed_server = Some("https://voice.example.org".into());
        assert_eq!(parse(&toml::to_string(&c).unwrap()).unwrap(), c, "the archive stores it as text");
    }

    /// Otherwise a stolen token for the dashboard could let strangers use the transmitter.
    #[test]
    fn whoever_lets_a_radio_transmit_for_a_group_has_to_name_the_server() {
        let mut c = parse(&with_voice()).unwrap();
        let mut path = |server: Option<&str>, allowed: Option<&str>| {
            let v = c.voice.as_mut().unwrap();
            v.radios[0].transmit = true;
            (v.server, v.allowed_server) = (server.map(Into::into), allowed.map(Into::into));
            validate(&c).into_iter().map(|i| i.path).collect::<Vec<_>>()
        };
        let good = Some("https://voice.example.org");
        assert_eq!(path(good, None), [""; 0]);
        assert_eq!(path(None, good), [""; 0]);
        assert_eq!(path(None, None), ["voice.allowed_server"]);
        assert_eq!(path(None, Some("http://voice.example.org")), ["voice.allowed_server"]);
        assert_eq!(path(good, good), ["voice.allowed_server"], "one of them would have no effect");
    }

    /// It can be written before the sound is set up.
    #[test]
    fn the_allowed_server_can_be_set_alone() {
        let text = format!("{SAMPLE}\n[voice]\nallowed_server = \"https://voice.example.org\"\n");
        assert_eq!(parse(&text).map(|c| c.audio.capture).map_err(|e| format!("{e:?}")), Ok(false));
    }

    #[test]
    fn wrong_voice_settings_are_refused() {
        let base = || parse(&with_voice()).unwrap();
        let path = |change: &dyn Fn(&mut VoiceConfig)| {
            let mut c = base();
            change(c.voice.as_mut().unwrap());
            validate(&c).into_iter().map(|i| i.path).collect::<Vec<_>>()
        };
        assert_eq!(path(&|_| {}), [""; 0]);
        assert_eq!(path(&|v| v.radios.clear()), ["voice.radios"]);
        assert_eq!(path(&|v| v.radios[0].radio = 9), ["voice.radios[0].radio"]);
        assert_eq!(path(&|v| v.radios.push(v.radios[0].clone())), ["voice.radios[1].radio"]);
        for dbfs in [-91, 1] {
            assert_eq!(path(&|v| v.radios[0].open_dbfs = dbfs), ["voice.radios[0].open_dbfs"]);
        }
        for ms in [199, 3_001] {
            assert_eq!(path(&|v| v.radios[0].hang_ms = ms), ["voice.radios[0].hang_ms"]);
        }
        for url in [
            "http://voice.example.org",
            "http://8.8.8.8",
            "voice.example.org",
            "https://",
            "http://10.0.0.1.example.org",
            // These lead to example.net, although they do not look like it.
            "https://voice.example.org@example.net",
            "http://10.0.0.1:x@example.net/",
            "https://voice.example.org\\@example.net",
            "https://example.net/ https://voice.example.org",
            "https://example.net?https://voice.example.org",
            "https://example.net#voice.example.org",
        ] {
            assert_eq!(path(&|v| v.server = Some(url.into())), ["voice.server"], "{url}");
        }
        for url in ["http://127.0.0.1:8300", "http://192.168.1.5", "https://voice.example.org/"] {
            assert_eq!(path(&|v| v.server = Some(url.into())), [""; 0], "{url}");
        }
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

    #[test]
    fn misspelled_keys_are_rejected_instead_of_silently_using_defaults() {
        let typo = SAMPLE.replacen("max_tx_secs", "max_tx_sec", 1);
        assert!(matches!(parse(&typo), Err(ConfigError::Parse(m)) if m.contains("max_tx_sec")));
        let typo = format!("antena_mode = \"single\"\n{SAMPLE}");
        assert!(matches!(parse(&typo), Err(ConfigError::Parse(_))));
    }

    #[test]
    fn optional_sections_default_to_the_safe_choice() {
        let c = cfg();
        assert_eq!(c.network.remote_access, RemoteAccess::Disabled);
        assert!(!c.audio.capture);
        assert_eq!(c.auth.tokens_file, None);
    }

    #[test]
    fn two_radios_may_share_a_card_only_as_left_and_right() {
        let share = |a: Option<Channel>, b: Option<Channel>| {
            issues(|c| {
                c.radios[0].audio_in =
                    AudioSelector { name_contains: Some("Card".into()), channel: a, ..Default::default() };
                c.radios[1].audio_in =
                    AudioSelector { name_contains: Some("Card".into()), channel: b, ..Default::default() };
            })
        };
        assert!(share(Some(Channel::Left), Some(Channel::Right)).is_empty());
        assert!(has(&share(Some(Channel::Left), Some(Channel::Left)), "radios[1].audio_in"));
        assert!(has(&share(None, Some(Channel::Left)), "radios[1].audio_in"));
    }

    #[test]
    fn the_central_example_is_valid_and_mistakes_are_not() {
        let example = include_str!("../../../configs/central.example.toml");
        let c = parse_central(example).unwrap();
        assert_eq!((c.offline_after_secs, c.alerts), (90, None));
        assert!(parse_central(&example.replace("offline_after_secs = 90", "offline_after_secs = 5")).is_err());
        assert!(parse_central(&format!("{example}\nunknown = 1")).is_err());
    }

    #[test]
    fn auto_stands_alone() {
        let auto = || AudioSelector { auto: true, ..Default::default() };
        assert!(issues(|c| c.radios[0].audio_in = auto()).is_empty());
        assert!(has(
            &issues(|c| c.radios[0].audio_in = AudioSelector { name_contains: Some("x".into()), ..auto() }),
            "radios[0].audio_in"
        ));
    }

    #[test]
    fn two_radios_may_not_share_one_soundcard_selector() {
        let card = || AudioSelector { usb_serial: Some("A1".into()), ..Default::default() };
        let v = issues(|c| (c.radios[0].audio_in, c.radios[1].audio_in) = (card(), card()));
        assert!(has(&v, "radios[1].audio_in"));
        let v = issues(|c| (c.radios[0].audio_out, c.radios[1].audio_out) = (card(), card()));
        assert!(has(&v, "radios[1].audio_out"));
    }

    #[test]
    fn gateway_id_must_be_a_plain_identifier() {
        assert!(has(&issues(|c| c.gateway_id = " ".into()), "gateway_id"));
        assert!(has(&issues(|c| c.gateway_id = "a\nb".into()), "gateway_id"));
        assert!(issues(|c| c.gateway_id = "site-01.north".into()).is_empty());
    }
}
