//! LiveKit's signalling, and the task that keeps a room alive.

use std::collections::HashMap;
use std::sync::Once;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use livekit_protocol::signal_request::Message as Ask;
use livekit_protocol::signal_response::Message as Told;
use livekit_protocol::{
    AddTrackRequest, AudioTrackFeature, DisconnectReason, LeaveRequest, MuteTrackRequest, ParticipantInfo, Ping,
    SessionDescription, SignalRequest, SignalResponse, SignalTarget, TrackSource, TrackType,
};
use prost::Message as _;
use str0m::change::SdpPendingOffer;
use str0m::media::{MediaData, Mid};
use str0m::{Event as Rtc, IceConnectionState};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::peer::{Packet, Peer, Res};
use crate::sdp::{self, Track};
use crate::{FRAME, RATE};

/// Time until everything stands.
const JOIN: Duration = Duration::from_secs(15);
const PING: Duration = Duration::from_secs(5);
/// The server answers every ping.
const SILENT: Duration = Duration::from_secs(15);
/// Longest gap that is concealed; also the longest packet Opus knows.
const CONCEAL: u64 = 120 * RATE as u64 / 1000;
/// The real time may be ahead of the sound by so much, in samples: 200 ms.
const PAUSE: u64 = RATE as u64 / 5;
/// The connection for the own sound, and the one for the others.
const UP: usize = 0;
const DOWN: usize = 1;
const TRACK: &str = "radio";

#[derive(Debug)]
pub enum Event {
    /// The own sound can pass (or, without `speak`, sound can arrive).
    Ready,
    /// Decoded sound of a participant. Lost packets are concealed.
    Voice { device: String, pcm: Vec<i16> },
    /// Always the last event.
    Ended(String),
}

/// Dropping it leaves the room.
pub struct Room {
    open: watch::Sender<bool>,
    pcm: mpsc::Sender<Vec<i16>>,
}

impl Room {
    /// Joins in the background. Needs a Tokio runtime. With `speak`, a track is published, muted.
    pub fn join(url: &str, token: &str, speak: bool) -> (Self, mpsc::Receiver<Event>) {
        let (open, on) = watch::channel(false);
        // One second: a sound card can deliver a lot at once.
        let (pcm, sound) = mpsc::channel(50);
        let (events, out) = mpsc::channel(256);
        let (url, token) = (url.to_string(), token.to_string());
        tokio::spawn(async move {
            let why = match run(&url, &token, speak, on, sound, &events).await {
                Ok(()) => "left".to_string(),
                Err(e) => e,
            };
            let _ = events.send(Event::Ended(why)).await;
        });
        (Self { open, pcm }, out)
    }

    /// Unmutes or mutes the own track, once the room is ready. From `speak(false)` on, nothing more is sent.
    pub fn speak(&self, on: bool) {
        self.open.send_if_modified(|v| std::mem::replace(v, on) != on);
    }

    /// 20 ms of sound. Never waits: it is dropped while muted, or if the connection is too slow.
    pub fn send(&self, pcm: Vec<i16>) {
        debug_assert_eq!(pcm.len(), FRAME);
        if *self.open.borrow() {
            let _ = self.pcm.try_send(pcm);
        }
    }
}

pub type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Opens a WebSocket (`ws://` or `wss://`). The error is the status of the answer, if there is one,
/// and a text for people.
pub async fn connect(url: &str, token: &str) -> Result<Socket, (Option<u16>, String)> {
    static TLS: Once = Once::new();
    TLS.call_once(|| {
        // Fails if the program has already chosen one, which is as good.
        #[allow(deprecated)] // the same library as in the gateway
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let bad = |e: String| (None, e);
    let mut request = url.into_client_request().map_err(|e| bad(e.to_string()))?;
    let access = format!("Bearer {token}").parse().map_err(|_| bad("the token is not valid text".into()))?;
    request.headers_mut().insert("Authorization", access);
    match tokio::time::timeout(JOIN, tokio_tungstenite::connect_async(request)).await {
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(WsError::Http(r))) => {
            let code = r.status().as_u16();
            Err((Some(code), format!("the connection was refused ({code})")))
        }
        Ok(Err(e)) => Err(bad(format!("the connection failed: {e}"))),
        Err(_) => Err(bad("the server does not answer".into())),
    }
}

struct Signal(Socket);

impl Signal {
    async fn connect(url: &str, token: &str) -> Res<Self> {
        let base = url.trim_end_matches('/').replacen("http", "ws", 1);
        let url = format!("{base}/rtc?auto_subscribe=1&protocol=15&sdk=rust&version={}", env!("CARGO_PKG_VERSION"));
        connect(&url, token).await.map(Self).map_err(|(_, e)| format!("voice: {e}"))
    }

    async fn ask(&mut self, m: Ask) -> Res<()> {
        let bytes = SignalRequest { message: Some(m) }.encode_to_vec();
        match tokio::time::timeout(PING, self.0.send(Message::Binary(bytes.into()))).await {
            Ok(Ok(())) => Ok(()),
            _ => Err("the voice connection is broken".into()),
        }
    }

    /// `None` for messages without a meaning here. Can be interrupted.
    async fn next(&mut self) -> Res<Option<Told>> {
        match self.0.next().await {
            Some(Ok(Message::Binary(b))) => {
                Ok(SignalResponse::decode(&b[..]).map_err(|e| format!("not a LiveKit server: {e}"))?.message)
            }
            Some(Ok(Message::Close(_))) | None => Err("the server closed the voice connection".into()),
            Some(Ok(_)) => Ok(None),
            Some(Err(e)) => Err(format!("the voice connection failed: {e}")),
        }
    }
}

/// Decodes one track of somebody else.
struct Voice {
    decoder: opus::Decoder,
    /// Time stamp that follows without a gap.
    next: Option<u64>,
}

impl Voice {
    fn new() -> Res<Self> {
        Ok(Self { decoder: opus::Decoder::new(RATE, opus::Channels::Mono).map_err(|e| e.to_string())?, next: None })
    }

    fn decode(&mut self, d: &MediaData) -> Vec<i16> {
        let time = d.time.rebase(str0m::media::Frequency::FORTY_EIGHT_KHZ).numer();
        let mut out = vec![];
        let mut add = |decoder: &mut opus::Decoder, data: &[u8], size: u64| {
            let mut pcm = vec![0; size as usize];
            // A damaged packet is a gap.
            let n = decoder.decode(data, &mut pcm, false).unwrap_or(0);
            out.extend_from_slice(&pcm[..n]);
            n as u64
        };
        let gap = self.next.map_or(0, |n| time.saturating_sub(n));
        // Opus conceals in steps of 2.5 ms.
        if gap > 0 && gap <= CONCEAL && gap.is_multiple_of(120) {
            add(&mut self.decoder, &[], gap);
        }
        let n = add(&mut self.decoder, &d.data, CONCEAL);
        self.next = Some(time + n);
        out
    }
}

/// Time stamps for the own sound, in samples.
#[derive(Default)]
struct Clock(Option<u64>);

impl Clock {
    /// Packets follow each other without a gap, even if several come at once. Only after a pause
    /// the real time counts, so that it stays a pause for the listeners.
    fn next(&mut self, now: u64) -> u64 {
        let follows = self.0.map_or(now, |t| t + FRAME as u64);
        let t = if now > follows + PAUSE { now } else { follows };
        self.0 = Some(t);
        t
    }
}

struct Joined {
    signal: Signal,
    peers: [Peer; 2],
    speak: bool,
    offer: Option<SdpPendingOffer>,
    mid: Option<Mid>,
    /// Name of the own track at the server.
    track: Option<String>,
    stands: [bool; 2],
    ready: bool,
    /// Participant of LiveKit to device.
    names: HashMap<String, String>,
    /// By media section.
    tracks: HashMap<String, Track>,
    /// The last source of each media section, also of those without a track now.
    sources: HashMap<String, String>,
    voices: HashMap<Mid, Voice>,
}

impl Joined {
    fn know(&mut self, all: Vec<ParticipantInfo>) {
        self.names.extend(all.into_iter().map(|p| (p.sid, p.identity)));
    }

    /// The server uses the media section of somebody who left for the next one. str0m would go on
    /// with the sequence numbers of the old source and drop everything from the new one if its
    /// numbers happen to be lower, so such a section has to start from the beginning.
    fn renew(&mut self) {
        for (section, track) in &self.tracks {
            let Some(source) = &track.source else { continue };
            let before = self.sources.insert(section.clone(), source.clone());
            if before.is_some_and(|b| b != *source) {
                let mid = Mid::from(section.as_str());
                self.peers[DOWN].forget(mid);
                self.voices.remove(&mid);
            }
        }
    }

    async fn told(&mut self, m: Told) -> Res<()> {
        match m {
            Told::Join(j) => {
                self.know(j.other_participants);
                if self.speak {
                    let track = AddTrackRequest {
                        cid: TRACK.into(),
                        name: TRACK.into(),
                        r#type: TrackType::Audio as i32,
                        source: TrackSource::Microphone as i32,
                        muted: true,
                        audio_features: vec![AudioTrackFeature::TfNoDtx as i32],
                        disable_red: true,
                        ..Default::default()
                    };
                    self.signal.ask(Ask::AddTrack(track)).await?;
                    let (offer, pending, mid) = self.peers[UP].offer(TRACK).await?;
                    (self.offer, self.mid) = (Some(pending), Some(mid));
                    self.signal.ask(Ask::Offer(described("offer", offer, 1))).await?;
                }
            }
            Told::Answer(a) => {
                if let Some(pending) = self.offer.take() {
                    self.peers[UP].answered(pending, &a.sdp).await?;
                }
            }
            Told::Offer(o) => {
                self.tracks = sdp::tracks(&o.sdp);
                self.renew();
                let answer = self.peers[DOWN].answer(&o.sdp).await?;
                self.signal.ask(Ask::Answer(described("answer", answer, o.id))).await?;
            }
            Told::Trickle(t) => {
                let init: serde_json::Value = serde_json::from_str(&t.candidate_init).unwrap_or_default();
                if let Some(c) = init["candidate"].as_str().filter(|c| !c.is_empty()) {
                    let peer = if t.target == SignalTarget::Publisher as i32 { UP } else { DOWN };
                    self.peers[peer].candidate(c.to_string()).await?;
                }
            }
            Told::Update(u) => self.know(u.participants),
            Told::TrackPublished(t) => self.track = t.track.map(|t| t.sid),
            Told::Leave(l) => {
                let why = DisconnectReason::try_from(l.reason).map_or("unknown", |r| r.as_str_name());
                return Err(format!("the server ended the voice connection ({why})"));
            }
            _ => {}
        }
        Ok(())
    }

    /// Passes on what happened in the connections.
    fn happened(&mut self, events: &mpsc::Sender<Event>) -> Res<()> {
        for index in [UP, DOWN] {
            for e in std::mem::take(&mut self.peers[index].events) {
                match e {
                    Rtc::Connected => self.stands[index] = true,
                    Rtc::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        return Err("the way to the voice server is broken".into());
                    }
                    Rtc::MediaData(d) => self.voice(d, events)?,
                    _ => {}
                }
            }
        }
        if !self.ready && self.stands[DOWN] && (!self.speak || (self.stands[UP] && self.track.is_some())) {
            self.ready = true;
            events.try_send(Event::Ready).map_err(|_| "nobody listens")?;
        }
        Ok(())
    }

    fn voice(&mut self, d: MediaData, events: &mpsc::Sender<Event>) -> Res<()> {
        let device = self.tracks.get(&d.mid.to_string()).and_then(|t| self.names.get(&t.owner));
        let Some(device) = device.cloned() else { return Ok(()) };
        let voice = match self.voices.entry(d.mid) {
            std::collections::hash_map::Entry::Occupied(v) => v.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(Voice::new()?),
        };
        let pcm = voice.decode(&d);
        // A listener that is too slow misses sound instead of getting it later and later.
        let _ = events.try_send(Event::Voice { device, pcm });
        Ok(())
    }

    async fn mute(&mut self, muted: bool) -> Res<()> {
        let Some(sid) = self.track.clone() else { return Ok(()) };
        self.signal.ask(Ask::Mute(MuteTrackRequest { sid, muted })).await
    }
}

fn described(kind: &str, sdp: String, id: u32) -> SessionDescription {
    SessionDescription { r#type: kind.into(), sdp, id, ..Default::default() }
}

async fn run(
    url: &str,
    token: &str,
    speak: bool,
    mut open: watch::Receiver<bool>,
    mut sound: mpsc::Receiver<Vec<i16>>,
    events: &mpsc::Sender<Event>,
) -> Res<()> {
    let start = Instant::now();
    let too_long = "the voice server cannot be reached; are its voice ports open?";
    let signal = tokio::select! {
        r = Signal::connect(url, token) => r?,
        _ = closed(&mut open) => return Ok(()),
    };
    let mut encoder =
        opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).map_err(|e| e.to_string())?;
    encoder.set_bitrate(opus::Bitrate::Bits(24_000)).map_err(|e| e.to_string())?;
    let (packets, mut arrived) = mpsc::channel::<Packet>(256);
    let mut j = Joined {
        signal,
        peers: [Peer::new(UP, packets.clone()), Peer::new(DOWN, packets)],
        speak,
        offer: None,
        mid: None,
        track: None,
        stands: [false; 2],
        ready: false,
        names: HashMap::new(),
        tracks: HashMap::new(),
        sources: HashMap::new(),
        voices: HashMap::new(),
    };
    let mut clock = Clock::default();
    let mut ping = tokio::time::interval(PING);
    let mut heard = Instant::now();
    loop {
        let due = j.peers[UP].due.min(j.peers[DOWN].due);
        tokio::select! {
            m = j.signal.next() => {
                heard = Instant::now();
                if let Some(m) = m? {
                    j.told(m).await?;
                }
            }
            Some(p) = arrived.recv() => {
                let peer = p.peer;
                j.peers[peer].received(p).await?;
            }
            _ = tokio::time::sleep_until(due.into()) => {
                let now = Instant::now();
                for p in &mut j.peers {
                    p.on_time(now).await?;
                }
            }
            changed = open.changed() => {
                if changed.is_err() {
                    let _ = j.signal.ask(Ask::Leave(LeaveRequest::default())).await;
                    return Ok(());
                }
                let on = *open.borrow_and_update();
                j.mute(!on).await?;
            }
            Some(pcm) = sound.recv() => {
                // Also what was still waiting when the track was muted.
                let on = *open.borrow();
                if let Some(mid) = j.mid.filter(|_| on) {
                    let opus = encoder.encode_vec(&pcm, 1_200).map_err(|e| e.to_string())?;
                    let time = clock.next(start.elapsed().as_millis() as u64 * u64::from(RATE) / 1000);
                    j.peers[UP].write(mid, time, opus).await?;
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() > SILENT {
                    return Err("the voice server is silent".into());
                }
                j.signal.ask(Ask::PingReq(Ping::default())).await?;
            }
        }
        j.happened(events)?;
        if !j.ready && start.elapsed() > JOIN {
            return Err(too_long.into());
        }
    }
}

/// Completes when the [`Room`] was dropped.
async fn closed(open: &mut watch::Receiver<bool>) {
    while open.changed().await.is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_that_come_together_get_times_one_after_the_other() {
        let ms = |t: u64| t * u64::from(RATE) / 1000;
        let mut c = Clock::default();
        // Blocks of 100 ms, five packets each, that come a little late or early.
        for (block, late) in [0, 30, 0, 90, 10].into_iter().enumerate() {
            for n in 0..5 {
                assert_eq!(c.next(ms(1_000 + block as u64 * 100 + late)), ms(1_000 + (block as u64 * 5 + n) * 20));
            }
        }
        assert_eq!(c.next(ms(3_000)), ms(3_000), "after a pause");
        assert_eq!(c.next(ms(3_020)), ms(3_020));
    }
}
