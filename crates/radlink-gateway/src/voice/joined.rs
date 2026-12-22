//! What an administrator has joined on the dashboard: a voice server, and a token for each radio.
//!
//! It is stored beside the audit log and not in `gateway.toml`. The service cannot write there, and
//! what only the owner of the computer may decide, such as `transmit`, stays there.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::lock;

// No Debug: the tokens must not get into a log.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Joined {
    pub server: String,
    /// The name of this gateway on the voice server.
    pub gateway: String,
    /// The token of each radio.
    pub radios: BTreeMap<u8, String>,
}

pub type Current = Option<Arc<Joined>>;

pub struct Store {
    path: PathBuf,
    /// No other server can be joined.
    allowed: Option<String>,
    now: watch::Sender<Current>,
    problem: Mutex<Option<String>>,
    /// One change at a time.
    busy: Mutex<()>,
}

impl Store {
    /// A damaged file is only reported: the radios work without the voice server.
    pub fn open(path: &Path, allowed: Option<String>) -> Self {
        let read = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<Option<Joined>>(&text).map_err(|e| e.to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        };
        let (now, problem) = match read {
            Ok(j) => (j.map(Arc::new), None),
            Err(e) => (None, Some(format!("cannot read {}: {e}; join again with a new code", path.display()))),
        };
        let strange = |j: &Arc<Joined>| allowed.as_ref().is_some_and(|a| *a != j.server);
        let (now, problem) = match now {
            Some(j) if strange(&j) => {
                (None, Some(format!("this gateway had joined {}, which gateway.toml does not allow now", j.server)))
            }
            now => (now, problem),
        };
        if let Some(p) = &problem {
            eprintln!("voice: {p}");
        }
        Self {
            path: path.into(),
            allowed,
            now: watch::Sender::new(now),
            problem: Mutex::new(problem),
            busy: Mutex::new(()),
        }
    }

    pub fn watch(&self) -> watch::Receiver<Current> {
        self.now.subscribe()
    }

    /// For the status. Contains no token.
    pub fn json(&self) -> Value {
        let j = self.now.borrow().clone();
        json!({
            "from_file": false, "allowed": self.allowed, "server": j.as_ref().map(|j| &j.server), "gateway": j.as_ref().map(|j| &j.gateway),
            "problem": *lock(&self.problem),
        })
    }

    fn write(&self, j: Option<&Joined>) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&j).expect("plain data");
        radlink_service::write_private(&self.path, text.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))
    }

    /// Exchanges a code for a token for each radio (number and name). Blocks. Returns the name of
    /// the gateway. If it fails, everything stays as it was.
    pub fn join(&self, server: &str, code: &str, radios: &[(u8, String)]) -> Result<String, String> {
        let _one = lock(&self.busy);
        let server = server.trim().trim_end_matches('/');
        radlink_config::check_url(server, "https://", "http://")
            .map_err(|e| format!("the address of the voice server {e}"))?;
        if let Some(a) = self.allowed.as_ref().filter(|a| *a != server) {
            return Err(format!("gateway.toml allows this gateway to join only {a}"));
        }
        self.check_place()?;
        let radios: Vec<Value> = radios.iter().map(|(n, name)| json!({ "radio": n, "name": name })).collect();
        let body = json!({ "code": code.trim(), "radios": radios });
        let v = super::post(server, "/v1/join-gateway", &body, "this code is for a phone or a single radio")?;
        let strange = || "this is not a RADLINK voice server".to_string();
        let gateway = v["gateway"].as_str().ok_or_else(strange)?;
        let gateway: String = gateway.chars().filter(|c| !c.is_control()).take(40).collect();
        let mut tokens = BTreeMap::new();
        for r in v["radios"].as_array().ok_or_else(strange)? {
            let radio = r["radio"].as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(strange)?;
            tokens.insert(radio, r["token"].as_str().ok_or_else(strange)?.to_string());
        }
        if tokens.is_empty() {
            return Err(strange());
        }
        let new = Joined { server: server.into(), gateway: gateway.clone(), radios: tokens };
        self.write(Some(&new)).map_err(|e| format!("{e}; the code is used up, so get a new one"))?;
        self.set(Some(new));
        Ok(gateway)
    }

    /// The devices stay on the voice server until an administrator removes them there.
    pub fn leave(&self) -> Result<(), String> {
        let _one = lock(&self.busy);
        self.write(None)?;
        self.set(None);
        Ok(())
    }

    fn set(&self, new: Option<Joined>) {
        *lock(&self.problem) = None;
        self.now.send_replace(new.map(Arc::new));
    }

    /// Finds out whether the result can be stored, before the code is used up.
    fn check_place(&self) -> Result<(), String> {
        let mut new = self.path.as_os_str().to_owned();
        new.push(".new");
        std::fs::write(&new, "")
            .and_then(|()| std::fs::remove_file(&new))
            .map_err(|e| format!("cannot write {}: {e}", Path::new(&new).display()))
    }
}
