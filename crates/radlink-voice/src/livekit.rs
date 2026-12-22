//! LiveKit: access for the app, and the few calls this server makes itself.

use std::collections::HashSet;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::hmac;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::config::Keys;

const ACCESS_SECS: u64 = 600;
const TIMEOUT: Duration = Duration::from_secs(3);

fn sign(keys: &Keys, claims: &Value) -> String {
    let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let body = format!("{}.{}", part(&json!({"alg": "HS256", "typ": "JWT"})), part(claims));
    let key = hmac::Key::new(hmac::HMAC_SHA256, keys.secret.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(hmac::sign(&key, body.as_bytes()));
    format!("{body}.{signature}")
}

/// Lets a device into the room of one group.
pub fn access(keys: &Keys, device: &str, name: &str, group: &str, may_speak: bool, now: u64) -> String {
    let claims = json!({
        "iss": keys.key, "sub": device, "name": name, "nbf": now, "exp": now + ACCESS_SECS,
        "video": {
            "room": group, "roomJoin": true, "canSubscribe": true, "canPublishData": false,
            "canPublish": may_speak, "canPublishSources": ["microphone"],
        }
    });
    sign(keys, &claims)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Track {
    pub sid: String,
    pub muted: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Participant {
    pub identity: String,
    pub tracks: Vec<Track>,
}

/// The calls block; run them on a thread that may.
#[derive(Clone)]
pub struct LiveKit {
    url: String,
    keys: Keys,
    agent: ureq::Agent,
}

impl LiveKit {
    pub fn new(url: &str, keys: Keys) -> Self {
        let config = ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).build();
        Self { url: url.trim_end_matches('/').into(), keys, agent: config.into() }
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    fn call(&self, method: &str, grant: Value, body: &Value) -> Result<Option<Value>, String> {
        let now = unix_now();
        let token = sign(&self.keys, &json!({"iss": self.keys.key, "nbf": now, "exp": now + 60, "video": grant}));
        let bad = |e: &dyn std::fmt::Display| format!("LiveKit {method}: {e}");
        let mut r = self
            .agent
            .post(format!("{}/twirp/livekit.RoomService/{method}", self.url))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .send(body.to_string())
            .map_err(|e| bad(&e))?;
        let status = r.status().as_u16();
        let text = r.body_mut().read_to_string().map_err(|e| bad(&e))?;
        match status {
            200 => serde_json::from_str(&text).map(Some).map_err(|e| bad(&e)),
            // The room or the participant is gone already.
            404 => Ok(None),
            _ => Err(bad(&format!("status {status}"))),
        }
    }

    /// Names of the rooms that exist now. Also tells whether LiveKit works.
    pub fn rooms(&self) -> Result<Vec<String>, String> {
        let v = self.call("ListRooms", json!({"roomList": true}), &json!({}))?.unwrap_or_default();
        let rooms = v["rooms"].as_array().into_iter().flatten();
        Ok(rooms.filter_map(|r| r["name"].as_str().map(String::from)).collect())
    }

    pub fn participants(&self, room: &str) -> Result<Vec<Participant>, String> {
        let grant = json!({"roomAdmin": true, "room": room});
        let Some(v) = self.call("ListParticipants", grant, &json!({"room": room}))? else { return Ok(Vec::new()) };
        match v.get("participants") {
            Some(p) => serde_json::from_value(p.clone()).map_err(|e| format!("LiveKit ListParticipants: {e}")),
            None => Ok(Vec::new()),
        }
    }

    /// Puts a device out of a room. Access made until now no longer works, if LiveKit is configured
    /// with `token_revocation`; without it the regular check of the rooms puts the device out again.
    pub fn remove(&self, room: &str, device: &str) -> Result<(), String> {
        let grant = json!({"roomAdmin": true, "room": room});
        // Whole seconds are compared, so access made within this second has to count as earlier.
        let until = unix_now() + 1;
        let body = json!({"room": room, "identity": device, "revoke_token_ts": until.to_string()});
        self.call("RemoveParticipant", grant, &body).map(drop)
    }

    pub fn mute(&self, room: &str, device: &str, track: &str) -> Result<(), String> {
        let grant = json!({"roomAdmin": true, "room": room});
        let body = json!({"room": room, "identity": device, "track_sid": track, "muted": true});
        self.call("MutePublishedTrack", grant, &body).map(drop)
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Something in a room that does not fit what this server decided.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Wrong {
    Stranger { room: String, device: String },
    Sending { room: String, device: String, track: String },
}

/// Compares a room with the devices that belong there and the one that may speak.
pub fn wrong_in(room: &str, there: &[Participant], members: &[String], speaker: Option<&str>) -> HashSet<Wrong> {
    let mut found = HashSet::new();
    for p in there {
        let (room, device) = (room.to_string(), p.identity.clone());
        if !members.contains(&p.identity) {
            found.insert(Wrong::Stranger { room, device });
        } else if speaker != Some(p.identity.as_str()) {
            for t in p.tracks.iter().filter(|t| !t.muted) {
                found.insert(Wrong::Sending { room: room.clone(), device: device.clone(), track: t.sid.clone() });
            }
        }
    }
    found
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const SECRET: &str = "test-secret-test-secret-test-secret-0";
    pub fn keys() -> Keys {
        Keys { key: "devkey".into(), secret: SECRET.into() }
    }

    #[test]
    fn access_is_for_one_room_and_ten_minutes_and_only_for_the_microphone() {
        let t = access(&keys(), "d-1", "Post 3", "g-1", true, 1_700_000_000);
        let parts: Vec<&str> = t.split('.').collect();
        let json = |s: &str| serde_json::from_slice::<Value>(&URL_SAFE_NO_PAD.decode(s).unwrap()).unwrap();
        assert_eq!(json(parts[0]), json!({"alg": "HS256", "typ": "JWT"}));
        let expected = json!({
            "iss": "devkey", "sub": "d-1", "name": "Post 3", "nbf": 1_700_000_000, "exp": 1_700_000_600,
            "video": {"room": "g-1", "roomJoin": true, "canPublish": true, "canPublishSources": ["microphone"],
                      "canPublishData": false, "canSubscribe": true}
        });
        assert_eq!(json(parts[1]), expected);
        let key = hmac::Key::new(hmac::HMAC_SHA256, SECRET.as_bytes());
        let signed = format!("{}.{}", parts[0], parts[1]);
        hmac::verify(&key, signed.as_bytes(), &URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap();
    }

    #[test]
    fn a_listener_gets_no_microphone() {
        let t = access(&keys(), "d-1", "Ear", "g-1", false, 0);
        let body = URL_SAFE_NO_PAD.decode(t.split('.').nth(1).unwrap()).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["video"]["canPublish"], false);
    }

    #[test]
    fn strangers_and_senders_without_the_floor_are_found() {
        let p = |id: &str, muted: bool| Participant {
            identity: id.into(),
            tracks: vec![Track { sid: format!("T{id}"), muted }],
        };
        let there = [p("a", false), p("b", true), p("c", false), p("x", true)];
        let members = ["a", "b", "c"].map(String::from);
        let found = wrong_in("g", &there, &members, Some("a"));
        let expected = [
            Wrong::Stranger { room: "g".into(), device: "x".into() },
            Wrong::Sending { room: "g".into(), device: "c".into(), track: "Tc".into() },
        ];
        assert_eq!(found, HashSet::from(expected));
    }

    #[test]
    fn an_unreachable_livekit_is_an_error_without_the_secret() {
        let e = LiveKit::new("http://127.0.0.1:9", keys()).rooms().unwrap_err();
        assert!(!e.contains(SECRET), "{e}");
    }
}
