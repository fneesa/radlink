//! `voice.toml`

use radlink_config::NetworkConfig;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceConfig {
    /// Shown in the app.
    pub name: String,
    /// Where the app connects.
    pub public_url: String,
    pub state_file: String,
    pub audit_file: String,
    pub tokens_file: String,
    #[serde(default = "default_limit")]
    pub floor_limit_secs: u64,
    pub livekit: LiveKitConfig,
    #[serde(default)]
    pub network: NetworkConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveKitConfig {
    /// LiveKit as this server reaches it.
    pub api_url: String,
    /// LiveKit as the app reaches it.
    pub public_url: String,
    pub keys_file: String,
}

fn default_limit() -> u64 {
    60
}

/// `secure://`, or without encryption for a test server given by a local IP address.
fn check_url(name: &str, url: &str, secure: &str, plain: &str) -> Result<(), String> {
    if url.strip_prefix(secure).is_some_and(|rest| !rest.is_empty()) {
        return Ok(());
    }
    let host = url.strip_prefix(plain).map(|r| r.split([':', '/']).next().unwrap_or(""));
    if host.and_then(|h| h.parse::<std::net::Ipv4Addr>().ok()).is_some_and(|a| a.is_loopback() || a.is_private()) {
        return Ok(());
    }
    Err(format!("{name} must start with {secure}"))
}

pub fn parse(text: &str) -> Result<VoiceConfig, String> {
    let c: VoiceConfig = toml::from_str(text).map_err(|e| e.to_string())?;
    if !(10..=300).contains(&c.floor_limit_secs) {
        return Err("floor_limit_secs must be 10..=300".into());
    }
    check_url("public_url", &c.public_url, "https://", "http://")?;
    // Without TLS, so only for the same machine or a private network.
    if !c.livekit.api_url.starts_with("http://") {
        return Err("livekit.api_url must start with http://".into());
    }
    check_url("livekit.public_url", &c.livekit.public_url, "wss://", "ws://")?;
    Ok(c)
}

#[derive(Clone)]
pub struct Keys {
    pub key: String,
    pub secret: String,
}

/// The key file of LiveKit itself: `<key>: <secret>`. Errors never repeat its content.
pub fn parse_keys(text: &str) -> Result<Keys, String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'));
    let (key, secret) = line.and_then(|l| l.split_once(':')).ok_or("expected one line `<key>: <secret>`")?;
    let (key, secret) = (key.trim().to_string(), secret.trim().to_string());
    if key.is_empty() || secret.len() < 32 {
        return Err("the LiveKit secret must have at least 32 characters".into());
    }
    Ok(Keys { key, secret })
}

#[cfg(test)]
mod tests {
    use super::*;
    const EXAMPLE: &str = include_str!("../../../configs/voice.example.toml");

    #[test]
    fn the_example_configuration_is_valid() {
        let c = parse(EXAMPLE).unwrap();
        assert_eq!((c.name.as_str(), c.floor_limit_secs), ("RADLINK", 60));
    }

    #[test]
    fn mistakes_are_named() {
        for (from, to, part) in [
            ("floor_limit_secs = 60 ", "floor_limit_secs = 9 ", "floor_limit_secs"),
            ("floor_limit_secs = 60 ", "floor_limit_secs = 301 ", "floor_limit_secs"),
            ("https://voice.example.org", "http://voice.example.org", "public_url"),
            ("wss://live.example.org", "ws://live.example.org", "livekit.public_url"),
            ("name = \"RADLINK\"", "nome = \"RADLINK\"", "nome"),
        ] {
            let text = EXAMPLE.replacen(from, to, 1);
            assert_ne!(text, EXAMPLE);
            let e = parse(&text).unwrap_err();
            assert!(e.contains(part), "{e}");
        }
    }

    #[test]
    fn a_test_server_on_this_machine_needs_no_certificate() {
        let text = EXAMPLE
            .replace("https://voice.example.org", "http://127.0.0.1:8300")
            .replace("wss://live.example.org", "ws://10.0.2.2:7880");
        parse(&text).unwrap();
    }

    #[test]
    fn the_livekit_key_is_read_and_a_mistake_does_not_show_it() {
        assert_eq!(parse_keys("# comment\n\nAPIabc: s3cret-s3cret-s3cret-s3cret-s3cret\n").unwrap().key, "APIabc");
        for bad in ["", "APIabc", "APIabc: short-secret"] {
            let e = parse_keys(bad).err().unwrap();
            assert!(!e.contains("short-secret"), "{e}");
        }
    }
}
