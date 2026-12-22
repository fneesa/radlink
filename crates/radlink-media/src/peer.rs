//! One WebRTC connection: str0m, which does no I/O itself, together with its sockets.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

pub type Res<T> = Result<T, String>;

pub struct Packet {
    /// Which connection it is for.
    pub peer: usize,
    from: SocketAddr,
    to: SocketAddr,
    data: Vec<u8>,
}

pub struct Peer {
    index: usize,
    rtc: Rtc,
    /// One for each own address that leads to the server.
    sockets: HashMap<IpAddr, Arc<UdpSocket>>,
    /// Ended when the connection is dropped.
    readers: JoinSet<()>,
    packets: mpsc::Sender<Packet>,
    /// When str0m wants to be called again.
    pub due: Instant,
    /// Addresses of the server can be used only after its description.
    described: bool,
    waiting: Vec<String>,
    /// What happened, for the caller to take.
    pub events: Vec<Event>,
}

impl Peer {
    pub fn new(index: usize, packets: mpsc::Sender<Packet>) -> Self {
        let rtc = Rtc::builder()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_opus(true, false)
            // Speech that comes late is worth less than a short gap.
            .set_reordering_timeout_audio(Some(Duration::from_millis(60)))
            .build(Instant::now());
        Self {
            index,
            rtc,
            sockets: HashMap::new(),
            readers: JoinSet::new(),
            packets,
            due: Instant::now(),
            described: false,
            waiting: vec![],
            events: vec![],
        }
    }

    /// Has to follow every change of `rtc`.
    async fn drain(&mut self) -> Res<()> {
        loop {
            match self.rtc.poll_output().map_err(|e| e.to_string())? {
                Output::Timeout(t) => {
                    self.due = t;
                    return Ok(());
                }
                // A lost packet is normal, and a dead connection is noticed by str0m.
                Output::Transmit(t) => {
                    if let Some(s) = self.sockets.get(&t.source.ip()) {
                        let _ = s.send_to(&t.contents, t.destination).await;
                    }
                }
                Output::Event(e) => self.events.push(e),
            }
        }
    }

    /// Offers one track of sound to the server.
    pub async fn offer(&mut self, name: &str) -> Res<(String, SdpPendingOffer, Mid)> {
        let mut change = self.rtc.sdp_api();
        let track = Some(name.to_string());
        let mid = change.add_media(MediaKind::Audio, Direction::SendOnly, track.clone(), track, None);
        let (offer, pending) = change.apply().ok_or("nothing to offer")?;
        self.drain().await?;
        Ok((offer.to_sdp_string(), pending, mid))
    }

    pub async fn answered(&mut self, pending: SdpPendingOffer, answer: &str) -> Res<()> {
        let answer = SdpAnswer::from_sdp_string(answer).map_err(|e| e.to_string())?;
        self.rtc.sdp_api().accept_answer(pending, answer).map_err(|e| e.to_string())?;
        self.described().await
    }

    pub async fn answer(&mut self, offer: &str) -> Res<String> {
        let offer = SdpOffer::from_sdp_string(offer).map_err(|e| e.to_string())?;
        let answer = self.rtc.sdp_api().accept_offer(offer).map_err(|e| e.to_string())?;
        self.described().await?;
        Ok(answer.to_sdp_string())
    }

    /// The next offer defines this media section as a new one.
    pub fn forget(&mut self, mid: Mid) {
        self.rtc.direct_api().remove_media(mid);
    }

    async fn described(&mut self) -> Res<()> {
        self.drain().await?;
        self.described = true;
        for c in std::mem::take(&mut self.waiting) {
            self.candidate(c).await?;
        }
        Ok(())
    }

    /// An address where the server may be reached.
    pub async fn candidate(&mut self, line: String) -> Res<()> {
        if !self.described {
            self.waiting.push(line);
            return Ok(());
        }
        let Ok(there) = Candidate::from_sdp_string(&line) else { return Ok(()) };
        if there.proto() != Protocol::Udp {
            return Ok(());
        }
        let Some(ip) = way_to(there.addr()) else { return Ok(()) };
        if !self.sockets.contains_key(&ip) && !self.open(ip).await? {
            return Ok(());
        }
        self.rtc.add_remote_candidate(there);
        self.drain().await?;
        // str0m tries an address only when it is told the time, and does not ask for that here.
        self.due = Instant::now();
        Ok(())
    }

    async fn open(&mut self, ip: IpAddr) -> Res<bool> {
        let Ok(socket) = UdpSocket::bind((ip, 0)).await else { return Ok(false) };
        let here = socket.local_addr().map_err(|e| e.to_string())?;
        let socket = Arc::new(socket);
        self.sockets.insert(ip, socket.clone());
        let (index, packets) = (self.index, self.packets.clone());
        self.readers.spawn(async move {
            let mut buffer = [0; 2_000];
            loop {
                match socket.recv_from(&mut buffer).await {
                    Ok((n, from)) => {
                        let p = Packet { peer: index, from, to: here, data: buffer[..n].to_vec() };
                        if packets.send(p).await.is_err() {
                            return;
                        }
                    }
                    // Windows reports here that an earlier packet did not arrive.
                    Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        });
        self.rtc.add_local_candidate(Candidate::host(here, "udp").map_err(|e| e.to_string())?);
        self.drain().await?;
        Ok(true)
    }

    pub async fn received(&mut self, p: Packet) -> Res<()> {
        // Anybody can send something here; what str0m does not know is dropped.
        let Ok(contents) = p.data.as_slice().try_into() else { return Ok(()) };
        let r = Receive { proto: Protocol::Udp, source: p.from, destination: p.to, contents };
        let input = Input::Receive(Instant::now(), r);
        if !self.rtc.accepts(&input) {
            return Ok(());
        }
        self.rtc.handle_input(input).map_err(|e| e.to_string())?;
        self.drain().await
    }

    pub async fn on_time(&mut self, now: Instant) -> Res<()> {
        if self.due > now {
            return Ok(());
        }
        self.rtc.handle_input(Input::Timeout(now)).map_err(|e| e.to_string())?;
        self.drain().await
    }

    /// Sends one packet of Opus. `time` counts samples.
    pub async fn write(&mut self, mid: Mid, time: u64, opus: Vec<u8>) -> Res<()> {
        let Some(w) = self.rtc.writer(mid) else { return Ok(()) };
        let Some(pt) = w.payload_params().next().map(|p| p.pt()) else { return Ok(()) };
        let time = MediaTime::new(time, Frequency::FORTY_EIGHT_KHZ);
        w.write(pt, Instant::now(), time, opus).map_err(|e| e.to_string())?;
        self.drain().await
    }
}

/// The own address from which the system would send to `there`. Sends nothing.
fn way_to(there: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = if there.is_ipv4() { ([0; 4], 0).into() } else { ([0; 16], 0).into() };
    let probe = std::net::UdpSocket::bind(any).ok()?;
    probe.connect(there).ok()?;
    probe.local_addr().ok().map(|a| a.ip())
}
