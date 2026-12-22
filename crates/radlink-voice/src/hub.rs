//! Who is connected, and what each message causes.
//!
//! No I/O: every call returns what the server has to do. Messages contain durations and never a
//! time of day, because the clock of a phone may be wrong.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use radlink_floor::{Denied, Ended, Floors, Why};
use serde::{Deserialize, Serialize};

use crate::registry::{Id, Member, Registry};

/// A holder renews every second.
const LEASE: Duration = Duration::from_secs(3);

/// One connection of a device. Never used again after it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Conn(u64);

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromApp {
    Select { group: Id },
    FloorRequest { id: u64 },
    FloorRenew { id: u64 },
    FloorRelease { id: u64 },
}

impl FromApp {
    /// `None` for anything this version does not know.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupInfo {
    pub id: Id,
    pub name: String,
    pub may_speak: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Speaker {
    pub device: Id,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Busy,
    ListenOnly,
    PressAgain,
    NoGroup,
    NoVoice,
    TimeLimit,
    Lost,
    Removed,
    Admin,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToApp {
    Welcome {
        device: String,
        groups: Vec<GroupInfo>,
    },
    Access {
        group: Id,
        url: String,
        token: String,
    },
    Granted {
        id: u64,
        limit_secs: u64,
    },
    /// Without this the app has to assume that it lost the floor.
    Renewed {
        id: u64,
    },
    Denied {
        id: u64,
        reason: Reason,
    },
    Revoked {
        id: u64,
        reason: Reason,
    },
    Floor {
        group: Id,
        holder: Option<Speaker>,
    },
    Members {
        group: Id,
        online: usize,
    },
    Removed,
}

#[derive(Debug, Clone)]
pub enum Out {
    Send(Conn, ToApp),
    /// Close the connection after what was sent before.
    Close(Conn),
    /// Make LiveKit access and send it.
    Access {
        conn: Conn,
        group: Id,
        may_speak: bool,
    },
    /// Put the device out of the LiveKit room and refuse its earlier access.
    Leave {
        device: Id,
        group: Id,
    },
    Audit {
        kind: &'static str,
        device: Option<String>,
        text: String,
    },
}

struct Session {
    device: Id,
    /// Still needed for the record when the device was just removed.
    name: String,
    group: Option<Id>,
}

pub struct Hub {
    pub registry: Registry,
    floors: Floors,
    limit: Duration,
    sessions: HashMap<Conn, Session>,
    next: u64,
    voice_ok: bool,
}

fn audit(kind: &'static str, device: Option<String>, text: String) -> Out {
    Out::Audit { kind, device, text }
}

impl Hub {
    pub fn new(registry: Registry, limit: Duration) -> Self {
        let floors = Floors::new(limit, LEASE);
        Self { registry, floors, limit, sessions: HashMap::new(), next: 0, voice_ok: false }
    }

    fn device_name(&self, id: &str) -> String {
        let registered = self.registry.device(id).map(|d| &d.name);
        let connected = || self.sessions.values().find(|s| s.device == id).map(|s| &s.name);
        registered.or_else(connected).cloned().unwrap_or_else(|| id.to_string())
    }

    fn conn_of(&self, device: &str) -> Option<Conn> {
        self.sessions.iter().find(|(_, s)| s.device == device).map(|(c, _)| *c)
    }

    pub fn device_of(&self, conn: Conn) -> Option<&str> {
        self.sessions.get(&conn).map(|s| s.device.as_str())
    }

    /// Ends the connection of a device, if it has one.
    pub fn drop_device(&mut self, device: &str, now: Instant) -> Vec<Out> {
        let Some(conn) = self.conn_of(device) else { return Vec::new() };
        let mut out = self.disconnect(conn, now);
        out.push(Out::Close(conn));
        out
    }

    /// The group a connected device has chosen.
    pub fn group_of(&self, device: &str) -> Option<Option<&str>> {
        self.sessions.values().find(|s| s.device == device).map(|s| s.group.as_deref())
    }

    /// The devices that belong in the LiveKit room of a group now.
    pub fn in_group(&self, group: &str) -> Vec<Id> {
        self.sessions.values().filter(|s| s.group.as_deref() == Some(group)).map(|s| s.device.clone()).collect()
    }

    pub fn speaker(&self, group: &str) -> Option<&str> {
        self.floors.holder(group).map(|h| h.device.as_str())
    }

    fn to_group(&self, group: &str, m: &ToApp) -> Vec<Out> {
        let here = self.sessions.iter().filter(|(_, s)| s.group.as_deref() == Some(group));
        here.map(|(c, _)| Out::Send(*c, m.clone())).collect()
    }

    fn floor_state(&self, group: &str) -> ToApp {
        let holder = self.speaker(group).map(|d| Speaker { device: d.to_string(), name: self.device_name(d) });
        ToApp::Floor { group: group.into(), holder }
    }

    fn members(&self, group: &str) -> ToApp {
        ToApp::Members { group: group.into(), online: self.in_group(group).len() }
    }

    fn welcome(&self, conn: Conn) -> Option<Out> {
        let d = self.registry.device(&self.sessions.get(&conn)?.device)?;
        let groups = self.registry.groups().iter().filter_map(|g| {
            let m = d.members.get(&g.id)?;
            Some(GroupInfo { id: g.id.clone(), name: g.name.clone(), may_speak: m.may_speak })
        });
        Some(Out::Send(conn, ToApp::Welcome { device: d.name.clone(), groups: groups.collect() }))
    }

    fn ended(&self, e: Ended) -> Vec<Out> {
        let name = self.registry.group(&e.group).map_or_else(|| e.group.clone(), |g| g.name.clone());
        self.ended_in(e, &name)
    }

    /// Tells everyone that a transmission is over, and records it.
    fn ended_in(&self, e: Ended, group: &str) -> Vec<Out> {
        let (reason, how) = match e.why {
            Why::Released => (None, "released"),
            Why::Left => (None, "left the group or the connection"),
            Why::TimeLimit => (Some(Reason::TimeLimit), "time limit"),
            Why::Lost => (Some(Reason::Lost), "connection lost"),
            Why::Removed => (Some(Reason::Removed), "removed"),
            Why::Admin => (Some(Reason::Admin), "ended by an administrator"),
        };
        let mut out = Vec::new();
        if let (Some(reason), Some(c)) = (reason, self.conn_of(&e.device)) {
            out.push(Out::Send(c, ToApp::Revoked { id: e.press, reason }));
        }
        out.extend(self.to_group(&e.group, &self.floor_state(&e.group)));
        let who = self.device_name(&e.device);
        let text = format!("{who} spoke in {group} for {:.1} s ({how})", e.lasted.as_secs_f64());
        out.push(audit("voice", Some(who), text));
        out
    }

    fn end_device(&mut self, device: &str, why: Why, now: Instant) -> Vec<Out> {
        self.floors.end_device(device, why, now).map(|e| self.ended(e)).unwrap_or_default()
    }

    /// Takes a connection out of its group.
    fn leave(&mut self, conn: Conn, why: Why, now: Instant) -> Vec<Out> {
        let Some(s) = self.sessions.get_mut(&conn) else { return Vec::new() };
        let (device, group) = (s.device.clone(), s.group.clone());
        let mut out = self.end_device(&device, why, now);
        if let Some(g) = group {
            self.sessions.get_mut(&conn).expect("looked up above").group = None;
            out.extend(self.to_group(&g, &self.members(&g)));
        }
        out
    }

    /// `None` if the device is unknown. An earlier connection of the same device is replaced: after
    /// a change of network the old one can look alive for a while.
    pub fn connect(&mut self, device: &str, now: Instant) -> Option<(Conn, Vec<Out>)> {
        let name = self.registry.device(device)?.name.clone();
        let mut out = self.drop_device(device, now);
        self.next += 1;
        let conn = Conn(self.next);
        self.sessions.insert(conn, Session { device: device.into(), name, group: None });
        out.extend(self.welcome(conn));
        Some((conn, out))
    }

    pub fn disconnect(&mut self, conn: Conn, now: Instant) -> Vec<Out> {
        let out = self.leave(conn, Why::Left, now);
        self.sessions.remove(&conn);
        out.into_iter().filter(|o| !matches!(o, Out::Send(c, _) if *c == conn)).collect()
    }

    pub fn message(&mut self, conn: Conn, m: FromApp, now: Instant) -> Vec<Out> {
        let Some(s) = self.sessions.get(&conn) else { return Vec::new() };
        let (device, group) = (s.device.clone(), s.group.clone());
        match m {
            FromApp::Select { group } => self.select(conn, &group, now),
            FromApp::FloorRequest { id } => match self.request(&device, group.as_deref(), id, now) {
                Err(reason) => vec![Out::Send(conn, ToApp::Denied { id, reason })],
                Ok(group) => {
                    let mut out = vec![Out::Send(conn, ToApp::Granted { id, limit_secs: self.limit.as_secs() })];
                    out.extend(self.to_group(&group, &self.floor_state(&group)));
                    out
                }
            },
            FromApp::FloorRenew { id } => {
                if self.floors.renew(&device, id, now) {
                    return vec![Out::Send(conn, ToApp::Renewed { id })];
                }
                // Either it has just run out, or the app missed that it did.
                let mut out = self.tick(now);
                let told = |o: &Out| matches!(o, Out::Send(c, ToApp::Revoked { .. }) if *c == conn);
                if !out.iter().any(told) {
                    out.push(Out::Send(conn, ToApp::Revoked { id, reason: Reason::Lost }));
                }
                out
            }
            FromApp::FloorRelease { id } => {
                self.floors.release(&device, id, now).map(|e| self.ended(e)).unwrap_or_default()
            }
        }
    }

    fn request(&mut self, device: &str, group: Option<&str>, id: u64, now: Instant) -> Result<Id, Reason> {
        let group = group.ok_or(Reason::NoGroup)?;
        let member = self.registry.member(group, device).ok_or(Reason::NoGroup)?;
        if !member.may_speak {
            return Err(Reason::ListenOnly);
        }
        if !self.voice_ok {
            return Err(Reason::NoVoice);
        }
        self.floors.request(group, device, id, now).map_err(|e| match e {
            Denied::Busy => Reason::Busy,
            Denied::PressAgain => Reason::PressAgain,
        })?;
        Ok(group.into())
    }

    fn select(&mut self, conn: Conn, group: &str, now: Instant) -> Vec<Out> {
        let s = &self.sessions[&conn];
        let Some(member) = self.registry.member(group, &s.device) else {
            // The app has an old list.
            return self.welcome(conn).into_iter().collect();
        };
        let access = Out::Access { conn, group: group.into(), may_speak: member.may_speak };
        if s.group.as_deref() == Some(group) {
            return vec![access];
        }
        let mut out = self.leave(conn, Why::Left, now);
        self.sessions.get_mut(&conn).expect("looked up above").group = Some(group.into());
        out.push(access);
        out.push(Out::Send(conn, self.floor_state(group)));
        out.extend(self.to_group(group, &self.members(group)));
        out
    }

    /// Call this several times a second.
    pub fn tick(&mut self, now: Instant) -> Vec<Out> {
        let ended = self.floors.tick(now);
        ended.into_iter().flat_map(|e| self.ended(e)).collect()
    }

    /// Without LiveKit nobody would be heard, so nobody may speak.
    pub fn set_voice_ok(&mut self, ok: bool, now: Instant) -> Vec<Out> {
        self.voice_ok = ok;
        if ok {
            return Vec::new();
        }
        let groups: Vec<Id> = self.registry.groups().iter().map(|g| g.id.clone()).collect();
        groups.iter().flat_map(|g| self.end_group(g, Why::Lost, now)).collect()
    }

    pub fn voice_ok(&self) -> bool {
        self.voice_ok
    }

    fn end_group(&mut self, group: &str, why: Why, now: Instant) -> Vec<Out> {
        self.floors.end_group(group, why, now).map(|e| self.ended(e)).unwrap_or_default()
    }

    /// An administrator ends the transmission in a group.
    pub fn release_group(&mut self, group: &str, now: Instant) -> Vec<Out> {
        self.end_group(group, Why::Admin, now)
    }

    pub fn remove_device(&mut self, device: &str, now: Instant) -> Result<Vec<Out>, String> {
        let d = self.registry.device(device).ok_or("no such device")?.clone();
        self.registry.remove_device(device)?;
        let mut out = Vec::new();
        if let Some(conn) = self.conn_of(device) {
            out.extend(self.leave(conn, Why::Removed, now));
            self.sessions.remove(&conn);
            out.push(Out::Send(conn, ToApp::Removed));
            out.push(Out::Close(conn));
        }
        out.extend(d.members.keys().map(|g| Out::Leave { device: device.into(), group: g.clone() }));
        out.push(audit("device", Some(d.name.clone()), format!("device {} removed", d.name)));
        Ok(out)
    }

    pub fn remove_group(&mut self, group: &str, now: Instant) -> Result<Vec<Out>, String> {
        let name = self.registry.group(group).ok_or("no such group")?.name.clone();
        let here: Vec<Conn> =
            self.sessions.iter().filter(|(_, s)| s.group.as_deref() == Some(group)).map(|(c, _)| *c).collect();
        let members: Vec<Id> =
            self.registry.devices().iter().filter(|d| d.members.contains_key(group)).map(|d| d.id.clone()).collect();
        self.registry.remove_group(group)?;
        let ended = self.floors.end_group(group, Why::Removed, now);
        let mut out = ended.map(|e| self.ended_in(e, &name)).unwrap_or_default();
        for c in here {
            if let Some(s) = self.sessions.get_mut(&c) {
                s.group = None;
                out.push(Out::Leave { device: s.device.clone(), group: group.into() });
            }
        }
        out.extend(members.iter().filter_map(|d| self.conn_of(d)).filter_map(|c| self.welcome(c)));
        out.push(audit("device", None, format!("group {name} removed")));
        Ok(out)
    }

    /// `None` takes the device out of the group.
    pub fn set_member(
        &mut self,
        group: &str,
        device: &str,
        member: Option<Member>,
        now: Instant,
    ) -> Result<Vec<Out>, String> {
        let before = self.registry.member(group, device);
        self.registry.set_member(group, device, member)?;
        if before == member {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if let Some(conn) = self.conn_of(device) {
            out.extend(self.welcome(conn));
            if self.sessions[&conn].group.as_deref() == Some(group) {
                match member {
                    None => out.extend(self.leave(conn, Why::Removed, now)),
                    Some(m) => {
                        if !m.may_speak {
                            out.extend(self.end_device(device, Why::Removed, now));
                        }
                        out.push(Out::Access { conn, group: group.into(), may_speak: m.may_speak });
                    }
                }
            }
        }
        if member.is_none() {
            out.push(Out::Leave { device: device.into(), group: group.into() });
        }
        let (d, g) = (self.device_name(device), self.registry.group(group).map_or(group, |g| g.name.as_str()));
        let what = match member {
            None => format!("{d} is no longer in {g}"),
            Some(m) if m.may_speak => format!("{d} may speak in {g}"),
            Some(_) => format!("{d} may only listen in {g}"),
        };
        out.push(audit("device", Some(d), what));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_service::testing::{tmp, TempDir};
    use serde_json::json;

    struct World {
        _dir: TempDir,
        hub: Hub,
        t: Instant,
        ops: Id,
        guard: Id,
    }

    fn world(name: &str) -> World {
        let dir = tmp(&format!("hub-{name}"));
        let mut r = Registry::open(&dir.0.join("s.json")).unwrap();
        let (ops, guard) = (r.add_group("Operations").unwrap(), r.add_group("Guard").unwrap());
        for n in ["a", "b", "c"] {
            r.add_device(n, &[ops.clone(), guard.clone()]).unwrap();
        }
        let mut hub = Hub::new(r, Duration::from_secs(60));
        hub.set_voice_ok(true, Instant::now());
        World { _dir: dir, hub, t: Instant::now(), ops, guard }
    }

    impl World {
        fn id(&self, name: &str) -> Id {
            self.hub.registry.devices().iter().find(|d| d.name == name).unwrap().id.clone()
        }
        /// Connects a device and chooses a group.
        fn on(&mut self, name: &str, group: &Id) -> Conn {
            let (c, out) = self.hub.connect(&self.id(name), self.t).unwrap();
            assert!(matches!(&out[..], [Out::Send(to, ToApp::Welcome { .. })] if *to == c), "{out:?}");
            self.say(c, FromApp::Select { group: group.clone() });
            c
        }
        fn say(&mut self, c: Conn, m: FromApp) -> Vec<Out> {
            self.hub.message(c, m, self.t)
        }
        fn later(&mut self, ms: u64) {
            self.t += Duration::from_millis(ms);
        }
    }

    /// The messages one connection gets, as JSON.
    fn to(c: Conn, out: &[Out]) -> Vec<serde_json::Value> {
        out.iter()
            .filter_map(|o| match o {
                Out::Send(x, m) if *x == c => Some(serde_json::to_value(m).unwrap()),
                _ => None,
            })
            .collect()
    }
    fn audits(out: &[Out]) -> Vec<&str> {
        out.iter().filter_map(|o| if let Out::Audit { text, .. } = o { Some(text.as_str()) } else { None }).collect()
    }

    #[test]
    fn two_devices_in_a_group_hear_about_each_other() {
        let mut w = world("two");
        let ops = w.ops.clone();
        let a = w.on("a", &ops);
        let (b, _) = w.hub.connect(&w.id("b"), w.t).unwrap();
        let out = w.say(b, FromApp::Select { group: ops.clone() });
        assert!(out
            .iter()
            .any(|o| matches!(o, Out::Access { conn, group, may_speak: true } if *conn == b && *group == ops)));
        assert_eq!(to(a, &out), [json!({"type": "members", "group": ops, "online": 2})]);
        let out = w.say(a, FromApp::FloorRequest { id: 1 });
        assert_eq!(to(a, &out)[0], json!({"type": "granted", "id": 1, "limit_secs": 60}));
        let speaking = json!({"type": "floor", "group": ops, "holder": {"device": w.id("a"), "name": "a"}});
        assert_eq!(to(b, &out), std::slice::from_ref(&speaking));
        assert_eq!(
            to(b, &w.say(b, FromApp::FloorRequest { id: 9 })),
            [json!({"type": "denied", "id": 9, "reason": "busy"})]
        );
        let (c, _) = w.hub.connect(&w.id("c"), w.t).unwrap();
        let out = w.say(c, FromApp::Select { group: ops.clone() });
        assert!(to(c, &out).contains(&speaking), "someone who comes later learns who speaks");
        let out = w.say(a, FromApp::FloorRelease { id: 1 });
        assert_eq!(to(b, &out), [json!({"type": "floor", "group": ops, "holder": null})]);
        let out = w.hub.disconnect(a, w.t);
        assert_eq!(to(b, &out), [json!({"type": "members", "group": ops, "online": 2})]);
    }

    #[test]
    fn another_group_hears_nothing() {
        let mut w = world("other");
        let (ops, guard) = (w.ops.clone(), w.guard.clone());
        let (a, b) = (w.on("a", &ops), w.on("b", &guard));
        assert!(to(b, &w.say(a, FromApp::FloorRequest { id: 1 })).is_empty());
        assert_eq!(to(b, &w.say(b, FromApp::FloorRequest { id: 1 }))[0]["type"], "granted");
    }

    #[test]
    fn a_listener_cannot_get_the_floor() {
        let mut w = world("listen");
        let ops = w.ops.clone();
        let a = w.on("a", &ops);
        w.say(a, FromApp::FloorRequest { id: 1 });
        let out = w.hub.set_member(&ops, &w.id("a"), Some(Member { may_speak: false }), w.t).unwrap();
        assert!(to(a, &out).contains(&json!({"type": "revoked", "id": 1, "reason": "removed"})), "{out:?}");
        assert!(
            out.iter().any(|o| matches!(o, Out::Access { may_speak: false, .. })),
            "new access without the microphone"
        );
        let out = w.say(a, FromApp::FloorRequest { id: 2 });
        assert_eq!(to(a, &out), [json!({"type": "denied", "id": 2, "reason": "listen_only"})]);
    }

    #[test]
    fn only_a_member_can_choose_a_group() {
        let mut w = world("member");
        let ops = w.ops.clone();
        let a = w.on("a", &ops);
        let out = w.hub.set_member(&ops, &w.id("a"), None, w.t).unwrap();
        assert!(out.iter().any(|o| matches!(o, Out::Leave { .. })), "{out:?}");
        assert_eq!(to(a, &out)[0]["groups"].as_array().unwrap().len(), 1, "the app gets its new list");
        let out = w.say(a, FromApp::Select { group: ops.clone() });
        assert!(!out.iter().any(|o| matches!(o, Out::Access { .. })));
        let out = w.say(a, FromApp::FloorRequest { id: 1 });
        assert_eq!(to(a, &out), [json!({"type": "denied", "id": 1, "reason": "no_group"})]);
    }

    #[test]
    fn changing_the_group_ends_the_transmission() {
        let mut w = world("change");
        let (ops, guard) = (w.ops.clone(), w.guard.clone());
        let (a, b) = (w.on("a", &ops), w.on("b", &ops));
        w.say(a, FromApp::FloorRequest { id: 1 });
        let out = w.say(a, FromApp::Select { group: ops.clone() });
        assert!(to(b, &out).is_empty(), "choosing the same group again only renews the access");
        let out = w.say(a, FromApp::Select { group: guard });
        assert_eq!(
            to(b, &out),
            [
                json!({"type": "floor", "group": ops, "holder": null}),
                json!({"type": "members", "group": ops, "online": 1}),
            ]
        );
    }

    #[test]
    fn a_new_connection_replaces_the_old_one_and_the_old_ones_end_changes_nothing() {
        let mut w = world("replace");
        let ops = w.ops.clone();
        let (old, b) = (w.on("a", &ops), w.on("b", &ops));
        w.say(old, FromApp::FloorRequest { id: 1 });
        let (new, out) = w.hub.connect(&w.id("a"), w.t).unwrap();
        assert!(out.iter().any(|o| matches!(o, Out::Close(c) if *c == old)));
        assert!(to(b, &out).contains(&json!({"type": "floor", "group": ops, "holder": null})));
        w.say(new, FromApp::Select { group: ops.clone() });
        w.say(new, FromApp::FloorRequest { id: 1 });
        assert!(w.hub.disconnect(old, w.t).is_empty());
        assert!(w.say(old, FromApp::FloorRelease { id: 1 }).is_empty());
        assert_eq!(w.hub.speaker(&ops), Some(w.id("a").as_str()));
        assert_eq!(w.hub.in_group(&ops).len(), 2);
    }

    #[test]
    fn removing_a_speaking_device_frees_the_group() {
        let mut w = world("remove");
        let ops = w.ops.clone();
        let (a, b) = (w.on("a", &ops), w.on("b", &ops));
        w.say(a, FromApp::FloorRequest { id: 1 });
        let out = w.hub.remove_device(&w.id("a"), w.t).unwrap();
        assert_eq!(to(a, &out).last().unwrap(), &json!({"type": "removed"}));
        assert!(out.iter().any(|o| matches!(o, Out::Close(c) if *c == a)));
        assert!(out.iter().any(|o| matches!(o, Out::Leave { group, .. } if *group == ops)));
        assert!(to(b, &out).contains(&json!({"type": "floor", "group": ops, "holder": null})));
        assert_eq!(w.hub.speaker(&ops), None);
        assert_eq!(audits(&out), ["a spoke in Operations for 0.0 s (removed)", "device a removed"]);
        assert!(w.hub.disconnect(a, w.t).is_empty());
    }

    #[test]
    fn removing_a_group_tells_its_members() {
        let mut w = world("group");
        let (ops, guard) = (w.ops.clone(), w.guard.clone());
        let (a, b, c) = (w.on("a", &ops), w.on("b", &ops), w.on("c", &guard));
        w.say(a, FromApp::FloorRequest { id: 1 });
        let out = w.hub.remove_group(&ops, w.t).unwrap();
        for x in [a, b, c] {
            let welcome = to(x, &out).into_iter().rfind(|m| m["type"] == "welcome").unwrap();
            assert_eq!(welcome["groups"].as_array().unwrap().len(), 1);
        }
        assert_eq!(out.iter().filter(|o| matches!(o, Out::Leave { .. })).count(), 2);
        assert_eq!(audits(&out), ["a spoke in Operations for 0.0 s (removed)", "group Operations removed"]);
        assert_eq!(
            to(b, &w.say(b, FromApp::FloorRequest { id: 1 })),
            [json!({"type": "denied", "id": 1, "reason": "no_group"})]
        );
        assert_eq!(w.hub.speaker(&ops), None);
    }

    #[test]
    fn without_livekit_nobody_gets_the_floor() {
        let mut w = world("novoice");
        let ops = w.ops.clone();
        let a = w.on("a", &ops);
        w.say(a, FromApp::FloorRequest { id: 1 });
        let out = w.hub.set_voice_ok(false, w.t);
        assert!(to(a, &out).contains(&json!({"type": "revoked", "id": 1, "reason": "lost"})));
        let out = w.say(a, FromApp::FloorRequest { id: 2 });
        assert_eq!(to(a, &out), [json!({"type": "denied", "id": 2, "reason": "no_voice"})]);
    }

    #[test]
    fn a_lost_or_too_long_transmission_ends_for_everyone() {
        let mut w = world("limit");
        let ops = w.ops.clone();
        let (a, b) = (w.on("a", &ops), w.on("b", &ops));
        w.say(a, FromApp::FloorRequest { id: 1 });
        for _ in 0..59 {
            w.later(1000);
            let out = w.say(a, FromApp::FloorRenew { id: 1 });
            assert_eq!(to(a, &out), [json!({"type": "renewed", "id": 1})], "so the app knows it still has the floor");
            assert_eq!(out.len(), 1);
            assert!(w.hub.tick(w.t).is_empty());
        }
        w.later(1000);
        let out = w.say(a, FromApp::FloorRenew { id: 1 });
        assert_eq!(to(a, &out).iter().filter(|m| m["type"] == "revoked").count(), 1, "{out:?}");
        assert_eq!(to(a, &out)[0]["reason"], "time_limit");
        assert_eq!(to(b, &out), [json!({"type": "floor", "group": ops, "holder": null})]);
        assert_eq!(to(a, &w.say(a, FromApp::FloorRequest { id: 1 }))[0]["reason"], "press_again");
        w.say(b, FromApp::FloorRequest { id: 1 });
        w.later(3000);
        assert_eq!(to(b, &w.hub.tick(w.t))[0], json!({"type": "revoked", "id": 1, "reason": "lost"}));
        let out = w.say(b, FromApp::FloorRenew { id: 1 });
        assert_eq!(
            to(b, &out),
            [json!({"type": "revoked", "id": 1, "reason": "lost"})],
            "an app that missed it is told again"
        );
    }

    #[test]
    fn each_transmission_is_recorded_once_with_its_end() {
        let mut w = world("audit");
        let ops = w.ops.clone();
        let a = w.on("a", &ops);
        assert!(audits(&w.say(a, FromApp::FloorRequest { id: 1 })).is_empty());
        w.later(1500);
        let out = w.say(a, FromApp::FloorRelease { id: 1 });
        assert_eq!(audits(&out), ["a spoke in Operations for 1.5 s (released)"]);
        assert!(w.say(a, FromApp::FloorRelease { id: 1 }).is_empty());
        w.say(a, FromApp::FloorRequest { id: 2 });
        assert_eq!(
            audits(&w.hub.release_group(&ops, w.t)),
            ["a spoke in Operations for 0.0 s (ended by an administrator)"]
        );
    }

    #[test]
    fn an_unknown_message_is_ignored() {
        for bad in ["", "hello", "{}", r#"{"type":"future","x":1}"#, r#"{"type":"floor_request"}"#] {
            assert!(FromApp::parse(bad).is_none(), "{bad}");
        }
        let m = FromApp::parse(r#"{"type":"floor_request","id":7,"new_field":true}"#);
        assert!(matches!(m, Some(FromApp::FloorRequest { id: 7 })));
    }
}
