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
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use radlink_bridge::{Bridge, BridgeEvent, Mode, Rule};
use radlink_config::{BridgeMode, GatewayConfig, InterlockConfig, PttMethod};
use radlink_ptt::{
    Authorization, AuditEvent, Fleet, InterlockPolicy, PttController, PttState, RadioId, ReleaseReason,
    mock::MockPtt,
};
use serde::Deserialize;
use serde_json::{Value, json};

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const MIN_TOKEN_LEN: usize = 16;
const RATE_MAX: usize = 20;
const RATE_WINDOW: Duration = Duration::from_secs(10);

struct Core {
    fleet: Fleet<MockPtt>,
    bridge: Bridge,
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
        let rules = cfg
            .bridges
            .iter()
            .map(|b| Rule { from: RadioId(b.from), to: RadioId(b.to), enabled: b.enabled })
            .collect();
        Ok(Self { fleet, bridge: Bridge::new(mode, rules) })
    }

    fn tick(&mut self, now: Instant) {
        self.fleet.tick(now);
        self.bridge.sync(&self.fleet);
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
    Authorization::new(name).ok_or(ApiError(StatusCode::BAD_REQUEST, "the X-Operator header is required for control commands".into()))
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
    let ready = app.config.radios.iter().all(|r| {
        matches!(core.fleet.state(RadioId(r.id)), Some(PttState::Idle | PttState::Tx { .. }))
    });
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
                "compat_status": r.compat_status, "ptt": st,
            })
        })
        .collect();
    Ok(Json(json!({
        "backend": "simulated",
        "antenna_mode": app.config.antenna_mode,
        "bridge_mode": app.config.bridge_mode,
        "interlock": app.config.interlock,
        "radios": radios,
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
            let event = match &e.event {
                AuditEvent::Asserted { operator } => format!("TX by {operator}"),
                AuditEvent::Released(r) => format!("released ({r:?})"),
                AuditEvent::Denied(d) => format!("denied ({d:?})"),
                AuditEvent::Fault(m) => format!("fault: {m}"),
            };
            json!({ "t_ms": e.at.saturating_duration_since(app.started).as_millis() as u64, "radio": e.radio.0, "event": event })
        })
        .collect();
    Ok(Json(Value::Array(rows)))
}

fn resolution_json(devs: &[radlink_audio::devices::DeviceInfo], sel: &radlink_config::AudioSelector, dir: radlink_audio::devices::Direction) -> Value {
    use radlink_audio::devices::{Resolution, resolve};
    match resolve(devs, sel, dir) {
        Resolution::Found(d) => json!({ "status": "found", "device": d.name, "id": d.id }),
        Resolution::Ambiguous(v) => json!({ "status": "ambiguous", "candidates": v.iter().map(|d| d.name.clone()).collect::<Vec<_>>() }),
        Resolution::NotFound => json!({ "status": "not_found" }),
    }
}

/// Audio devices visible to the system and the match result per radio. Does not open a stream.
async fn audio_devices(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    use radlink_audio::devices::{Direction, list_devices};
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
        .map(|d| json!({ "id": d.id, "name": d.name, "input": d.supports_input, "output": d.supports_output,
                          "sample_rate": d.default_sample_rate, "channels": d.default_channels }))
        .collect();
    Ok(Json(json!({ "devices": list, "radios": radios })))
}

async fn config_export(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Role::Admin)?;
    Ok(Json(serde_json::to_value(&*app.config).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?))
}

#[derive(Deserialize)]
struct RadioReq {
    radio: u8,
}

async fn tx_request(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    let auth = control_auth(&app, &headers)?;
    let mut core = lock(&app.core);
    match core.fleet.request_tx(RadioId(req.radio), Instant::now(), &auth) {
        Ok(()) => Ok(Json(json!({ "ok": true, "backend": "simulated" }))),
        Err(d) => Err(ApiError(StatusCode::CONFLICT, format!("denied: {d:?}"))),
    }
}

async fn tx_release(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<RadioReq>) -> ApiResult {
    control_auth(&app, &headers)?;
    lock(&app.core).fleet.release(RadioId(req.radio), Instant::now(), ReleaseReason::Requested);
    Ok(Json(json!({ "ok": true })))
}

async fn tx_emergency(State(app): State<AppState>, headers: HeaderMap) -> ApiResult {
    control_auth(&app, &headers)?;
    lock(&app.core).fleet.emergency_release_all(Instant::now());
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
    if cfg.radios.iter().any(|r| r.ptt != PttMethod::Unverified) {
        return Err("a physical PTT method was chosen but no physical adapter exists yet".into());
    }
    let tokens = Tokens { admin: read_token(&cfg.auth.admin_token_env)?, operator: read_token(&cfg.auth.operator_token_env)? };
    let core = Core::from_config(&cfg)?;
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

    // The PTT watchdog runs independently of HTTP requests.
    let wd = core.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(200));
        loop {
            iv.tick().await;
            lock(&wd).tick(Instant::now());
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
    lock(&core).fleet.shutdown(Instant::now());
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

    async fn call(app: &AppState, method: &str, path: &str, token: Option<&str>, operator: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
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
        let (s, v) = call(&app, "POST", "/api/sim/rx", Some(OPER), Some("a"), Some(json!({"radio": 1, "active": true}))).await;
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
