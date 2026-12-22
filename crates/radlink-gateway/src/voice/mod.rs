//! Radios as members of voice groups, together with phones and PoC radios.
//!
//! One task per radio connects to the voice server and to the group's LiveKit room. What the radio
//! receives goes to the group. What the group says keys the radio, if the configuration allows it,
//! and is played to a radio with a physical PTT. [`member`] decides, this file carries out.
//!
//! Trouble here never makes the gateway "not ready": the radios work without the voice server.

mod joined;
mod member;
mod sound;

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use radlink_audio::stream::{ListenFn, PlayFn};
use radlink_config::{GatewayConfig, PttMethod, VoiceRadio};
use radlink_media::{Event, Message, Room, Socket, FRAME, RATE};
use radlink_ptt::RadioId;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::{lock, Core};
pub use joined::Store;
use member::{FromServer, In, Member, Out};
use sound::{Frames, Gate, Outlet};

const TICK: Duration = Duration::from_millis(20);
/// The state of a radio that nobody has made a member.
const OFF: &str = "off";
/// The server sends a ping every 5 seconds.
const SILENT: Duration = Duration::from_secs(15);
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(15);
/// How often to look for a new token.
const LOOK: Duration = Duration::from_secs(2);
/// A token that the server does not know is tried again, in case the server was wrong.
const REFUSED: Duration = Duration::from_secs(60);

/// Sound can arrive after the message that the person has finished. Later, the media server sends
/// only silence, for about a second.
const LATE: Duration = Duration::from_millis(100);
const NO_CAPTURE: &str = "the group could not hear the radios, because this gateway does not record sound; run radlink-gateway --setup-audio on its computer, or set capture = true in [audio]";
const NO_SOUND: &str = "the output of its sound card is not running";

type Block = (Vec<f32>, u32);

/// What the rest of the gateway sees of a radio in a voice group.
pub struct Line {
    transmit: bool,
    sound: mpsc::Sender<Block>,
    simulated: watch::Sender<bool>,
    outlet: Option<Outlet>,
    view: Arc<Mutex<View>>,
}

#[derive(Default, PartialEq)]
struct View {
    state: &'static str,
    group: Option<String>,
    speaker: Option<String>,
    problem: Option<String>,
}

impl Line {
    /// Null if nobody has made the radio a member.
    pub fn json(&self) -> Value {
        let v = lock(&self.view);
        if v.state == OFF {
            return Value::Null;
        }
        json!({ "state": v.state, "group": v.group, "speaker": v.speaker, "problem": v.problem, "transmit": self.transmit })
    }

    /// For the capture stream of the radio.
    pub fn listener(&self) -> ListenFn {
        let to = self.sound.clone();
        // Dropped if the task cannot keep up: late speech is worse than a gap.
        Box::new(move |samples, rate| {
            if let Ok(place) = to.try_reserve() {
                place.send((samples.to_vec(), rate));
            }
        })
    }

    /// For the playback stream of the radio. Only if it really transmits the group: with a simulated
    /// PTT, the sound alone could key a radio that has VOX.
    pub fn player(&self) -> Option<PlayFn> {
        self.outlet.as_ref().map(Outlet::player)
    }

    /// Pretends that the radio receives a tone.
    pub fn simulate(&self, receiving: bool) {
        self.simulated.send_replace(receiving);
    }
}

/// The voice server that the configuration file names.
fn named(cfg: &GatewayConfig) -> Option<&str> {
    cfg.voice.as_ref().and_then(|v| v.server.as_deref())
}

/// The only server that can be joined on the dashboard, if the owner of the computer has set one.
pub fn allowed(cfg: &GatewayConfig) -> Option<String> {
    let only = cfg.voice.as_ref().and_then(|v| v.allowed_server.as_deref());
    only.map(|s| s.trim_end_matches('/').to_string())
}

/// Why an administrator cannot join or leave a voice server on the dashboard.
pub fn not_here(cfg: &GatewayConfig) -> Option<&'static str> {
    named(cfg).map(|_| "the voice server is set in gateway.toml, so it can only be changed there")
}

/// Why joining would be of no use.
pub fn no_use(cfg: &GatewayConfig) -> Option<&'static str> {
    (!cfg.audio.capture).then_some(NO_CAPTURE)
}

/// For the public status.
pub fn status(cfg: &GatewayConfig, joined: &Store) -> Value {
    if let Some(server) = named(cfg) {
        return json!({ "from_file": true, "server": server, "allowed": null, "gateway": null, "problem": null });
    }
    let mut v = joined.json();
    if let Some(p) = no_use(cfg) {
        v["problem"] = p.into();
    }
    v
}

/// Starts one task per radio that is, or can become, a member. `file` is the configuration file.
/// Needs a Tokio runtime.
pub fn start(cfg: &GatewayConfig, file: &Path, joined: &Store, core: &Arc<Mutex<Core>>) -> HashMap<u8, Line> {
    let mut lines = HashMap::new();
    let listed = cfg.voice.as_ref().map_or(&[][..], |v| &v.radios);
    let radios: Vec<VoiceRadio> = if named(cfg).is_some() {
        listed.to_vec()
    } else if cfg.audio.capture {
        let settings = |id| listed.iter().find(|r| r.radio == id).cloned().unwrap_or_else(|| VoiceRadio::new(id));
        cfg.radios.iter().map(|r| settings(r.id)).collect()
    } else {
        vec![]
    };
    for radio in &radios {
        let outlet = match cfg.radios.iter().find(|r| r.id == radio.radio).map(|r| &r.ptt) {
            Some(PttMethod::Serial { lead_ms, .. }) if radio.transmit => Some(Outlet::new(*lead_ms)),
            _ => None,
        };
        let (sound, blocks) = mpsc::channel(64);
        let (simulated, sim) = watch::channel(false);
        let access = match named(cfg) {
            Some(server) => Access::File { server: server.into(), token: token_file(file, radio.radio) },
            None => Access::Joined(joined.watch()),
        };
        let view = Arc::new(Mutex::new(View { state: OFF, ..View::default() }));
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let link = Link {
            radio: radio.clone(),
            core: core.clone(),
            member: Member::new(radio.transmit, ms),
            gate: Gate::new(radio.open_dbfs, Duration::from_millis(radio.hang_ms.into())),
            frames: Frames::default(),
            blocks,
            simulated: sim,
            samples: 0,
            room: None,
            speaking: false,
            receiving: false,
            keyed: None,
            outlet: outlet.clone(),
            heard: None,
            next: vec![],
            finish: None,
            problem: None,
            view: view.clone(),
        };
        tokio::spawn(link.run(access));
        lines.insert(radio.radio, Line { transmit: radio.transmit, sound, simulated, outlet, view });
    }
    lines
}

/// Where a radio gets its voice server and its token from.
enum Access {
    /// `gateway.toml`, and `--join-voice`.
    File { server: String, token: PathBuf },
    /// The dashboard.
    Joined(watch::Receiver<joined::Current>),
}

impl Access {
    /// Otherwise the state to show, and what the owner has to do.
    fn get(&mut self, radio: u8) -> Result<(String, String), (&'static str, Option<String>)> {
        const NOT_JOINED: &str = "not joined";
        match self {
            // Read again each time: joining needs no restart of the gateway.
            Self::File { server, token } => match std::fs::read_to_string(&token) {
                Ok(t) => Ok((server.clone(), t.trim().to_string())),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    let how = format!("not joined yet; run radlink-gateway --join-voice {radio} <code>");
                    Err((NOT_JOINED, Some(how)))
                }
                Err(e) => Err((NOT_JOINED, Some(format!("cannot read {}: {e}", token.display())))),
            },
            Self::Joined(now) => {
                let Some(j) = now.borrow_and_update().clone() else { return Err((OFF, None)) };
                let token = j.radios.get(&radio).ok_or_else(|| {
                    let how = format!(
                        "this radio came later; join again with a new code for the gateway {} from {}",
                        j.gateway, j.server
                    );
                    (NOT_JOINED, Some(how))
                })?;
                Ok((j.server.clone(), token.clone()))
            }
        }
    }

    /// Completes when an administrator has joined or left on the dashboard since the last `get`.
    async fn changed(&mut self) {
        if let Self::Joined(now) = self {
            if now.changed().await.is_ok() {
                return;
            }
        }
        std::future::pending().await
    }

    /// Waits for so long, or until something changes.
    async fn wait(&mut self, time: Duration) {
        tokio::select! {
            () = tokio::time::sleep(time) => {}
            () = self.changed() => {}
        }
    }
}

struct Link {
    radio: VoiceRadio,
    core: Arc<Mutex<Core>>,
    member: Member,
    gate: Gate,
    frames: Frames,
    blocks: mpsc::Receiver<Block>,
    simulated: watch::Receiver<bool>,
    /// Position in the simulated tone.
    samples: usize,
    room: Option<(Room, mpsc::Receiver<Event>)>,
    /// The group hears the radio now.
    speaking: bool,
    receiving: bool,
    /// Start of the transmission that the group has caused.
    keyed: Option<Instant>,
    outlet: Option<Outlet>,
    /// New sound of the person whom the radio transmits.
    heard: Option<Vec<i16>>,
    /// Sound of the next person, who does not wait for the rest of the last one.
    next: Vec<i16>,
    /// When the person has finished. The rest is still being played.
    finish: Option<Instant>,
    problem: Option<String>,
    view: Arc<Mutex<View>>,
}

/// Never completes without a room.
async fn next_event(room: &mut Option<(Room, mpsc::Receiver<Event>)>) -> Event {
    match room {
        Some((_, events)) => events.recv().await.unwrap_or_else(|| Event::Ended("the voice connection ended".into())),
        None => std::future::pending().await,
    }
}

impl Link {
    fn show(&mut self, state: Option<&'static str>) {
        let s = self.member.status();
        let problem = self.problem.clone().or(s.problem);
        let new = View { state: state.unwrap_or(s.state), group: s.group, speaker: s.speaker, problem };
        let mut v = lock(&self.view);
        if let Some(p) = new.problem.as_ref().filter(|p| v.problem.as_ref() != Some(p)) {
            eprintln!("voice, radio {}: {p}", self.radio.radio);
        }
        *v = new;
    }

    async fn run(mut self, mut access: Access) {
        let mut wait = RETRY_MIN;
        let mut refused: Option<(String, Instant)> = None;
        loop {
            let (server, token) = match access.get(self.radio.radio) {
                Ok(a) => a,
                Err((state, problem)) => {
                    self.problem = problem;
                    self.show(Some(state));
                    access.wait(LOOK).await;
                    continue;
                }
            };
            if refused.as_ref().is_some_and(|(t, at)| *t == token && at.elapsed() < REFUSED) {
                access.wait(LOOK).await;
                continue;
            }
            let url = format!("{}/v1/connect?v=1", server.trim_end_matches('/').replacen("http", "ws", 1));
            let start = Instant::now();
            let connected = tokio::select! {
                c = radlink_media::connect(&url, &token) => c,
                () = access.changed() => continue,
            };
            let why = match connected {
                Ok(mut socket) => match self.session(&mut socket, &mut access).await {
                    Some(why) => why,
                    None => {
                        wait = RETRY_MIN;
                        continue;
                    }
                },
                Err((Some(401), _)) => {
                    refused = Some((token, start));
                    "the voice server does not know this radio (any more); join again with a new code".into()
                }
                Err((Some(426), _)) => "the voice server needs another version of the gateway; update both".into(),
                Err((_, e)) => format!("voice server: {e}"),
            };
            self.problem = Some(why);
            self.show(None);
            wait = if start.elapsed() > RETRY_MAX { RETRY_MIN } else { (wait * 2).min(RETRY_MAX) };
            access.wait(wait).await;
        }
    }

    /// From a new connection to its end. Returns why it ended; None if the radio has another server
    /// now, or none.
    async fn session(&mut self, socket: &mut Socket, access: &mut Access) -> Option<String> {
        // From before; nobody wants to hear that now.
        while self.blocks.try_recv().is_ok() {}
        self.problem = None;
        let mut heard = Instant::now();
        let mut tick = tokio::time::interval(TICK);
        let mut out = self.member.handle(In::Connected, heard);
        let why = loop {
            if let Err(e) = self.perform(out, Some(&mut *socket)).await {
                break Some(e);
            }
            self.show(None);
            out = tokio::select! {
                m = socket.next() => {
                    heard = Instant::now();
                    match m {
                        Some(Ok(Message::Text(t))) => match serde_json::from_str::<FromServer>(&t) {
                            Ok(m) => self.member.handle(In::Server(m), heard),
                            Err(_) => vec![],
                        },
                        Some(Ok(Message::Close(_))) | None => break Some("the voice server ended the connection".into()),
                        Some(Ok(_)) => vec![],
                        Some(Err(e)) => break Some(format!("the connection to the voice server broke: {e}")),
                    }
                }
                () = access.changed() => break None,
                e = next_event(&mut self.room) => self.event(e),
                Some((samples, rate)) = self.blocks.recv() => {
                    if !*self.simulated.borrow() {
                        for f in self.frames.push(&samples, rate) {
                            self.received(f);
                        }
                    }
                    vec![]
                }
                _ = tick.tick() => {
                    if heard.elapsed() > SILENT {
                        break Some("the voice server is silent".into());
                    }
                    if *self.simulated.borrow() {
                        let f = self.tone();
                        self.received(f);
                    }
                    self.member.tick(Instant::now())
                }
            };
            out.extend(self.look());
        };
        let now = Instant::now();
        self.receiving = false;
        for i in [In::Radio(false), In::Room(false), In::Lost] {
            let out = self.member.handle(i, now);
            let _ = self.perform(out, None).await;
        }
        self.room = None;
        self.speaking = false;
        why
    }

    fn event(&mut self, e: Event) -> Vec<Out> {
        let i = match e {
            Event::Ready => {
                self.problem = None;
                In::Room(true)
            }
            Event::Voice { device, pcm } => {
                let out = self.member.handle(In::Voice(device.clone()), Instant::now());
                let late = self.finish.is_some_and(|t| t.elapsed() > LATE);
                if self.member.plays(&device) && !late {
                    self.heard = Some(pcm);
                } else if self.member.waits(&device) {
                    self.next.extend(pcm);
                }
                return out;
            }
            Event::Ended(why) => {
                self.room = None;
                self.problem = Some(why);
                In::Room(false)
            }
        };
        self.member.handle(i, Instant::now())
    }

    /// 1 kHz at -20 dBFS.
    fn tone(&mut self) -> Vec<i16> {
        let from = self.samples;
        self.samples = (from + FRAME) % RATE as usize;
        let wave = |i: usize| ((from + i) as f32 / RATE as f32 * 1_000.0 * std::f32::consts::TAU).sin();
        (0..FRAME).map(|i| (wave(i) * 0.1 * f32::from(i16::MAX)) as i16).collect()
    }

    /// One packet from the receiver.
    fn received(&mut self, frame: Vec<i16>) {
        self.gate.feed(&frame, Instant::now());
        if let Some((room, _)) = self.room.as_ref().filter(|_| self.speaking) {
            room.send(frame);
        }
    }

    /// Tells the member what has changed at the radio.
    fn look(&mut self) -> Vec<Out> {
        let (now, id) = (Instant::now(), self.radio.radio);
        let mut out = vec![];
        let transmits = {
            let core = lock(&self.core);
            if self.keyed.is_some_and(|since| !core.voice_keyed(id, since)) {
                self.keyed = None;
                self.finish = None;
                self.outlet.iter().for_each(Outlet::stop);
                out = self.member.handle(In::Unkeyed, now);
            }
            core.fleet.is_tx(RadioId(id))
        };
        if let (Some(o), Some(_)) = (&self.outlet, self.keyed) {
            if !o.alive(now) {
                self.problem = Some(format!("the transmission was ended; {NO_SOUND}"));
                self.release(now);
                out.extend(self.member.handle(In::Unkeyed, now));
            } else if self.finish.is_some_and(|t| now >= t + o.rest() || o.done(now)) {
                self.release(now);
                out.extend(self.member.handle(In::Released, now));
            }
        }
        // While somebody at the dashboard transmits, the receiver hears only that. The own
        // transmissions are known to the member.
        let receiving = self.gate.is_open(now) && (!transmits || self.keyed.is_some());
        if receiving != self.receiving {
            self.receiving = receiving;
            out.extend(self.member.handle(In::Radio(receiving), now));
        }
        out
    }

    fn release(&mut self, now: Instant) {
        if let Some(since) = self.keyed.take() {
            lock(&self.core).voice_unkey(self.radio.radio, since, now);
        }
        self.finish = None;
        self.outlet.iter().for_each(Outlet::stop);
    }

    async fn perform(&mut self, mut todo: Vec<Out>, socket: Option<&mut Socket>) -> Result<(), String> {
        let (now, id) = (Instant::now(), self.radio.radio);
        let mut send = vec![];
        // Sending can take time, so the radio comes first.
        while !todo.is_empty() {
            for o in std::mem::take(&mut todo) {
                match o {
                    Out::Send(text) => send.push(text),
                    Out::Join { url, token, speak } => {
                        self.speaking = false;
                        self.room = Some(Room::join(&url, &token, speak));
                    }
                    Out::Leave => self.room = None,
                    Out::Speak(on) => {
                        self.speaking = on;
                        if let Some((room, _)) = &self.room {
                            room.speak(on);
                        }
                    }
                    Out::Key(speaker) => {
                        // Without sound it would only block the channel.
                        let result = match &self.outlet {
                            Some(o) if !o.alive(now) => Err(NO_SOUND.to_string()),
                            _ => lock(&self.core).voice_key(id, &speaker.name, now),
                        };
                        match result {
                            Ok(()) => {
                                (self.keyed, self.problem) = (Some(now), None);
                                if let Some(o) = &self.outlet {
                                    o.start();
                                    o.push(&self.next);
                                }
                            }
                            Err(why) => {
                                self.problem = Some(format!("{} was not transmitted; {why}", speaker.name));
                                todo.extend(self.member.handle(In::KeyRefused, now));
                            }
                        }
                    }
                    Out::Finish => match &self.outlet {
                        Some(o) if self.keyed.is_some() => self.finish = Some(now),
                        _ => {
                            self.release(now);
                            todo.extend(self.member.handle(In::Released, now));
                        }
                    },
                    Out::Unkey => self.release(now),
                }
            }
        }
        if let (Some(o), Some(pcm), Some(_)) = (&self.outlet, self.heard.take(), self.keyed) {
            o.push(&pcm);
        }
        if self.finish.is_none() {
            self.next.clear();
        }
        let Some(socket) = socket else { return Ok(()) };
        for text in send {
            match tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Text(text.into()))).await {
                Ok(Ok(())) => {}
                _ => return Err("the connection to the voice server broke".into()),
            }
        }
        Ok(())
    }
}

/// Proves to the voice server who the radio is. Beside the configuration; see [`protect`].
fn token_file(config: &Path, radio: u8) -> PathBuf {
    config.with_file_name(format!("voice-{radio}.token"))
}

/// Whoever may read the configuration as the owner or the group may read the token: the installer
/// lets the service read it through the group. Nobody else may.
#[cfg_attr(not(unix), allow(unused_variables))]
fn protect(config: &Path, file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{chown, MetadataExt, PermissionsExt};
        let c = std::fs::metadata(config)?;
        // The group first: it must not get in before it is the right one.
        chown(file, None, Some(c.gid()))?;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600 | (c.mode() & 0o040)))?;
    }
    Ok(())
}

/// Uses a join code. Blocks. The error is meant for the owner.
fn post(server: &str, path: &str, body: &Value, wrong_kind: &str) -> Result<Value, String> {
    let url = format!("{}{path}", server.trim_end_matches('/'));
    let sent = crate::alert::agent().post(url).header("content-type", "application/json").send(body.to_string());
    let mut r = sent.map_err(|e| match e {
        ureq::Error::StatusCode(403) => "the code is wrong or no longer valid".into(),
        ureq::Error::StatusCode(404 | 405) => {
            "there is no RADLINK voice server at this address, or it is too old for this gateway".into()
        }
        ureq::Error::StatusCode(409) => wrong_kind.to_string(),
        ureq::Error::StatusCode(429) => "too many wrong codes; wait 15 minutes".into(),
        e => format!("the voice server cannot be used: {e}"),
    })?;
    let text = r.body_mut().read_to_string().map_err(|e| e.to_string())?;
    Ok(serde_json::from_str(&text).unwrap_or_default())
}

/// Exchanges a join code for the token of a radio, for a server in `gateway.toml`. Blocks.
pub fn join(config: &Path, radio: &str, code: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(config).map_err(|e| format!("cannot read {}: {e}", config.display()))?;
    let c = radlink_config::parse(&text).map_err(|e| format!("{e:?}"))?;
    let server = named(&c).ok_or("the configuration names no server in [voice]; join on the dashboard instead")?;
    let radio = c.voice.iter().flat_map(|v| &v.radios).map(|r| r.radio).find(|r| r.to_string() == radio);
    let radio = radio.ok_or("this radio is not listed in [[voice.radios]]")?;
    let v = post(server, "/v1/join", &json!({ "code": code.trim() }), "this code is for a whole gateway")?;
    let token = v["token"].as_str().ok_or("this is not a RADLINK voice server")?;
    let file = token_file(config, radio);
    // The code is used up now, so the owner has to know what to do next.
    radlink_service::write_private(&file, token.as_bytes())
        .and_then(|()| protect(config, &file))
        .map_err(|e| format!("cannot write {}: {e}; get a new code and try again", file.display()))?;
    Ok(format!(
        "Radio {radio} is \"{}\" on {} now. A running gateway uses it within seconds.",
        v["device"].as_str().unwrap_or("?"),
        v["server"].as_str().unwrap_or("?")
    ))
}

#[cfg(test)]
mod tests {
    use super::joined::Joined;
    use super::*;
    use crate::tests::{app_with, call, ADMIN as BOSS, OPER};
    use crate::AppState;
    use radlink_config::{SerialLine, VoiceConfig};
    use radlink_ptt::{mock::MockPtt, Backend, PttError, PttLine};
    use radlink_service::auth::hash_token;
    use radlink_service::testing::{tmp, write_file, TempDir};
    use radlink_voice::{config as server_config, server};
    use std::sync::atomic::{AtomicBool, Ordering};

    const ADMIN: &str = "admin-token-for-tests-0000000000000000";

    /// A voice server, and the directory for its files and those of the gateway.
    struct Server {
        dir: TempDir,
        url: String,
        livekit: String,
        /// Its own runtime: without it, open connections would outlive the server, unlike in reality.
        running: Option<tokio::runtime::Runtime>,
    }

    impl Server {
        async fn start(name: &str, livekit: &str) -> Self {
            let dir = tmp(&format!("voice-{name}"));
            write_file(&dir.0.join("tokens"), &format!("admin dewi {}\n", hash_token(ADMIN)));
            let mut s = Self { dir, url: "http://127.0.0.1:0".into(), livekit: livekit.into(), running: None };
            s.run();
            s
        }

        /// Also after `stop`, at the same address and with the same devices.
        fn run(&mut self) {
            let file = |n: &str| self.dir.0.join(n).display().to_string();
            let mut c = server_config::parse(include_str!("../../../../configs/voice.example.toml")).unwrap();
            (c.state_file, c.audit_file, c.tokens_file) = (file("state.json"), file("audit.jsonl"), file("tokens"));
            c.livekit.api_url = self.livekit.clone();
            c.livekit.public_url = self.livekit.replacen("http", "ws", 1);
            let keys = server_config::parse_keys("devkey: test-secret-test-secret-test-secret-0").unwrap();
            let listener = std::net::TcpListener::bind(self.url.strip_prefix("http://").unwrap()).unwrap();
            listener.set_nonblocking(true).unwrap();
            self.url = format!("http://{}", listener.local_addr().unwrap());
            let runtime = tokio::runtime::Runtime::new().unwrap();
            // A server that has just been stopped still holds its files for a moment.
            let app = (0..50).find_map(|_| {
                let app = server::App::new(c.clone(), keys.clone());
                app.inspect_err(|_| std::thread::sleep(Duration::from_millis(100))).ok()
            });
            let app = app.expect("the voice server does not start");
            runtime.spawn(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                server::run(app, listener, std::future::pending()).await.unwrap();
            });
            self.running = Some(runtime);
        }

        /// Like a crash: all connections end.
        fn stop(&mut self) {
            if let Some(r) = self.running.take() {
                r.shutdown_background();
            }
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

        async fn group(&self, name: &str) -> String {
            let g = self.admin("POST", "/api/groups", json!({ "name": name })).await;
            g["id"].as_str().unwrap_or_else(|| panic!("{g}")).to_string()
        }

        /// A code for all radios of a gateway.
        async fn site(&self, name: &str, group: &str) -> String {
            let c = self.admin("POST", "/api/gateways/code", json!({ "name": name, "group": group })).await;
            c["code"].as_str().unwrap_or_else(|| panic!("{c}")).to_string()
        }

        /// The devices that are connected now.
        async fn online(&self) -> Vec<String> {
            let state = self.admin("GET", "/api/state", json!({})).await;
            let on = state["devices"].as_array().unwrap().iter().filter(|d| d["online"] == true);
            on.map(|d| d["name"].as_str().unwrap().to_string()).collect()
        }

        fn config(&self) -> PathBuf {
            let path = self.dir.0.join("gateway.toml");
            let example = include_str!("../../../../configs/gateway.example.toml");
            let voice = format!("[voice]\nserver = \"{}\"\n[[voice.radios]]\nradio = 1\n", self.url);
            std::fs::write(&path, format!("{example}\n{voice}").replace("capture = false", "capture = true")).unwrap();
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
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
            let meta = |p: &Path| std::fs::metadata(p).map(|m| (m.mode() & 0o777, m.gid())).unwrap();
            // The installer lets the group of the service read the configuration.
            for (of_config, expected) in [(0o600, 0o600), (0o644, 0o640), (0o640, 0o640)] {
                mode(&config, of_config);
                protect(&config, &file).unwrap();
                assert_eq!(meta(&file), (expected, meta(&config).1));
            }
        }
        assert!(join_as(&config, "1", &code).await.is_err(), "a code works once");
        assert!(file.exists(), "a failure keeps the old token");
    }

    /// Another member of the group: what the app on a phone does.
    struct Phone {
        send: mpsc::UnboundedSender<String>,
        told: mpsc::UnboundedReceiver<Value>,
        room: Room,
        events: mpsc::Receiver<Event>,
        press: u64,
    }

    impl Phone {
        async fn join(s: &Server, name: &str, group: &str) -> Self {
            let code = s.code(&s.device(name, &[group]).await).await;
            let token =
                s.admin("POST", "/v1/join", json!({ "code": code })).await["token"].as_str().unwrap().to_string();
            let url = format!("{}/v1/connect?v=1", s.url.replacen("http", "ws", 1));
            let (mut write, mut read) = radlink_media::connect(&url, &token).await.unwrap().split();
            let (send, mut to_send) = mpsc::unbounded_channel::<String>();
            tokio::spawn(async move {
                while let Some(t) = to_send.recv().await {
                    write.send(Message::Text(t.into())).await.unwrap();
                }
            });
            let (tell, mut told) = mpsc::unbounded_channel();
            tokio::spawn(async move {
                while let Some(Ok(m)) = read.next().await {
                    if let Message::Text(t) = m {
                        let _ = tell.send(serde_json::from_str(&t).unwrap());
                    }
                }
            });
            send.send(json!({ "type": "select", "group": group }).to_string()).unwrap();
            let access = message(&mut told, |v| v["type"] == "access").await;
            let text = |k: &str| access[k].as_str().unwrap().to_string();
            let (room, mut events) = Room::join(&text("url"), &text("token"), true);
            assert!(matches!(events.recv().await, Some(Event::Ready)));
            Self { send, told, room, events, press: 0 }
        }

        async fn told(&mut self, fits: impl Fn(&Value) -> bool) -> Value {
            message(&mut self.told, fits).await
        }

        /// Presses the button and speaks for so long, without letting go.
        async fn speak(&mut self, time: Duration) {
            self.press += 1;
            let id = self.press;
            self.send.send(json!({ "type": "floor_request", "id": id }).to_string()).unwrap();
            self.told(|v| v["type"] == "granted").await;
            self.room.speak(true);
            self.go_on(time).await;
        }

        async fn go_on(&mut self, time: Duration) {
            let mut tick = tokio::time::interval(TICK);
            for n in 0..time.as_millis() / 20 {
                tick.tick().await;
                if n % 25 == 0 {
                    self.send.send(json!({ "type": "floor_renew", "id": self.press }).to_string()).unwrap();
                }
                self.room.send((0..FRAME).map(|i| if i % 48 < 24 { 5_000 } else { -5_000 }).collect());
            }
        }

        fn let_go(&mut self) {
            self.room.speak(false);
            self.send.send(json!({ "type": "floor_release", "id": self.press }).to_string()).unwrap();
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop();
        }
    }

    async fn message(from: &mut mpsc::UnboundedReceiver<Value>, fits: impl Fn(&Value) -> bool) -> Value {
        let wait = async {
            loop {
                let v = from.recv().await.expect("the connection ended");
                if fits(&v) {
                    return v;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait).await.expect("no such message")
    }

    fn holder(name: Option<&'static str>) -> impl Fn(&Value) -> bool {
        move |v| v["type"] == "floor" && v["holder"]["name"].as_str() == name
    }

    /// Radio 1 of a gateway is in the group "Ops".
    async fn gateway(s: &Server, transmit: bool) -> (AppState, String) {
        gateway_with(s, transmit, None).await
    }

    /// With `line`, the PTT of radio 1 is a physical one.
    async fn gateway_with(s: &Server, transmit: bool, line: Option<Timed>) -> (AppState, String) {
        let config = s.config();
        let group = s.admin("POST", "/api/groups", json!({ "name": "Ops" })).await["id"].as_str().unwrap().to_string();
        let code = s.code(&s.device("Radio VHF", &[&group]).await).await;
        join_as(&config, "1", &code).await.unwrap();
        let mut app = app_with(|_| {});
        let mut cfg = radlink_config::parse(&std::fs::read_to_string(&config).unwrap()).unwrap();
        cfg.voice.as_mut().unwrap().radios[0].transmit = transmit;
        if let Some(line) = line {
            cfg.radios[0].ptt = serial();
            let core = Core::with_lines(&cfg, |r| {
                Ok(if r.id == 1 { Box::new(line.clone()) as Box<dyn PttLine> } else { Box::new(MockPtt::default()) })
            });
            app.core = Arc::new(Mutex::new(core.unwrap()));
        }
        app.voice = Arc::new(start(&cfg, &config, &app.joined, &app.core));
        let core = app.core.clone();
        tokio::spawn(async move {
            loop {
                lock(&core).tick(Instant::now());
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
        until(&app, 10, |v| v["state"] == "connected").await;
        (app, group)
    }

    fn transmits(app: &AppState) -> bool {
        lock(&app.core).fleet.is_tx(RadioId(1))
    }

    /// Waits for a state of radio 1 in the public status, and returns how long it took.
    async fn until(app: &AppState, secs: u64, fits: impl Fn(&Value) -> bool) -> Duration {
        let start = Instant::now();
        loop {
            let (_, v) = call(app, "GET", "/api/status", Some(OPER), None, None).await;
            let v = &v["radios"][0]["voice"];
            if fits(v) {
                return start.elapsed();
            }
            assert!(start.elapsed() < Duration::from_secs(secs), "still {v}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    const LEAD: u32 = 200;

    fn serial() -> PttMethod {
        PttMethod::Serial { port: "COM3".into(), line: SerialLine::Rts, lead_ms: LEAD }
    }

    /// A physical PTT that notes when it changes.
    #[derive(Clone, Default)]
    struct Timed(Arc<Mutex<Vec<(bool, Instant)>>>);

    impl PttLine for Timed {
        fn set(&mut self, on: bool) -> Result<(), PttError> {
            let mut all = lock(&self.0);
            if all.last().is_none_or(|(last, _)| *last != on) {
                all.push((on, Instant::now()));
            }
            Ok(())
        }
        fn backend(&self) -> Backend {
            Backend::Hardware
        }
    }

    impl Timed {
        /// Beginning and end of each transmission.
        fn all(&self) -> Vec<(Instant, Instant)> {
            let all = lock(&self.0);
            assert!(!all[0].0, "released first");
            all[1..].as_chunks::<2>().0.iter().map(|[on, off]| (on.1, off.1)).collect()
        }
    }

    /// A sound card, and the times at which it played something.
    struct Card {
        running: Arc<AtomicBool>,
        loud: Arc<Mutex<Vec<Instant>>>,
    }

    impl Card {
        fn on(app: &AppState) -> Self {
            let c = Self { running: Arc::new(AtomicBool::new(true)), loud: Arc::default() };
            let mut play = app.voice[&1].player().expect("nothing is played to this radio");
            let (running, loud) = (c.running.clone(), c.loud.clone());
            std::thread::spawn(move || {
                let (start, mut n) = (Instant::now(), 0);
                while running.load(Ordering::Relaxed) {
                    let mut block = [0.0; FRAME];
                    play(&mut block, RATE);
                    if block.iter().any(|s: &f32| s.abs() > 0.05) {
                        lock(&loud).push(Instant::now());
                    }
                    n += 1;
                    std::thread::sleep((start + TICK * n).saturating_duration_since(Instant::now()));
                }
            });
            c
        }
        fn during(&self, (from, to): (Instant, Instant)) -> Vec<Instant> {
            lock(&self.loud).iter().copied().filter(|t| (from..=to).contains(t)).collect()
        }
    }

    impl Drop for Card {
        fn drop(&mut self) {
            self.running.store(false, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn sound_goes_only_to_a_radio_that_really_transmits_the_group() {
        let d = tmp("voice-player");
        let core = app_with(|_| {}).core;
        let lines = |ptt: PttMethod, transmit: bool| {
            let voice = "[voice]\nserver = \"http://127.0.0.1:9\"\n[[voice.radios]]\nradio = 1\n";
            let text = format!("{}\n{voice}", include_str!("../../../../configs/gateway.example.toml"));
            let mut c = radlink_config::parse(&text.replace("capture = false", "capture = true")).unwrap();
            c.radios[0].ptt = ptt;
            c.voice.as_mut().unwrap().radios[0].transmit = transmit;
            start(&c, &d.0.join("gateway.toml"), &Store::open(&d.0.join("voice.json"), None), &core)[&1]
                .player()
                .is_some()
        };
        assert!(lines(serial(), true));
        assert!(!lines(serial(), false));
        assert!(!lines(PttMethod::Unverified, true), "a radio with VOX would transmit it");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_radio_plays_the_group_only_while_it_transmits() {
        let Some(livekit) = livekit() else { return };
        let s = Server::start("play", &livekit).await;
        let line = Timed::default();
        let (app, group) = gateway_with(&s, true, Some(line.clone())).await;
        let mut a = Phone::join(&s, "Post 3", &group).await;
        let mut b = Phone::join(&s, "Post 4", &group).await;
        let card = Card::on(&app);
        tokio::time::sleep(Duration::from_millis(100)).await;

        a.speak(Duration::from_secs(1)).await;
        a.let_go();
        // At once, while the rest of the first is still being played.
        b.told(holder(Some("Post 3"))).await;
        b.told(holder(None)).await;
        b.speak(Duration::from_secs(1)).await;
        b.let_go();
        b.told(holder(None)).await;
        until(&app, 2, |v| v["state"] == "connected").await;

        let all = line.all();
        assert_eq!(all.len(), 2, "each person has a transmission of their own");
        let mut inside = 0;
        for t in &all {
            let loud = card.during(*t);
            let ms = |a: Instant, b: Instant| b.saturating_duration_since(a).as_millis();
            let (lead, rest) = (ms(t.0, loud[0]), ms(*loud.last().unwrap(), t.1));
            eprintln!("transmission: {lead} ms lead, {} packets, {rest} ms after the last", loud.len());
            // About 200 ms each, more on a busy computer. The silence that the media server adds
            // would make half a second or more at the end.
            assert!((180..=500).contains(&lead), "{lead} ms from the PTT to the sound");
            assert!(rest <= 400, "{rest} ms of silence at the end");
            assert!(loud.len() >= 47, "{} of 50 packets", loud.len());
            inside += loud.len();
        }
        assert_eq!(inside, lock(&card.loud).len(), "no sound without the PTT");
        let (_, log) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        let who: Vec<&str> = log.as_array().unwrap().iter().filter_map(|e| e["operator"].as_str()).collect();
        assert!(who.contains(&"voice: Post 3") && who.contains(&"voice: Post 4"), "{log}");

        a.speak(Duration::from_millis(600)).await;
        assert!(transmits(&app));
        call(&app, "POST", "/api/tx/emergency-release", Some(OPER), Some("a"), Some(json!({}))).await;
        a.go_on(Duration::from_millis(400)).await;
        let end = line.all()[2].1 + Duration::from_millis(60);
        assert!(lock(&card.loud).iter().all(|t| *t < end), "the sound ends with the PTT");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn without_a_running_sound_card_the_radio_does_not_transmit() {
        let Some(livekit) = livekit() else { return };
        let s = Server::start("mute", &livekit).await;
        let line = Timed::default();
        let (app, group) = gateway_with(&s, true, Some(line.clone())).await;
        let mut phone = Phone::join(&s, "Post 3", &group).await;
        let problem = |v: &Value| v["problem"].as_str().is_some_and(|p| p.contains("sound card"));

        phone.speak(Duration::from_millis(500)).await;
        until(&app, 1, problem).await;
        assert!(line.all().is_empty(), "never keyed");
        phone.let_go();
        phone.told(holder(None)).await;

        let card = Card::on(&app);
        tokio::time::sleep(Duration::from_millis(100)).await;
        phone.speak(Duration::from_millis(500)).await;
        assert!(transmits(&app));
        drop(card);
        phone.go_on(Duration::from_secs(1)).await;
        assert!(!transmits(&app), "the sound card stopped while the person went on");
        until(&app, 1, problem).await;
        assert_eq!(line.all().len(), 1, "and it does not start again");
    }

    async fn sim_rx(app: &AppState, active: bool) {
        let body = json!({ "radio": 1, "active": active });
        assert_eq!(call(app, "POST", "/api/sim/rx", Some(OPER), Some("a"), Some(body)).await.0, 200);
    }

    fn livekit() -> Option<String> {
        let url = std::env::var("RADLINK_TEST_LIVEKIT").ok();
        if url.is_none() {
            eprintln!("skipped: RADLINK_TEST_LIVEKIT is not set");
        }
        url
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn joining_needs_no_restart_not_even_after_a_removal() {
        let s = Server::start("again", "http://127.0.0.1:9").await;
        let config = s.config();
        let cfg = radlink_config::parse(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let mut app = app_with(|_| {});
        let file = token_file(&config, 1);
        std::fs::create_dir(&file).unwrap();
        app.voice = Arc::new(start(&cfg, &config, &app.joined, &app.core));
        let problem = |text: &'static str| move |v: &Value| v["problem"].as_str().is_some_and(|p| p.contains(text));
        until(&app, 1, problem("cannot read")).await;
        std::fs::remove_dir(&file).unwrap();
        until(&app, 5, problem("--join-voice 1")).await;

        let device = s.device("Radio VHF", &[]).await;
        join_as(&config, "1", &s.code(&device).await).await.unwrap();
        until(&app, 5, |v| v["state"] == "no group").await;
        s.admin("DELETE", &format!("/api/devices/{device}"), json!({})).await;
        until(&app, 5, problem("join again")).await;
        let device = s.device("Radio VHF", &[]).await;
        join_as(&config, "1", &s.code(&device).await).await.unwrap();
        until(&app, 5, |v| v["state"] == "no group").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_group_hears_what_the_radio_receives() {
        let Some(livekit) = livekit() else { return };
        let s = Server::start("rx", &livekit).await;
        let (app, group) = gateway(&s, false).await;
        let mut phone = Phone::join(&s, "Post 3", &group).await;
        for _ in 0..2 {
            let start = Instant::now();
            sim_rx(&app, true).await;
            phone.told(holder(Some("Radio VHF"))).await;
            let heard = async {
                loop {
                    if let Event::Voice { pcm, .. } = phone.events.recv().await.unwrap() {
                        if pcm.iter().any(|s| *s > 2_000) {
                            return;
                        }
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(2), heard).await.expect("the phone hears nothing");
            eprintln!("from the radio to the phone: {:?}", start.elapsed());
            assert!(start.elapsed() < Duration::from_millis(1_500));
            until(&app, 1, |v| v["state"] == "speaking").await;
            sim_rx(&app, false).await;
            phone.told(holder(None)).await;
        }
        phone.speak(Duration::from_secs(1)).await;
        until(&app, 1, |v| v["speaker"] == "Post 3").await;
        assert!(!transmits(&app), "transmitting is off");
        sim_rx(&app, true).await;
        phone.go_on(Duration::from_millis(500)).await;
        phone.let_go();
        phone.told(holder(None)).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(phone.told.try_recv().is_err(), "what began during another transmission is not forwarded");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_sound_card_of_a_radio_is_heard_in_the_group() {
        let Some(livekit) = livekit() else { return };
        let s = Server::start("card", &livekit).await;
        let (app, group) = gateway(&s, false).await;
        let mut phone = Phone::join(&s, "Post 3", &group).await;
        let mut card = app.voice[&1].listener();
        let mut heard = 0;
        for n in 0..30 {
            // Two seconds of speech in blocks of 100 ms, then the noise of an open channel.
            let level = if n < 20 { 0.3 } else { 0.001 };
            let block: Vec<f32> = (0..4_410).map(|i| if i % 44 < 22 { level } else { -level }).collect();
            card(&block, 44_100);
            tokio::time::sleep(Duration::from_millis(100)).await;
            while let Ok(e) = phone.events.try_recv() {
                if let Event::Voice { pcm, .. } = e {
                    heard += usize::from(pcm.iter().any(|s| *s > 5_000)) * pcm.len() / FRAME;
                }
            }
        }
        assert!((90..=105).contains(&heard), "{heard} of 100 packets");
        phone.told(holder(Some("Radio VHF"))).await;
        phone.told(holder(None)).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_radio_transmits_what_the_group_says() {
        let Some(livekit) = livekit() else { return };
        let s = Server::start("tx", &livekit).await;
        let (app, group) = gateway(&s, true).await;
        let mut phone = Phone::join(&s, "Post 3", &group).await;
        let post = async |path: &str, radio: u8| {
            call(&app, "POST", path, Some(OPER), Some("a"), Some(json!({ "radio": radio }))).await.0
        };

        phone.speak(Duration::from_secs(1)).await;
        assert!(transmits(&app));
        assert_eq!(post("/api/tx/request", 2).await, 409, "one radio at a time");
        let (_, log) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        assert!(log.as_array().unwrap().iter().any(|e| e["kind"] == "tx" && e["operator"] == "voice: Post 3"), "{log}");
        phone.let_go();
        let time = until(&app, 1, |v| v["state"] == "connected").await;
        eprintln!("released after {time:?}");
        assert!(!transmits(&app));

        phone.speak(Duration::from_secs(1)).await;
        assert!(transmits(&app));
        post("/api/tx/emergency-release", 0).await;
        phone.go_on(Duration::from_secs(1)).await;
        assert!(!transmits(&app), "the same speaker does not key the radio again");
        until(&app, 0, |v| v["state"] == "connected" && v["speaker"] == "Post 3").await;
        phone.let_go();
        phone.told(holder(None)).await;

        assert_eq!(post("/api/tx/request", 2).await, 200);
        phone.speak(Duration::from_secs(1)).await;
        assert!(!transmits(&app));
        until(&app, 1, |v| v["problem"].as_str().is_some_and(|p| p.contains("radio 2 is transmitting"))).await;
        until(&app, 0, |v| v["state"] == "connected").await;
        phone.let_go();
        phone.told(holder(None)).await;
        post("/api/tx/release", 2).await;

        phone.speak(Duration::from_secs(1)).await;
        assert!(transmits(&app));
        until(&app, 1, |v| v["problem"].is_null()).await;
        drop(phone);
        until(&app, 2, |v| v["state"] == "connected").await;
        assert!(!transmits(&app), "the phone is gone");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lost_voice_server_releases_the_radio_and_is_found_again() {
        let Some(livekit) = livekit() else { return };
        let mut s = Server::start("lost", &livekit).await;
        let (app, group) = gateway(&s, true).await;
        let mut phone = Phone::join(&s, "Post 3", &group).await;
        phone.speak(Duration::from_secs(1)).await;
        assert!(transmits(&app));
        s.stop();
        until(&app, 2, |v| v["state"] == "offline").await;
        assert!(!transmits(&app));
        s.run();
        until(&app, 10, |v| v["state"] == "connected" && v["problem"].is_null()).await;
        let mut phone = Phone::join(&s, "Post 4", &group).await;
        phone.speak(Duration::from_secs(1)).await;
        assert!(transmits(&app));
    }

    /// A gateway with two radios and no server in its configuration. It keeps what it joins in `d`.
    fn unjoined(d: &TempDir, change: impl FnOnce(&mut GatewayConfig), line: Option<Timed>) -> AppState {
        let mut app = app_with(|c| {
            c.audio.capture = true;
            change(c);
        });
        if let Some(line) = line {
            let core = Core::with_lines(&app.config, |r| {
                Ok(if r.id == 1 { Box::new(line.clone()) as Box<dyn PttLine> } else { Box::new(MockPtt::default()) })
            });
            app.core = Arc::new(Mutex::new(core.unwrap()));
        }
        app.joined = Arc::new(Store::open(&d.0.join("voice.json"), allowed(&app.config)));
        app.voice = Arc::new(start(&app.config, &d.0.join("gateway.toml"), &app.joined, &app.core));
        app
    }

    async fn enter(app: &AppState, server: &str, code: &str) -> (u16, String) {
        let body = json!({ "server": server, "code": code });
        let (s, v) = call(app, "POST", "/api/voice/join", Some(BOSS), Some("dewi"), Some(body)).await;
        (s.as_u16(), v["error"].as_str().unwrap_or_default().to_string())
    }

    async fn leave(app: &AppState) -> u16 {
        call(app, "POST", "/api/voice/leave", Some(BOSS), Some("dewi"), Some(json!({}))).await.0.as_u16()
    }

    async fn status(app: &AppState) -> Value {
        call(app, "GET", "/api/status", Some(OPER), None, None).await.1
    }

    /// Waits until these devices, and no others, are connected to the server.
    async fn online(s: &Server, names: &[&str]) {
        let start = Instant::now();
        loop {
            let now = s.online().await;
            if now == names {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "online: {now:?}, expected {names:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_code_on_the_dashboard_makes_every_radio_a_member() {
        let s = Server::start("site", "http://127.0.0.1:9").await;
        let d = tmp("voice-site-gateway");
        let app = unjoined(&d, |_| {}, None);
        let v = status(&app).await;
        assert!(v["radios"][0]["voice"].is_null() && v["voice"]["server"].is_null(), "{v}");
        let code = s.site("Site 1", &s.group("Ops").await).await;

        for (token, expected) in [(None, 401), (Some(OPER), 403)] {
            for path in ["/api/voice/join", "/api/voice/leave"] {
                let body = json!({ "server": s.url, "code": code });
                assert_eq!(call(&app, "POST", path, token, Some("a"), Some(body)).await.0, expected, "{path}");
            }
        }
        assert_eq!(enter(&app, &format!(" {}/ ", s.url), &code).await, (200, String::new()));
        online(&s, &["Site 1 Radio VHF", "Site 1 Radio UHF"]).await;
        until(&app, 5, |v| v["group"] == "Ops").await;
        let v = status(&app).await;
        assert_eq!((&v["voice"]["server"], &v["voice"]["gateway"]), (&json!(s.url), &json!("Site 1")));
        for r in v["radios"].as_array().unwrap() {
            assert_eq!(r["voice"]["transmit"], false, "only the configuration file can allow that");
        }
        let (_, log) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        let entry = log.as_array().unwrap().iter().find(|e| e["event"].as_str().unwrap().contains(&s.url));
        assert_eq!(entry.unwrap_or_else(|| panic!("{log}"))["operator"], "dewi");

        let text = std::fs::read_to_string(d.0.join("voice.json")).unwrap();
        let stored: Joined = serde_json::from_str(&text).unwrap();
        assert!(!log.to_string().contains(&stored.radios[&1]) && !v.to_string().contains(&stored.radios[&1]));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(d.0.join("voice.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_eq!(leave(&app).await, 200);
        online(&s, &[]).await;
        let v = status(&app).await;
        assert!(v["radios"][0]["voice"].is_null() && v["voice"]["server"].is_null(), "{v}");
        std::fs::write(d.0.join("voice.json"), text).unwrap();
        let _again = unjoined(&d, |_| {}, None);
        online(&s, &["Site 1 Radio VHF", "Site 1 Radio UHF"]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn joining_another_server_leaves_the_first() {
        let (a, b) =
            (Server::start("first", "http://127.0.0.1:9").await, Server::start("second", "http://127.0.0.1:9").await);
        let d = tmp("voice-move");
        let app = unjoined(&d, |c| c.radios.truncate(1), None);
        let code = a.site("Site 1", &a.group("Ops").await).await;
        assert_eq!(enter(&app, &a.url, &code).await.0, 200);
        online(&a, &["Site 1 Radio VHF"]).await;
        let code = b.site("North", &b.group("Other").await).await;
        assert_eq!(enter(&app, &b.url, &code).await.0, 200);
        online(&b, &["North Radio VHF"]).await;
        online(&a, &[]).await;
        until(&app, 5, |v| v["group"] == "Other").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_attempt_changes_nothing_and_is_recorded() {
        let s = Server::start("refuse", "http://127.0.0.1:9").await;
        let d = tmp("voice-refuse");
        let app = unjoined(&d, |c| c.radios.truncate(1), None);
        let group = s.group("Ops").await;
        assert_eq!(enter(&app, &s.url, &s.site("Site 1", &group).await).await.0, 200);
        let file = d.0.join("voice.json");
        let before = std::fs::read_to_string(&file).unwrap();
        let for_phone = s.code(&s.device("Post 3", &[&group]).await).await;
        let good = s.site("Site 1", &group).await;
        for (server, code, reason) in [
            (s.url.as_str(), "WRONGONE", "wrong"),
            (&s.url, &for_phone, "phone"),
            ("http://voice.example.org", &good, "https://"),
            ("https://", &good, "https://"),
            ("http://127.0.0.1:9", &good, "cannot be used"),
        ] {
            let (status, why) = enter(&app, server, code).await;
            assert!(status == 409 && why.contains(reason), "{server}: {status} {why}");
        }
        // A directory in the way of the temporary file: found out before the code is used.
        std::fs::create_dir(d.0.join("voice.json.new")).unwrap();
        let (status, why) = enter(&app, &s.url, &good).await;
        assert!(status == 409 && why.contains("voice.json"), "{why}");
        std::fs::remove_dir(d.0.join("voice.json.new")).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        online(&s, &["Site 1 Radio VHF"]).await;
        let (_, log) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        assert!(log.to_string().contains("could not join the voice server http://voice.example.org"), "{log}");
        assert_eq!(enter(&app, &s.url, &good).await, (200, String::new()), "the code still works");
    }

    /// A server that gives the same answer to everything.
    async fn answers(status: u16, body: Value) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let status = axum::http::StatusCode::from_u16(status).unwrap();
        let app = axum::Router::new().fallback(move || async move { (status, body.to_string()) });
        tokio::spawn(async move { axum::serve(l, app).await });
        url
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_old_or_foreign_server_is_recognised() {
        let d = tmp("voice-foreign");
        let app = unjoined(&d, |c| c.radios.truncate(1), None);
        let radio = |token: Value| json!({ "gateway": "Site 1", "radios": [{ "radio": 1, "token": token }] });
        for (status, answer, reason) in [
            (404, json!({}), "too old"),
            (429, json!({}), "15 minutes"),
            (200, json!("hello"), "not a RADLINK voice server"),
            (200, json!({ "gateway": "Site 1" }), "not a RADLINK voice server"),
            (200, radio(json!(null)), "not a RADLINK voice server"),
            (200, json!({ "gateway": "Site 1", "radios": [] }), "not a RADLINK voice server"),
        ] {
            let url = answers(status, answer.clone()).await;
            let (code, why) = enter(&app, &url, "ABCD2345").await;
            assert!(code == 409 && why.contains(reason), "{answer}: {code} {why}");
        }
        assert!(!d.0.join("voice.json").exists());

        // The name goes into the audit log and onto the dashboard.
        let mut long = radio(json!("t"));
        long["gateway"] = json!(format!("a\nb{}", "x".repeat(9_000)));
        let url = answers(200, long).await;
        assert_eq!(enter(&app, &url, "ABCD2345").await.0, 200);
        let name = status(&app).await["voice"]["gateway"].as_str().unwrap().to_string();
        assert!(name.starts_with("abx") && name.len() == 40, "{name}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_file_is_shown_and_replaced_by_joining_again() {
        let s = Server::start("damaged", "http://127.0.0.1:9").await;
        let d = tmp("voice-damaged");
        std::fs::write(d.0.join("voice.json"), "{\"server\":").unwrap();
        let app = unjoined(&d, |_| {}, None);
        let v = status(&app).await;
        assert!(v["voice"]["problem"].as_str().is_some_and(|p| p.contains("join again")), "{v}");
        let code = s.site("Site 1", &s.group("Ops").await).await;
        assert_eq!(enter(&app, &s.url, &code).await.0, 200);
        assert!(status(&app).await["voice"]["problem"].is_null());
        online(&s, &["Site 1 Radio VHF", "Site 1 Radio UHF"]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_radio_that_came_later_is_shown_until_the_gateway_joins_again() {
        let s = Server::start("later", "http://127.0.0.1:9").await;
        let d = tmp("voice-later");
        let group = s.group("Ops").await;
        let first = unjoined(&d, |c| c.radios.truncate(1), None);
        assert_eq!(enter(&first, &s.url, &s.site("Site 1", &group).await).await.0, 200);
        let app = unjoined(&d, |_| {}, None);
        until(&app, 5, |v| v["group"] == "Ops").await;
        let v = status(&app).await["radios"][1]["voice"].clone();
        assert_eq!(v["state"], "not joined");
        assert!(v["problem"].as_str().unwrap().contains("Site 1"), "{v}");
        drop(first);
        assert_eq!(enter(&app, &s.url, &s.site("Site 1", &group).await).await.0, 200);
        online(&s, &["Site 1 Radio VHF", "Site 1 Radio UHF"]).await;
    }

    #[tokio::test]
    async fn the_dashboard_cannot_join_if_the_file_names_a_server_or_no_sound_is_captured() {
        let d = tmp("voice-cannot");
        let named = |c: &mut GatewayConfig| {
            let server = Some("https://v.example.org".into());
            c.voice = Some(VoiceConfig { server, allowed_server: None, radios: vec![VoiceRadio::new(1)] });
        };
        let app = unjoined(&d, named, None);
        assert!(app.voice.contains_key(&1) && !app.voice.contains_key(&2), "as before");
        let (status_code, why) = enter(&app, "https://other.example.org", "ABCD2345").await;
        assert!(status_code == 409 && why.contains("gateway.toml"), "{why}");
        assert_eq!(leave(&app).await, 409);
        assert_eq!(status(&app).await["voice"]["from_file"], true);

        let app = unjoined(&d, |c| c.audio.capture = false, None);
        let (status_code, why) = enter(&app, "https://other.example.org", "ABCD2345").await;
        assert!(status_code == 409 && why.contains("--setup-audio"), "{why}");
        assert!(status(&app).await["voice"]["problem"].as_str().unwrap().contains("--setup-audio"));
        assert!(app.voice.is_empty() && !d.0.join("voice.json").exists());
    }

    /// Otherwise a stolen token for the dashboard could let strangers use the transmitter.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_allowed_server_can_be_joined() {
        let good = Server::start("allowed", "http://127.0.0.1:9").await;
        let strange = Server::start("strange", "http://127.0.0.1:9").await;
        let d = tmp("voice-allowed");
        let first = unjoined(&d, |c| c.radios.truncate(1), None);
        let group = strange.group("Ops").await;
        assert_eq!(enter(&first, &strange.url, &strange.site("Site 1", &group).await).await.0, 200);
        online(&strange, &["Site 1 Radio VHF"]).await;

        // Since then the owner has allowed only the other one, and started the gateway again.
        let only = |c: &mut GatewayConfig| {
            c.radios.truncate(1);
            let allowed_server = Some(format!("{}/", good.url));
            c.voice = Some(VoiceConfig { server: None, allowed_server, radios: vec![VoiceRadio::new(1)] });
        };
        let app = unjoined(&d, only, None);
        let v = status(&app).await;
        assert!(v["voice"]["server"].is_null() && v["radios"][0]["voice"].is_null(), "{v}");
        assert!(v["voice"]["problem"].as_str().is_some_and(|p| p.contains(&strange.url)), "{v}");
        assert_eq!(v["voice"]["allowed"], good.url);
        let code = strange.site("Site 1", &group).await;
        let (status_code, why) = enter(&app, &strange.url, &code).await;
        assert!(status_code == 409 && why.contains("gateway.toml"), "{why}");
        let code = good.site("Site 1", &good.group("Ops").await).await;
        assert_eq!(enter(&app, &good.url, &code).await, (200, String::new()));
        online(&good, &["Site 1 Radio VHF"]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn leaving_ends_a_transmission_for_the_group_at_once() {
        let Some(livekit) = livekit() else { return };
        let s = Server::start("leave", &livekit).await;
        let d = tmp("voice-leave");
        let line = Timed::default();
        let transmits_group = |c: &mut GatewayConfig| {
            c.radios.truncate(1);
            c.radios[0].ptt = serial();
            let radios = vec![VoiceRadio { transmit: true, ..VoiceRadio::new(1) }];
            c.voice = Some(VoiceConfig { server: None, allowed_server: Some(s.url.clone()), radios });
        };
        let app = unjoined(&d, transmits_group, Some(line.clone()));
        let core = app.core.clone();
        tokio::spawn(async move {
            loop {
                lock(&core).tick(Instant::now());
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
        let group = s.group("Ops").await;
        assert_eq!(enter(&app, &s.url, &s.site("Site 1", &group).await).await.0, 200);
        until(&app, 10, |v| v["state"] == "connected").await;
        let mut phone = Phone::join(&s, "Post 3", &group).await;
        sim_rx_real(&app, &mut phone).await;

        let card = Card::on(&app);
        tokio::time::sleep(Duration::from_millis(100)).await;
        phone.speak(Duration::from_millis(600)).await;
        assert!(transmits(&app));
        let t = Instant::now();
        assert_eq!(leave(&app).await, 200);
        while transmits(&app) {
            assert!(t.elapsed() < Duration::from_millis(500), "the radio still transmits");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        phone.go_on(Duration::from_millis(400)).await;
        assert_eq!(line.all().len(), 1, "and it does not start again");
        let end = line.all()[0].1 + Duration::from_millis(60);
        assert!(lock(&card.loud).iter().all(|t| *t < end), "the sound ends with the PTT");
    }

    /// The group hears a radio that has joined through the dashboard. The mode is not SIMULATION, so
    /// this goes past `/api/sim/rx`.
    async fn sim_rx_real(app: &AppState, phone: &mut Phone) {
        app.voice[&1].simulate(true);
        phone.told(holder(Some("Site 1 Radio VHF"))).await;
        app.voice[&1].simulate(false);
        phone.told(holder(None)).await;
    }
}
