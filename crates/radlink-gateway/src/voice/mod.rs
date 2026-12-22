//! Radios as members of voice groups, together with phones and PoC radios.
//!
//! One task per radio connects to the voice server and to the group's LiveKit room. What the radio
//! receives goes to the group. What the group says keys the radio, if the configuration allows it,
//! and is played to a radio with a physical PTT. [`member`] decides, this file carries out.
//!
//! Trouble here never makes the gateway "not ready": the radios work without the voice server.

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
use member::{FromServer, In, Member, Out};
use sound::{Frames, Gate, Outlet};

const TICK: Duration = Duration::from_millis(20);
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
    pub fn json(&self) -> Value {
        let v = lock(&self.view);
        json!({ "state": v.state, "group": v.group, "speaker": v.speaker, "problem": v.problem, "transmit": self.transmit })
    }

    /// For the capture stream of the radio.
    pub fn listener(&self) -> ListenFn {
        let to = self.sound.clone();
        // Dropped if the task cannot keep up: late speech is worse than a gap.
        Box::new(move |samples, rate| {
            let _ = to.try_send((samples.to_vec(), rate));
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

/// Starts one task per radio in `[voice]`. `file` is the configuration file. Needs a Tokio runtime.
pub fn start(cfg: &GatewayConfig, file: &Path, core: &Arc<Mutex<Core>>) -> HashMap<u8, Line> {
    let mut lines = HashMap::new();
    let Some(voice) = &cfg.voice else { return lines };
    for radio in &voice.radios {
        let outlet = match cfg.radios.iter().find(|r| r.id == radio.radio).map(|r| &r.ptt) {
            Some(PttMethod::Serial { lead_ms, .. }) if radio.transmit => Some(Outlet::new(*lead_ms)),
            _ => None,
        };
        let (sound, blocks) = mpsc::channel(64);
        let (simulated, sim) = watch::channel(false);
        let view = Arc::new(Mutex::new(View { state: "offline", ..View::default() }));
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
        tokio::spawn(link.run(voice.server.clone(), token_file(file, radio.radio)));
        lines.insert(radio.radio, Line { transmit: radio.transmit, sound, simulated, outlet, view });
    }
    lines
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

    async fn run(mut self, server: String, file: PathBuf) {
        let url = format!("{}/v1/connect?v=1", server.trim_end_matches('/').replacen("http", "ws", 1));
        let mut wait = RETRY_MIN;
        let mut refused: Option<(String, Instant)> = None;
        loop {
            // Read again each time: joining needs no restart of the gateway.
            let token = match std::fs::read_to_string(&file) {
                Ok(t) => t.trim().to_string(),
                Err(e) => {
                    self.problem = Some(match e.kind() {
                        ErrorKind::NotFound => {
                            format!("not joined yet; run radlink-gateway --join-voice {} <code>", self.radio.radio)
                        }
                        _ => format!("cannot read {}: {e}", file.display()),
                    });
                    self.show(Some("not joined"));
                    tokio::time::sleep(LOOK).await;
                    continue;
                }
            };
            if refused.as_ref().is_some_and(|(t, at)| *t == token && at.elapsed() < REFUSED) {
                tokio::time::sleep(LOOK).await;
                continue;
            }
            let start = Instant::now();
            let why = match radlink_media::connect(&url, &token).await {
                Ok(mut socket) => self.session(&mut socket).await,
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
            tokio::time::sleep(wait).await;
        }
    }

    /// From a new connection to its end. Returns why it ended.
    async fn session(&mut self, socket: &mut Socket) -> String {
        // From before; nobody wants to hear that now.
        while self.blocks.try_recv().is_ok() {}
        self.problem = None;
        let mut heard = Instant::now();
        let mut tick = tokio::time::interval(TICK);
        let mut out = self.member.handle(In::Connected, heard);
        let why = loop {
            if let Err(e) = self.perform(out, Some(&mut *socket)).await {
                break e;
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
                        Some(Ok(Message::Close(_))) | None => break "the voice server ended the connection".into(),
                        Some(Ok(_)) => vec![],
                        Some(Err(e)) => break format!("the connection to the voice server broke: {e}"),
                    }
                }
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
                        break "the voice server is silent".into();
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
    use super::*;
    use crate::tests::{app_with, call, OPER};
    use crate::AppState;
    use radlink_config::SerialLine;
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
        app.voice = Arc::new(start(&cfg, &config, &app.core));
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
            start(&c, &d.0.join("gateway.toml"), &core)[&1].player().is_some()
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
        app.voice = Arc::new(start(&cfg, &config, &app.core));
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
}
