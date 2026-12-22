//! One radio as a member of a group of the voice server: who may speak, and when the radio may be
//! keyed. No I/O and no clock of its own, so that every rule can be tested.
//!
//! An analog radio cannot be told anything. Whoever talks on it while somebody else has the floor,
//! or after the time is over, is simply not forwarded until the channel was quiet once.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

/// The voice server frees the floor after the same time.
const PATIENCE: Duration = Duration::from_secs(3);
const RENEW: Duration = Duration::from_secs(1);
/// The sound of the holder stops for so long: the radio must not transmit silence. In a pause of
/// the speech, the app sends only every 400 ms something.
const NO_VOICE: Duration = Duration::from_secs(1);
/// What the receiver brings right after an own transmission is still that transmission.
const TAIL: Duration = Duration::from_millis(300);
/// First and later waiting time before asking for the room again.
const RETRY: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub may_speak: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Speaker {
    pub device: String,
    pub name: String,
}

/// Messages of the voice server; see `ToApp` there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromServer {
    Welcome {
        device: String,
        groups: Vec<Group>,
    },
    Access {
        group: String,
        url: String,
        token: String,
    },
    Granted {
        id: u64,
    },
    Renewed {
        id: u64,
    },
    Denied {
        id: u64,
        reason: String,
    },
    Revoked {
        id: u64,
        reason: String,
    },
    Floor {
        group: String,
        holder: Option<Speaker>,
    },
    Removed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug)]
pub enum In {
    Connected,
    Lost,
    Server(FromServer),
    /// The voice connection stands, or has ended.
    Room(bool),
    /// The radio receives something, or no longer.
    Radio(bool),
    /// Sound of this device arrived from the group.
    Voice(String),
    /// The gateway refused to key the radio.
    KeyRefused,
    /// The gateway ended the transmission: time limit, emergency release, fault.
    Unkeyed,
    /// The rest was played and the radio is released, after [`Out::Finish`].
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Send(String),
    Join {
        url: String,
        token: String,
        speak: bool,
    },
    Leave,
    /// Forward what the radio receives.
    Speak(bool),
    /// Transmit what this device says.
    Key(Speaker),
    /// The person has finished: play the rest, then release the radio.
    Finish,
    /// Release the radio at once.
    Unkey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: &'static str,
    pub group: Option<String>,
    pub speaker: Option<String>,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Floor {
    None,
    /// `answered` is the last sign of the server.
    Asking {
        id: u64,
        answered: Instant,
    },
    Mine {
        id: u64,
        answered: Instant,
        renewed: Instant,
    },
}

pub struct Member {
    /// What the group says goes on the air.
    transmit: bool,
    next: u64,
    me: String,
    connected: bool,
    group: Option<Group>,
    /// The server knows about the group. From then on it sends new access by itself.
    selected: bool,
    in_room: bool,
    /// When to ask for the room, unless it stands or comes before.
    retry: Option<Instant>,
    receiving: bool,
    /// The radio user is not forwarded until the channel was quiet.
    shut: bool,
    floor: Floor,
    holder: Option<Speaker>,
    /// Newest sound of the holder.
    voice: Option<Instant>,
    /// The device whose voice is transmitted.
    keyed: Option<String>,
    /// It has finished, but the radio still transmits the rest.
    ending: bool,
    /// The holder must not key the radio again.
    refused: bool,
    unkeyed: Option<Instant>,
    problem: Option<String>,
}

impl Member {
    /// `first` differs from run to run, because the server refuses a request it has ended.
    pub fn new(transmit: bool, first: u64) -> Self {
        Self {
            transmit,
            next: first,
            me: String::new(),
            connected: false,
            group: None,
            selected: false,
            in_room: false,
            retry: None,
            receiving: false,
            shut: false,
            floor: Floor::None,
            holder: None,
            voice: None,
            keyed: None,
            ending: false,
            refused: false,
            unkeyed: None,
            problem: None,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            state: match () {
                _ if !self.connected => "offline",
                _ if self.group.is_none() => "no group",
                _ if !self.in_room => "connecting",
                _ if self.keyed.is_some() => "transmitting",
                _ if matches!(self.floor, Floor::Mine { .. }) => "speaking",
                _ => "connected",
            },
            group: self.group.as_ref().map(|g| g.name.clone()),
            speaker: self.holder.as_ref().map(|h| h.name.clone()),
            problem: self.problem.clone(),
        }
    }

    /// What this device says now belongs to the running transmission.
    pub fn plays(&self, device: &str) -> bool {
        self.keyed.as_deref() == Some(device)
    }

    /// This device speaks already, while the radio still transmits the rest of somebody else.
    pub fn waits(&self, device: &str) -> bool {
        self.ending && self.holder.as_ref().is_some_and(|h| h.device == device)
    }

    /// The radio does not transmit any more.
    fn unkeyed(&mut self, now: Instant) {
        self.ending = false;
        if self.keyed.take().is_some() {
            self.unkeyed = Some(now);
        }
    }

    pub fn handle(&mut self, i: In, now: Instant) -> Vec<Out> {
        let mut out = vec![];
        match i {
            In::Connected => self.connected = true,
            In::Lost => {
                self.connected = false;
                self.selected = false;
                self.retry = None;
                self.silence(false, &mut out);
                self.holder = None;
            }
            In::Server(m) => self.server(m, now, &mut out),
            In::Room(stands) => {
                let was = std::mem::replace(&mut self.in_room, stands);
                self.retry = (!stands).then(|| now + RETRY[usize::from(!was)]);
                if !stands {
                    self.silence(true, &mut out);
                }
            }
            In::Radio(on) => {
                self.receiving = on;
                if !on {
                    self.shut = false;
                    self.silence(true, &mut out);
                }
            }
            In::Voice(device) => {
                if self.holder.as_ref().is_some_and(|h| h.device == device) {
                    self.voice = Some(now);
                }
            }
            In::KeyRefused | In::Unkeyed => {
                // During the rest, the holder is somebody else already.
                self.refused |= !self.ending;
                self.unkeyed(now);
            }
            In::Released => self.unkeyed(now),
        }
        self.settle(now, &mut out);
        out
    }

    /// Call it several times per second.
    pub fn tick(&mut self, now: Instant) -> Vec<Out> {
        let mut out = vec![];
        let past = |t: Instant, d: Duration| now.saturating_duration_since(t) >= d;
        match &mut self.floor {
            Floor::Asking { answered, .. } | Floor::Mine { answered, .. } if past(*answered, PATIENCE) => {
                self.shut = true;
                self.silence(true, &mut out);
            }
            Floor::Mine { id, renewed, .. } if past(*renewed, RENEW) => {
                *renewed = now;
                out.push(Out::Send(json!({ "type": "floor_renew", "id": id }).to_string()));
            }
            _ => {}
        }
        if self.connected && self.retry.is_some_and(|t| now >= t) {
            self.select(now, &mut out);
        }
        self.settle(now, &mut out);
        out
    }

    fn server(&mut self, m: FromServer, now: Instant, out: &mut Vec<Out>) {
        match m {
            FromServer::Welcome { device, groups } => {
                self.me = device;
                let [group] = <[Group; 1]>::try_from(groups).map_or([None], |[g]| [Some(g)]);
                self.problem = group.is_none().then(|| "this radio must be a member of exactly one group".to_string());
                let same = |g: &Group| self.group.as_ref().is_some_and(|old| old.id == g.id);
                if !group.as_ref().is_some_and(same) {
                    self.silence(true, out);
                    self.holder = None;
                    self.selected = false;
                    if std::mem::take(&mut self.in_room) || self.group.is_some() {
                        out.push(Out::Leave);
                    }
                }
                self.group = group;
                if !self.selected {
                    self.select(now, out);
                }
            }
            FromServer::Access { group, url, token } => {
                if let Some(speak) = self.group.as_ref().filter(|g| g.id == group).map(|g| g.may_speak) {
                    // This replaces a room that stands. The new one reports when it is ready or over.
                    self.silence(true, out);
                    self.in_room = false;
                    self.retry = None;
                    out.push(Out::Join { url, token, speak });
                }
            }
            FromServer::Granted { id } => match self.floor {
                Floor::Asking { id: mine, .. } if mine == id => {
                    self.floor = Floor::Mine { id, answered: now, renewed: now };
                    out.push(Out::Speak(true));
                }
                Floor::Mine { id: mine, .. } if mine == id => {}
                // Too late: nobody would use it.
                _ => out.push(release(id)),
            },
            FromServer::Renewed { id } => {
                if let Floor::Mine { id: mine, answered, .. } = &mut self.floor {
                    if *mine == id {
                        *answered = now;
                    }
                }
            }
            FromServer::Denied { id, .. } | FromServer::Revoked { id, .. } => {
                let mine = match self.floor {
                    Floor::Asking { id: mine, .. } | Floor::Mine { id: mine, .. } => mine == id,
                    Floor::None => false,
                };
                if mine {
                    self.shut = true;
                    self.silence(false, out);
                }
            }
            FromServer::Floor { group, holder } => {
                if self.group.as_ref().is_some_and(|g| g.id == group) {
                    let holder = holder.filter(|h| h.name != self.me);
                    if holder != self.holder {
                        self.refused = false;
                        self.voice = None;
                    }
                    self.holder = holder;
                }
            }
            FromServer::Removed => {
                self.silence(false, out);
                self.holder = None;
                self.group = None;
                self.selected = false;
                self.in_room = false;
                self.retry = None;
                self.problem = Some("this radio was removed from the voice server".into());
                out.push(Out::Leave);
            }
            FromServer::Unknown => {}
        }
    }

    fn select(&mut self, now: Instant, out: &mut Vec<Out>) {
        self.retry = None;
        if let Some(g) = &self.group {
            self.selected = true;
            out.push(Out::Send(json!({ "type": "select", "group": g.id }).to_string()));
            // In case the answer never comes.
            self.retry = Some(now + RETRY[1]);
        }
    }

    /// Ends forwarding what the radio receives.
    fn silence(&mut self, tell: bool, out: &mut Vec<Out>) {
        let was = std::mem::replace(&mut self.floor, Floor::None);
        let (Floor::Asking { id, .. } | Floor::Mine { id, .. }) = was else { return };
        if matches!(was, Floor::Mine { .. }) {
            out.push(Out::Speak(false));
        }
        if tell && self.connected {
            out.push(release(id));
        }
    }

    /// Brings the radio and the floor in line with what is known now.
    fn settle(&mut self, now: Instant, out: &mut Vec<Out>) {
        let stands = self.connected && self.in_room;
        let sounding = self.voice.is_some_and(|t| now.saturating_duration_since(t) < NO_VOICE);
        let may_key = self.transmit && stands && sounding && !self.refused;
        match &self.holder {
            _ if self.keyed.is_some() && !stands => {
                self.unkeyed(now);
                out.push(Out::Unkey);
            }
            // `In::Released` follows.
            _ if self.ending => return,
            Some(h) if may_key => {
                // Not over somebody who is talking on the channel.
                if self.keyed.is_none() && !self.receiving {
                    self.keyed = Some(h.device.clone());
                    out.push(Out::Key(h.clone()));
                }
            }
            _ if self.keyed.is_some() => {
                self.ending = true;
                out.push(Out::Finish);
                return;
            }
            _ => {}
        }
        if !self.receiving || self.shut || self.floor != Floor::None {
            return;
        }
        if self.unkeyed.is_some_and(|t| now.saturating_duration_since(t) < TAIL) {
            return;
        }
        if !stands || !self.group.as_ref().is_some_and(|g| g.may_speak) {
            return;
        }
        // Also the own transmission, if the receiver hears it. It may do so for longer than `TAIL`.
        if self.holder.is_some() {
            self.shut = true;
            return;
        }
        let id = self.next;
        self.next += 1;
        self.floor = Floor::Asking { id, answered: now };
        out.push(Out::Send(json!({ "type": "floor_request", "id": id }).to_string()));
    }
}

fn release(id: u64) -> Out {
    Out::Send(json!({ "type": "floor_release", "id": id }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sim {
        m: Member,
        now: Instant,
    }

    fn group(id: &str, may_speak: bool) -> Group {
        Group { id: id.into(), name: format!("Group {id}"), may_speak }
    }

    fn welcome(groups: Vec<Group>) -> In {
        In::Server(FromServer::Welcome { device: "Radio VHF".into(), groups })
    }

    fn access() -> In {
        In::Server(FromServer::Access { group: "g".into(), url: "wss://x".into(), token: "t".into() })
    }

    fn floor(who: Option<&str>) -> In {
        let holder = who.map(|w| Speaker { device: format!("d-{w}"), name: w.into() });
        In::Server(FromServer::Floor { group: "g".into(), holder })
    }

    fn voice(who: &str) -> In {
        In::Voice(format!("d-{who}"))
    }

    fn asks(id: u64) -> Out {
        Out::Send(json!({ "type": "floor_request", "id": id }).to_string())
    }

    fn select() -> Out {
        Out::Send(json!({ "type": "select", "group": "g" }).to_string())
    }

    fn key(who: &str) -> Out {
        Out::Key(Speaker { device: format!("d-{who}"), name: who.into() })
    }

    impl Sim {
        fn new(transmit: bool) -> Self {
            Self { m: Member::new(transmit, 10), now: Instant::now() }
        }

        /// In the group, and its room stands.
        fn ready(transmit: bool) -> Self {
            let mut s = Self::new(transmit);
            s.on(In::Connected);
            assert_eq!(s.on(welcome(vec![group("g", true)])), [select()]);
            s.on(access());
            assert_eq!(s.m.status().state, "connecting");
            assert_eq!(s.on(In::Room(true)), []);
            assert_eq!(s.m.status().state, "connected");
            s
        }

        fn speaking(transmit: bool) -> Self {
            let mut s = Self::ready(transmit);
            assert_eq!(s.on(In::Radio(true)), [asks(10)]);
            assert_eq!(s.on(In::Server(FromServer::Granted { id: 10 })), [Out::Speak(true)]);
            s
        }

        fn keyed() -> Self {
            let mut s = Self::ready(true);
            s.on(floor(Some("Post 3")));
            assert_eq!(s.on(voice("Post 3")), [key("Post 3")]);
            s
        }

        fn on(&mut self, i: In) -> Vec<Out> {
            self.m.handle(i, self.now)
        }

        /// What happens in this time, with a tick every 50 ms. `voice` goes on speaking meanwhile.
        fn pass(&mut self, ms: u64, voice: Option<&str>) -> Vec<Out> {
            let mut out = vec![];
            for _ in 0..ms / 50 {
                self.now += Duration::from_millis(50);
                if let Some(v) = voice {
                    out.extend(self.on(super::tests::voice(v)));
                }
                out.extend(self.m.tick(self.now));
            }
            out
        }
    }

    #[test]
    fn a_radio_enters_its_only_group() {
        let mut s = Sim::new(false);
        assert_eq!(s.m.status().state, "offline");
        s.on(In::Connected);
        assert_eq!(s.on(welcome(vec![group("g", true)])), [select()]);
        assert_eq!(s.on(access()), [Out::Join { url: "wss://x".into(), token: "t".into(), speak: true }]);
        s.on(In::Room(true));
        assert_eq!(s.m.status().group.as_deref(), Some("Group g"));
        // The server repeats this when something changed, and sends new access by itself.
        assert_eq!(s.on(In::Radio(true)), [asks(10)]);
        s.on(In::Server(FromServer::Granted { id: 10 }));
        assert_eq!(s.on(welcome(vec![group("g", false)])), []);
        let join = Out::Join { url: "wss://x".into(), token: "t".into(), speak: false };
        assert_eq!(s.on(access()), [Out::Speak(false), release(10), join]);
        assert_eq!(s.m.status().state, "connecting", "until the new room stands");
    }

    #[test]
    fn without_exactly_one_group_it_stays_out() {
        for groups in [vec![], vec![group("g", true), group("h", true)]] {
            let mut s = Sim::new(false);
            s.on(In::Connected);
            assert_eq!(s.on(welcome(groups)), []);
            assert_eq!(s.m.status().state, "no group");
            assert!(s.m.status().problem.unwrap().contains("exactly one group"));
        }
        let mut s = Sim::speaking(false);
        let out = s.on(welcome(vec![]));
        assert!(out.contains(&Out::Speak(false)) && out.contains(&Out::Leave), "taken out of its group: {out:?}");
        assert_eq!(s.on(welcome(vec![group("g", true)])), [select()], "and back");
        assert_eq!(s.m.status().problem, None);
    }

    #[test]
    fn what_the_radio_receives_is_forwarded_while_it_has_the_floor() {
        let mut s = Sim::speaking(false);
        assert_eq!(s.m.status().state, "speaking");
        assert_eq!(s.on(In::Radio(false)), [Out::Speak(false), release(10)]);
        assert_eq!(s.on(In::Radio(true)), [asks(11)]);
        assert_eq!(s.on(In::Radio(false)), [release(11)]);
        let late = s.on(In::Server(FromServer::Granted { id: 11 }));
        assert_eq!(late, [release(11)], "nobody speaks any more");
    }

    #[test]
    fn the_floor_is_renewed_and_given_up_without_an_answer() {
        let mut s = Sim::speaking(false);
        let renew = Out::Send(json!({ "type": "floor_renew", "id": 10 }).to_string());
        for _ in 0..5 {
            assert_eq!(s.pass(1_000, None), std::slice::from_ref(&renew));
            s.on(In::Server(FromServer::Renewed { id: 10 }));
        }
        let out = s.pass(3_000, None);
        assert!(out.ends_with(&[Out::Speak(false), release(10)]), "{out:?}");
        assert_eq!(s.pass(5_000, None), [], "the user still talks, and is not forwarded");
        s.on(In::Radio(false));
        assert_eq!(s.on(In::Radio(true)), [asks(11)]);
    }

    #[test]
    fn an_unanswered_request_is_given_up() {
        let mut s = Sim::ready(false);
        s.on(In::Radio(true));
        assert_eq!(s.pass(4_000, None), [release(10)]);
    }

    #[test]
    fn after_a_refusal_or_the_time_limit_the_channel_must_be_quiet_first() {
        let mut denied = Sim::ready(false);
        denied.on(In::Radio(true));
        assert_eq!(denied.on(In::Server(FromServer::Denied { id: 10, reason: "busy".into() })), []);
        let mut revoked = Sim::speaking(false);
        let over = In::Server(FromServer::Revoked { id: 10, reason: "time_limit".into() });
        assert_eq!(revoked.on(over), [Out::Speak(false)]);
        for mut s in [denied, revoked] {
            assert_eq!(s.pass(10_000, None), []);
            assert_eq!(s.on(In::Radio(false)), []);
            assert_eq!(s.on(In::Radio(true)), [asks(11)]);
        }
    }

    #[test]
    fn the_radio_is_keyed_while_somebody_in_the_group_speaks() {
        let mut s = Sim::keyed();
        assert_eq!(s.m.status().state, "transmitting");
        assert_eq!(s.m.status().speaker.as_deref(), Some("Post 3"));
        assert_eq!(s.pass(5_000, Some("Post 3")), []);
        assert_eq!(s.on(floor(None)), [Out::Finish]);
        assert_eq!(s.pass(5_000, None), []);
        assert_eq!(s.m.status().state, "transmitting", "until the rest was played");
        assert_eq!(s.on(In::Released), []);
        assert_eq!(s.m.status().state, "connected");
    }

    #[test]
    fn the_rest_is_played_before_somebody_else_is_transmitted() {
        let mut s = Sim::keyed();
        assert!(s.m.plays("d-Post 3") && !s.m.plays("d-Post 4"));
        assert!(!s.m.waits("d-Post 3"));
        assert_eq!(s.on(floor(Some("Post 4"))), [Out::Finish]);
        assert_eq!(s.pass(300, Some("Post 4")), []);
        assert!(s.m.plays("d-Post 3") && !s.m.plays("d-Post 4"), "late packets still belong to the first");
        assert!(!s.m.waits("d-Post 3") && s.m.waits("d-Post 4"));
        assert_eq!(s.on(In::Released), [key("Post 4")]);
        assert!(!s.m.plays("d-Post 3") && s.m.plays("d-Post 4"));
        assert!(!s.m.waits("d-Post 4"));
    }

    #[test]
    fn a_lost_room_or_the_gateway_ends_the_rest_at_once() {
        let mut s = Sim::keyed();
        s.on(floor(None));
        assert_eq!(s.on(In::Room(false)), [Out::Unkey]);
        assert!(!s.m.plays("d-Post 3"));
        let mut s = Sim::keyed();
        s.on(floor(Some("Post 4")));
        assert_eq!(s.on(In::Unkeyed), []);
        assert_eq!(s.pass(50, Some("Post 4")), [key("Post 4")], "that was not about the next speaker");
    }

    #[test]
    fn the_rest_of_the_own_transmission_does_not_ask_for_the_floor() {
        let mut s = Sim::keyed();
        s.on(floor(None));
        assert_eq!(s.on(In::Radio(true)), []);
        assert_eq!(s.pass(600, None), []);
        assert_eq!(s.on(In::Released), []);
        assert_eq!(s.pass(250, None), []);
        assert_eq!(s.pass(50, None), [asks(10)]);
    }

    #[test]
    fn only_the_holder_of_the_floor_keys_the_radio() {
        let mut s = Sim::ready(true);
        assert_eq!(s.pass(1_000, Some("Post 3")), [], "sound without the floor");
        s.on(floor(Some("Post 4")));
        assert_eq!(s.pass(1_000, Some("Post 3")), []);
        assert_eq!(s.on(floor(Some("Radio VHF"))), [], "that is this radio");
        assert_eq!(s.pass(1_000, Some("Radio VHF")), []);
    }

    #[test]
    fn transmitting_is_off_unless_switched_on() {
        let mut s = Sim::ready(false);
        s.on(floor(Some("Post 3")));
        assert_eq!(s.pass(2_000, Some("Post 3")), []);
        assert_eq!(s.m.status().speaker.as_deref(), Some("Post 3"), "but it is shown");
    }

    #[test]
    fn silence_of_the_holder_unkeys_the_radio() {
        let mut s = Sim::keyed();
        assert_eq!(s.pass(950, None), []);
        assert_eq!(s.pass(50, None), [Out::Finish]);
        s.on(In::Released);
        assert_eq!(s.pass(5_000, None), []);
        assert_eq!(s.on(voice("Post 3")), [key("Post 3")]);
    }

    #[test]
    fn a_lost_connection_ends_everything_at_once() {
        for i in [In::Lost, In::Room(false)] {
            assert_eq!(Sim::keyed().on(i), [Out::Unkey]);
        }
        assert_eq!(Sim::speaking(true).on(In::Lost), [Out::Speak(false)]);
        assert_eq!(Sim::speaking(true).on(In::Room(false)), [Out::Speak(false), release(10)]);
        let mut s = Sim::keyed();
        let out = s.on(In::Server(FromServer::Removed));
        assert!(out.contains(&Out::Unkey) && out.contains(&Out::Leave), "{out:?}");
        assert!(s.m.status().problem.unwrap().contains("removed"));
    }

    #[test]
    fn the_own_transmission_does_not_ask_for_the_floor() {
        let mut s = Sim::keyed();
        assert_eq!(s.on(In::Radio(true)), []);
        assert_eq!(s.pass(1_000, Some("Post 3")), []);
        assert_eq!(s.on(floor(None)), [Out::Finish]);
        s.on(In::Released);
        assert_eq!(s.pass(1_000, None), [], "the squelch closes late");
        s.on(In::Radio(false));
        assert_eq!(s.on(In::Radio(true)), [asks(10)], "that is somebody");
    }

    #[test]
    fn a_quick_answer_on_the_radio_is_heard() {
        let mut s = Sim::keyed();
        s.on(floor(None));
        s.on(In::Released);
        assert_eq!(s.on(In::Radio(true)), [], "it can still be the own transmission");
        assert_eq!(s.pass(300, None), [asks(10)]);
    }

    #[test]
    fn a_busy_channel_is_not_talked_over() {
        let mut s = Sim::ready(true);
        s.on(In::Server(FromServer::Unknown));
        s.on(floor(Some("Post 3")));
        assert_eq!(s.on(In::Radio(true)), [], "not forwarded either: somebody has the floor");
        assert_eq!(s.pass(2_000, Some("Post 3")), []);
        assert_eq!(s.on(In::Radio(false)), [key("Post 3")]);
        s.on(floor(None));
        let mut s = Sim::ready(true);
        s.on(floor(Some("Post 3")));
        s.on(In::Radio(true));
        s.on(floor(None));
        assert_eq!(s.pass(2_000, None), [], "the rest of what was not forwarded is not forwarded");
    }

    #[test]
    fn what_the_gateway_has_ended_does_not_start_again_for_the_same_speaker() {
        for i in [In::KeyRefused, In::Unkeyed] {
            let mut s = Sim::keyed();
            assert_eq!(s.on(i), []);
            assert_eq!(s.pass(5_000, Some("Post 3")), []);
            assert_eq!(s.m.status().state, "connected");
            s.on(floor(None));
            s.on(floor(Some("Post 3")));
            assert_eq!(s.on(voice("Post 3")), [key("Post 3")], "the next time it speaks");
        }
    }

    #[test]
    fn a_listener_does_not_ask() {
        let mut s = Sim::new(false);
        s.on(In::Connected);
        s.on(welcome(vec![group("g", false)]));
        s.on(access());
        s.on(In::Room(true));
        assert_eq!(s.on(In::Radio(true)), []);
        assert_eq!(s.pass(2_000, None), []);
    }

    #[test]
    fn a_lost_room_is_asked_for_again() {
        let mut s = Sim::ready(false);
        s.on(In::Room(false));
        assert_eq!(s.pass(950, None), []);
        assert_eq!(s.pass(50, None), [select()]);
        s.on(access());
        assert_eq!(s.pass(14_000, None), [], "a slow network needs its time; the room reports its end");
        s.on(In::Room(false));
        assert_eq!(s.pass(2_950, None), []);
        assert_eq!(s.pass(50, None), [select()]);
        assert_eq!(s.pass(3_000, None), [select()], "no answer");
        s.on(In::Lost);
        assert_eq!(s.pass(10_000, None), [], "nothing without the server");
        s.on(In::Connected);
        assert_eq!(s.on(welcome(vec![group("g", true)])), [select()]);
    }

    #[test]
    fn messages_of_the_server_are_understood() {
        let parse = |t: &str| serde_json::from_str::<FromServer>(t).unwrap();
        assert_eq!(parse(r#"{"type":"granted","id":7,"limit_secs":60}"#), FromServer::Granted { id: 7 });
        assert_eq!(
            parse(r#"{"type":"floor","group":"g","holder":null}"#),
            FromServer::Floor { group: "g".into(), holder: None }
        );
        assert_eq!(parse(r#"{"type":"members","group":"g","online":3}"#), FromServer::Unknown);
        assert_eq!(parse(r#"{"type":"something_new"}"#), FromServer::Unknown);
    }
}
