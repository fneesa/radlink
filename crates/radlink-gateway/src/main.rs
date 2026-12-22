//! Server gateway RADLINK (Axum + Tokio).
//!
//! IMPORTANT: there is no physical PTT adapter yet. The server only uses `MockPtt` and labels everything
//! as `simulated`. There is no RF transmission. The server refuses to start for `controlled_bridge`.
//!
//! Jalankan: RADLINK_ADMIN_TOKEN=... RADLINK_OPERATOR_TOKEN=... \
//!   cargo run -p radlink-gateway -- --config configs/gateway.toml [--addr 127.0.0.1:8100]

use std::collections::VecDeque;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use radlink_audio::devices::Direction;
use radlink_audio::monitor::{AudioEvent, SelectionTracker, SlotState};
use radlink_bridge::{Bridge, BridgeEvent, Mode, Rule};
use radlink_config::{BridgeMode, GatewayConfig, InterlockConfig, PttMethod};
use radlink_ptt::{
    mock::MockPtt, AuditEvent, Authorization, Fleet, InterlockPolicy, PttController, PttState, RadioId, ReleaseReason,
};
use serde::Deserialize;
use serde_json::{json, Value};

mod audit_sink;
use audit_sink::{AuditRecord, AuditSink, JsonlFileSink};

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const MIN_TOKEN_LEN: usize = 16;
const AUDIO_STABLE: Duration = Duration::from_secs(2);
const RATE_MAX: usize = 20;
const RATE_WINDOW: Duration = Duration::from_secs(10);

struct Core {
    fleet: Fleet<MockPtt>,
    bridge: Bridge,
    tracker: SelectionTracker,
    /// When true, TX is refused unless both audio devices of the radio are present.
    require_audio: bool,
    /// Human-readable audio events, newest last (bounded).
    audio_log: Vec<String>,
    sink: Option<Box<dyn AuditSink>>,
    /// Number of fleet audit entries already persisted.
    persisted: usize,
    /// Audio events not yet persisted.
    pending_audio: Vec<(Instant, String)>,
    /// False after a failed write; new TX is refused until a flush succeeds.
    audit_ok: bool,
    /// Wall-clock UTC seconds at `started`, to timestamp monotonic events.
    start_wall_secs: u64,
    started: Instant,
}

fn event_text(e: &AuditEvent) -> String {
    match e {
        AuditEvent::Asserted { operator } => format!("TX by {operator}"),
        AuditEvent::Released(r) => format!("released ({r:?})"),
        AuditEvent::Denied(d) => format!("denied ({d:?})"),
        AuditEvent::Fault(m) => format!("fault: {m}"),
    }
}

impl Core {
    fn from_config(cfg: &GatewayConfig) -> Result<Self, String> {
        if cfg.bridge_mode == BridgeMode::ControlledBridge {
            return Err("controlled_bridge refused: no physical PTT adapter exists yet (simulation only)".into());
        }
        let radios = cfg
            .radios
            .iter()
            .map(|r| PttController::new(RadioId(r.id), MockPtt::default(), Duration::from_secs(r.max_tx_secs as u64)))
            .collect();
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
        Ok(Self {
            fleet,
            bridge: Bridge::new(mode, rules),
            tracker: SelectionTracker::new(AUDIO_STABLE, selectors),
            require_audio: false,
            audio_log: Vec::new(),
            sink: None,
            persisted: 0,
            pending_audio: Vec::new(),
            audit_ok: true,
            start_wall_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            started: Instant::now(),
        })
    }

    fn audio_ready(&self, radio: u8) -> bool {
        [Direction::Input, Direction::Output]
            .iter()
            .all(|d| matches!(self.tracker.state(radio, *d), Some(SlotState::Present { .. })))
    }

    /// Applies a device snapshot. Losing or ambiguating a radio's audio releases its PTT at once;
    /// regaining it only returns the radio to Idle (it never asserts PTT).
    fn observe_audio(&mut self, now: Instant, devices: &[radlink_audio::devices::DeviceInfo]) {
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
                    if self.audio_ready(radio) {
                        self.fleet.recover(RadioId(radio));
                    }
                }
            }
            self.pending_audio.push((now, text.clone()));
            self.audio_log.push(text);
            if self.audio_log.len() > 200 {
                self.audio_log.remove(0);
            }
        }
        self.bridge.sync(&self.fleet);
    }

    fn tick(&mut self, now: Instant) {
        self.fleet.tick(now);
        self.bridge.sync(&self.fleet);
        self.flush_audit();
    }

    fn ts(&self, at: Instant) -> String {
        let secs = self.start_wall_secs + at.saturating_duration_since(self.started).as_secs();
        radlink_diag::format_utc(secs)
    }

    /// Persists new audit entries. On failure nothing is marked persisted and TX is refused
    /// until a later flush succeeds.
    fn flush_audit(&mut self) {
        if self.sink.is_none() {
            return;
        }
        let mut records: Vec<AuditRecord> = self.fleet.audit()[self.persisted..]
            .iter()
            .map(|e| AuditRecord { ts: self.ts(e.at), radio: Some(e.radio.0), event: event_text(&e.event) })
            .collect();
        let fleet_n = records.len();
        records.extend(self.pending_audio.iter().map(|(at, t)| AuditRecord {
            ts: self.ts(*at),
            radio: None,
            event: t.clone(),
        }));
        if records.is_empty() && self.audit_ok {
            return;
        }
        let result = self.sink.as_mut().expect("checked").write(&records);
        match result {
            Ok(()) => {
                self.persisted += fleet_n;
                self.pending_audio.clear();
                self.audit_ok = true;
            }
            Err(e) => {
                if self.audit_ok {
                    eprintln!("audit write failed: {e}; refusing new TX until it recovers");
                }
                self.audit_ok = false;
            }
        }
    }
}

struct Tokens {
    admin: String,
    operator: String,
}

#[derive(Default)]
struct Limiter(VecDeque<Instant>);

impl Limiter {
    fn allow(&mut self, now: Instant) -> bool {
        while self.0.front().is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW) {
            self.0.pop_front();
        }
        if self.0.len() >= RATE_MAX {
            return false;
        }
        self.0.push_back(now);
        true
    }
}

#[derive(Clone)]
struct AppState {
    core: Arc<Mutex<Core>>,
    tokens: Arc<Tokens>,
    limiter: Arc<Mutex<Limiter>>,
    config: Arc<GatewayConfig>,
    started: Instant,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Role {
    Operator,
    Admin,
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

/// Constant-time comparison for tokens.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0xFF);
    }
    diff == 0
}

fn authorize(app: &AppState, headers: &HeaderMap, min: Role) -> Result<Role, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let role = if same(token, &app.tokens.admin) {
        Role::Admin
    } else if same(token, &app.tokens.operator) {
        Role::Operator
    } else {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid token".into()));
    };
    if role < min {
        return Err(ApiError(StatusCode::FORBIDDEN, "insufficient role".into()));
    }
    Ok(role)
}

/// Control endpoint: authentication, rate limit, and a mandatory operator name (for audit).
fn control_auth(app: &AppState, headers: &HeaderMap) -> Result<Authorization, ApiError> {
    authorize(app, headers, Role::Operator)?;
    if !lock(&app.limiter).allow(Instant::now()) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many control commands".into()));
    }
    let name = headers.get("x-operator").and_then(|v| v.to_str().ok()).unwrap_or("");
    Authorization::new(name)
        .ok_or(ApiError(StatusCode::BAD_REQUEST, "the X-Operator header is required for control commands".into()))
}

fn state_text(s: &PttState) -> String {
    match s {
        PttState::Idle => "idle".into(),
        PttState::Tx { .. } => "tx".into(),
        PttState::Fault(m) => format!("fault: {m}"),
        PttState::Disconnected => "disconnected".into(),
    }
}

async fn healthz() -> &'static str {
    "ok"
}

async fn readyz(State(app): State<AppState>) -> impl IntoResponse {
    let core = lock(&app.core);
    let ready = app
        .config
        .radios
        .iter()
        .all(|r| matches!(core.fleet.state(RadioId(r.id)), Some(PttState::Idle | PttState::Tx { .. })));
    let code = if ready { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, Json(json!({ "ready": ready, "backend": "simulated" })))
}

async fn status(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Role::Operator)?;
    let core = lock(&app.core);
    let radios: Vec<Value> = app
        .config
        .radios
        .iter()
        .map(|r| {
            let st = core.fleet.state(RadioId(r.id)).map(state_text).unwrap_or_else(|| "unknown".into());
            json!({
                "id": r.id, "name": r.name, "band": r.band, "model": r.model,
                "compat_status": r.compat_status, "ptt": st, "audio_ready": core.audio_ready(r.id),
            })
        })
        .collect();
    Ok(Json(json!({
        "backend": "simulated",
        "antenna_mode": app.config.antenna_mode,
        "bridge_mode": app.config.bridge_mode,
        "interlock": app.config.interlock,
        "radios": radios,
        "audit_persisted": core.sink.is_some() && core.audit_ok,
        "audio_events": core.audio_log.iter().rev().take(20).collect::<Vec<_>>(),
    })))
}

async fn audit(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Role::Operator)?;
    let core = lock(&app.core);
    let rows: Vec<Value> = core
        .fleet
        .audit()
        .iter()
        .map(|e| {
            let event = event_text(&e.event);
            json!({ "t_ms": e.at.saturating_duration_since(app.started).as_millis() as u64, "radio": e.radio.0, "event": event })
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

fn resolution_json(
    devs: &[radlink_audio::devices::DeviceInfo],
    sel: &radlink_config::AudioSelector,
    dir: radlink_audio::devices::Direction,
) -> Value {
    use radlink_audio::devices::{resolve, Resolution};
    match resolve(devs, sel, dir) {
        Resolution::Found(d) => json!({ "status": "found", "device": d.name, "id": d.id }),
        Resolution::Ambiguous(v) => {
            json!({ "status": "ambiguous", "candidates": v.iter().map(|d| d.name.clone()).collect::<Vec<_>>() })
        }
        Resolution::NotFound => json!({ "status": "not_found" }),
    }
}

/// Audio devices visible to the system and the match result per radio. Does not open a stream.
async fn audio_devices(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    use radlink_audio::devices::{list_devices, Direction};
    authorize(&app, &headers, Role::Operator)?;
    let devs = list_devices().map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("{e:?}")))?;
    let radios: Vec<Value> = app
        .config
        .radios
        .iter()
        .map(|r| {
            json!({
                "id": r.id, "name": r.name,
                "audio_in": resolution_json(&devs, &r.audio_in, Direction::Input),
                "audio_out": resolution_json(&devs, &r.audio_out, Direction::Output),
            })
        })
        .collect();
    let list: Vec<Value> = devs
        .iter()
        .map(|d| {
            json!({ "id": d.id, "name": d.name, "input": d.supports_input, "output": d.supports_output,
                          "sample_rate": d.default_sample_rate, "channels": d.default_channels })
        })
        .collect();
    Ok(Json(json!({ "devices": list, "radios": radios })))
}

async fn config_export(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Role::Admin)?;
    Ok(Json(
        serde_json::to_value(&*app.config).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
    ))
}

/// Things this build cannot run even though the config is valid.
fn gateway_refusals(cfg: &GatewayConfig) -> Vec<String> {
    let mut v = Vec::new();
    if cfg.bridge_mode == BridgeMode::ControlledBridge {
        v.push("controlled_bridge refused: no physical PTT adapter exists yet (simulation only)".to_string());
    }
    if cfg.radios.iter().any(|r| r.ptt != PttMethod::Unverified) {
        v.push("a physical PTT method was chosen but no physical adapter exists yet".to_string());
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
    authorize(&app, &headers, Role::Admin)?;
    if !lock(&app.limiter).allow(Instant::now()) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many requests".into()));
    }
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
    audio_in: radlink_config::AudioSelector,
    audio_out: radlink_config::AudioSelector,
}

/// Dry run: adds a radio profile to the running configuration and returns the candidate TOML.
/// Nothing is applied; the operator reviews the text, saves it as the config file and restarts.
async fn config_merge_profile(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MergeProfileReq>,
) -> ApiResult {
    authorize(&app, &headers, Role::Admin)?;
    if !lock(&app.limiter).allow(Instant::now()) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many requests".into()));
    }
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
    cfg.radios.push(profile.to_radio_config(req.id, req.audio_in, req.audio_out));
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
    let auth = control_auth(&app, &headers)?;
    let mut core = lock(&app.core);
    core.flush_audit();
    if core.sink.is_some() && !core.audit_ok {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "denied: audit log cannot be written".into()));
    }
    if core.require_audio && !core.audio_ready(req.radio) {
        return Err(ApiError(StatusCode::CONFLICT, "denied: audio devices for this radio are not present".into()));
    }
    let result = core.fleet.request_tx(RadioId(req.radio), Instant::now(), &auth);
    core.flush_audit();
    match result {
        Ok(()) => Ok(Json(json!({ "ok": true, "backend": "simulated" }))),
        Err(d) => Err(ApiError(StatusCode::CONFLICT, format!("denied: {d:?}"))),
    }
}

async fn tx_release(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    control_auth(&app, &headers)?;
    {
        let mut core = lock(&app.core);
        core.fleet.release(RadioId(req.radio), Instant::now(), ReleaseReason::Requested);
        core.flush_audit();
    }
    Ok(Json(json!({ "ok": true })))
}

async fn tx_emergency(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    control_auth(&app, &headers)?;
    {
        let mut core = lock(&app.core);
        core.fleet.emergency_release_all(Instant::now());
        core.flush_audit();
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SimRx {
    radio: u8,
    active: bool,
}

/// Injects a mock RX status to test the bridge. It exists only because the backend is simulated.
async fn sim_rx(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<SimRx>) -> ApiResult {
    control_auth(&app, &headers)?;
    let mut guard = lock(&app.core);
    let core = &mut *guard;
    let events = core.bridge.on_rx(&mut core.fleet, RadioId(req.radio), req.active, Instant::now());
    let text: Vec<String> = events.iter().map(|e: &BridgeEvent| format!("{e:?}")).collect();
    Ok(Json(json!({ "events": text, "backend": "simulated" })))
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
        .route("/api/config", get(config_export))
        .route("/api/config/validate", post(config_validate))
        .route("/api/config/merge-profile", post(config_merge_profile))
        .route("/api/audio/devices", get(audio_devices))
        .route("/api/tx/request", post(tx_request))
        .route("/api/tx/release", post(tx_release))
        .route("/api/tx/emergency-release", post(tx_emergency))
        .route("/api/sim/rx", post(sim_rx))
        .with_state(app)
}

fn read_token(name: &str) -> Result<String, String> {
    let v = std::env::var(name).map_err(|_| format!("environment variable {name} is not set"))?;
    if v.len() < MIN_TOKEN_LEN {
        return Err(format!("{name} is too short (minimum {MIN_TOKEN_LEN} characters)"));
    }
    Ok(v)
}

fn build_state(cfg: GatewayConfig) -> Result<AppState, String> {
    // Any PTT method other than unverified has no real adapter yet.
    if let Some(first) = gateway_refusals(&cfg).into_iter().next() {
        return Err(first);
    }
    let tokens =
        Tokens { admin: read_token(&cfg.auth.admin_token_env)?, operator: read_token(&cfg.auth.operator_token_env)? };
    let mut core = Core::from_config(&cfg)?;
    core.require_audio = true;
    Ok(AppState {
        core: Arc::new(Mutex::new(core)),
        tokens: Arc::new(tokens),
        limiter: Arc::new(Mutex::new(Limiter::default())),
        config: Arc::new(cfg),
        started: Instant::now(),
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |k: &str, d: &str| {
        args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| d.to_string())
    };
    let path = arg("--config", "configs/gateway.toml");
    let addr: SocketAddr = arg("--addr", "127.0.0.1:8100").parse()?;

    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {path}: {e} (copy configs/gateway.example.toml and adjust it)"))?;
    let cfg = radlink_config::parse(&text).map_err(|e| match e {
        radlink_config::ConfigError::Parse(m) => format!("configuration could not be parsed: {m}"),
        radlink_config::ConfigError::Invalid(issues) => {
            let lines: Vec<String> = issues.iter().map(|i| format!("  - {}: {}", i.path, i.message)).collect();
            format!("invalid configuration:\n{}", lines.join("\n"))
        }
    })?;
    let app = build_state(cfg)?;
    let core = app.core.clone();
    let audit_path = arg("--audit-file", "audit/gateway-audit.jsonl");
    lock(&core).sink = Some(Box::new(
        JsonlFileSink::open(std::path::Path::new(&audit_path))
            .map_err(|e| format!("cannot open audit file {audit_path}: {e}"))?,
    ));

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
            match tokio::task::spawn_blocking(radlink_audio::devices::list_devices).await {
                Ok(Ok(devs)) => lock(&am).observe_audio(Instant::now(), &devs),
                // Enumeration failed: treat as no devices so PTT is released (fail-safe).
                _ => lock(&am).observe_audio(Instant::now(), &[]),
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("RADLINK gateway (SIMULATED, no real radio) at http://{addr}");
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    // Shutdown always releases every PTT.
    {
        let mut c = lock(&core);
        c.fleet.shutdown(Instant::now());
        c.flush_audit();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const ADMIN: &str = "admin-token-0123456789";
    const OPER: &str = "operator-token-0123456789";

    fn app_with(mutate: impl FnOnce(&mut GatewayConfig)) -> AppState {
        let mut cfg = radlink_config::parse(include_str!("../../../configs/gateway.example.toml")).unwrap();
        mutate(&mut cfg);
        AppState {
            core: Arc::new(Mutex::new(Core::from_config(&cfg).unwrap())),
            tokens: Arc::new(Tokens { admin: ADMIN.into(), operator: OPER.into() }),
            limiter: Arc::new(Mutex::new(Limiter::default())),
            config: Arc::new(cfg),
            started: Instant::now(),
        }
    }

    async fn call(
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
            manufacturer: None,
            address: None,
            supports_input: true,
            supports_output: true,
            default_sample_rate: Some(48_000),
            default_channels: Some(1),
        }
    }

    #[tokio::test]
    async fn audio_loss_releases_ptt_and_blocks_tx_until_stable_again() {
        let app = app_with(|c| {
            for r in &mut c.radios {
                let key = if r.id == 1 { "VHFCARD" } else { "UHFCARD" };
                r.audio_in.name_contains = Some(key.into());
                r.audio_out.name_contains = Some(key.into());
            }
        });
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
        let sink = audit_sink::tests::MemSink::default();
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
    async fn control_endpoints_are_rate_limited() {
        let app = app_with(|_| {});
        let mut last = StatusCode::OK;
        for _ in 0..(RATE_MAX + 1) {
            last = call(&app, "POST", "/api/tx/release", Some(OPER), Some("a"), Some(json!({"radio": 1}))).await.0;
        }
        assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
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

    #[test]
    fn token_compare_is_exact() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
        assert!(!same("", "abc"));
    }
}
