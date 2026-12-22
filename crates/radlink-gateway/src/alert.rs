//! Tells people about problems through a webhook.
//!
//! A problem is reported once it has lasted for [`HOLD`], and once more when it is over. Sending runs
//! apart from everything else: an address that does not answer never delays the gateway.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use radlink_config::{AlertFormat, AlertsConfig};
use serde_json::json;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use ureq::tls::{RootCerts, TlsConfig};

/// Shorter interruptions are not worth waking anyone up.
pub const HOLD: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(15);
/// With the growing pauses this is about two hours.
const ATTEMPTS: u32 = 30;

/// Decides when a changing state is worth a message. `None` means that all is well.
#[derive(Debug, Default)]
pub struct Watch {
    told: Option<String>,
    now: Option<String>,
    since: Option<Instant>,
}

impl Watch {
    /// Returns true if `state` has lasted long enough and people were told something else.
    pub fn changed(&mut self, at: Instant, state: Option<String>) -> bool {
        if self.since.is_none() || state != self.now {
            (self.now, self.since) = (state, Some(at));
        }
        let lasted = self.since.is_some_and(|t| at.saturating_duration_since(t) >= HOLD);
        if lasted && self.now != self.told {
            self.told.clone_from(&self.now);
            return true;
        }
        false
    }
}

/// For requests that carry a secret: they are never sent on to another address.
pub fn agent() -> ureq::Agent {
    #[allow(deprecated)] // see archive::tls
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    ureq::Agent::config_builder().tls_config(tls).timeout_global(Some(TIMEOUT)).max_redirects(0).build().into()
}

#[derive(Clone)]
pub struct Target {
    url: String,
    format: AlertFormat,
    source: String,
}

impl Target {
    pub fn load(c: &AlertsConfig, source: &str) -> Result<Self, String> {
        let shown = &c.url_file;
        let url = std::fs::read_to_string(Path::new(shown)).map_err(|e| format!("{shown}: {e}"))?;
        let url = url.trim();
        // The address is a secret: it is never repeated in a message.
        let uri: ureq::http::Uri = url.parse().map_err(|_| format!("{shown} does not contain a valid address"))?;
        let local = matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]"));
        match uri.scheme_str() {
            Some("https") => {}
            Some("http") if local => {}
            _ => return Err(format!("the address in {shown} must start with https://")),
        }
        Ok(Self { url: url.into(), format: c.format, source: source.into() })
    }

    /// Blocks for up to [`TIMEOUT`].
    pub fn send(&self, message: &str) -> Result<(), String> {
        let (kind, body) = match self.format {
            // Chat services differ in the name of the field and ignore the others.
            AlertFormat::Json => {
                ("application/json", json!({ "text": message, "content": message, "source": self.source }).to_string())
            }
            AlertFormat::Text => ("text/plain; charset=utf-8", message.to_string()),
        };
        match agent().post(&self.url).header("content-type", kind).send(body) {
            Ok(r) if r.status().is_success() => Ok(()),
            Ok(r) => Err(format!("the address answered {}", r.status().as_u16())),
            Err(ureq::Error::StatusCode(c)) => Err(format!("the address answered {c}")),
            Err(ureq::Error::Io(e)) => Err(format!("cannot reach the address ({})", e.kind())),
            Err(ureq::Error::Timeout(_)) => Err("the address did not answer in time".into()),
            Err(ureq::Error::HostNotFound) => Err("the host of the address was not found".into()),
            Err(_) => Err("the connection to the address failed".into()),
        }
    }
}

/// Sends messages in order and keeps trying for a while.
pub fn sender(target: Target) -> UnboundedSender<String> {
    let (tx, mut rx) = unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            let mut wait = Duration::from_secs(5);
            for attempt in 1..=ATTEMPTS {
                let (t, m) = (target.clone(), message.clone());
                let result = tokio::task::spawn_blocking(move || t.send(&m)).await;
                let Err(e) = result.unwrap_or_else(|e| Err(e.to_string())) else { break };
                if attempt == 1 || attempt == ATTEMPTS {
                    let end = if attempt == 1 { "trying again" } else { "giving up on this message" };
                    eprintln!("alert not delivered, {end}: {e}");
                }
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_secs(300));
            }
        }
    });
    tx
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers one request per status and returns what it received.
    pub fn receiver(statuses: &'static [u16]) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook?key=secret", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let mut got = Vec::new();
            for s in statuses {
                let (mut c, _) = l.accept().unwrap();
                let (mut text, mut buf) = (String::new(), [0; 4096]);
                loop {
                    let n = c.read(&mut buf).unwrap();
                    text += &String::from_utf8_lossy(&buf[..n]);
                    let length = text
                        .to_lowercase()
                        .split("content-length: ")
                        .nth(1)
                        .and_then(|s| s.split("\r\n").next()?.parse::<usize>().ok());
                    let body = text.split("\r\n\r\n").nth(1).map(str::len);
                    if n == 0 || (length.is_some() && body >= length) {
                        break;
                    }
                }
                got.push(text);
                write!(c, "HTTP/1.1 {s} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            }
            got
        });
        (url, t)
    }

    fn target(url: &str, format: AlertFormat) -> Result<Target, String> {
        // Tests run at the same time, so each call needs its own folder.
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = radlink_service::testing::tmp(&format!("alert-{n}"));
        let f = d.0.join("url");
        std::fs::write(&f, format!("{url}\n")).unwrap();
        Target::load(&AlertsConfig { url_file: f.display().to_string(), format }, "gw")
    }

    #[test]
    fn only_lasting_changes_are_told_and_each_only_once() {
        let mut w = Watch::default();
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let bad = || Some("audio".to_string());
        assert!(!w.changed(at(0), None));
        assert!(!w.changed(at(60), None), "nothing to tell while all is well");
        assert!(!w.changed(at(61), bad()));
        assert!(!w.changed(at(70), None), "a short interruption");
        assert!(!w.changed(at(75), bad()));
        assert!(!w.changed(at(104), bad()));
        assert!(w.changed(at(105), bad()));
        assert!(!w.changed(at(500), bad()));
        assert!(!w.changed(at(501), Some("ptt".into())));
        assert!(w.changed(at(531), Some("ptt".into())), "another problem");
        assert!(!w.changed(at(532), None));
        assert!(w.changed(at(562), None), "well again");
    }

    #[test]
    fn a_message_arrives_and_errors_do_not_reveal_the_address() {
        let (url, server) = receiver(&[200, 500]);
        let t = target(&url, AlertFormat::Json).unwrap();
        t.send("radio \"1\" is not ready").unwrap();
        let e = t.send("x").unwrap_err();
        assert!(e.contains("500") && !e.contains("secret"), "{e}");
        let got = server.join().unwrap();
        assert!(got[0].contains(r#""text":"radio \"1\" is not ready""#), "{}", got[0]);
        let (url, server) = receiver(&[204]);
        target(&url, AlertFormat::Text).unwrap().send("plain").unwrap();
        assert!(server.join().unwrap()[0].ends_with("\r\n\r\nplain"));
    }

    #[test]
    fn only_https_may_leave_the_machine() {
        assert!(target("https://hooks.example.org/a", AlertFormat::Json).is_ok());
        for bad in ["http://hooks.example.org/secret", "ftp://127.0.0.1/secret", "not an address secret", ""] {
            let e = target(bad, AlertFormat::Json).err().unwrap();
            assert!(!e.contains("secret"), "{e}");
        }
    }
}
