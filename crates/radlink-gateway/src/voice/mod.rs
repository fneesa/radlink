//! Radios as members of voice groups, together with phones and PoC radios.
//!
//! One task per radio connects to the voice server and to the group's LiveKit room. What the radio
//! receives goes to the group. What the group says keys the radio, if the configuration allows it;
//! as everywhere in the gateway, that is a simulation until there is a physical PTT adapter, and
//! nothing is played back. [`member`] decides, this file carries out.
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
use radlink_audio::stream::ListenFn;
use radlink_config::{VoiceConfig, VoiceRadio};
use radlink_media::{Event, Message, Room, Socket, FRAME, RATE};
use radlink_ptt::RadioId;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};

use crate::{lock, Core};
use member::{FromServer, In, Member, Out};
use sound::{Frames, Gate};

const TICK: Duration = Duration::from_millis(20);
/// The server sends a ping every 5 seconds.
const SILENT: Duration = Duration::from_secs(15);
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(15);
/// How often to look for a new token.
const LOOK: Duration = Duration::from_secs(2);
/// A token that the server does not know is tried again, in case the server was wrong.
const REFUSED: Duration = Duration::from_secs(60);

type Block = (Vec<f32>, u32);

/// What the rest of the gateway sees of a radio in a voice group.
pub struct Line {
    transmit: bool,
    sound: mpsc::Sender<Block>,
    simulated: watch::Sender<bool>,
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

    /// Pretends that the radio receives a tone.
    pub fn simulate(&self, receiving: bool) {
        self.simulated.send_replace(receiving);
    }
}

/// Starts one task per radio. Needs a Tokio runtime.
pub fn start(voice: &VoiceConfig, config: &Path, core: &Arc<Mutex<Core>>) -> HashMap<u8, Line> {
    let mut lines = HashMap::new();
    for radio in &voice.radios {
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
            problem: None,
            view: view.clone(),
        };
        tokio::spawn(link.run(voice.server.clone(), token_file(config, radio.radio)));
        lines.insert(radio.radio, Line { transmit: radio.transmit, sound, simulated, view });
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
            Event::Voice { device, .. } => In::Voice(device),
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
                out = self.member.handle(In::Unkeyed, now);
            }
            core.fleet.is_tx(RadioId(id))
        };
        // While somebody at the dashboard transmits, the receiver hears only that. The own
        // transmissions are known to the member.
        let receiving = self.gate.is_open(now) && (!transmits || self.keyed.is_some());
        if receiving != self.receiving {
            self.receiving = receiving;
            out.extend(self.member.handle(In::Radio(receiving), now));
        }
        out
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
                        let result = lock(&self.core).voice_key(id, &speaker.name, now);
                        match result {
                            Ok(()) => (self.keyed, self.problem) = (Some(now), None),
                            Err(why) => {
                                self.problem = Some(format!("{} was not transmitted; {why}", speaker.name));
                                todo.extend(self.member.handle(In::KeyRefused, now));
                            }
                        }
                    }
                    Out::Unkey => {
                        if let Some(since) = self.keyed.take() {
                            lock(&self.core).voice_unkey(id, since, now);
                        }
                    }
                }
            }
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

/// Proves to the voice server who the radio is. Beside the configuration, for the owner only.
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
    use radlink_service::auth::hash_token;
    use radlink_service::testing::{tmp, write_file, TempDir};
    use radlink_voice::{config as server_config, server};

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
        let config = s.config();
        let group = s.admin("POST", "/api/groups", json!({ "name": "Ops" })).await["id"].as_str().unwrap().to_string();
        let code = s.code(&s.device("Radio VHF", &[&group]).await).await;
        join_as(&config, "1", &code).await.unwrap();
        let mut app = app_with(|_| {});
        let mut voice = radlink_config::parse(&std::fs::read_to_string(&config).unwrap()).unwrap().voice.unwrap();
        voice.radios[0].transmit = transmit;
        app.voice = Arc::new(start(&voice, &config, &app.core));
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
        let voice = radlink_config::parse(&std::fs::read_to_string(&config).unwrap()).unwrap().voice.unwrap();
        let mut app = app_with(|_| {});
        let file = token_file(&config, 1);
        std::fs::create_dir(&file).unwrap();
        app.voice = Arc::new(start(&voice, &config, &app.core));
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
