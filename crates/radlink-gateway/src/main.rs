//! RADLINK gateway server (Axum + Tokio).
//!
//! IMPORTANT: a radio transmits only if its PTT is configured as a physical one. Every other radio is
//! simulated and labelled as such. Everything that keys a radio goes through [`Core::tx_refusal`],
//! the interlock of [`Fleet`] and the audit log.
//!
//! Run: RADLINK_ADMIN_TOKEN=... RADLINK_OPERATOR_TOKEN=... \
//!   cargo run -p radlink-gateway -- --config configs/gateway.toml [--addr 127.0.0.1:8100]
//! `--data-dir <dir>` keeps configuration, tokens and audit log together; `--init` creates them.
//! Windows: `--install-service [--start]` and `--uninstall-service`, both as administrator.
//! `--central` runs the overview of several gateways instead (see [`central`]).
//! `--list-serial` and `--test-ptt <radio>` are for connecting a PTT (see [`ptt`]).
//! `--join-voice <radio> <code>` makes a radio a member of a voice group (see [`voice`]).
//! Tools: `--verify-audit <file>` checks an audit log, `--hash-token` hashes a token from stdin.

use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use radlink_audio::devices::{Direction, Resolution};
use radlink_audio::monitor::{AudioEvent, SelectionTracker, SlotState};
use radlink_audio::shared::Hub;
use radlink_audio::stream::{CpalBackend, RecentAudio, StreamMetrics, StreamSession, StreamState};
use radlink_bridge::{Bridge, BridgeEvent, Mode, Rule};
use radlink_config::{
    BridgeMode, CompatStatus, GatewayConfig, InterlockConfig, PttMethod, RadioConfig, RemoteAccess, SerialLine,
};
use radlink_ptt::serial::{Pin, SerialPtt};
use radlink_ptt::{
    mock::MockPtt, AuditEvent, Authorization, Backend, DenyReason, Fleet, InterlockPolicy, PttController, PttLine,
    PttState, RadioId, ReleaseReason,
};
use radlink_tone::autotone::{RadioToneSupport, SyncError, ToneStatus, ToneSync};
use radlink_tone::detect::{detect, DetectConfidence, DetectError};
use serde::Deserialize;
use serde_json::{json, Value};

mod alert;
mod archive;
mod central;
mod proposal;
mod ptt;
#[cfg(windows)]
mod service;
mod setup;
mod sound;
mod voice;
use radlink_service::audit_sink::{self, AuditRecord, AuditSink, JsonlFileSink, Rotation, SinkMeta, ThreadedSink};
use radlink_service::auth::{self, Action, Auth, Identity, Role};
use radlink_service::http::{boot_id, check_bind, guard_response, stop_signal};
use radlink_service::VERSION;
use setup::DataDir;

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const MIN_TOKEN_LEN: usize = 16;
const MAX_BODY: usize = 128 * 1024;
const MAX_NAME: usize = 64;
const AUDIO_STABLE: Duration = Duration::from_secs(2);
/// Without a device scan for this long, the audio devices count as lost.
const SCAN_STALE: Duration = Duration::from_secs(10);
/// Without a report from the capture thread for this long, no stream counts as active.
const STREAM_STALE: Duration = Duration::from_secs(3);
/// Without a watchdog tick for this long, TX is refused.
const WATCHDOG_STALE: Duration = Duration::from_secs(3);
/// How long the audit storage may take before it counts as failed.
const AUDIT_TIMEOUT: Duration = Duration::from_millis(500);
/// How often the PTT lines are looked at while nothing changes.
const LINE_CHECK: Duration = Duration::from_secs(1);
const AUTH_REPORT_EVERY: Duration = Duration::from_secs(10);
/// Open connections get this long to finish; PTT is already released before.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Audio kept per radio for tone detection; the detectors use at most this much.
const TONE_WINDOW: Duration = Duration::from_secs(2);
/// Events kept in memory for the API.
const HISTORY_MAX: usize = 1000;
/// Events kept for storage while the audit log cannot be written.
const UNSAVED_MAX: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tx,
    Release,
    Denied,
    Interlock,
    Watchdog,
    Emergency,
    Fault,
    Recovered,
    Audio,
    Stream,
    Auth,
    Config,
    Tone,
    System,
}

/// Normal operation. As text, because the central overview reads kinds from the database.
const NO_INCIDENT: &[&str] = &["tx", "release", "denied", "auth", "config", "tone"];

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tx => "tx",
            Self::Release => "release",
            Self::Denied => "denied",
            Self::Interlock => "interlock",
            Self::Watchdog => "watchdog",
            Self::Emergency => "emergency",
            Self::Fault => "fault",
            Self::Recovered => "recovered",
            Self::Audio => "audio",
            Self::Stream => "stream",
            Self::Auth => "auth",
            Self::Config => "config",
            Self::Tone => "tone",
            Self::System => "system",
        }
    }

    fn is_incident(self) -> bool {
        !NO_INCIDENT.contains(&self.as_str())
    }

    fn of(e: &AuditEvent) -> Self {
        match e {
            AuditEvent::Asserted { .. } => Self::Tx,
            AuditEvent::Released(r) => match r {
                ReleaseReason::Requested | ReleaseReason::Shutdown => Self::Release,
                ReleaseReason::Timeout => Self::Watchdog,
                ReleaseReason::Emergency => Self::Emergency,
                ReleaseReason::Disconnected => Self::Audio,
                ReleaseReason::Fault => Self::Fault,
            },
            AuditEvent::Denied(DenyReason::Interlock(_)) => Self::Interlock,
            AuditEvent::Denied(_) => Self::Denied,
            AuditEvent::Fault(_) => Self::Fault,
            AuditEvent::Recovered => Self::Recovered,
        }
    }
}

struct Entry {
    at: Instant,
    kind: Kind,
    /// Event text without the operator's name, for redacted exports.
    text: String,
    record: AuditRecord,
}

/// Result of a subsystem check.
struct Check {
    ok: bool,
    detail: String,
}

struct Core {
    fleet: Fleet<Box<dyn PttLine>>,
    bridge: Bridge,
    tracker: SelectionTracker,
    /// When true, TX is refused unless the radio's audio is ready.
    require_audio: bool,
    /// Capture streams are configured, so a radio is only ready while its stream is active.
    capture: bool,
    streams: HashMap<u8, StreamMetrics>,
    streams_at: Option<Instant>,
    /// Last stream state written to the audit, to log changes only.
    stream_logged: HashMap<(u8, &'static str), StreamState>,
    /// Streams to the radios that transmit a voice group.
    playing: HashMap<u8, StreamState>,
    tones: HashMap<u8, ToneSync>,
    last_scan: Option<Instant>,
    last_tick: Instant,
    last_line_check: Option<Instant>,
    shutting_down: bool,
    /// Newest last, bounded by `HISTORY_MAX`.
    history: VecDeque<Entry>,
    next_id: u64,
    sink: Option<Box<dyn AuditSink>>,
    /// Not yet stored, oldest first, bounded by `UNSAVED_MAX`.
    unsaved: VecDeque<AuditRecord>,
    lost: usize,
    /// False after a failed write; new TX is refused until a flush succeeds.
    audit_ok: bool,
    auth_failures: usize,
    auth_reported: Option<Instant>,
    /// Wall-clock UTC seconds at `started`, to timestamp monotonic events.
    start_wall_secs: u64,
    started: Instant,
}

fn event_text(e: &AuditEvent) -> String {
    match e {
        AuditEvent::Asserted { .. } => "TX".into(),
        AuditEvent::Released(r) => format!("released ({r:?})"),
        AuditEvent::Denied(d) => format!("denied ({d:?})"),
        AuditEvent::Fault(m) => format!("fault: {m}"),
        AuditEvent::Recovered => "recovered".into(),
    }
}

/// Chooses the PTT backend for a radio. A physical method never falls back to the mock: without its
/// adapter the radio is `Disconnected`.
fn ptt_line(r: &RadioConfig) -> Result<Box<dyn PttLine>, String> {
    match &r.ptt {
        PttMethod::Unverified => Ok(Box::new(MockPtt::default())),
        PttMethod::Serial { port, line, .. } => {
            let pin = match line {
                SerialLine::Rts => Pin::Rts,
                SerialLine::Dtr => Pin::Dtr,
            };
            Ok(Box::new(SerialPtt::new(port, pin)))
        }
        PttMethod::Gpio { .. } => Err(NO_GPIO.into()),
    }
}

const NO_GPIO: &str = "a PTT of the kind gpio is not supported yet, only serial";
const NO_BRIDGE: &str = "controlled_bridge refused: the gateway does not pass sound from radio to radio yet";

impl Core {
    fn from_config(cfg: &GatewayConfig) -> Result<Self, String> {
        Self::with_lines(cfg, ptt_line)
    }

    fn with_lines(
        cfg: &GatewayConfig,
        mut line: impl FnMut(&RadioConfig) -> Result<Box<dyn PttLine>, String>,
    ) -> Result<Self, String> {
        if cfg.bridge_mode == BridgeMode::ControlledBridge {
            return Err(NO_BRIDGE.into());
        }
        let mut radios = Vec::new();
        for r in &cfg.radios {
            radios.push(PttController::new(RadioId(r.id), line(r)?, Duration::from_secs(r.max_tx_secs as u64)));
        }
        let mut fleet = Fleet::new(radios);
        if let InterlockConfig::Simultaneous { rf_evidence } = &cfg.interlock {
            let policy = InterlockPolicy::simultaneous(rf_evidence).ok_or("RF evidence is empty")?;
            fleet.set_policy(policy);
        }
        let mode = match cfg.bridge_mode {
            BridgeMode::MonitorOnly => Mode::MonitorOnly,
            BridgeMode::SimulatedBridge => Mode::SimulatedBridge,
            BridgeMode::ControlledBridge => unreachable!("refused above"),
        };
        let rules =
            cfg.bridges.iter().map(|b| Rule { from: RadioId(b.from), to: RadioId(b.to), enabled: b.enabled }).collect();
        let mut selectors = Vec::new();
        for r in &cfg.radios {
            selectors.push((r.id, Direction::Input, r.audio_in.clone()));
            selectors.push((r.id, Direction::Output, r.audio_out.clone()));
        }
        let now = Instant::now();
        Ok(Self {
            fleet,
            bridge: Bridge::new(mode, rules),
            tracker: SelectionTracker::new(AUDIO_STABLE, selectors),
            require_audio: false,
            capture: cfg.audio.capture,
            streams: HashMap::new(),
            streams_at: None,
            stream_logged: HashMap::new(),
            playing: HashMap::new(),
            tones: cfg.radios.iter().map(|r| (r.id, ToneSync::new(DetectConfidence::Medium))).collect(),
            last_scan: None,
            last_tick: now,
            last_line_check: None,
            shutting_down: false,
            history: VecDeque::new(),
            next_id: 1,
            sink: None,
            unsaved: VecDeque::new(),
            lost: 0,
            audit_ok: true,
            auth_failures: 0,
            auth_reported: None,
            start_wall_secs: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            started: now,
        })
    }

    fn devices_present(&self, radio: u8) -> bool {
        [Direction::Input, Direction::Output]
            .iter()
            .all(|d| matches!(self.tracker.state(radio, *d), Some(SlotState::Present { .. })))
    }

    /// Both devices are present and, if capture is configured, samples are really arriving.
    fn audio_ready(&self, radio: u8, now: Instant) -> bool {
        let fresh = self.streams_at.is_some_and(|t| now.saturating_duration_since(t) < STREAM_STALE);
        let streaming = fresh && self.streams.get(&radio).is_some_and(|m| m.state == StreamState::Active);
        self.devices_present(radio) && (!self.capture || streaming)
    }

    /// Applies a device snapshot. Losing or ambiguating a radio's audio releases its PTT at once;
    /// regaining it only returns the radio to Idle (it never asserts PTT or clears a fault).
    fn observe_audio(&mut self, now: Instant, devices: &[radlink_audio::devices::DeviceInfo]) {
        self.last_scan = Some(now);
        for ev in self.tracker.observe(now, devices) {
            let (radio, text) = match &ev {
                AudioEvent::Lost { radio, direction } => (*radio, format!("radio {radio}: audio {direction:?} lost")),
                AudioEvent::Ambiguous { radio, direction, count } => {
                    (*radio, format!("radio {radio}: audio {direction:?} ambiguous ({count} matches)"))
                }
                AudioEvent::Connected { radio, direction, name } => {
                    (*radio, format!("radio {radio}: audio {direction:?} connected ({name})"))
                }
            };
            match ev {
                AudioEvent::Lost { .. } | AudioEvent::Ambiguous { .. } => self.fleet.on_disconnect(RadioId(radio), now),
                AudioEvent::Connected { .. } => {
                    if self.devices_present(radio) {
                        self.fleet.reconnect(RadioId(radio), now);
                    }
                }
            }
            self.note(now, Kind::Audio, Some(radio), None, text);
        }
        self.bridge.sync(&self.fleet);
    }

    /// Device wanted per radio, for the audio thread.
    fn targets(&self, cfg: &GatewayConfig, direction: Direction) -> Vec<(u8, Option<String>)> {
        cfg.radios
            .iter()
            .map(|r| match self.tracker.state(r.id, direction) {
                Some(SlotState::Present { id, .. }) => (r.id, Some(id.clone())),
                _ => (r.id, None),
            })
            .collect()
    }

    /// Stores the newest stream measurements. PTT reacts to them in [`Core::tick`].
    fn update_streams(&mut self, now: Instant, all: Vec<(u8, StreamMetrics)>) {
        self.streams_at = Some(now);
        for (radio, m) in all {
            self.log_stream(now, radio, "capture", &m.state);
            self.streams.insert(radio, m);
        }
    }

    fn update_playback(&mut self, now: Instant, radio: u8, state: &StreamState) {
        self.log_stream(now, radio, "playback", state);
        self.playing.insert(radio, state.clone());
    }

    fn log_stream(&mut self, now: Instant, radio: u8, what: &'static str, state: &StreamState) {
        let text = match state {
            StreamState::Active => format!("radio {radio}: {what} active"),
            StreamState::Failed(e) => format!("radio {radio}: {what} failed: {e}"),
            StreamState::Starting | StreamState::Stopped => return,
        };
        if self.stream_logged.get(&(radio, what)) != Some(state) {
            self.stream_logged.insert((radio, what), state.clone());
            self.note(now, Kind::Stream, Some(radio), None, text);
        }
    }

    /// PTT watchdog. Everything here must stay quick: it runs several times per second.
    fn tick(&mut self, now: Instant) {
        self.last_tick = now;
        self.fleet.tick(now);
        if self.last_line_check.is_none_or(|t| now.saturating_duration_since(t) >= LINE_CHECK) {
            self.last_line_check = Some(now);
            self.fleet.check(now);
            for radio in self.tracker.radios() {
                if self.devices_present(radio) {
                    self.fleet.reconnect(RadioId(radio), now);
                }
            }
        }
        if self.require_audio {
            if self.last_scan.is_some_and(|t| now.saturating_duration_since(t) >= SCAN_STALE) {
                self.observe_audio(now, &[]);
            }
            for radio in self.tracker.radios() {
                if self.fleet.is_tx(RadioId(radio)) && !self.audio_ready(radio, now) {
                    self.fleet.release(RadioId(radio), now, ReleaseReason::Fault);
                }
            }
        }
        if self.auth_failures > 0
            && self.auth_reported.is_none_or(|t| now.saturating_duration_since(t) >= AUTH_REPORT_EVERY)
        {
            let n = std::mem::take(&mut self.auth_failures);
            self.auth_reported = Some(now);
            self.note(now, Kind::Auth, None, None, format!("{n} rejected login attempts"));
        }
        self.bridge.sync(&self.fleet);
        self.flush_audit(None);
    }

    fn begin_shutdown(&mut self, now: Instant) {
        if !self.shutting_down {
            self.shutting_down = true;
            self.fleet.shutdown(now);
        }
        self.flush_audit(None);
    }

    /// Why a radio may not transmit right now, besides the rules in `Fleet`.
    fn tx_refusal(&mut self, radio: u8, now: Instant) -> Option<ApiError> {
        self.flush_audit(None);
        let (code, why) = if self.shutting_down {
            (StatusCode::SERVICE_UNAVAILABLE, "the gateway is shutting down")
        } else if !self.watchdog_check(now).ok {
            (StatusCode::SERVICE_UNAVAILABLE, "the PTT watchdog is not running")
        } else if !self.audit_ok {
            (StatusCode::SERVICE_UNAVAILABLE, "audit log cannot be written")
        } else if self.require_audio && !self.audio_ready(radio, now) {
            (StatusCode::CONFLICT, "audio for this radio is not ready")
        } else {
            return None;
        };
        Some(ApiError(code, format!("denied: {why}")))
    }

    /// Somebody in the voice group speaks. The same rules as for a person at the dashboard.
    fn voice_key(&mut self, radio: u8, speaker: &str, now: Instant) -> Result<(), String> {
        self.key(radio, &format!("voice: {speaker}"), now)
    }

    fn key(&mut self, radio: u8, operator: &str, now: Instant) -> Result<(), String> {
        if let Some(ApiError(_, why)) = self.tx_refusal(radio, now) {
            return Err(why);
        }
        let auth = Authorization::new(operator).ok_or("denied: no operator name")?;
        let result = self.fleet.request_tx(RadioId(radio), now, &auth);
        self.flush_audit(None);
        if result.is_ok() && !self.audit_ok {
            self.fleet.release(RadioId(radio), now, ReleaseReason::Fault);
            self.collect(None);
            return Err("denied: audit log cannot be written".into());
        }
        result.map_err(|d| match d {
            DenyReason::Interlock(other) => format!("denied: radio {} is transmitting", other.0),
            _ => match self.fleet.problem(RadioId(radio)) {
                Some(why) => format!("denied: {why}"),
                None => "denied: the radio is transmitting already or not usable".into(),
            },
        })
    }

    /// The transmission that began at `since` is still going on.
    fn voice_keyed(&self, radio: u8, since: Instant) -> bool {
        self.fleet.state(RadioId(radio)) == Some(&PttState::Tx { since })
    }

    /// Ends only the transmission that began at `since`, not one of somebody else.
    fn voice_unkey(&mut self, radio: u8, since: Instant, now: Instant) {
        if self.voice_keyed(radio, since) {
            self.fleet.release(RadioId(radio), now, ReleaseReason::Requested);
            self.flush_audit(None);
        }
    }

    fn ts(&self, at: Instant) -> String {
        let secs = self.start_wall_secs + at.saturating_duration_since(self.started).as_secs();
        radlink_diag::format_utc(secs)
    }

    fn push(
        &mut self,
        at: Instant,
        kind: Kind,
        radio: Option<u8>,
        operator: Option<String>,
        corr: Option<&str>,
        text: String,
    ) {
        let event = match &operator {
            Some(o) => format!("{text} by {o}"),
            None => text.clone(),
        };
        let record = AuditRecord {
            id: self.next_id,
            ts: self.ts(at),
            radio,
            kind: kind.as_str(),
            operator,
            correlation: corr.map(str::to_string),
            event,
        };
        self.next_id += 1;
        if self.sink.is_some() {
            self.unsaved.push_back(record.clone());
            if self.unsaved.len() > UNSAVED_MAX {
                self.unsaved.pop_front();
                self.lost += 1;
            }
        }
        self.history.push_back(Entry { at, kind, text, record });
        if self.history.len() > HISTORY_MAX {
            self.history.pop_front();
        }
    }

    /// Records a gateway event. PTT events are recorded by `Fleet`.
    fn note(&mut self, at: Instant, kind: Kind, radio: Option<u8>, by: Option<(&str, &str)>, text: String) {
        // Keep the order: PTT events that already happened come first.
        self.collect(None);
        let (operator, corr) = by.unzip();
        self.push(at, kind, radio, operator.map(str::to_string), corr, text);
    }

    /// Moves new PTT events from the fleet into the history and the storage queue.
    fn collect(&mut self, corr: Option<&str>) {
        let new = self.fleet.audit().to_vec();
        self.fleet.trim_audit(0);
        for e in new {
            let operator = match &e.event {
                AuditEvent::Asserted { operator } => Some(operator.clone()),
                _ => None,
            };
            self.push(e.at, Kind::of(&e.event), Some(e.radio.0), operator, corr, event_text(&e.event));
        }
    }

    /// Stores new events; `corr` is the request that caused them. On failure nothing is dropped
    /// and TX is refused until a later flush succeeds.
    fn flush_audit(&mut self, corr: Option<&str>) {
        self.collect(corr);
        if self.sink.is_none() || (self.unsaved.is_empty() && self.audit_ok) {
            return;
        }
        let result = self.sink.as_mut().expect("checked").write(self.unsaved.make_contiguous());
        match result {
            Ok(()) => {
                self.unsaved.clear();
                self.audit_ok = true;
                let lost = std::mem::take(&mut self.lost);
                if lost > 0 {
                    let text = format!("{lost} audit records were lost while the log could not be written");
                    self.note(Instant::now(), Kind::System, None, None, text);
                    self.flush_audit(None);
                }
            }
            Err(e) => {
                if self.audit_ok {
                    eprintln!("audit write failed: {e}; refusing new TX until it recovers");
                }
                self.audit_ok = false;
            }
        }
    }

    fn mode(&self, cfg: &GatewayConfig) -> &'static str {
        let hw = cfg.radios.iter().filter(|r| self.fleet.backend(RadioId(r.id)) == Some(Backend::Hardware)).count();
        match hw {
            0 => "SIMULATION",
            n if n == cfg.radios.len() => "HARDWARE",
            _ => "MIXED",
        }
    }

    fn watchdog_check(&self, now: Instant) -> Check {
        let ok = now.saturating_duration_since(self.last_tick) < WATCHDOG_STALE;
        Check { ok, detail: if ok { "running" } else { "stalled" }.into() }
    }

    /// Each subsystem on its own, so a healthy PTT cannot hide an audio failure.
    fn checks(&self, cfg: &GatewayConfig, now: Instant) -> Vec<(&'static str, Check)> {
        let count = |f: &dyn Fn(u8) -> bool| cfg.radios.iter().filter(|r| f(r.id)).count();
        let n = cfg.radios.len();
        let ptt = count(&|id| matches!(self.fleet.state(RadioId(id)), Some(PttState::Idle | PttState::Tx { .. })));
        let audio = count(&|id| self.audio_ready(id, now));
        let what = if self.capture { "capturing" } else { "with devices present (capture is off)" };
        let unclear = |id| {
            [Direction::Input, Direction::Output]
                .iter()
                .any(|d| matches!(self.tracker.state(id, *d), Some(SlotState::Ambiguous { .. })))
        };
        let hint = if count(&unclear) > 0 {
            "; it is not clear which sound card belongs to which radio, run radlink-gateway --setup-audio"
        } else {
            ""
        };
        let lines: String =
            cfg.radios.iter().filter_map(|r| self.fleet.problem(RadioId(r.id))).map(|p| format!("; {p}")).collect();
        let audit = match (&self.sink, self.audit_ok) {
            (None, _) => "not stored",
            (_, true) => "stored",
            (_, false) => "cannot be written",
        };
        vec![
            ("ptt", Check { ok: ptt == n, detail: format!("{ptt} of {n} radios usable{lines}") }),
            (
                "audio",
                Check { ok: !self.require_audio || audio == n, detail: format!("{audio} of {n} radios {what}{hint}") },
            ),
            ("audit", Check { ok: self.audit_ok, detail: audit.into() }),
            ("watchdog", self.watchdog_check(now)),
        ]
    }

    fn health(&self, cfg: &GatewayConfig, now: Instant) -> (bool, Value) {
        let checks = self.checks(cfg, now);
        let ready = !self.shutting_down && checks.iter().all(|(_, c)| c.ok);
        let hardware_ready = ready
            && cfg.radios.iter().all(|r| {
                self.fleet.backend(RadioId(r.id)) == Some(Backend::Hardware)
                    && r.compat_status >= CompatStatus::Partial
                    && self.capture
                    && self.audio_ready(r.id, now)
            });
        let subsystems: serde_json::Map<String, Value> =
            checks.into_iter().map(|(k, c)| (k.into(), json!({ "ok": c.ok, "detail": c.detail }))).collect();
        let mode = self.mode(cfg);
        let backend = if mode == "SIMULATION" { "simulated" } else { "hardware" };
        // The updater waits for this.
        let transmitting =
            cfg.radios.iter().any(|r| matches!(self.fleet.state(RadioId(r.id)), Some(PttState::Tx { .. })));
        let body = json!({ "ready": ready, "transmitting": transmitting, "mode": mode, "backend": backend, "hardware_ready": hardware_ready,
            "shutting_down": self.shutting_down, "subsystems": subsystems });
        (ready, body)
    }
}

#[derive(Clone)]
struct AppState {
    core: Arc<Mutex<Core>>,
    auth: Arc<Auth>,
    config: Arc<GatewayConfig>,
    /// Newest received audio per radio and when it was taken. Its own lock, so that copying audio
    /// never delays PTT.
    heard: Arc<Mutex<HashMap<u8, (Instant, RecentAudio)>>>,
    archive: archive::Shared,
    /// The radios that are members of a voice group.
    voice: Arc<HashMap<u8, voice::Line>>,
    /// The voice server that was joined on the dashboard.
    joined: Arc<voice::Store>,
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Set by [`guard_response`], never by the client.
fn request_id(headers: &HeaderMap) -> &str {
    headers.get("x-request-id").and_then(|v| v.to_str().ok()).unwrap_or("")
}

fn authorize(app: &AppState, headers: &HeaderMap, action: Action) -> Result<Identity, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let Some(who) = app.auth.identify(token) else {
        // No token at all is a dashboard waiting for its login, not an attempt.
        if !token.is_empty() {
            lock(&app.core).auth_failures += 1;
        }
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid token".into()));
    };
    if app.auth.first_use(&who) {
        let name = person(&who, headers).unwrap_or_else(|| "unnamed".into());
        let by = Some((name.as_str(), request_id(headers)));
        let role = if who.role == Role::Admin { "admin" } else { "operator" };
        lock(&app.core).note(Instant::now(), Kind::Auth, None, by, format!("first login as {role}"));
    }
    if who.role < action.min_role() {
        return Err(ApiError(StatusCode::FORBIDDEN, "insufficient role".into()));
    }
    Ok(who)
}

fn limit(app: &AppState, who: &Identity) -> Result<(), ApiError> {
    if app.auth.allow(&who.label(), Instant::now()) {
        Ok(())
    } else {
        Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many requests".into()))
    }
}

/// The person behind a request: the credential's own name, or what a shared token claims in X-Operator.
fn person(who: &Identity, headers: &HeaderMap) -> Option<String> {
    who.name.clone().or_else(|| {
        let v = headers.get("x-operator")?.to_str().ok()?.trim();
        (!v.is_empty() && v.len() <= MAX_NAME).then(|| v.to_string())
    })
}

/// Commands that may start a transmission: rate limited, and the operator must be known.
fn tx_auth(app: &AppState, headers: &HeaderMap, action: Action) -> Result<Authorization, ApiError> {
    let who = authorize(app, headers, action)?;
    limit(app, &who)?;
    person(&who, headers).and_then(|n| Authorization::new(&n)).ok_or_else(|| {
        ApiError(StatusCode::BAD_REQUEST, format!("the X-Operator header (1 to {MAX_NAME} characters) is required"))
    })
}

fn admin_check(app: &AppState, headers: &HeaderMap) -> Result<Identity, ApiError> {
    let who = authorize(app, headers, Action::CheckConfig)?;
    limit(app, &who)?;
    Ok(who)
}

/// Audits an administrative action.
fn note(app: &AppState, headers: &HeaderMap, who: &Identity, text: &str) {
    let name = person(who, headers).unwrap_or_else(|| "unnamed".into());
    lock(&app.core).note(Instant::now(), Kind::Config, None, Some((&name, request_id(headers))), text.into());
}

fn state_text(s: &PttState) -> String {
    match s {
        PttState::Idle => "idle".into(),
        PttState::Tx { .. } => "tx".into(),
        PttState::Fault(m) => format!("fault: {m}"),
        PttState::Disconnected => "disconnected".into(),
    }
}

/// Liveness only: the process answers. Use `/readyz` to know whether it can work.
async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(app): State<AppState>) -> impl IntoResponse {
    let (ready, body) = lock(&app.core).health(&app.config, Instant::now());
    (if ready { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE }, Json(body))
}

fn slot_text(s: Option<&SlotState>) -> &'static str {
    match s {
        Some(SlotState::Present { .. }) => "present",
        Some(SlotState::Ambiguous { .. }) => "ambiguous",
        Some(SlotState::Missing) | None => "missing",
    }
}

fn stream_text(s: &StreamState) -> &'static str {
    match s {
        StreamState::Stopped => "stopped",
        StreamState::Starting => "starting",
        StreamState::Active => "active",
        StreamState::Failed(_) => "failed",
    }
}

fn stream_json(m: &StreamMetrics) -> Value {
    json!({
        "state": stream_text(&m.state), "peak_dbfs": m.level.map(|l| l.peak_dbfs), "rms_dbfs": m.level.map(|l| l.rms_dbfs),
        "silent": m.silent, "clipped_blocks": m.clipped_blocks, "frames": m.frames, "overruns": m.overruns,
        "latency_ms": m.latency_ms, "reconnects": m.reconnects, "last_error": m.last_error,
    })
}

async fn status(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Action::View)?;
    Ok(Json(status_json(&app, Instant::now())))
}

fn status_json(app: &AppState, now: Instant) -> Value {
    let core = lock(&app.core);
    let radios: Vec<Value> = app
        .config
        .radios
        .iter()
        .map(|r| {
            let st = core.fleet.state(RadioId(r.id)).map(state_text).unwrap_or_else(|| "unknown".into());
            json!({
                "id": r.id, "name": r.name, "band": r.band, "model": r.model,
                "compat_status": r.compat_status, "ptt": st,
                "ptt_physical": core.fleet.backend(RadioId(r.id)) == Some(Backend::Hardware),
                "ptt_problem": core.fleet.problem(RadioId(r.id)),
                "audio": {
                    "ready": core.audio_ready(r.id, now),
                    "input": slot_text(core.tracker.state(r.id, Direction::Input)),
                    "output": slot_text(core.tracker.state(r.id, Direction::Output)),
                    "capture": if core.capture { core.streams.get(&r.id).map(stream_json) } else { None },
                    "playback": core.playing.get(&r.id).map(stream_text),
                },
                "voice": app.voice.get(&r.id).map(voice::Line::json),
            })
        })
        .collect();
    let (_, health) = core.health(&app.config, now);
    let audio_events: Vec<&str> =
        core.history.iter().rev().filter(|e| e.kind == Kind::Audio).take(20).map(|e| e.text.as_str()).collect();
    json!({
        "gateway_id": app.config.gateway_id,
        "version": VERSION,
        "uptime_secs": now.saturating_duration_since(core.started).as_secs(),
        "backend": health["backend"],
        "health": health,
        "antenna_mode": app.config.antenna_mode,
        "bridge_mode": app.config.bridge_mode,
        "interlock": app.config.interlock,
        "capture_enabled": core.capture,
        "archive": app.config.archive.as_ref().map(|_| lock(&app.archive).json(now)),
        "radios": radios,
        "voice": voice::status(&app.config, &app.joined),
        "audit_persisted": core.sink.is_some() && core.audit_ok,
        "audio_events": audio_events,
    })
}

fn history_json(core: &mut Core, keep: impl Fn(&Entry) -> bool) -> Json<Value> {
    core.collect(None);
    let started = core.started;
    let rows = core.history.iter().filter(|e| keep(e)).map(|e| {
        json!({
            "t_ms": e.at.saturating_duration_since(started).as_millis() as u64, "ts": e.record.ts,
            "radio": e.record.radio, "kind": e.record.kind, "operator": e.record.operator,
            "correlation_id": e.record.correlation, "event": e.record.event,
        })
    });
    Json(Value::Array(rows.collect()))
}

/// The newest events, oldest first. The complete log is the audit file.
async fn audit(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Action::View)?;
    Ok(history_json(&mut lock(&app.core), |_| true))
}

async fn incidents(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Action::View)?;
    Ok(history_json(&mut lock(&app.core), |e| e.kind.is_incident()))
}

/// The newest events for sharing outside: operator names become pseudonyms that are stable within
/// one run of the gateway only.
async fn audit_export(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    let who = authorize(&app, &headers, Action::ExportAudit)?;
    note(&app, &headers, &who, "audit exported");
    let core = lock(&app.core);
    let pseudonym = |name: &str| format!("op-{}", &auth::hash_token(&format!("{}{name}", boot_id()))[..8]);
    let records: Vec<Value> = core
        .history
        .iter()
        .map(|e| {
            json!({
                "ts": e.record.ts, "radio": e.record.radio, "kind": e.record.kind, "event": e.text,
                "operator": e.record.operator.as_deref().map(pseudonym), "correlation_id": e.record.correlation,
            })
        })
        .collect();
    Ok(Json(json!({ "gateway_id": app.config.gateway_id, "version": VERSION,
        "mode": core.mode(&app.config), "records": records })))
}

fn resolution_json(r: Resolution) -> Value {
    match r {
        Resolution::Found(d) => json!({ "status": "found", "device": d.name, "id": d.id }),
        Resolution::Ambiguous(v) => {
            json!({ "status": "ambiguous", "candidates": v.iter().map(|d| d.name.clone()).collect::<Vec<_>>() })
        }
        Resolution::NotFound => json!({ "status": "not_found" }),
    }
}

/// Audio devices visible to the system and the match result per radio. Does not open a stream.
async fn audio_devices(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    use radlink_audio::devices::{list_devices, resolve_all};
    authorize(&app, &headers, Action::View)?;
    let devs = list_devices().map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("{e:?}")))?;
    let slots: Vec<_> = app
        .config
        .radios
        .iter()
        .flat_map(|r| [(Direction::Input, &r.audio_in), (Direction::Output, &r.audio_out)])
        .collect();
    let mut found = resolve_all(&devs, &slots).into_iter().map(resolution_json);
    let radios: Vec<Value> = app
        .config
        .radios
        .iter()
        .map(|r| json!({ "id": r.id, "name": r.name, "audio_in": found.next(), "audio_out": found.next() }))
        .collect();
    let list: Vec<Value> = devs
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "input": d.supports_input, "output": d.supports_output, "card": d.card(),
                          "bus": d.bus.name(), "path": d.path, "serial": d.serial, "digital": d.digital,
                          "sample_rate": d.default_sample_rate, "channels": d.default_channels }))
        .collect();
    Ok(Json(json!({ "devices": list, "radios": radios })))
}

async fn config_export(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Action::ReadConfig)?;
    Ok(Json(
        serde_json::to_value(&*app.config).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    ))
}

/// Things this build cannot run even though the config is valid.
fn gateway_refusals(cfg: &GatewayConfig) -> Vec<String> {
    let mut v = Vec::new();
    if cfg.bridge_mode == BridgeMode::ControlledBridge {
        v.push(NO_BRIDGE.to_string());
    }
    if cfg.radios.iter().any(|r| matches!(r.ptt, PttMethod::Gpio { .. })) {
        v.push(NO_GPIO.to_string());
    }
    v
}

#[derive(Deserialize)]
struct ValidateReq {
    toml: String,
}

/// Dry-run check of a candidate configuration. It NEVER applies anything: the running
/// configuration only changes by editing the file and restarting the gateway.
async fn config_validate(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<ValidateReq>) -> ApiResult {
    let who = admin_check(&app, &headers)?;
    note(&app, &headers, &who, "configuration checked");
    if req.toml.len() > 64 * 1024 {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "configuration is larger than 64 KiB".into()));
    }
    let body = match radlink_config::parse(&req.toml) {
        Ok(cfg) => {
            let refusals = gateway_refusals(&cfg);
            json!({ "valid": refusals.is_empty(), "issues": [], "gateway_refusals": refusals, "applied": false })
        }
        Err(radlink_config::ConfigError::Parse(m)) => {
            json!({ "valid": false, "issues": [{ "path": "", "message": m }], "gateway_refusals": [], "applied": false })
        }
        Err(radlink_config::ConfigError::Invalid(issues)) => {
            let list: Vec<Value> = issues.iter().map(|i| json!({ "path": i.path, "message": i.message })).collect();
            json!({ "valid": false, "issues": list, "gateway_refusals": [], "applied": false })
        }
    };
    Ok(Json(body))
}

#[derive(Deserialize)]
struct MergeProfileReq {
    profile: String,
    id: u8,
    /// Without them: the sound cards of the replaced radio, or `auto`.
    audio_in: Option<radlink_config::AudioSelector>,
    audio_out: Option<radlink_config::AudioSelector>,
    /// The profile takes the place of the radio with this ID, whose sound cards and limits stay.
    #[serde(default)]
    replace: bool,
}

/// Dry run: adds a radio profile to the running configuration and returns the candidate TOML.
/// Nothing is applied; the operator reviews the text, saves it as the config file and restarts.
async fn config_merge_profile(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MergeProfileReq>,
) -> ApiResult {
    let who = admin_check(&app, &headers)?;
    note(&app, &headers, &who, "radio profile merge checked");
    if req.profile.len() > 16 * 1024 {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "profile is larger than 16 KiB".into()));
    }
    let rejected = |issues: Vec<Value>| {
        Json(json!({ "valid": false, "issues": issues, "candidate_toml": null, "applied": false }))
    };
    let profile = match radlink_profile::parse(&req.profile) {
        Ok(p) => p,
        Err(radlink_profile::ProfileError::Parse(m)) => {
            return Ok(rejected(vec![json!({ "path": "profile", "message": m })]))
        }
        Err(radlink_profile::ProfileError::Invalid(v)) => {
            return Ok(rejected(
                v.into_iter()
                    .map(|i| json!({ "path": format!("profile.{}", i.field), "message": i.message }))
                    .collect(),
            ));
        }
    };
    let mut cfg = (*app.config).clone();
    let old = if req.replace { cfg.radios.iter().position(|r| r.id == req.id) } else { None };
    if req.replace && old.is_none() {
        return Ok(rejected(vec![json!({ "path": "id", "message": format!("there is no radio {}", req.id) })]));
    }
    let previous = old.map(|i| cfg.radios[i].clone());
    let auto = || radlink_config::AudioSelector { auto: true, ..Default::default() };
    let audio = |new: Option<radlink_config::AudioSelector>, kept: Option<&radlink_config::AudioSelector>| {
        new.or_else(|| kept.cloned()).unwrap_or_else(auto)
    };
    let mut radio = profile.to_radio_config(
        req.id,
        audio(req.audio_in, previous.as_ref().map(|r| &r.audio_in)),
        audio(req.audio_out, previous.as_ref().map(|r| &r.audio_out)),
    );
    if let Some(p) = &previous {
        radio.max_tx_secs = p.max_tx_secs;
        radio.ptt = p.ptt.clone();
    }
    match old {
        Some(i) => cfg.radios[i] = radio,
        None => cfg.radios.push(radio),
    }
    let issues = radlink_config::validate(&cfg);
    let mut list: Vec<Value> = issues.iter().map(|i| json!({ "path": i.path, "message": i.message })).collect();
    list.extend(gateway_refusals(&cfg).into_iter().map(|m| json!({ "path": "", "message": m })));
    if !list.is_empty() {
        return Ok(rejected(list));
    }
    let text = toml::to_string(&cfg).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "valid": true, "issues": [], "candidate_toml": text, "applied": false })))
}

#[derive(Deserialize)]
struct RadioReq {
    radio: u8,
}

async fn tx_request(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    let auth = tx_auth(&app, &headers, Action::Transmit)?;
    let now = Instant::now();
    let mut core = lock(&app.core);
    if let Some(refused) = core.tx_refusal(req.radio, now) {
        return Err(refused);
    }
    let result = core.fleet.request_tx(RadioId(req.radio), now, &auth);
    core.flush_audit(Some(request_id(&headers)));
    if result.is_ok() && !core.audit_ok {
        core.fleet.release(RadioId(req.radio), now, ReleaseReason::Fault);
        core.collect(Some(request_id(&headers)));
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "released again: audit log cannot be written".into()));
    }
    match result {
        Ok(()) => Ok(Json(json!({ "ok": true, "mode": core.mode(&app.config) }))),
        Err(d) => Err(ApiError(StatusCode::CONFLICT, format!("denied: {d:?}"))),
    }
}

/// Authentication for releasing PTT: any valid role, no rate limit, and a missing name is no obstacle.
fn release_auth(app: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    let who = authorize(app, headers, Action::Release)?;
    Ok(person(&who, headers).unwrap_or_else(|| "unnamed".into()))
}

async fn tx_release(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    let name = release_auth(&app, &headers)?;
    let (now, id) = (Instant::now(), request_id(&headers));
    let mut core = lock(&app.core);
    core.fleet.release(RadioId(req.radio), now, ReleaseReason::Requested);
    core.collect(Some(id));
    core.note(now, Kind::Release, Some(req.radio), Some((&name, id)), "release requested".into());
    core.flush_audit(None);
    Ok(Json(json!({ "ok": true })))
}

async fn tx_emergency(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    let name = release_auth(&app, &headers)?;
    let (now, id) = (Instant::now(), request_id(&headers));
    let mut core = lock(&app.core);
    core.fleet.emergency_release_all(now);
    core.collect(Some(id));
    core.note(now, Kind::Emergency, None, Some((&name, id)), "emergency release requested".into());
    core.flush_audit(None);
    let stuck: Vec<u8> = app
        .config
        .radios
        .iter()
        .map(|r| r.id)
        .filter(|r| matches!(core.fleet.state(RadioId(*r)), Some(PttState::Fault(_))))
        .collect();
    Ok(Json(json!({ "ok": stuck.is_empty(), "radios_in_fault": stuck })))
}

/// Clears a fault after someone checked the radio. Only works if the line confirms a release.
async fn tx_clear_fault(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    let auth = tx_auth(&app, &headers, Action::ClearFault)?;
    let (now, id) = (Instant::now(), request_id(&headers));
    let mut core = lock(&app.core);
    let ok = core.fleet.recover(RadioId(req.radio), now);
    core.collect(Some(id));
    core.note(
        now,
        Kind::System,
        Some(req.radio),
        Some((auth.operator(), id)),
        "clearing the fault was requested".into(),
    );
    core.flush_audit(None);
    if ok {
        Ok(Json(json!({ "ok": true })))
    } else {
        Err(ApiError(StatusCode::CONFLICT, "not cleared: the radio is transmitting or its PTT does not release".into()))
    }
}

#[derive(Deserialize)]
struct VoiceJoin {
    server: String,
    code: String,
}

/// Makes all radios members of the voice group that the code belongs to. It cannot make a radio
/// transmit for the group: only `gateway.toml` can.
async fn voice_join(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<VoiceJoin>) -> ApiResult {
    let who = authorize(&app, &headers, Action::ManageVoice)?;
    limit(&app, &who)?;
    let conflict = |m: String| ApiError(StatusCode::CONFLICT, m);
    if let Some(why) = voice::not_here(&app.config).or_else(|| voice::no_use(&app.config)) {
        return Err(conflict(why.into()));
    }
    let server: String = req.server.trim().chars().filter(|c| !c.is_control()).take(200).collect();
    let radios: Vec<(u8, String)> = app.config.radios.iter().map(|r| (r.id, r.name.clone())).collect();
    let (joined, address) = (app.joined.clone(), server.clone());
    let result = tokio::task::spawn_blocking(move || joined.join(&address, &req.code, &radios))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    match result {
        Ok(gateway) => {
            note(&app, &headers, &who, &format!("joined the voice server {server} as {gateway}"));
            Ok(Json(json!({ "gateway": gateway })))
        }
        Err(e) => {
            note(&app, &headers, &who, &format!("could not join the voice server {server}: {e}"));
            Err(conflict(e))
        }
    }
}

async fn voice_leave(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    let who = authorize(&app, &headers, Action::ManageVoice)?;
    limit(&app, &who)?;
    let conflict = |m: String| ApiError(StatusCode::CONFLICT, m);
    if let Some(why) = voice::not_here(&app.config) {
        return Err(conflict(why.into()));
    }
    let joined = app.joined.clone();
    let result = tokio::task::spawn_blocking(move || joined.leave()).await.unwrap_or_else(|e| Err(e.to_string()));
    result.map_err(conflict)?;
    note(&app, &headers, &who, "left the voice server");
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct SimRx {
    radio: u8,
    active: bool,
}

/// Injects a mock RX status to test the bridge. It exists only because the backend is simulated.
async fn sim_rx(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<SimRx>) -> ApiResult {
    tx_auth(&app, &headers, Action::Simulate)?;
    let now = Instant::now();
    let mut guard = lock(&app.core);
    let core = &mut *guard;
    if core.mode(&app.config) != "SIMULATION" {
        return Err(ApiError(StatusCode::CONFLICT, "only available in simulation".into()));
    }
    let targets: Vec<u8> =
        app.config.bridges.iter().filter(|b| b.enabled && b.from == req.radio).map(|b| b.to).collect();
    if req.active && app.config.bridge_mode != BridgeMode::MonitorOnly {
        for t in &targets {
            if let Some(refused) = core.tx_refusal(*t, now) {
                return Err(refused);
            }
        }
    }
    if let Some(line) = app.voice.get(&req.radio) {
        line.simulate(req.active);
    }
    let events = core.bridge.on_rx(&mut core.fleet, RadioId(req.radio), req.active, now);
    core.flush_audit(Some(request_id(&headers)));
    if !core.audit_ok && events.iter().any(|e| matches!(e, BridgeEvent::Forwarding { .. })) {
        for t in targets {
            core.fleet.release(RadioId(t), now, ReleaseReason::Fault);
        }
        core.bridge.sync(&core.fleet);
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "released again: audit log cannot be written".into()));
    }
    let text: Vec<String> = events.iter().map(|e| format!("{e:?}")).collect();
    Ok(Json(json!({ "events": text, "mode": "SIMULATION" })))
}

fn tone_status(s: ToneStatus) -> &'static str {
    match s {
        ToneStatus::Idle => "idle",
        ToneStatus::Detected => "detected",
        ToneStatus::Mapped => "mapped",
        ToneStatus::Applied => "applied",
        ToneStatus::Unsupported => "unsupported",
        ToneStatus::LowConfidence => "low_confidence",
        ToneStatus::Failed => "failed",
    }
}

fn tone_json(r: &RadioConfig, s: &ToneSync) -> Value {
    let text = |t: Option<radlink_tone::Tone>| t.map(|t| t.to_string());
    let history: Vec<Value> =
        s.history().iter().rev().take(20).map(|h| json!({ "status": tone_status(h.status), "note": h.note })).collect();
    json!({
        "radio": r.id, "name": r.name, "status": tone_status(s.status()), "detected": text(s.detected_tone()),
        "mapped": text(s.mapped_tone()), "applied": text(s.applied_tone()), "support": r.tones, "history": history,
    })
}

fn tone_radio(app: &AppState, id: u8) -> Result<(&RadioConfig, RadioToneSupport, bool), ApiError> {
    let r = app.config.radios.iter().find(|r| r.id == id);
    let r = r.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "unknown radio".into()))?;
    let support = RadioToneSupport { ctcss: r.tones.ctcss, dcs: r.tones.dcs };
    Ok((r, support, support.ctcss || support.dcs))
}

/// Audits the newest tone history entry and returns the radio's tone state.
fn tone_done(core: &mut Core, r: &RadioConfig, operator: &str, id: &str) -> Json<Value> {
    let sync = &core.tones[&r.id];
    let body = tone_json(r, sync);
    // A detection can add two entries (detected, then mapped); the status says how far it got.
    let text = format!(
        "tone {}: {}",
        tone_status(sync.status()),
        match (sync.status(), sync.detected_tone()) {
            (ToneStatus::Mapped, Some(t)) => format!("{t} detected or selected, not applied"),
            _ => sync.history().last().map(|h| h.note.clone()).unwrap_or_default(),
        }
    );
    core.note(Instant::now(), Kind::Tone, Some(r.id), Some((operator, id)), text);
    Json(body)
}

async fn tone_list(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Action::View)?;
    let core = lock(&app.core);
    Ok(Json(app.config.radios.iter().map(|r| tone_json(r, &core.tones[&r.id])).collect()))
}

/// Looks for CTCSS/DCS in the last seconds of received audio. It changes nothing on any radio.
async fn tone_detect(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    let auth = tx_auth(&app, &headers, Action::Tone)?;
    let (r, support, declared) = tone_radio(&app, req.radio)?;
    let conflict = |m: &str| ApiError(StatusCode::CONFLICT, m.into());
    if !app.config.audio.capture {
        return Err(conflict("live audio is off: set [audio] capture = true"));
    }
    if lock(&app.core).fleet.is_tx(RadioId(r.id)) {
        return Err(conflict("the radio is transmitting"));
    }
    let heard = lock(&app.heard).get(&r.id).filter(|(at, _)| at.elapsed() < STREAM_STALE).cloned();
    let (_, audio) = heard.ok_or_else(|| conflict("no live audio from this radio"))?;
    // Off the async threads: this is pure computation.
    let result = tokio::task::spawn_blocking(move || detect(&audio.samples, audio.sample_rate))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut core = lock(&app.core);
    let sync = core.tones.get_mut(&r.id).expect("one per radio");
    match result {
        Ok(reading) => sync.observe(&reading),
        Err(DetectError::InsufficientData { needed_ms, got_ms }) => {
            sync.observe_failure(&format!("only {got_ms} ms of audio so far, {needed_ms} ms are needed"))
        }
        Err(DetectError::InvalidSamples) => sync.observe_failure("the device delivers invalid samples"),
        Err(DetectError::InvalidSampleRate(hz)) => sync.observe_failure(&format!("cannot use a rate of {hz} Hz")),
    }
    if declared && sync.status() == ToneStatus::Detected {
        sync.map_to(support).expect("the status is Detected");
    }
    Ok(tone_done(&mut core, r, auth.operator(), request_id(&headers)))
}

#[derive(Deserialize)]
struct ToneReq {
    radio: u8,
    tone: String,
}

fn parse_tone(text: &str) -> Result<radlink_tone::Tone, ApiError> {
    radlink_tone::parse(text).map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))
}

/// The operator picks a tone by hand, for example to resolve an ambiguous DCS code.
async fn tone_select(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<ToneReq>) -> ApiResult {
    let auth = tx_auth(&app, &headers, Action::Tone)?;
    let (r, support, declared) = tone_radio(&app, req.radio)?;
    let tone = parse_tone(&req.tone)?;
    if !declared {
        let m = "this radio's tone support is not declared: set [radios.tones] in the configuration";
        return Err(ApiError(StatusCode::CONFLICT, m.into()));
    }
    let mut core = lock(&app.core);
    let sync = core.tones.get_mut(&r.id).expect("one per radio");
    sync.manual_override(auth.operator(), tone, support).map_err(tone_error)?;
    Ok(tone_done(&mut core, r, auth.operator(), request_id(&headers)))
}

/// The operator states that they set the mapped tone on the radio. The gateway cannot check it.
async fn tone_confirm(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<ToneReq>) -> ApiResult {
    let auth = tx_auth(&app, &headers, Action::Tone)?;
    let (r, _, _) = tone_radio(&app, req.radio)?;
    let tone = parse_tone(&req.tone)?;
    let mut core = lock(&app.core);
    let sync = core.tones.get_mut(&r.id).expect("one per radio");
    sync.confirm_applied(auth.operator(), tone).map_err(tone_error)?;
    Ok(tone_done(&mut core, r, auth.operator(), request_id(&headers)))
}

fn tone_error(e: SyncError) -> ApiError {
    let m = match e {
        SyncError::WrongState(s) => format!("no tone is mapped (status: {})", tone_status(s)),
        SyncError::OperatorRequired => "an operator name is required".into(),
        SyncError::ToneMismatch => "this is not the mapped tone".into(),
    };
    ApiError(StatusCode::CONFLICT, m)
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn app_js() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], APP_JS)
}

fn router(app: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/api/status", get(status))
        .route("/api/audit", get(audit))
        .route("/api/audit/export", get(audit_export))
        .route("/api/incidents", get(incidents))
        .route("/api/config", get(config_export))
        .route("/api/config/validate", post(config_validate))
        .route("/api/config/merge-profile", post(config_merge_profile))
        .route("/api/audio/devices", get(audio_devices))
        .route("/api/tx/request", post(tx_request))
        .route("/api/tx/release", post(tx_release))
        .route("/api/tx/emergency-release", post(tx_emergency))
        .route("/api/tx/clear-fault", post(tx_clear_fault))
        .route("/api/tone", get(tone_list))
        .route("/api/tone/detect", post(tone_detect))
        .route("/api/tone/select", post(tone_select))
        .route("/api/tone/confirm", post(tone_confirm))
        .route("/api/voice/join", post(voice_join))
        .route("/api/voice/leave", post(voice_leave))
        .route("/api/sim/rx", post(sim_rx))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn(guard_response))
        .with_state(app)
}

fn read_token(name: &str) -> Result<String, String> {
    let v = std::env::var(name).map_err(|_| format!("environment variable {name} is not set"))?;
    if v.len() < MIN_TOKEN_LEN {
        return Err(format!("{name} is too short (minimum {MIN_TOKEN_LEN} characters)"));
    }
    Ok(v)
}

fn build_auth(cfg: &GatewayConfig) -> Result<Auth, String> {
    let mut fixed = Vec::new();
    for (role, name) in [(Role::Admin, &cfg.auth.admin_token_env), (Role::Operator, &cfg.auth.operator_token_env)] {
        // With a token file the shared environment tokens are optional.
        if cfg.auth.tokens_file.is_none() || std::env::var_os(name).is_some() {
            fixed.push((role, read_token(name)?));
        }
    }
    if fixed.len() == 2 && fixed[0].1 == fixed[1].1 {
        return Err("the admin and operator tokens are the same".into());
    }
    let auth = Auth::new(fixed.iter().map(|(r, t)| (*r, t.as_str())));
    if let Some(f) = &cfg.auth.tokens_file {
        auth.watch_file(Path::new(f))?;
    }
    if !auth.has_admin() {
        return Err("no admin credential is configured".into());
    }
    Ok(auth)
}

/// `joined` is the file for what is joined on the dashboard.
fn build_state(cfg: GatewayConfig, joined: &Path) -> Result<AppState, String> {
    if let Some(first) = gateway_refusals(&cfg).into_iter().next() {
        return Err(first);
    }
    let auth = build_auth(&cfg)?;
    let mut core = Core::from_config(&cfg)?;
    core.require_audio = true;
    let only = voice::allowed(&cfg);
    Ok(AppState {
        core: Arc::new(Mutex::new(core)),
        auth: Arc::new(auth),
        config: Arc::new(cfg),
        heard: Default::default(),
        archive: Default::default(),
        voice: Default::default(),
        joined: Arc::new(voice::Store::open(joined, only)),
    })
}

/// Keeps the streams from and to the radios running and publishes the measurements. It has its own
/// thread because opening a device can block; it never holds the core lock while doing so.
fn run_audio(app: AppState) {
    let mut sessions: HashMap<u8, StreamSession> = HashMap::new();
    let hub = Hub::new(Box::new(CpalBackend));
    let radio = |id| app.config.radios.iter().find(|r| r.id == id);
    let side = |id| radio(id).and_then(|r| r.audio_in.channel);
    let play = |(id, line): (&u8, &voice::Line)| {
        let tap = hub.tap(radio(*id)?.audio_out.channel);
        Some((*id, StreamSession::playback(tap).play(line.player()?)))
    };
    let mut players: HashMap<u8, StreamSession> = app.voice.iter().filter_map(play).collect();
    loop {
        let (targets, outputs, sending) = {
            let core = lock(&app.core);
            if core.shutting_down {
                return;
            }
            let targets = core.targets(&app.config, Direction::Input);
            let outputs = core.targets(&app.config, Direction::Output);
            let sending: Vec<u8> = targets.iter().map(|(r, _)| *r).filter(|r| core.fleet.is_tx(RadioId(*r))).collect();
            (targets, outputs, sending)
        };
        for (radio, device) in outputs {
            if let Some(s) = players.get_mut(&radio) {
                s.set_device(device.as_deref());
                let state = s.poll(Instant::now());
                lock(&app.core).update_playback(Instant::now(), radio, state);
            }
        }
        let mut all = Vec::new();
        for (radio, device) in targets {
            let s = sessions.entry(radio).or_insert_with(|| {
                let s = StreamSession::capture(hub.tap(side(radio))).keep_recent(TONE_WINDOW);
                match app.voice.get(&radio) {
                    Some(line) => s.listen(line.listener()),
                    None => s,
                }
            });
            s.set_device(device.as_deref());
            s.poll(Instant::now());
            // What a radio picks up while it transmits is not a received signal.
            if sending.contains(&radio) {
                s.clear_recent();
            }
            let recent = s.recent().map(|r| (Instant::now(), r));
            let mut heard = lock(&app.heard);
            match recent {
                Some(r) => heard.insert(radio, r),
                None => heard.remove(&radio),
            };
            drop(heard);
            all.push((radio, s.metrics()));
        }
        lock(&app.core).update_streams(Instant::now(), all);
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Command-line tools that do not start the server. Returns true if one ran.
fn run_tool(args: &[String]) -> Result<bool, Box<dyn Error>> {
    if let Some(i) = args.iter().position(|a| a == "--verify-audit") {
        let path = args.get(i + 1).ok_or("--verify-audit needs a file")?;
        let r = audit_sink::verify(Path::new(path)).map_err(|e| format!("audit log is NOT intact: {e}"))?;
        println!(
            "audit chain intact: {} records, {} unprotected older records, {} torn lines",
            r.records, r.legacy, r.torn
        );
        return Ok(true);
    }
    if args.iter().any(|a| a == "--init") {
        let dir = data_dir(args).ok_or("--init needs --data-dir <dir>")?;
        if dir.init()? {
            println!("Created. The generated tokens are in {}", dir.first_login().display());
        } else {
            println!("The tokens exist already; nothing was changed.");
        }
        return Ok(true);
    }
    if args.iter().any(|a| a == "--list-audio") {
        sound::list()?;
        return Ok(true);
    }
    if args.iter().any(|a| a == "--list-serial") {
        ptt::list();
        return Ok(true);
    }
    if let Some(i) = args.iter().position(|a| a == "--test-ptt") {
        let radio = args.get(i + 1).ok_or("--test-ptt needs the number of the radio")?;
        let (config, audit) = paths(args);
        ptt::test(&config, &audit, radio)?;
        return Ok(true);
    }
    if args.iter().any(|a| a == "--apply-proposal") {
        proposal::apply(&paths(args).0)?;
        return Ok(true);
    }
    if let Some(i) = args.iter().position(|a| a == "--join-voice") {
        let (Some(radio), Some(code)) = (args.get(i + 1), args.get(i + 2)) else {
            return Err("--join-voice needs the number of the radio and the code from the voice server".into());
        };
        println!("{}", voice::join(&paths(args).0, radio, code)?);
        return Ok(true);
    }
    if args.iter().any(|a| a == "--test-alert") {
        let path = paths(args).0;
        let (alerts, name) = if args.iter().any(|a| a == "--central") {
            (central::load(&path)?.alerts, "central".to_string())
        } else {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let c = radlink_config::parse(&text).map_err(|e| format!("{e:?}"))?;
            (c.alerts, c.gateway_id)
        };
        let alerts = alerts.ok_or("the configuration has no [alerts]")?;
        alert::Target::load(&alerts, &name)?.send(&format!("RADLINK {name}: this is a test message"))?;
        println!("The address accepted the message. Check that it arrived.");
        return Ok(true);
    }
    if args.iter().any(|a| a == "--setup-audio") {
        sound::setup(&paths(args).0)?;
        return Ok(true);
    }
    if args.iter().any(|a| a == "--hash-token") {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let token = line.trim();
        if token.len() < 32 {
            return Err("use a random token of at least 32 characters, e.g. from `openssl rand -hex 32`".into());
        }
        println!("{}", auth::hash_token(token));
        return Ok(true);
    }
    Ok(false)
}

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned()
}

fn data_dir(args: &[String]) -> Option<DataDir> {
    arg(args, "--data-dir").map(|d| DataDir(d.into()))
}

/// Configuration and audit file. Explicit options win over `--data-dir`.
fn paths(args: &[String]) -> (PathBuf, PathBuf) {
    let dir = data_dir(args);
    let pick = |key: &str, inside: &dyn Fn(&DataDir) -> PathBuf, default: &str| {
        arg(args, key).map(PathBuf::from).or_else(|| dir.as_ref().map(inside)).unwrap_or_else(|| default.into())
    };
    (
        pick("--config", &DataDir::config, "configs/gateway.toml"),
        pick("--audit-file", &|d| d.audit().join("gateway-audit.jsonl"), "audit/gateway-audit.jsonl"),
    )
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if service::handle(&args)? {
        return Ok(());
    }
    if run_tool(&args)? {
        return Ok(());
    }
    if args.iter().any(|a| a == "--central") {
        let addr = arg(&args, "--addr").unwrap_or_else(|| "127.0.0.1:8200".into()).parse()?;
        let path = arg(&args, "--config").unwrap_or_else(|| "configs/central.toml".into());
        return tokio::runtime::Runtime::new()?.block_on(central::serve(Path::new(&path), addr, stop_signal()));
    }
    run(args, stop_signal(), || {})
}

/// Runs [`serve`] to its end. A device scan that hangs in the driver must not delay the exit.
fn run(
    args: Vec<String>,
    stop: impl Future<Output = ()> + Send + 'static,
    ready: impl FnOnce(),
) -> Result<(), Box<dyn Error>> {
    let rt = tokio::runtime::Runtime::new()?;
    let result = rt.block_on(serve(args, stop, ready));
    rt.shutdown_background();
    result
}

/// Runs the gateway until `stop` completes. `ready` is called once it accepts connections.
async fn serve(
    args: Vec<String>,
    stop: impl Future<Output = ()> + Send + 'static,
    ready: impl FnOnce(),
) -> Result<(), Box<dyn Error>> {
    let (config_path, audit_path) = paths(&args);
    let path = config_path.display();
    let addr: SocketAddr = arg(&args, "--addr").unwrap_or_else(|| "127.0.0.1:8100".into()).parse()?;

    let text = std::fs::read_to_string(path.to_string())
        .map_err(|e| format!("cannot read {path}: {e} (copy configs/gateway.example.toml and adjust it)"))?;
    let cfg = radlink_config::parse(&text).map_err(|e| match e {
        radlink_config::ConfigError::Parse(m) => format!("configuration could not be parsed: {m}"),
        radlink_config::ConfigError::Invalid(issues) => {
            let lines: Vec<String> = issues.iter().map(|i| format!("  - {}: {}", i.path, i.message)).collect();
            format!("invalid configuration:\n{}", lines.join("\n"))
        }
    })?;
    check_bind(addr, cfg.network.remote_access == RemoteAccess::BehindTlsProxy)?;
    let alerts = cfg.alerts.as_ref().map(|a| alert::Target::load(a, &cfg.gateway_id)).transpose()?;
    let mut app = build_state(cfg, &audit_path.with_file_name("voice.json"))?;
    app.voice = Arc::new(voice::start(&app.config, &config_path, &app.joined, &app.core));
    let core = app.core.clone();
    let meta = SinkMeta { gateway: app.config.gateway_id.clone(), boot: boot_id().into() };
    let file = JsonlFileSink::open(&audit_path, meta, Rotation::default())
        .map_err(|e| format!("cannot open audit file {}: {e}", audit_path.display()))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    {
        let mut c = lock(&core);
        c.sink = Some(Box::new(ThreadedSink::new(Box::new(file), AUDIT_TIMEOUT)));
        let mode = c.mode(&app.config);
        c.note(Instant::now(), Kind::System, None, None, format!("gateway started ({mode})"));
        c.flush_audit(None);
        let what = if mode == "SIMULATION" { ", no real radio" } else { "" };
        println!("RADLINK gateway ({mode}{what}) at http://{addr}");
    }

    // The PTT watchdog runs independently of HTTP requests.
    let wd = core.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(200));
        loop {
            iv.tick().await;
            lock(&wd).tick(Instant::now());
        }
    });

    // Audio device monitor: enumeration may block, so it runs on the blocking pool.
    let am = core.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(1));
        loop {
            iv.tick().await;
            match tokio::task::spawn_blocking(radlink_audio::devices::scan_devices).await {
                Ok(Ok(devs)) => lock(&am).observe_audio(Instant::now(), &devs),
                // Enumeration failed: treat as no devices so PTT is released (fail-safe).
                _ => lock(&am).observe_audio(Instant::now(), &[]),
            }
        }
    });

    if app.config.audio.capture {
        let a = app.clone();
        std::thread::Builder::new().name("audio".into()).spawn(move || run_audio(a))?;
    }

    // Independent of everything above: without the database the gateway works as before.
    if let Some(config) = &app.config.archive {
        let task = archive::Archive {
            config: config.clone(),
            gateway: app.config.gateway_id.clone(),
            toml: toml::to_string(&*app.config)?,
            audit: audit_path,
            status: app.archive.clone(),
            snapshot: {
                let a = app.clone();
                Box::new(move || status_json(&a, Instant::now()))
            },
        };
        let c = core.clone();
        tokio::spawn(task.run(move |text| {
            eprintln!("{text}");
            lock(&c).note(Instant::now(), Kind::System, None, None, text);
        }));
    }

    if let Some(target) = alerts {
        let (a, send) = (app.clone(), alert::sender(target));
        tokio::spawn(async move {
            let mut watch = alert::Watch::default();
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let now = Instant::now();
                let (ready, health) = lock(&a.core).health(&a.config, now);
                if health["shutting_down"] == true {
                    return;
                }
                let (keys, texts): (Vec<_>, Vec<_>) = central::failing(&health).into_iter().unzip();
                if watch.changed(now, (!ready).then(|| keys.join(","))) {
                    let what = if ready { "working again".into() } else { format!("not ready; {}", texts.join("; ")) };
                    let _ = send.send(format!("RADLINK {}: {what}", a.config.gateway_id));
                }
            }
        });
    }

    if app.config.auth.tokens_file.is_some() {
        let a = app.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(2));
            loop {
                iv.tick().await;
                if let Some(result) = a.auth.reload_file() {
                    let text = match result {
                        Ok(n) => format!("token file reloaded, {n} credentials"),
                        Err(e) => format!("token file rejected, previous credentials stay valid: {e}"),
                    };
                    eprintln!("{text}");
                    lock(&a.core).note(Instant::now(), Kind::System, None, None, text);
                }
            }
        });
    }

    // PTT is released the moment the signal arrives, before waiting for open connections.
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let sc = core.clone();
    tokio::spawn(async move {
        stop.await;
        lock(&sc).begin_shutdown(Instant::now());
        let _ = stop_tx.send(true);
    });
    ready();
    let mut stop_wait = stop_rx.clone();
    let server = axum::serve(listener, router(app)).with_graceful_shutdown(async move {
        let _ = stop_wait.changed().await;
    });
    let result = tokio::select! {
        r = async { server.await } => r,
        _ = async {
            let _ = stop_rx.changed().await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => Ok(()),
    };
    // Also covers a server that ended with an error.
    lock(&core).begin_shutdown(Instant::now());
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    pub const ADMIN: &str = "admin-token-0123456789";
    pub const OPER: &str = "operator-token-0123456789";

    pub fn app_with(mutate: impl FnOnce(&mut GatewayConfig)) -> AppState {
        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        mutate(&mut cfg);
        AppState {
            core: Arc::new(Mutex::new(Core::from_config(&cfg).unwrap())),
            auth: Arc::new(Auth::new([(Role::Admin, ADMIN), (Role::Operator, OPER)])),
            config: Arc::new(cfg),
            heard: Default::default(),
            archive: Default::default(),
            voice: Default::default(),
            joined: Arc::new(voice::Store::open(Path::new("no-such-directory/voice.json"), None)),
        }
    }

    pub async fn call(
        app: &AppState,
        method: &str,
        path: &str,
        token: Option<&str>,
        operator: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        if let Some(o) = operator {
            req = req.header("x-operator", o);
        }
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let resp = router(app.clone()).oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn dev(name: &str) -> radlink_audio::devices::DeviceInfo {
        radlink_audio::devices::DeviceInfo {
            id: name.into(),
            name: name.into(),
            supports_input: true,
            supports_output: true,
            default_sample_rate: Some(48_000),
            default_channels: Some(1),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn audio_loss_releases_ptt_and_blocks_tx_until_stable_again() {
        let app = app_with(card_selectors);
        let t0 = Instant::now();
        let both = [dev("VHFCARD"), dev("UHFCARD")];
        {
            let mut core = lock(&app.core);
            core.require_audio = true;
            core.observe_audio(t0, &both);
        }
        // Not stable yet: TX denied.
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::CONFLICT);
        lock(&app.core).observe_audio(t0 + AUDIO_STABLE, &both);
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::OK);
        // The VHF card disappears while transmitting: PTT released immediately.
        lock(&app.core).observe_audio(t0 + AUDIO_STABLE * 2, &[dev("UHFCARD")]);
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::CONFLICT);
        // Back, but only usable after the stable period; reconnecting never asserts PTT.
        let t1 = t0 + AUDIO_STABLE * 3;
        lock(&app.core).observe_audio(t1, &both);
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        lock(&app.core).observe_audio(t1 + AUDIO_STABLE, &both);
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::OK);
        let (_, st) = call(&app, "GET", "/api/status", Some(OPER), None, None).await;
        assert!(st["audio_events"].as_array().unwrap().iter().any(|e| e.as_str().unwrap().contains("lost")));
    }

    #[tokio::test]
    async fn audit_is_persisted_and_failure_blocks_new_tx() {
        let app = app_with(|_| {});
        let sink = radlink_service::testing::MemSink::default();
        lock(&app.core).sink = Some(Box::new(sink.clone()));
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(sink.rows.lock().unwrap().iter().any(|r| r == "TX by alice"));
        // Disk failure: release still works, new TX is refused.
        *sink.fail.lock().unwrap() = true;
        let (s, _) = call(&app, "POST", "/api/tx/release", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        // Recovery persists the missed entries, then TX works again.
        *sink.fail.lock().unwrap() = false;
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::OK);
        let rows = sink.rows.lock().unwrap().clone();
        assert!(rows.iter().any(|r| r.contains("released")), "{rows:?}");
        assert_eq!(rows.iter().filter(|r| *r == "TX by alice").count(), 2);
    }

    #[tokio::test]
    async fn health_and_ready_need_no_auth() {
        let app = app_with(|_| {});
        assert_eq!(call(&app, "GET", "/healthz", None, None, None).await.0, StatusCode::OK);
        let (s, v) = call(&app, "GET", "/readyz", None, None, None).await;
        assert_eq!((s, v["ready"].clone()), (StatusCode::OK, json!(true)));
        assert_eq!(v["transmitting"], false);
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("budi"), Some(json!({ "radio": 1 }))).await;
        assert_eq!(call(&app, "GET", "/readyz", None, None, None).await.1["transmitting"], true);
    }

    #[tokio::test]
    async fn status_requires_valid_token_and_is_labelled_simulated() {
        let app = app_with(|_| {});
        assert_eq!(call(&app, "GET", "/api/status", None, None, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&app, "GET", "/api/status", Some("wrong"), None, None).await.0, StatusCode::UNAUTHORIZED);
        let (s, v) = call(&app, "GET", "/api/status", Some(OPER), None, None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["backend"], "simulated");
        assert_eq!(v["radios"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn tx_needs_operator_name_and_is_audited() {
        let app = app_with(|_| {});
        let b = json!({ "radio": 1 });
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), None, Some(b.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("budi"), Some(b)).await;
        assert_eq!(s, StatusCode::OK);
        let (_, audit) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        assert!(audit.as_array().unwrap().iter().any(|e| e["event"] == "TX by budi"));
    }

    #[tokio::test]
    async fn interlock_returns_conflict_for_second_radio() {
        let app = app_with(|_| {});
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 2}))).await;
        assert_eq!(s, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn emergency_release_clears_tx() {
        let app = app_with(|_| {});
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        let (s, _) = call(&app, "POST", "/api/tx/emergency-release", Some(OPER), Some("a"), None).await;
        assert_eq!(s, StatusCode::OK);
        let (_, v) = call(&app, "GET", "/api/status", Some(OPER), None, None).await;
        assert!(v["radios"].as_array().unwrap().iter().all(|r| r["ptt"] == "idle"));
    }

    #[tokio::test]
    async fn audio_devices_requires_auth_and_reports_each_radio() {
        let app = app_with(|_| {});
        assert_eq!(call(&app, "GET", "/api/audio/devices", None, None, None).await.0, StatusCode::UNAUTHORIZED);
        let (s, v) = call(&app, "GET", "/api/audio/devices", Some(OPER), None, None).await;
        if s == StatusCode::OK {
            // The example selectors are still placeholders, so nothing may be "found".
            assert_eq!(v["radios"].as_array().unwrap().len(), 2);
            assert_eq!(v["radios"][0]["audio_in"]["status"], "not_found");
        } else {
            assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        }
    }

    #[tokio::test]
    async fn config_validate_is_admin_only_dry_run() {
        let app = app_with(|_| {});
        let good = include_str!("../../../configs/gateway.example.toml");
        let body = |t: &str| Some(json!({ "toml": t }));
        assert_eq!(
            call(&app, "POST", "/api/config/validate", Some(OPER), None, body(good)).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "POST", "/api/config/validate", None, None, body(good)).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (s, v) = call(&app, "POST", "/api/config/validate", Some(ADMIN), None, body(good)).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["valid"], true);
        assert_eq!(v["applied"], false);
        // Syntax error and semantic error are reported, not applied.
        let (_, v) = call(&app, "POST", "/api/config/validate", Some(ADMIN), None, body("not = [toml")).await;
        assert_eq!(v["valid"], false);
        let dup = good.replace("id = 2", "id = 1");
        let (_, v) = call(&app, "POST", "/api/config/validate", Some(ADMIN), None, body(&dup)).await;
        assert_eq!(v["valid"], false);
        assert!(!v["issues"].as_array().unwrap().is_empty());
        // Valid for the schema but not runnable in this build.
        let ctl = good.replace("monitor_only", "controlled_bridge");
        let (_, v) = call(&app, "POST", "/api/config/validate", Some(ADMIN), None, body(&ctl)).await;
        assert_eq!(v["valid"], false);
        // The running configuration is untouched.
        assert_eq!(lock(&app.core).fleet.state(RadioId(1)), Some(&PttState::Idle));
        let big = "x".repeat(70 * 1024);
        assert_eq!(
            call(&app, "POST", "/api/config/validate", Some(ADMIN), None, body(&big)).await.0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[tokio::test]
    async fn merge_profile_is_a_dry_run_that_cannot_enable_ptt() {
        // Start from a config with only the UHF radio so a VHF profile fits.
        let app = app_with(|c| {
            c.radios.retain(|r| r.id == 2);
            c.bridges.clear();
        });
        let profile = "schema_version = 1\nname = \"Radio VHF\"\nmodel = \"SCOM FC10 PRO\"\nband = \"vhf\"\n";
        let sel = json!({ "by_path": null, "usb_serial": null, "name_contains": "VHFCARD" });
        let body = json!({ "profile": profile, "id": 1, "audio_in": sel, "audio_out": sel });
        let url = "/api/config/merge-profile";
        assert_eq!(call(&app, "POST", url, Some(OPER), None, Some(body.clone())).await.0, StatusCode::FORBIDDEN);
        let (s, v) = call(&app, "POST", url, Some(ADMIN), None, Some(body.clone())).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["valid"], true, "{v}");
        assert_eq!(v["applied"], false);
        let cand = radlink_config::parse(v["candidate_toml"].as_str().unwrap()).unwrap();
        assert_eq!(cand.radios.len(), 2);
        assert!(cand.radios.iter().all(|r| r.ptt == radlink_config::PttMethod::Unverified));
        // Running state is unchanged.
        assert_eq!(app.config.radios.len(), 1);
        // Taking the place of a radio keeps what belongs to the installation.
        let wired = app_with(|c| c.radios[0].ptt = serial_ptt());
        let body = json!({ "profile": profile, "id": 1, "replace": true });
        let (_, v) = call(&wired, "POST", url, Some(ADMIN), None, Some(body)).await;
        let cand = radlink_config::parse(v["candidate_toml"].as_str().unwrap_or_else(|| panic!("{v}"))).unwrap();
        assert_eq!(cand.radios[0].ptt, serial_ptt());
        let uhf2 = profile.replace("vhf", "uhf").replace("Radio VHF", "New UHF");
        let (_, v) =
            call(&app, "POST", url, Some(ADMIN), None, Some(json!({ "profile": uhf2, "id": 2, "replace": true })))
                .await;
        let cand = radlink_config::parse(v["candidate_toml"].as_str().unwrap()).unwrap();
        assert_eq!((cand.radios.len(), cand.radios[0].name.as_str()), (1, "New UHF"));
        assert_eq!(cand.radios[0].audio_in, app.config.radios[0].audio_in);
        let (_, v) =
            call(&app, "POST", url, Some(ADMIN), None, Some(json!({ "profile": uhf2, "id": 7, "replace": true })))
                .await;
        assert_eq!(v["valid"], false);
        // Same band twice, bad profile and duplicate id are reported, not merged.
        let uhf = profile.replace("vhf", "uhf");
        let (_, v) = call(
            &app,
            "POST",
            url,
            Some(ADMIN),
            None,
            Some(json!({ "profile": uhf, "id": 3, "audio_in": sel, "audio_out": sel })),
        )
        .await;
        assert_eq!(v["valid"], false);
        let (_, v) = call(
            &app,
            "POST",
            url,
            Some(ADMIN),
            None,
            Some(json!({ "profile": profile, "id": 2, "audio_in": sel, "audio_out": sel })),
        )
        .await;
        assert_eq!(v["valid"], false);
        let (_, v) = call(
            &app,
            "POST",
            url,
            Some(ADMIN),
            None,
            Some(json!({ "profile": "garbage", "id": 1, "audio_in": sel, "audio_out": sel })),
        )
        .await;
        assert_eq!(v["valid"], false);
    }

    #[tokio::test]
    async fn config_export_is_admin_only() {
        let app = app_with(|_| {});
        assert_eq!(call(&app, "GET", "/api/config", Some(OPER), None, None).await.0, StatusCode::FORBIDDEN);
        let (s, v) = call(&app, "GET", "/api/config", Some(ADMIN), None, None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(v.to_string().contains("RADLINK_ADMIN_TOKEN"));
        assert!(!v.to_string().contains(ADMIN), "the token value must not leak");
    }

    #[tokio::test]
    async fn tx_requests_are_rate_limited_but_releases_never_are() {
        let app = app_with(|_| {});
        let b = || Some(json!({"radio": 1}));
        let mut last = StatusCode::OK;
        for _ in 0..(auth::RATE_MAX + 1) {
            last = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), b()).await.0;
        }
        assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
        assert!(lock(&app.core).fleet.is_tx(RadioId(1)));
        assert_eq!(call(&app, "POST", "/api/tx/release", Some(OPER), Some("a"), b()).await.0, StatusCode::OK);
        assert_eq!(
            call(&app, "POST", "/api/tx/emergency-release", Some(OPER), Some("a"), None).await.0,
            StatusCode::OK
        );
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        // Another identity has its own budget.
        assert_eq!(call(&app, "POST", "/api/tx/request", Some(ADMIN), Some("b"), b()).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn emergency_release_works_without_an_operator_name() {
        let app = app_with(|_| {});
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(call(&app, "POST", "/api/tx/emergency-release", Some(OPER), None, None).await.0, StatusCode::OK);
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        assert_eq!(call(&app, "POST", "/api/tx/emergency-release", None, None, None).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn releases_record_who_asked_and_which_request_it_was() {
        let app = app_with(|_| {});
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        call(&app, "POST", "/api/tx/emergency-release", Some(OPER), Some("bob"), None).await;
        let (_, v) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        let rows = v.as_array().unwrap();
        let by = |who: &str| rows.iter().find(|r| r["operator"] == who).unwrap_or_else(|| panic!("{who}: {v}")).clone();
        assert!(by("bob")["event"].as_str().unwrap().contains("emergency release"));
        let (a, b) = (by("alice")["correlation_id"].clone(), by("bob")["correlation_id"].clone());
        assert!(a.is_string() && b.is_string() && a != b);
        let released = rows.iter().find(|r| r["event"] == "released (Emergency)").unwrap();
        assert_eq!(released["correlation_id"], b);
    }

    /// Accepts `ok` writes, then fails.
    struct FailAfter(usize);
    impl AuditSink for FailAfter {
        fn write(&mut self, r: &[AuditRecord]) -> std::io::Result<()> {
            if r.is_empty() {
                return Ok(());
            }
            self.0 = self.0.checked_sub(1).ok_or_else(|| std::io::Error::other("disk full"))?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn tx_that_cannot_be_audited_is_released_again() {
        let app = app_with(|_| {});
        lock(&app.core).sink = Some(Box::new(FailAfter(1))); // the login record
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        assert!(lock(&app.core).history.iter().any(|e| e.text == "released (Fault)"), "it was keyed, then released");
    }

    #[tokio::test]
    async fn the_bridge_obeys_the_same_gates_as_manual_tx() {
        let app = app_with(|c| c.bridge_mode = BridgeMode::SimulatedBridge);
        let rx = || Some(json!({"radio": 1, "active": true}));
        lock(&app.core).require_audio = true;
        assert_eq!(call(&app, "POST", "/api/sim/rx", Some(OPER), Some("a"), rx()).await.0, StatusCode::CONFLICT);
        assert!(!lock(&app.core).fleet.is_tx(RadioId(2)));
        lock(&app.core).require_audio = false;
        lock(&app.core).sink = Some(Box::new(FailAfter(0)));
        assert_eq!(
            call(&app, "POST", "/api/sim/rx", Some(OPER), Some("a"), rx()).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(!lock(&app.core).fleet.is_tx(RadioId(2)));
    }

    #[tokio::test]
    async fn readiness_reports_each_subsystem_and_the_mode() {
        let app = app_with(|_| {});
        let (s, v) = call(&app, "GET", "/readyz", None, None, None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!((&v["mode"], &v["hardware_ready"]), (&json!("SIMULATION"), &json!(false)));
        for k in ["ptt", "audio", "audit", "watchdog"] {
            assert!(v["subsystems"][k]["ok"].is_boolean(), "{k}: {v}");
        }
        // A healthy PTT must not hide missing audio.
        lock(&app.core).require_audio = true;
        let (s, v) = call(&app, "GET", "/readyz", None, None, None).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!((&v["subsystems"]["ptt"]["ok"], &v["subsystems"]["audio"]["ok"]), (&json!(true), &json!(false)));
        // The process itself is still alive.
        assert_eq!(call(&app, "GET", "/healthz", None, None, None).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn audit_failure_shows_in_readiness() {
        let app = app_with(|_| {});
        {
            let mut c = lock(&app.core);
            c.sink = Some(Box::new(FailAfter(0)));
            c.note(Instant::now(), Kind::System, None, None, "x".into());
            c.flush_audit(None);
        }
        let (s, v) = call(&app, "GET", "/readyz", None, None, None).await;
        assert_eq!((s, &v["subsystems"]["audit"]["ok"]), (StatusCode::SERVICE_UNAVAILABLE, &json!(false)));
    }

    #[tokio::test]
    async fn a_dead_watchdog_blocks_tx() {
        let app = app_with(|_| {});
        lock(&app.core).last_tick = Instant::now().checked_sub(WATCHDOG_STALE).unwrap();
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
        let (_, v) = call(&app, "GET", "/readyz", None, None, None).await;
        assert_eq!(v["subsystems"]["watchdog"]["ok"], false);
    }

    #[tokio::test]
    async fn shutdown_releases_at_once_and_refuses_new_tx() {
        let app = app_with(|_| {});
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        lock(&app.core).begin_shutdown(Instant::now());
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        lock(&app.core).begin_shutdown(Instant::now());
        let n = lock(&app.core).history.iter().filter(|e| e.text == "released (Shutdown)").count();
        assert_eq!(n, 2, "once per radio, even if shutdown is requested twice");
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    }

    /// App whose radio 1 uses `line`, with soundcards VHFCARD and UHFCARD.
    fn app_with_line(line: MockPtt) -> AppState {
        let mut app = app_with(card_selectors);
        let core = Core::with_lines(&app.config, |r| {
            Ok(if r.id == 1 { Box::new(line.clone()) as Box<dyn PttLine> } else { Box::new(MockPtt::default()) })
        });
        app.core = Arc::new(Mutex::new(core.unwrap()));
        app
    }
    fn card_selectors(c: &mut GatewayConfig) {
        for r in &mut c.radios {
            let key = if r.id == 1 { "VHFCARD" } else { "UHFCARD" };
            for s in [&mut r.audio_in, &mut r.audio_out] {
                (s.auto, s.name_contains) = (false, Some(key.into()));
            }
        }
    }

    #[tokio::test]
    async fn a_fault_is_cleared_only_by_an_admin_not_by_audio_coming_back() {
        let line = MockPtt::default();
        let app = app_with_line(line.clone());
        let both = [dev("VHFCARD"), dev("UHFCARD")];
        let t = Instant::now();
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        line.fail_with(Some(radlink_ptt::PttError::Io("stuck".into())));
        call(&app, "POST", "/api/tx/release", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await;
        line.fail_with(None);
        lock(&app.core).observe_audio(t, &both);
        lock(&app.core).observe_audio(t + AUDIO_STABLE, &both);
        assert!(matches!(lock(&app.core).fleet.state(RadioId(1)), Some(PttState::Fault(_))));
        let b = || Some(json!({"radio": 1}));
        assert_eq!(
            call(&app, "POST", "/api/tx/clear-fault", Some(OPER), Some("a"), b()).await.0,
            StatusCode::FORBIDDEN
        );
        line.fail_with(Some(radlink_ptt::PttError::Io("stuck".into())));
        assert_eq!(
            call(&app, "POST", "/api/tx/clear-fault", Some(ADMIN), Some("a"), b()).await.0,
            StatusCode::CONFLICT
        );
        line.fail_with(None);
        assert_eq!(call(&app, "POST", "/api/tx/clear-fault", Some(ADMIN), Some("a"), b()).await.0, StatusCode::OK);
        assert_eq!(lock(&app.core).fleet.state(RadioId(1)), Some(&PttState::Idle));
        let (_, v) = call(&app, "GET", "/api/incidents", Some(OPER), None, None).await;
        let kinds: Vec<_> = v.as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap()).collect();
        assert!(kinds.contains(&"fault") && kinds.contains(&"recovered"), "{v}");
        assert!(!kinds.contains(&"tx"), "normal traffic is not an incident");
    }

    fn stream(state: StreamState) -> StreamMetrics {
        StreamMetrics {
            state,
            level: None,
            silent: false,
            clipped_blocks: 0,
            frames: 0,
            overruns: 0,
            underruns: 0,
            latency_ms: None,
            reconnects: 0,
            last_error: None,
        }
    }

    #[test]
    fn a_stream_that_fails_again_and_again_is_logged_once() {
        let app = app_with(|_| {});
        let mut core = lock(&app.core);
        let now = Instant::now();
        let before = core.history.len();
        for _ in 0..5 {
            for state in [StreamState::Starting, StreamState::Failed("no samples".into())] {
                core.update_playback(now, 1, &state);
                core.update_streams(now, vec![(1, stream(state))]);
            }
        }
        core.update_playback(now, 1, &StreamState::Active);
        let texts: Vec<&str> = core.history.iter().skip(before).map(|e| e.text.as_str()).collect();
        let expected = ["playback failed: no samples", "capture failed: no samples", "playback active"];
        assert_eq!(texts, expected.map(|t| format!("radio 1: {t}")));
    }

    #[tokio::test]
    async fn with_capture_enabled_only_an_active_stream_counts_as_ready() {
        let app = app_with(|c| {
            card_selectors(c);
            c.audio.capture = true;
        });
        let t = Instant::now();
        let both = [dev("VHFCARD"), dev("UHFCARD")];
        {
            let mut c = lock(&app.core);
            c.require_audio = true;
            c.observe_audio(t, &both);
            c.observe_audio(t + AUDIO_STABLE, &both);
        }
        let tx = || call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(json!({"radio": 1})));
        assert_eq!(tx().await.0, StatusCode::CONFLICT, "present, but not streaming");
        lock(&app.core).update_streams(Instant::now(), vec![(1, stream(StreamState::Starting))]);
        assert_eq!(tx().await.0, StatusCode::CONFLICT);
        lock(&app.core).update_streams(Instant::now(), vec![(1, stream(StreamState::Active))]);
        assert_eq!(tx().await.0, StatusCode::OK);
        // The stream dies during TX.
        lock(&app.core).update_streams(Instant::now(), vec![(1, stream(StreamState::Failed("unplugged".into())))]);
        lock(&app.core).tick(Instant::now());
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)));
        // Active, but the capture thread stopped reporting.
        lock(&app.core).update_streams(Instant::now(), vec![(1, stream(StreamState::Active))]);
        assert!(lock(&app.core).audio_ready(1, Instant::now()));
        assert!(!lock(&app.core).audio_ready(1, Instant::now() + STREAM_STALE));
    }

    #[test]
    fn a_hung_device_scan_counts_as_lost_audio() {
        let app = app_with(card_selectors);
        let t = Instant::now();
        let mut c = lock(&app.core);
        c.require_audio = true;
        let both = [dev("VHFCARD"), dev("UHFCARD")];
        c.observe_audio(t, &both);
        c.observe_audio(t + AUDIO_STABLE, &both);
        c.fleet.request_tx(RadioId(1), t, &Authorization::new("a").unwrap()).unwrap();
        c.tick(t + AUDIO_STABLE + SCAN_STALE / 2);
        assert!(c.fleet.is_tx(RadioId(1)));
        c.tick(t + AUDIO_STABLE + SCAN_STALE);
        assert!(!c.fleet.is_tx(RadioId(1)));
    }

    #[test]
    fn history_in_memory_is_bounded() {
        let app = app_with(|_| {});
        let mut c = lock(&app.core);
        for i in 0..HISTORY_MAX + 50 {
            c.note(Instant::now(), Kind::System, None, None, format!("{i}"));
        }
        c.flush_audit(None);
        assert_eq!(c.history.len(), HISTORY_MAX);
        // With a sink that never works the unsaved backlog is bounded too, and the loss is recorded.
        c.sink = Some(Box::new(FailAfter(0)));
        for i in 0..UNSAVED_MAX + 50 {
            c.note(Instant::now(), Kind::System, None, None, format!("{i}"));
        }
        c.flush_audit(None);
        assert_eq!(c.unsaved.len(), UNSAVED_MAX);
        let mem = radlink_service::testing::MemSink::default();
        c.sink = Some(Box::new(mem.clone()));
        c.flush_audit(None);
        assert!(c.audit_ok);
        assert!(mem.rows.lock().unwrap().iter().any(|r| r.contains("50 audit records were lost")));
    }

    #[tokio::test]
    async fn audit_export_is_admin_only_and_hides_operator_names() {
        let app = app_with(|_| {});
        call(&app, "POST", "/api/tx/request", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        call(&app, "POST", "/api/tx/release", Some(OPER), Some("alice"), Some(json!({"radio": 1}))).await;
        assert_eq!(call(&app, "GET", "/api/audit/export", Some(OPER), None, None).await.0, StatusCode::FORBIDDEN);
        let (s, v) = call(&app, "GET", "/api/audit/export", Some(ADMIN), Some("carol"), None).await;
        assert_eq!(s, StatusCode::OK);
        assert!(!v.to_string().contains("alice") && !v.to_string().contains("carol"), "{v}");
        let op = |event: &str| {
            let r = v["records"].as_array().unwrap().iter().find(|r| r["event"] == event);
            r.unwrap_or_else(|| panic!("{event}: {v}"))["operator"].as_str().unwrap().to_string()
        };
        assert!(op("TX").starts_with("op-"));
        assert_eq!(op("TX"), op("release requested"), "same person, same pseudonym");
        assert_ne!(op("TX"), op("audit exported"));
    }

    #[tokio::test]
    async fn failed_logins_are_audited_without_the_token_and_without_flooding() {
        let app = app_with(|_| {});
        for _ in 0..30 {
            call(&app, "GET", "/api/status", Some("guessed-secret"), None, None).await;
        }
        lock(&app.core).tick(Instant::now());
        let (_, v) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        let auth: Vec<_> = v.as_array().unwrap().iter().filter(|r| r["kind"] == "auth").collect();
        assert_eq!(auth.iter().filter(|r| r["event"].as_str().unwrap().contains("30 rejected")).count(), 1, "{v}");
        // A request without any token is refused, but it is not a login attempt.
        call(&app, "GET", "/api/status", None, None, None).await;
        assert_eq!(lock(&app.core).auth_failures, 0);
        assert!(!v.to_string().contains("guessed-secret"));
    }

    #[tokio::test]
    async fn responses_carry_security_headers_and_a_server_made_request_id() {
        let app = app_with(|_| {});
        let get = |path: &str| {
            let r = Request::builder().uri(path).header("x-request-id", "forged").body(Body::empty()).unwrap();
            router(app.clone()).oneshot(r)
        };
        let (a, b) = (get("/").await.unwrap(), get("/healthz").await.unwrap());
        assert!(a.headers()["content-security-policy"].to_str().unwrap().contains("default-src 'none'"));
        assert_eq!(a.headers()["x-content-type-options"], "nosniff");
        assert_eq!(a.headers()["x-frame-options"], "DENY");
        assert_eq!(a.headers()["cache-control"], "no-store");
        assert_ne!(a.headers()["x-request-id"], "forged");
        assert_ne!(a.headers()["x-request-id"], b.headers()["x-request-id"]);
    }

    #[tokio::test]
    async fn oversized_bodies_are_refused_on_every_endpoint() {
        let app = app_with(|_| {});
        let body = json!({ "radio": 1, "pad": "x".repeat(200 * 1024) });
        let (s, _) = call(&app, "POST", "/api/tx/request", Some(OPER), Some("a"), Some(body)).await;
        assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn remote_binding_needs_explicit_configuration() {
        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        let addr = |s: &str| s.parse::<SocketAddr>().unwrap();
        for ok in ["127.0.0.1:1", "[::1]:1"] {
            assert!(check_bind(addr(ok), cfg.network.remote_access == RemoteAccess::BehindTlsProxy).is_ok());
        }
        for bad in ["0.0.0.0:1", "192.168.1.5:1", "[::]:1"] {
            assert!(check_bind(addr(bad), cfg.network.remote_access == RemoteAccess::BehindTlsProxy).is_err());
        }
        cfg.network.remote_access = radlink_config::RemoteAccess::BehindTlsProxy;
        assert!(check_bind(addr("0.0.0.0:1"), cfg.network.remote_access == RemoteAccess::BehindTlsProxy).is_ok());
    }

    #[test]
    fn a_physical_ptt_never_falls_back_to_the_mock() {
        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        cfg.radios[0].ptt = PttMethod::Gpio { line: "x".into() };
        assert!(Core::from_config(&cfg).is_err());

        cfg.radios[0].ptt = serial_ptt();
        let mut core = Core::from_config(&cfg).unwrap();
        assert_eq!((core.fleet.backend(RadioId(1)), core.mode(&cfg)), (Some(Backend::Hardware), "MIXED"));
        assert_eq!(core.fleet.state(RadioId(1)), Some(&PttState::Disconnected));
        let now = Instant::now();
        let why = core.key(1, "a", now).unwrap_err();
        assert!(why.contains("/dev/serial/by-id/not-there"), "{why}");
        core.key(2, "a", now).unwrap();
    }

    fn serial_ptt() -> PttMethod {
        let port = "/dev/serial/by-id/not-there".into();
        PttMethod::Serial { port, line: radlink_config::SerialLine::Rts, lead_ms: 200 }
    }

    #[tokio::test]
    async fn the_status_tells_which_radios_really_transmit_and_what_is_wrong() {
        let app = app_with(|c| c.radios[0].ptt = serial_ptt());
        let (_, v) = call(&app, "GET", "/api/status", Some(OPER), None, None).await;
        let of = |i: usize| (v["radios"][i]["ptt_physical"].clone(), v["radios"][i]["ptt_problem"].clone());
        assert_eq!(of(0).0, true);
        assert!(of(0).1.as_str().unwrap().contains("not-there"), "{v}");
        assert_eq!(of(1), (false.into(), Value::Null));
        let ptt = &v["health"]["subsystems"]["ptt"];
        assert_eq!(ptt["ok"], false);
        assert!(ptt["detail"].as_str().unwrap().contains("not-there"), "{ptt}");
    }

    #[test]
    fn a_radio_comes_back_when_both_its_ptt_and_its_sound_cards_are_there() {
        let line = MockPtt::default();
        let app = app_with_line(line.clone());
        let mut c = lock(&app.core);
        let t = Instant::now();
        let both = [dev("VHFCARD"), dev("UHFCARD")];
        c.observe_audio(t, &both);
        c.observe_audio(t + AUDIO_STABLE, &both);
        c.tick(t);
        let gone = || Some(radlink_ptt::PttError::Disconnected);
        let state = |c: &Core| c.fleet.state(RadioId(1)).unwrap().clone();
        line.fail_with(gone());
        c.tick(t + LINE_CHECK / 2);
        assert_eq!(state(&c), PttState::Idle, "not looked at yet");
        c.tick(t + LINE_CHECK);
        assert_eq!(state(&c), PttState::Disconnected, "found while nobody transmits");
        line.fail_with(None);
        c.tick(t + LINE_CHECK * 2);
        assert_eq!(state(&c), PttState::Idle);

        line.fail_with(gone());
        c.observe_audio(t + AUDIO_STABLE * 2, &[dev("UHFCARD")]);
        line.fail_with(None);
        c.tick(t + LINE_CHECK * 9);
        assert_eq!(state(&c), PttState::Disconnected, "its sound card is still missing");
        assert!(!line.history.lock().unwrap().contains(&true));
    }

    #[tokio::test]
    async fn named_credentials_set_the_operator_and_can_be_revoked_while_running() {
        let d = radlink_service::testing::tmp("tokens");
        let file = d.0.join("tokens");
        let token = "named-token-0123456789-0123456789-abc";
        radlink_service::testing::write_file(&file, &format!("operator dewi {}\n", auth::hash_token(token)));
        let app = app_with(|_| {});
        app.auth.watch_file(&file).unwrap();
        // The name comes from the credential; the header cannot override it.
        let b = || Some(json!({"radio": 1}));
        assert_eq!(call(&app, "POST", "/api/tx/request", Some(token), Some("mallory"), b()).await.0, StatusCode::OK);
        let (_, v) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        assert!(v.as_array().unwrap().iter().any(|e| e["event"] == "TX by dewi"), "{v}");
        assert!(!v.to_string().contains("mallory"));
        radlink_service::testing::write_file(&file, "# nobody\n");
        assert!(app.auth.reload_file().unwrap().is_ok());
        assert_eq!(call(&app, "GET", "/api/status", Some(token), None, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(call(&app, "GET", "/api/status", Some(OPER), None, None).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn simulated_bridge_forwards_and_reports_events() {
        let app = app_with(|c| c.bridge_mode = BridgeMode::SimulatedBridge);
        let (s, v) =
            call(&app, "POST", "/api/sim/rx", Some(OPER), Some("a"), Some(json!({"radio": 1, "active": true}))).await;
        assert_eq!(s, StatusCode::OK);
        assert!(v["events"][0].as_str().unwrap().contains("Forwarding"));
        let (_, st) = call(&app, "GET", "/api/status", Some(OPER), None, None).await;
        assert_eq!(st["radios"][1]["ptt"], "tx");
    }

    #[test]
    fn watchdog_tick_releases_after_timeout() {
        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        cfg.radios[0].max_tx_secs = 1;
        let mut core = Core::from_config(&cfg).unwrap();
        let t = Instant::now();
        core.fleet.request_tx(RadioId(1), t, &Authorization::new("a").unwrap()).unwrap();
        core.tick(t + Duration::from_secs(1));
        assert_eq!(core.fleet.state(RadioId(1)), Some(&PttState::Idle));
    }

    #[test]
    fn controlled_bridge_is_refused_at_startup() {
        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        cfg.bridge_mode = BridgeMode::ControlledBridge;
        assert!(Core::from_config(&cfg).is_err());
    }

    fn tone_app(support: radlink_config::ToneSupport) -> AppState {
        app_with(|c| {
            c.audio.capture = true;
            c.radios[0].tones = support;
        })
    }

    /// Two seconds of a sine, as if the capture thread had just delivered it.
    fn hear(app: &AppState, hz: f32, at: Instant) {
        let samples = (0..16_000).map(|i| 0.1 * (std::f32::consts::TAU * hz * i as f32 / 8_000.0).sin()).collect();
        lock(&app.heard).insert(1, (at, RecentAudio { samples, sample_rate: 8_000 }));
    }

    async fn tone(app: &AppState, path: &str, body: Value) -> (StatusCode, Value) {
        call(app, "POST", path, Some(OPER), Some("dewi"), Some(body)).await
    }

    const CTCSS_ONLY: radlink_config::ToneSupport = radlink_config::ToneSupport { ctcss: true, dcs: false };

    #[tokio::test]
    async fn a_live_tone_is_detected_and_mapped_but_applied_only_by_the_operator() {
        let app = tone_app(CTCSS_ONLY);
        hear(&app, 88.5, Instant::now());
        let (s, v) = tone(&app, "/api/tone/detect", json!({"radio": 1})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!((v["status"].clone(), v["detected"].clone()), (json!("mapped"), json!("88.5 Hz")));
        assert_eq!(v["applied"], Value::Null);
        assert_eq!(tone(&app, "/api/tone/confirm", json!({"radio": 1, "tone": "91.5"})).await.0, StatusCode::CONFLICT);
        let (s, v) = tone(&app, "/api/tone/confirm", json!({"radio": 1, "tone": "88.5"})).await;
        assert_eq!((s, v["applied"].clone()), (StatusCode::OK, json!("88.5 Hz")));
        let (_, all) = call(&app, "GET", "/api/tone", Some(OPER), None, None).await;
        assert_eq!((all[0]["status"].clone(), all[1]["status"].clone()), (json!("applied"), json!("idle")));
        let (_, log) = call(&app, "GET", "/api/audit", Some(OPER), None, None).await;
        let hit = |t: &str| {
            log.as_array().unwrap().iter().any(|e| e["kind"] == "tone" && e["event"].as_str().unwrap().contains(t))
        };
        assert!(hit("detected") && hit("confirmed") && hit("by dewi"), "{log}");
        assert!(!lock(&app.core).fleet.is_tx(RadioId(1)), "tone work never keys a radio");
    }

    #[tokio::test]
    async fn without_declared_tone_support_nothing_is_mapped() {
        let app = tone_app(Default::default());
        hear(&app, 88.5, Instant::now());
        let (_, v) = tone(&app, "/api/tone/detect", json!({"radio": 1})).await;
        assert_eq!((v["status"].clone(), v["mapped"].clone()), (json!("detected"), Value::Null));
        assert_eq!(tone(&app, "/api/tone/select", json!({"radio": 1, "tone": "88.5"})).await.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn the_operator_can_select_a_tone_the_radio_supports() {
        let app = tone_app(CTCSS_ONLY);
        let (s, v) = tone(&app, "/api/tone/select", json!({"radio": 1, "tone": "100.0"})).await;
        assert_eq!((s, v["mapped"].clone()), (StatusCode::OK, json!("100.0 Hz")));
        let (_, v) = tone(&app, "/api/tone/select", json!({"radio": 1, "tone": "D023N"})).await;
        assert_eq!((v["status"].clone(), v["mapped"].clone()), (json!("unsupported"), Value::Null));
        assert_eq!(tone(&app, "/api/tone/select", json!({"radio": 1, "tone": "x"})).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn tone_detection_needs_fresh_live_audio_from_a_receiving_radio() {
        let detect = |app: AppState| async move { tone(&app, "/api/tone/detect", json!({"radio": 1})).await.0 };
        let app = tone_app(CTCSS_ONLY);
        assert_eq!(detect(app.clone()).await, StatusCode::CONFLICT, "nothing captured");
        let old = Instant::now().checked_sub(STREAM_STALE).unwrap();
        hear(&app, 88.5, old);
        assert_eq!(detect(app.clone()).await, StatusCode::CONFLICT, "stale");
        hear(&app, 88.5, Instant::now());
        assert_eq!(detect(app.clone()).await, StatusCode::OK);
        let auth = Authorization::new("a").unwrap();
        lock(&app.core).fleet.request_tx(RadioId(1), Instant::now(), &auth).unwrap();
        assert_eq!(detect(app.clone()).await, StatusCode::CONFLICT, "its own transmission is not received audio");
        assert_eq!(tone(&app, "/api/tone/detect", json!({"radio": 9})).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&app, "GET", "/api/tone", None, None, None).await.0, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn a_data_directory_sets_both_paths_unless_they_are_given() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (config, audit) = paths(&args(&["--data-dir", "d"]));
        assert_eq!(config, Path::new("d").join("gateway.toml"));
        assert_eq!(audit, Path::new("d").join("audit").join("gateway-audit.jsonl"));
        let (config, audit) = paths(&args(&["--config", "c.toml"]));
        assert_eq!((config, audit), ("c.toml".into(), "audit/gateway-audit.jsonl".into()));
    }

    /// The path a Windows service takes: started, told to stop by the system, PTT released.
    #[tokio::test]
    async fn serve_reports_ready_and_ends_when_told_to_stop() {
        let d = DataDir(std::env::temp_dir().join(format!("radlink-serve-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&d.0);
        d.init().unwrap();
        let args = ["--data-dir", d.0.to_str().unwrap(), "--addr", "127.0.0.1:0"].map(String::from).to_vec();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let mut tx = Some(tx);
        let stop = async move {
            let _ = rx.await;
        };
        // Stopping is only requested by `ready`, so a gateway that never gets there would hang.
        let run = serve(args, stop, || tx.take().unwrap().send(()).unwrap());
        tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap();
        let r = audit_sink::verify(&d.audit().join("gateway-audit.jsonl")).unwrap();
        assert!(r.records >= 1);
        std::fs::remove_dir_all(&d.0).unwrap();
    }

    #[test]
    fn a_voice_group_has_no_more_rights_than_a_person() {
        let app = app_with(|_| {});
        let mut core = lock(&app.core);
        let sink = radlink_service::testing::MemSink::default();
        core.sink = Some(Box::new(sink.clone()));
        let t = Instant::now();
        let audit_fails = |fail| *sink.fail.lock().unwrap() = fail;

        audit_fails(true);
        assert!(core.voice_key(1, "Post 3", t).unwrap_err().contains("audit log"));
        assert!(!core.fleet.is_tx(RadioId(1)));
        audit_fails(false);
        core.require_audio = true;
        assert!(core.voice_key(1, "Post 3", t).unwrap_err().contains("audio"));
        core.require_audio = false;
        core.shutting_down = true;
        assert!(core.voice_key(1, "Post 3", t).is_err());
        core.shutting_down = false;
        assert!(!core.fleet.is_tx(RadioId(1)));

        core.voice_key(1, "Post 3", t).unwrap();
        assert!(core.voice_keyed(1, t));
        assert!(core.voice_key(1, "Post 4", t).is_err() && core.voice_key(2, "Post 4", t).is_err());
        let later = t + Duration::from_secs(1);
        core.voice_unkey(1, later, later);
        assert!(core.fleet.is_tx(RadioId(1)), "that was not the transmission of this group");
        core.voice_unkey(1, t, later);
        assert!(!core.fleet.is_tx(RadioId(1)));
        let rows = sink.rows.lock().unwrap();
        assert!(rows.contains(&"TX by voice: Post 3".to_string()), "{rows:?}");
    }
}
