//! What a release looks like to the updater, and the checks before anything of it is used.
//!
//! `update.txt` has two lines: an Ed25519 signature in hex, and the signed JSON. The JSON pins the
//! installer by size and SHA-256, so neither GitHub nor the network has to be trusted.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ring::digest::{Context, SHA256};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};
use ureq::tls::{RootCerts, TlsConfig};
use ureq::Agent;

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub const SETUP: &str = "radlink-setup-x64.exe";
/// Part of the signed text, so that a signature made for something else is never accepted.
const PRODUCT: &str = "radlink-windows-x64";
const MAX_SETUP: u64 = 500 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl std::str::FromStr for Version {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let parts: Option<Vec<u32>> = s.trim().split('.').map(|p| p.parse().ok()).collect();
        parts.and_then(|p| p.try_into().ok()).map(Version).ok_or_else(|| format!("'{}' is not a version", s.trim()))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0[0], self.0[1], self.0[2])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Release {
    product: String,
    version: String,
    size: u64,
    sha256: String,
}

impl Release {
    pub fn version(&self) -> Version {
        self.version.parse().expect("checked when the release was read")
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Res<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("not a hexadecimal value".into());
    }
    Ok((0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16)).collect::<Result<_, _>>()?)
}

fn digest(path: &Path) -> Res<(u64, String)> {
    let (mut f, mut c, mut size) = (File::open(path)?, Context::new(&SHA256), 0);
    let mut buf = vec![0; 64 * 1024];
    loop {
        match f.read(&mut buf)? {
            0 => return Ok((size, hex(c.finish().as_ref()))),
            n => {
                size += n as u64;
                c.update(&buf[..n]);
            }
        }
    }
}

/// A new key pair as (private seed, public key), both in hex.
pub fn new_key() -> Res<(String, String)> {
    let seed: [u8; 32] =
        ring::rand::generate(&ring::rand::SystemRandom::new()).map_err(|_| "no random numbers")?.expose();
    let pair = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|e| e.to_string())?;
    Ok((hex(&seed), hex(pair.public_key().as_ref())))
}

/// The content of `update.txt` for an installer.
pub fn sign(setup: &Path, version: &str, seed: &str) -> Res<String> {
    let pair = Ed25519KeyPair::from_seed_unchecked(&unhex(seed)?).map_err(|e| e.to_string())?;
    let version = version.parse::<Version>()?.to_string();
    let (size, sha256) = digest(setup)?;
    let json = serde_json::to_string(&Release { product: PRODUCT.into(), version, size, sha256 })?;
    Ok(format!("{}\n{json}\n", hex(pair.sign(json.as_bytes()).as_ref())))
}

/// Reads `update.txt`. Nothing in it is looked at before the signature is checked.
pub fn verify(text: &str, public: &str) -> Res<Release> {
    let (signature, json) = text.trim_end().split_once('\n').ok_or("the update information is incomplete")?;
    UnparsedPublicKey::new(&ED25519, unhex(public)?)
        .verify(json.as_bytes(), &unhex(signature)?)
        .map_err(|_| "the update information is not signed with the RADLINK key")?;
    let r: Release = serde_json::from_str(json)?;
    if r.product != PRODUCT {
        return Err("the update is for another product".into());
    }
    r.version.parse::<Version>()?;
    if r.size > MAX_SETUP {
        return Err("the update is implausibly large".into());
    }
    Ok(r)
}

pub fn agent() -> Agent {
    // See radlink-gateway's archive.rs for why this provider.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(1800)))
        .build()
        .new_agent()
}

/// The newest release, if it is newer than `installed`. An older one is never offered.
pub fn newer(agent: &Agent, feed: &str, public: &str, installed: Version) -> Res<Option<Release>> {
    let url = format!("{feed}/latest/download/update.txt");
    let text = agent.get(&url).call()?.body_mut().with_config().limit(10_000).read_to_string()?;
    Ok(Some(verify(&text, public)?).filter(|r| r.version() > installed))
}

/// Whether the gateway at this address says that a radio transmits. No answer means no.
pub fn transmitting(agent: &Agent, gateway: &str) -> bool {
    let request = agent.get(format!("{gateway}/readyz")).config().http_status_as_error(false);
    let answer = request.timeout_global(Some(Duration::from_secs(5))).build().call();
    let text = answer.ok().and_then(|mut r| r.body_mut().read_to_string().ok()).unwrap_or_default();
    serde_json::from_str::<serde_json::Value>(&text).is_ok_and(|v| v["transmitting"] == true)
}

/// Downloads the installer. The file exists afterwards only if it is exactly the signed one.
pub fn download(agent: &Agent, feed: &str, r: &Release, to: &Path) -> Res<()> {
    let result = (|| {
        let url = format!("{feed}/download/v{}/{SETUP}", r.version());
        let mut body = agent.get(&url).call()?.into_body().into_with_config().limit(r.size + 1).reader();
        let mut f = File::create(to)?;
        std::io::copy(&mut body, &mut f)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        if digest(to)? != (r.size, r.sha256.clone()) {
            return Err("the downloaded installer is not the signed one".into());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn dir(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("radlink-up-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    /// Serves `update.txt` and one installer like GitHub does.
    fn server(update: String, version: &str, setup: &'static [u8]) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let feed = format!("http://{}", l.local_addr().unwrap());
        let setup_path = format!("/download/v{version}/{SETUP}");
        std::thread::spawn(move || {
            for s in l.incoming() {
                let mut s = s.unwrap();
                let lines: Vec<String> =
                    BufReader::new(&s).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
                let path = lines[0].split(' ').nth(1).unwrap();
                let (code, body) = match path {
                    "/latest/download/update.txt" => (200, update.as_bytes()),
                    p if p == setup_path => (200, setup),
                    _ => (404, &b""[..]),
                };
                write!(s, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                s.write_all(body).unwrap();
            }
        });
        feed
    }

    fn v(s: &str) -> Version {
        s.parse().unwrap()
    }

    #[test]
    fn a_transmitting_gateway_is_noticed_even_if_it_is_not_ready() {
        let gateway = |status: &'static str, body: &'static str| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", l.local_addr().unwrap());
            std::thread::spawn(move || {
                let mut s = l.accept().unwrap().0;
                let request: Vec<String> =
                    BufReader::new(&s).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
                assert!(request[0].starts_with("GET /readyz "));
                write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    .unwrap();
            });
            transmitting(&agent(), &url)
        };
        assert!(gateway("200 OK", r#"{"ready":true,"transmitting":true}"#));
        assert!(gateway("503 Service Unavailable", r#"{"ready":false,"transmitting":true}"#));
        assert!(!gateway("200 OK", r#"{"ready":true,"transmitting":false}"#));
        assert!(!gateway("200 OK", "something else"));
        assert!(!transmitting(&agent(), "http://127.0.0.1:9"));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(v("0.1.10") > v("0.1.9") && v("0.2.0") > v("0.1.99") && v("1.0.0\r\n") == v("1.0.0"));
        for bad in ["", "1", "1.2", "1.2.3.4", "v1.2.3", "1.2.x", "1.2.-3"] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_signed_newer_release_is_downloaded() {
        let d = dir("ok");
        let (seed, public) = new_key().unwrap();
        std::fs::write(d.0.join("s"), b"installer").unwrap();
        let feed = server(sign(&d.0.join("s"), "0.1.7", &seed).unwrap(), "0.1.7", b"installer");
        let a = agent();
        assert_eq!(newer(&a, &feed, &public, v("0.1.7")).unwrap(), None, "already installed");
        assert_eq!(newer(&a, &feed, &public, v("0.2.0")).unwrap(), None, "never back to an older version");
        let r = newer(&a, &feed, &public, v("0.1.6")).unwrap().unwrap();
        download(&a, &feed, &r, &d.0.join("got")).unwrap();
        assert_eq!(std::fs::read(d.0.join("got")).unwrap(), b"installer");
    }

    #[test]
    fn a_replaced_installer_is_refused_and_removed() {
        for other in [&b"INSTALLER"[..], b"installer with more", b"inst"] {
            let d = dir(&format!("swap{}", other.len()));
            let (seed, public) = new_key().unwrap();
            std::fs::write(d.0.join("s"), b"installer").unwrap();
            let feed = server(sign(&d.0.join("s"), "0.1.7", &seed).unwrap(), "0.1.7", other);
            let r = newer(&agent(), &feed, &public, v("0.1.6")).unwrap().unwrap();
            let e = download(&agent(), &feed, &r, &d.0.join("got")).unwrap_err().to_string();
            assert!(!d.0.join("got").exists(), "{e}");
        }
    }

    #[test]
    fn update_information_needs_the_right_signature() {
        let d = dir("sig");
        let (seed, public) = new_key().unwrap();
        std::fs::write(d.0.join("s"), b"installer").unwrap();
        let text = sign(&d.0.join("s"), "0.1.7", &seed).unwrap();
        assert!(verify(&text, &public).is_ok());
        assert!(verify(&text, &new_key().unwrap().1).is_err(), "another key");
        assert!(verify(&text.replace("0.1.7", "0.1.8"), &public).is_err(), "changed");
        assert!(verify(text.lines().nth(1).unwrap(), &public).is_err(), "no signature");
        assert!(verify(&text, "").is_err(), "no key set up");
        // Correctly signed, but not meant for this product.
        let pair = Ed25519KeyPair::from_seed_unchecked(&unhex(&seed).unwrap()).unwrap();
        let json = text.lines().nth(1).unwrap().replace(PRODUCT, "other");
        let other = format!("{}\n{json}\n", hex(pair.sign(json.as_bytes()).as_ref()));
        assert!(verify(&other, &public).unwrap_err().to_string().contains("another product"));
    }
}
