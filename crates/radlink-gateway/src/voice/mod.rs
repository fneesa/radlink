//! Radios as members of voice groups, together with phones and PoC radios.
#![allow(dead_code)] // until the gateway uses it

mod member;
mod sound;

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Proves to the voice server who the radio is. Beside the configuration, for the owner only.
fn token_file(config: &Path, radio: u8) -> PathBuf {
    config.with_file_name(format!("voice-{radio}.token"))
}

/// Exchanges a join code for the token of a radio. Blocks.
pub fn join(config: &Path, radio: &str, code: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(config).map_err(|e| format!("cannot read {}: {e}", config.display()))?;
    let c = radlink_config::parse(&text).map_err(|e| format!("{e:?}"))?;
    let voice = c.voice.ok_or("the configuration has no [voice]")?;
    let radio = voice.radios.iter().map(|r| r.radio).find(|r| r.to_string() == radio);
    let radio = radio.ok_or("this radio is not listed in [[voice.radios]]")?;

    let url = format!("{}/v1/join", voice.server.trim_end_matches('/'));
    let body = json!({ "code": code.trim() }).to_string();
    let mut r = match crate::alert::agent().post(url).header("content-type", "application/json").send(body) {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(403)) => return Err("the code is wrong or no longer valid".into()),
        Err(ureq::Error::StatusCode(429)) => return Err("too many wrong codes; wait 15 minutes".into()),
        Err(e) => return Err(format!("the voice server cannot be used: {e}")),
    };
    let text = r.body_mut().read_to_string().map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    let token = v["token"].as_str().ok_or("this is not a RADLINK voice server")?;
    let file = token_file(config, radio);
    // The code is used up now, so the owner has to know what to do next.
    radlink_service::write_private(&file, token.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}; get a new code and try again", file.display()))?;
    Ok(format!(
        "Radio {radio} is \"{}\" on {} now. A running gateway uses it within seconds.",
        v["device"].as_str().unwrap_or("?"),
        v["server"].as_str().unwrap_or("?")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_service::auth::hash_token;
    use radlink_service::testing::{tmp, write_file, TempDir};
    use radlink_voice::{config as server_config, server};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    const ADMIN: &str = "admin-token-for-tests-0000000000000000";

    /// A voice server, and the directory for its files and those of the gateway.
    struct Server {
        dir: TempDir,
        url: String,
        _stop: oneshot::Sender<()>,
    }

    impl Server {
        async fn start(name: &str, livekit: &str) -> Self {
            let dir = tmp(&format!("voice-{name}"));
            let file = |n: &str| dir.0.join(n).display().to_string();
            write_file(&dir.0.join("tokens"), &format!("admin dewi {}\n", hash_token(ADMIN)));
            let mut c = server_config::parse(include_str!("../../../../configs/voice.example.toml")).unwrap();
            (c.state_file, c.audit_file, c.tokens_file) = (file("state.json"), file("audit.jsonl"), file("tokens"));
            c.livekit.api_url = livekit.into();
            c.livekit.public_url = livekit.replacen("http", "ws", 1);
            let secret = "test-secret-test-secret-test-secret-0";
            let keys = server_config::parse_keys(&format!("devkey: {secret}")).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (_stop, stopped) = oneshot::channel::<()>();
            let app = server::App::new(c, keys).unwrap();
            tokio::spawn(server::run(app, listener, async {
                let _ = stopped.await;
            }));
            Self { dir, url, _stop }
        }

        async fn admin(&self, method: &str, path: &str, body: Value) -> Value {
            let request = axum::http::Request::builder()
                .method(method)
                .uri(format!("{}{path}", self.url))
                .header("authorization", format!("Bearer {ADMIN}"))
                .header("content-type", "application/json")
                .body(body.to_string())
                .unwrap();
            let run = move || ureq::run(request).unwrap().body_mut().read_to_string().unwrap();
            serde_json::from_str(&tokio::task::spawn_blocking(run).await.unwrap()).unwrap()
        }

        async fn device(&self, name: &str, groups: &[&str]) -> String {
            let d = self.admin("POST", "/api/devices", json!({ "name": name, "groups": groups })).await;
            d["id"].as_str().unwrap_or_else(|| panic!("{d}")).to_string()
        }

        async fn code(&self, device: &str) -> String {
            let c = self.admin("POST", &format!("/api/devices/{device}/code"), json!({})).await;
            c["code"].as_str().unwrap_or_else(|| panic!("{c}")).to_string()
        }

        fn config(&self) -> PathBuf {
            let path = self.dir.0.join("gateway.toml");
            let example = include_str!("../../../../configs/gateway.example.toml");
            let voice = format!("[voice]\nserver = \"{}\"\n[[voice.radios]]\nradio = 1\n", self.url);
            std::fs::write(&path, format!("{example}\n{voice}")).unwrap();
            path
        }
    }

    async fn join_as(config: &Path, radio: &'static str, code: &str) -> Result<String, String> {
        let (config, code) = (config.to_path_buf(), code.to_string());
        tokio::task::spawn_blocking(move || join(&config, radio, &code)).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_code_makes_the_radio_a_member() {
        let s = Server::start("join", "http://127.0.0.1:9").await;
        let config = s.config();
        let file = s.dir.0.join("voice-1.token");
        assert!(join_as(&config, "1", "WRONGCODE").await.unwrap_err().contains("wrong"));
        assert!(!file.exists());
        let code = s.code(&s.device("Radio VHF", &[]).await).await;
        assert!(join_as(&config, "2", &code).await.unwrap_err().contains("not listed"), "and the code still works");
        let text = join_as(&config, "1", &code).await.unwrap();
        assert!(text.contains("Radio VHF"), "{text}");
        assert!(std::fs::read_to_string(&file).unwrap().len() >= 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(join_as(&config, "1", &code).await.is_err(), "a code works once");
        assert!(file.exists(), "a failure keeps the old token");
    }
}
