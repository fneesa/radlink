//! HTTP, WebSocket and the background work.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path as UrlPath, Query, State,
    },
    http::{header, Extensions, HeaderMap, StatusCode},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use radlink_config::RemoteAccess;
use radlink_service::audit_sink::{AuditRecord, AuditSink, JsonlFileSink, Rotation, SinkMeta};
use radlink_service::auth::{Action, Auth, Identity};
use radlink_service::http::{boot_id, guard_response};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::config::{Keys, VoiceConfig};
use crate::hub::{Conn, FromApp, Hub, Out, ToApp};
use crate::livekit::{self, LiveKit, Wrong};
use crate::registry::{JoinError, Member, Registry};

const HTML: &str = include_str!("../static/admin.html");
const JS: &str = include_str!("../static/admin.js");
/// Changes only when an older app can no longer work with this server.
const PROTOCOL: &str = "1";
const MAX_BODY: usize = 16 * 1024;
const MAX_MESSAGE: usize = 4096;
/// Radios of one gateway.
const MAX_RADIOS: usize = 16;
/// An app sends one or two messages a second.
const MAX_PER_SECOND: u32 = 20;
const PING: Duration = Duration::from_secs(5);
const SILENT: Duration = Duration::from_secs(15);
const CHECK_ROOMS: Duration = Duration::from_secs(5);
const KEEP_EVENTS: usize = 200;

struct Core {
    hub: Hub,
    lines: HashMap<Conn, mpsc::Sender<Line>>,
    events: VecDeque<Value>,
    last_seen: HashMap<String, Instant>,
    records: u64,
}

enum Line {
    Text(String),
    Close,
}

#[derive(Clone)]
pub struct App {
    config: Arc<VoiceConfig>,
    auth: Arc<Auth>,
    livekit: LiveKit,
    core: Arc<Mutex<Core>>,
    log: std::sync::mpsc::Sender<AuditRecord>,
    log_ok: Arc<AtomicBool>,
    /// Records that are not written yet.
    log_open: Arc<AtomicU64>,
}

struct ApiError(StatusCode, String);
type ApiResult = Result<Json<Value>, ApiError>;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn refused(e: String) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, e)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Writes the audit log on a thread of its own, so a slow disk does not hold up a conversation.
/// What could not be written is tried again; meanwhile the server reports that it is not ready.
fn log_writer(
    mut sink: JsonlFileSink,
    rx: std::sync::mpsc::Receiver<AuditRecord>,
    ok: Arc<AtomicBool>,
    open: Arc<AtomicU64>,
) {
    let mut waiting: Vec<AuditRecord> = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(r) => waiting.push(r),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        waiting.extend(rx.try_iter());
        if waiting.is_empty() {
            continue;
        }
        match sink.write(&waiting) {
            Ok(()) => {
                open.fetch_sub(waiting.len() as u64, Ordering::Relaxed);
                waiting.clear();
                ok.store(true, Ordering::Relaxed);
            }
            Err(e) => {
                if ok.swap(false, Ordering::Relaxed) {
                    eprintln!("the audit log cannot be written: {e}");
                }
            }
        }
    }
}

impl App {
    pub fn new(config: VoiceConfig, keys: Keys) -> Result<Self, Box<dyn Error>> {
        let auth = Auth::new([]);
        auth.watch_file(Path::new(&config.tokens_file))?;
        let registry = Registry::open(Path::new(&config.state_file))?;
        let meta = SinkMeta { gateway: config.name.clone(), boot: boot_id().into() };
        let sink = JsonlFileSink::open(Path::new(&config.audit_file), meta, Rotation::default())
            .map_err(|e| format!("{}: {e}", config.audit_file))?;
        let (log, rx) = std::sync::mpsc::channel();
        let log_ok = Arc::new(AtomicBool::new(true));
        let log_open = Arc::new(AtomicU64::new(0));
        let (ok, open) = (log_ok.clone(), log_open.clone());
        std::thread::Builder::new().name("audit".into()).spawn(move || log_writer(sink, rx, ok, open))?;
        let core = Core {
            hub: Hub::new(registry, Duration::from_secs(config.floor_limit_secs)),
            lines: HashMap::new(),
            events: VecDeque::new(),
            last_seen: HashMap::new(),
            records: 0,
        };
        Ok(Self {
            livekit: LiveKit::new(&config.livekit.api_url, keys),
            config: Arc::new(config),
            auth: Arc::new(auth),
            core: Arc::new(Mutex::new(core)),
            log,
            log_ok,
            log_open,
        })
    }

    fn record(&self, core: &mut Core, kind: &'static str, who: Option<String>, text: String) {
        let ts = radlink_diag::utc_now();
        core.events.push_front(json!({"ts": ts, "text": text, "who": who}));
        core.events.truncate(KEEP_EVENTS);
        core.records += 1;
        let r = AuditRecord { id: core.records, ts, kind, operator: who, event: text, ..Default::default() };
        self.log_open.fetch_add(1, Ordering::Relaxed);
        let _ = self.log.send(r);
    }

    /// Carries out what the hub decided. `by`: the administrator who caused it.
    fn perform(&self, core: &mut Core, out: Vec<Out>, by: Option<&str>) {
        for o in out {
            match o {
                Out::Send(conn, m) => send(core, conn, &m),
                Out::Access { conn, group, may_speak } => {
                    let Some(device) = core.hub.device_of(conn).map(String::from) else { continue };
                    let name = core.hub.registry.device(&device).map_or("", |d| d.name.as_str());
                    let now = livekit::unix_now();
                    let token = livekit::access(self.livekit.keys(), &device, name, &group, may_speak, now);
                    let url = self.config.livekit.public_url.clone();
                    send(core, conn, &ToApp::Access { group, url, token });
                }
                Out::Close(conn) => {
                    if let Some(l) = core.lines.remove(&conn) {
                        let _ = l.try_send(Line::Close);
                    }
                }
                Out::Leave { device, group } => {
                    let lk = self.livekit.clone();
                    // If this fails, the regular check of the rooms finds the device.
                    std::thread::spawn(move || lk.remove(&group, &device));
                }
                Out::Audit { kind, device, text } => self.record(core, kind, by.map(String::from).or(device), text),
            }
        }
    }

    fn authorize(&self, headers: &HeaderMap, action: Action) -> Result<Identity, ApiError> {
        let Some(who) = self.auth.identify(bearer(headers)) else {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid token".into()));
        };
        if who.role < action.min_role() {
            return Err(ApiError(StatusCode::FORBIDDEN, "insufficient role".into()));
        }
        Ok(who)
    }

    fn change(
        &self,
        headers: &HeaderMap,
        f: impl FnOnce(&mut Hub, Instant) -> Result<(Vec<Out>, Value), String>,
    ) -> ApiResult {
        let who = self.authorize(headers, Action::ManageVoice)?;
        let mut core = lock(&self.core);
        let (out, answer) = f(&mut core.hub, Instant::now()).map_err(refused)?;
        self.perform(&mut core, out, Some(&who.label()));
        Ok(Json(answer))
    }

    /// The address that wrong codes are counted for.
    fn address(&self, headers: &HeaderMap, ext: &Extensions) -> String {
        if self.config.network.remote_access == RemoteAccess::BehindTlsProxy {
            // The proxy appends the address it sees; everything before it comes from the client.
            let list = headers.get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok());
            if let Some(a) = list.and_then(|l| l.rsplit(',').next()).map(str::trim).filter(|a| !a.is_empty()) {
                return a.into();
            }
        }
        ext.get::<axum::extract::ConnectInfo<SocketAddr>>().map_or_else(String::new, |c| c.0.ip().to_string())
    }
}

fn bearer(headers: &HeaderMap) -> &str {
    let v = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    v.and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("")
}

fn send(core: &mut Core, conn: Conn, m: &ToApp) {
    let Some(line) = core.lines.get(&conn) else { return };
    let text = serde_json::to_string(m).expect("plain data");
    // A connection that takes nothing for so long is dead; dropping the line ends it.
    if line.try_send(Line::Text(text)).is_err() {
        core.lines.remove(&conn);
    }
}

// ------------------------------------------------------------------- the app

#[derive(Deserialize)]
struct Join {
    code: String,
}

fn not_joined(e: JoinError, wrong_kind: &str) -> ApiError {
    let (status, text) = match e {
        JoinError::Wrong => (StatusCode::FORBIDDEN, "this code is wrong or no longer valid"),
        JoinError::Blocked => (StatusCode::TOO_MANY_REQUESTS, "too many wrong codes; wait 15 minutes"),
        JoinError::Kind => (StatusCode::CONFLICT, wrong_kind),
        JoinError::Failed => (StatusCode::SERVICE_UNAVAILABLE, "the server cannot store this now"),
    };
    ApiError(status, text.into())
}

async fn join(State(app): State<App>, headers: HeaderMap, ext: Extensions, Json(req): Json<Join>) -> ApiResult {
    let address = app.address(&headers, &ext);
    let mut core = lock(&app.core);
    let (id, token) = core
        .hub
        .registry
        .join(&req.code, &address, Instant::now())
        .map_err(|e| not_joined(e, "this code is for a gateway; enter it on the dashboard of the gateway"))?;
    let name = core.hub.registry.device(&id).map(|d| d.name.clone()).unwrap_or_default();
    // A device that joined before with another token has to use the new one.
    let out = core.hub.drop_device(&id, Instant::now());
    app.perform(&mut core, out, None);
    app.record(&mut core, "device", Some(name.clone()), format!("{name} joined with a code"));
    Ok(Json(json!({ "token": token, "device": name, "server": app.config.name })))
}

#[derive(Deserialize)]
struct JoinGateway {
    code: String,
    radios: Vec<JoinRadio>,
}

#[derive(Deserialize)]
struct JoinRadio {
    radio: u8,
    name: String,
}

/// A device and a token for each radio of a gateway.
async fn join_gateway(
    State(app): State<App>,
    headers: HeaderMap,
    ext: Extensions,
    Json(req): Json<JoinGateway>,
) -> ApiResult {
    let radios: Vec<(u8, String)> = req.radios.into_iter().map(|r| (r.radio, r.name)).collect();
    let different: HashSet<u8> = radios.iter().map(|(n, _)| *n).collect();
    if !(1..=MAX_RADIOS).contains(&radios.len()) || different.len() != radios.len() {
        let text = format!("a gateway joins with 1 to {MAX_RADIOS} different radios");
        return Err(ApiError(StatusCode::BAD_REQUEST, text));
    }
    let address = app.address(&headers, &ext);
    let now = Instant::now();
    let mut core = lock(&app.core);
    let made = core
        .hub
        .registry
        .join_gateway(&req.code, &radios, &address, now)
        .map_err(|e| not_joined(e, "this code is for a phone or a single radio; make one for a gateway"))?;
    let mut gateway = String::new();
    let mut answer = Vec::new();
    for (radio, id, token) in made {
        let out = core.hub.drop_device(&id, now);
        app.perform(&mut core, out, None);
        let Some(d) = core.hub.registry.device(&id) else { continue };
        gateway = d.gateway.as_ref().map(|g| g.name.clone()).unwrap_or_default();
        answer.push(json!({ "radio": radio, "device": d.name, "token": token }));
    }
    let text =
        format!("{gateway} joined with a code, {} radio{}", answer.len(), if answer.len() == 1 { "" } else { "s" });
    app.record(&mut core, "device", Some(gateway.clone()), text);
    Ok(Json(json!({ "gateway": gateway, "server": app.config.name, "radios": answer })))
}

#[derive(Deserialize)]
struct Version {
    #[serde(default)]
    v: String,
}

async fn connect(
    State(app): State<App>,
    headers: HeaderMap,
    Query(version): Query<Version>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let device = lock(&app.core).hub.registry.identify(bearer(&headers));
    let device = device.ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "unknown device".into()))?;
    if version.v != PROTOCOL {
        return Err(ApiError(StatusCode::UPGRADE_REQUIRED, "this version of the app does not fit; update it".into()));
    }
    Ok(ws.max_message_size(MAX_MESSAGE).on_upgrade(move |socket| talk(app, device, socket)))
}

async fn talk(app: App, device: String, mut socket: WebSocket) {
    let (tx, mut rx) = mpsc::channel(64);
    let conn = {
        let mut core = lock(&app.core);
        // Removed since the request was checked.
        let Some((conn, out)) = core.hub.connect(&device, Instant::now()) else { return };
        core.lines.insert(conn, tx);
        app.perform(&mut core, out, None);
        conn
    };
    let mut ping = tokio::time::interval(PING);
    let mut heard = Instant::now();
    let mut second = (Instant::now(), 0);
    loop {
        tokio::select! {
            line = rx.recv() => match line {
                Some(Line::Text(t)) => {
                    let sent = tokio::time::timeout(PING, socket.send(Message::Text(t.into()))).await;
                    if !matches!(sent, Ok(Ok(()))) {
                        break;
                    }
                }
                Some(Line::Close) | None => break,
            },
            m = socket.recv() => {
                let Some(Ok(m)) = m else { break };
                heard = Instant::now();
                if second.0.elapsed() >= Duration::from_secs(1) {
                    second = (heard, 0);
                }
                second.1 += 1;
                if second.1 > MAX_PER_SECOND {
                    break;
                }
                match m {
                    Message::Text(t) => if let Some(m) = FromApp::parse(&t) {
                        let mut core = lock(&app.core);
                        let out = core.hub.message(conn, m, Instant::now());
                        app.perform(&mut core, out, None);
                    },
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() > SILENT {
                    break;
                }
                let sent = tokio::time::timeout(PING, socket.send(Message::Ping(Default::default()))).await;
                if !matches!(sent, Ok(Ok(()))) {
                    break;
                }
            }
        }
    }
    {
        let mut core = lock(&app.core);
        core.lines.remove(&conn);
        core.last_seen.insert(device, Instant::now());
        let out = core.hub.disconnect(conn, Instant::now());
        app.perform(&mut core, out, None);
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
}

// ----------------------------------------------------------- the administrator

async fn state(State(app): State<App>, headers: HeaderMap) -> ApiResult {
    app.authorize(&headers, Action::View)?;
    let core = lock(&app.core);
    let (hub, r) = (&core.hub, &core.hub.registry);
    let groups: Vec<Value> = r
        .groups()
        .iter()
        .map(
            |g| json!({"id": g.id, "name": g.name, "online": hub.in_group(&g.id).len(), "speaker": hub.speaker(&g.id)}),
        )
        .collect();
    let devices: Vec<Value> = r
        .devices()
        .iter()
        .map(|d| {
            let on = hub.group_of(&d.id);
            json!({
                "id": d.id, "name": d.name, "gateway": d.gateway.as_ref().map(|g| &g.name), "joined": d.token.is_some(), "online": on.is_some(),
                "group": on.flatten(), "members": d.members,
                "seen_secs_ago": core.last_seen.get(&d.id).map(|t| t.elapsed().as_secs()),
            })
        })
        .collect();
    Ok(Json(json!({
        "name": app.config.name, "version": radlink_service::VERSION, "voice_ok": hub.voice_ok(),
        "audit_ok": app.log_ok.load(Ordering::Relaxed), "groups": groups, "devices": devices,
    })))
}

async fn events(State(app): State<App>, headers: HeaderMap) -> ApiResult {
    app.authorize(&headers, Action::View)?;
    Ok(Json(json!(lock(&app.core).events)))
}

#[derive(Deserialize)]
struct NewDevice {
    name: String,
    groups: Vec<String>,
}

fn noted(text: String) -> Out {
    Out::Audit { kind: "device", device: None, text }
}

async fn add_device(State(app): State<App>, headers: HeaderMap, Json(d): Json<NewDevice>) -> ApiResult {
    app.change(&headers, |hub, _| {
        let id = hub.registry.add_device(&d.name, &d.groups)?;
        Ok((vec![noted(format!("device {} added", d.name.trim()))], json!({ "id": id })))
    })
}

async fn remove_device(State(app): State<App>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> ApiResult {
    app.change(&headers, |hub, now| Ok((hub.remove_device(&id, now)?, json!({}))))
}

/// Percent-encodes everything but letters, digits and `-._~`.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn new_code(State(app): State<App>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> ApiResult {
    let server = encode(&app.config.public_url);
    app.change(&headers, |hub, now| {
        let code = hub.registry.new_code(&id, now)?;
        let link = format!("radlink://join?server={server}&code={code}");
        let qr = qrcode::QrCode::new(&link).map_err(|e| e.to_string())?;
        let dark: Vec<char> =
            qr.to_colors().iter().map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' }).collect();
        let rows: Vec<String> = dark.chunks(qr.width()).map(|r| r.iter().collect()).collect();
        let name = hub.registry.device(&id).map_or("", |d| d.name.as_str());
        let note = noted(format!("a join code was made for {name}"));
        Ok((vec![note], json!({ "code": code, "link": link, "qr": rows })))
    })
}

#[derive(Deserialize)]
struct GatewayCode {
    name: String,
    group: String,
}

async fn new_gateway_code(State(app): State<App>, headers: HeaderMap, Json(g): Json<GatewayCode>) -> ApiResult {
    let server = encode(&app.config.public_url);
    app.change(&headers, |hub, now| {
        let code = hub.registry.new_gateway_code(&g.name, &g.group, now)?;
        let link = format!("radlink://gateway?server={server}&code={code}");
        let note = noted(format!("a join code was made for the gateway {}", g.name.trim()));
        Ok((vec![note], json!({ "code": code, "link": link })))
    })
}

#[derive(Deserialize)]
struct NewGroup {
    name: String,
}

async fn add_group(State(app): State<App>, headers: HeaderMap, Json(g): Json<NewGroup>) -> ApiResult {
    app.change(&headers, |hub, _| {
        let id = hub.registry.add_group(&g.name)?;
        Ok((vec![noted(format!("group {} added", g.name.trim()))], json!({ "id": id })))
    })
}

async fn remove_group(State(app): State<App>, headers: HeaderMap, UrlPath(id): UrlPath<String>) -> ApiResult {
    app.change(&headers, |hub, now| Ok((hub.remove_group(&id, now)?, json!({}))))
}

async fn set_member(
    State(app): State<App>,
    headers: HeaderMap,
    UrlPath((group, device)): UrlPath<(String, String)>,
    Json(m): Json<Member>,
) -> ApiResult {
    app.change(&headers, |hub, now| Ok((hub.set_member(&group, &device, Some(m), now)?, json!({}))))
}

async fn unset_member(
    State(app): State<App>,
    headers: HeaderMap,
    UrlPath((group, device)): UrlPath<(String, String)>,
) -> ApiResult {
    app.change(&headers, |hub, now| Ok((hub.set_member(&group, &device, None, now)?, json!({}))))
}

async fn release(State(app): State<App>, headers: HeaderMap, UrlPath(group): UrlPath<String>) -> ApiResult {
    let who = app.authorize(&headers, Action::Release)?;
    let mut core = lock(&app.core);
    let out = core.hub.release_group(&group, Instant::now());
    app.perform(&mut core, out, Some(&who.label()));
    Ok(Json(json!({})))
}

async fn readyz(State(app): State<App>) -> impl IntoResponse {
    let (voice, log) = (lock(&app.core).hub.voice_ok(), app.log_ok.load(Ordering::Relaxed));
    let status = if voice && log { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(json!({ "livekit": voice, "audit": log })))
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(|| async { Html(HTML) }))
        .route("/admin.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], JS) }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/v1/join", post(join))
        .route("/v1/join-gateway", post(join_gateway))
        .route("/v1/connect", get(connect))
        .route("/api/state", get(state))
        .route("/api/events", get(events))
        .route("/api/devices", post(add_device))
        .route("/api/devices/{id}", delete(remove_device))
        .route("/api/devices/{id}/code", post(new_code))
        .route("/api/gateways/code", post(new_gateway_code))
        .route("/api/groups", post(add_group))
        .route("/api/groups/{id}", delete(remove_group))
        .route("/api/groups/{id}/release", post(release))
        .route("/api/groups/{id}/members/{device}", put(set_member).delete(unset_member))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn(guard_response))
        .with_state(app)
}

// -------------------------------------------------------- the background work

/// One round over all rooms. Something is only acted on if the round before saw it too: a device
/// that has just let go of the button is no intruder.
fn check_rooms(app: &App, before: &HashSet<Wrong>) -> Result<HashSet<Wrong>, String> {
    let mut found = HashSet::new();
    for room in app.livekit.rooms()? {
        if lock(&app.core).hub.registry.group(&room).is_none() {
            // Not ours, or removed. Its members lost their access when the group was removed.
            continue;
        }
        let there = app.livekit.participants(&room)?;
        let core = lock(&app.core);
        found.extend(livekit::wrong_in(&room, &there, &core.hub.in_group(&room), core.hub.speaker(&room)));
    }
    for w in found.intersection(before) {
        let (device, text) = match w {
            Wrong::Stranger { room, device } => {
                app.livekit.remove(room, device)?;
                (device, "was put out of a room it does not belong in")
            }
            Wrong::Sending { room, device, track } => {
                app.livekit.mute(room, device, track)?;
                (device, "sent voice without the floor and was muted")
            }
        };
        let mut core = lock(&app.core);
        let name = core.hub.registry.device(device).map_or_else(|| device.clone(), |d| d.name.clone());
        app.record(&mut core, "voice", Some(name.clone()), format!("{name} {text}"));
    }
    Ok(found)
}

async fn watch_rooms(app: App) {
    let (mut seen, mut failures) = (HashSet::new(), 0);
    loop {
        let (a, s) = (app.clone(), std::mem::take(&mut seen));
        let result = tokio::task::spawn_blocking(move || check_rooms(&a, &s)).await;
        let result = result.unwrap_or_else(|e| Err(e.to_string()));
        failures = if result.is_ok() { 0 } else { failures + 1 };
        let was = lock(&app.core).hub.voice_ok();
        // One failed round may be a hiccup.
        let ok = if was { failures < 2 } else { failures == 0 };
        if ok != was {
            let text = match &result {
                Err(e) => format!("LiveKit does not work, nobody can speak: {e}"),
                Ok(_) => "LiveKit works".into(),
            };
            eprintln!("{text}");
            let mut core = lock(&app.core);
            let out = core.hub.set_voice_ok(ok, Instant::now());
            app.perform(&mut core, out, None);
            app.record(&mut core, "system", None, text);
        }
        seen = result.unwrap_or_default();
        tokio::time::sleep(CHECK_ROOMS).await;
    }
}

pub async fn run(
    app: App,
    listener: tokio::net::TcpListener,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    app.record(&mut lock(&app.core), "system", None, "voice server started".into());
    let a = app.clone();
    let ticks = tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(200));
        loop {
            iv.tick().await;
            let mut core = lock(&a.core);
            let out = core.hub.tick(Instant::now());
            a.perform(&mut core, out, None);
        }
    });
    let a = app.clone();
    let tokens = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let text = match a.auth.reload_file() {
                Some(Ok(n)) => format!("token file reloaded, {n} credentials"),
                Some(Err(e)) => format!("token file rejected, previous credentials stay valid: {e}"),
                None => continue,
            };
            eprintln!("{text}");
            a.record(&mut lock(&a.core), "system", None, text);
        }
    });
    let rooms = tokio::spawn(watch_rooms(app.clone()));
    let service = router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    // Open connections of apps would keep a graceful stop waiting for ever.
    let result = tokio::select! {
        r = async { axum::serve(listener, service).await } => r,
        () = stop => Ok(()),
    };
    for t in [ticks, tokens, rooms] {
        t.abort();
    }
    {
        // Ends and records what is being said right now.
        let mut core = lock(&app.core);
        let out = core.hub.set_voice_ok(false, Instant::now());
        app.perform(&mut core, out, None);
        app.record(&mut core, "system", None, "voice server stopped".into());
    }
    for _ in 0..20 {
        if app.log_open.load(Ordering::Relaxed) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;
    use crate::livekit::tests::keys;
    use axum::body::Body;
    use axum::http::Request;
    use futures_util::{SinkExt, StreamExt};
    use http_body_util::BodyExt;
    use radlink_service::auth::hash_token;
    use radlink_service::testing::{tmp, write_file, TempDir};
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message as Ws};
    use tower::ServiceExt;

    const ADMIN: &str = "admin-token-for-tests";
    const OPERATOR: &str = "operator-token-for-tests";

    fn app(name: &str, livekit: &str, proxy: bool) -> (TempDir, App) {
        let d = tmp(&format!("voice-{name}"));
        let file = |n: &str| d.0.join(n).display().to_string();
        let tokens = format!("admin dewi {}\noperator budi {}\n", hash_token(ADMIN), hash_token(OPERATOR));
        write_file(&d.0.join("tokens"), &tokens);
        let mut c = config::parse(include_str!("../../../configs/voice.example.toml")).unwrap();
        (c.state_file, c.audit_file, c.tokens_file) = (file("state.json"), file("audit.jsonl"), file("tokens"));
        c.livekit.api_url = livekit.into();
        if proxy {
            c.network.remote_access = RemoteAccess::BehindTlsProxy;
        }
        let app = App::new(c, keys()).unwrap();
        (d, app)
    }

    async fn call(app: &App, method: &str, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        call_from(app, method, path, token, body, "").await
    }

    async fn call_from(
        app: &App,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
        from: &str,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-forwarded-for", from)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = router(app.clone()).oneshot(req).await.unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Adds a group if needed and a device in it; returns the ids and the token of the device.
    async fn device(app: &App, name: &str) -> (String, String, String) {
        let state = call(app, "GET", "/api/state", ADMIN, Value::Null).await.1;
        let group = match state["groups"][0]["id"].as_str() {
            Some(g) => g.to_string(),
            None => call(app, "POST", "/api/groups", ADMIN, json!({"name": "Operations"})).await.1["id"]
                .as_str()
                .unwrap()
                .into(),
        };
        let (s, v) = call(app, "POST", "/api/devices", ADMIN, json!({"name": name, "groups": [group]})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let id = v["id"].as_str().unwrap().to_string();
        let (_, code) = call(app, "POST", &format!("/api/devices/{id}/code"), ADMIN, json!({})).await;
        let (s, v) = call(app, "POST", "/v1/join", "", json!({"code": code["code"]})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        (group, id, v["token"].as_str().unwrap().into())
    }

    #[tokio::test]
    async fn every_api_path_needs_a_token_and_changes_need_an_administrator() {
        let (_d, app) = app("auth", "http://127.0.0.1:9", false);
        let (g, d, device_token) = device(&app, "Post 3").await;
        let member = json!({"may_speak": true});
        let admin = [
            ("POST", "/api/devices".to_string(), json!({"name": "x", "groups": []})),
            ("POST", format!("/api/devices/{d}/code"), json!({})),
            ("POST", "/api/groups".to_string(), json!({"name": "x"})),
            ("POST", "/api/gateways/code".to_string(), json!({"name": "Site 1", "group": g})),
            ("PUT", format!("/api/groups/{g}/members/{d}"), member),
            ("DELETE", format!("/api/groups/{g}/members/{d}"), json!({})),
            ("DELETE", format!("/api/devices/{d}"), json!({})),
            ("DELETE", format!("/api/groups/{g}"), json!({})),
        ];
        for (m, p, b) in &admin {
            assert_eq!(call(&app, m, p, "wrong", b.clone()).await.0, StatusCode::UNAUTHORIZED, "{m} {p}");
            assert_eq!(call(&app, m, p, &device_token, b.clone()).await.0, StatusCode::UNAUTHORIZED, "{m} {p}");
            assert_eq!(call(&app, m, p, OPERATOR, b.clone()).await.0, StatusCode::FORBIDDEN, "{m} {p}");
        }
        for (m, p) in
            [("GET", "/api/state".into()), ("GET", "/api/events".into()), ("POST", format!("/api/groups/{g}/release"))]
        {
            assert_eq!(call(&app, m, &p, "", json!({})).await.0, StatusCode::UNAUTHORIZED, "{m} {p}");
            assert_eq!(call(&app, m, &p, OPERATOR, json!({})).await.0, StatusCode::OK, "{m} {p}");
        }
        for (m, p, b) in admin {
            assert_eq!(call(&app, m, &p, ADMIN, b).await.0, StatusCode::OK, "{m} {p}");
        }
    }

    #[tokio::test]
    async fn the_state_shows_no_secret() {
        let (_d, app) = app("secret", "http://127.0.0.1:9", false);
        let (_, _, token) = device(&app, "Post 3").await;
        let (_, v) = call(&app, "GET", "/api/state", OPERATOR, Value::Null).await;
        let text = v.to_string();
        assert!(text.contains("Post 3") && !text.contains(&token) && !text.contains(&hash_token(&token)), "{text}");
    }

    #[tokio::test]
    async fn the_code_comes_with_a_link_for_the_app() {
        let (_d, app) = app("link", "http://127.0.0.1:9", false);
        let (_, id, _) = device(&app, "Post 3").await;
        let (_, v) = call(&app, "POST", &format!("/api/devices/{id}/code"), ADMIN, json!({})).await;
        let code = v["code"].as_str().unwrap();
        assert_eq!(v["link"], format!("radlink://join?server=https%3A%2F%2Fvoice.example.org&code={code}"));
        let rows = v["qr"].as_array().unwrap();
        assert!(rows.len() >= 21 && rows.iter().all(|r| r.as_str().unwrap().len() == rows.len()));
    }

    #[tokio::test]
    async fn a_gateway_joins_with_all_its_radios() {
        let (d, app) = app("gateway", "http://127.0.0.1:9", false);
        let (group, phone, _) = device(&app, "Post 3").await;
        let (s, v) = call(&app, "POST", "/api/gateways/code", ADMIN, json!({"name": "Site 1", "group": group})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let code = v["code"].as_str().unwrap().to_string();
        assert_eq!(v["link"], format!("radlink://gateway?server=https%3A%2F%2Fvoice.example.org&code={code}"));

        let radios = |n: std::ops::RangeInclusive<u8>| -> Vec<Value> {
            n.map(|n| json!({"radio": n, "name": format!("Radio {n}")})).collect()
        };
        let mut twice = radios(1..=2);
        twice[1]["radio"] = json!(1);
        for bad in [json!([]), json!(radios(1..=17)), json!(twice)] {
            let (s, v) = call(&app, "POST", "/v1/join-gateway", "", json!({"code": code, "radios": bad})).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        }
        let (s, v) = call(&app, "POST", "/v1/join", "", json!({"code": code})).await;
        assert!(s == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("gateway"), "{v}");
        let for_phone = call(&app, "POST", &format!("/api/devices/{phone}/code"), ADMIN, json!({})).await.1;
        let body = json!({"code": for_phone["code"], "radios": radios(1..=1)});
        let (s, v) = call(&app, "POST", "/v1/join-gateway", "", body).await;
        assert!(s == StatusCode::CONFLICT && v["error"].as_str().unwrap().contains("phone"), "{v}");

        let body = json!({"code": code, "radios": radios(1..=2)});
        let (s, v) = call(&app, "POST", "/v1/join-gateway", "", body.clone()).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!((&v["gateway"], v["radios"].as_array().unwrap().len()), (&json!("Site 1"), 2));
        assert_eq!((&v["radios"][1]["radio"], &v["radios"][1]["device"]), (&json!(2), &json!("Site 1 Radio 2")));
        let token = v["radios"][1]["token"].as_str().unwrap().to_string();
        assert_eq!(call(&app, "POST", "/v1/join-gateway", "", body).await.0, StatusCode::FORBIDDEN);

        let state = call(&app, "GET", "/api/state", OPERATOR, Value::Null).await.1;
        let of: Vec<&Value> = state["devices"].as_array().unwrap().iter().map(|d| &d["gateway"]).collect();
        assert_eq!(of, [&Value::Null, &json!("Site 1"), &json!("Site 1")]);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        run(app, l, tokio::time::sleep(Duration::from_millis(100))).await.unwrap();
        let log = std::fs::read_to_string(d.0.join("audit.jsonl")).unwrap();
        for text in ["a join code was made for the gateway Site 1", "Site 1 joined with a code, 2 radios"] {
            assert!(log.contains(text), "{text}: {log}");
        }
        assert!(!log.contains(&token) && !log.contains(&code));
    }

    #[tokio::test]
    async fn a_gateway_that_joins_again_drops_its_old_connections() {
        let (_d, app) = app("gateway-again", "http://127.0.0.1:9", false);
        let (group, _, _) = device(&app, "Post 3").await;
        let join = async || {
            let v = call(&app, "POST", "/api/gateways/code", ADMIN, json!({"name": "Site 1", "group": group})).await.1;
            let body = json!({"code": v["code"], "radios": [{"radio": 1, "name": "VHF"}]});
            let v = call(&app, "POST", "/v1/join-gateway", "", body).await.1;
            v["radios"][0]["token"].as_str().unwrap().to_string()
        };
        let first = join().await;
        let addr = start(&app).await;
        let mut old = connect(addr, &first, "1").await.unwrap();
        next(&mut old, "welcome").await;
        let second = join().await;
        closed(&mut old, 2).await;
        assert_eq!(connect(addr, &first, "1").await.err(), Some(401));
        assert!(connect(addr, &second, "1").await.is_ok());
    }

    #[tokio::test]
    async fn wrong_codes_are_counted_by_the_address_the_proxy_reports() {
        let bad = json!({"code": "AAAAAAAA"});
        let (_d, app1) = app("proxy", "http://127.0.0.1:9", true);
        for _ in 0..5 {
            // Only the last address was written by the proxy; the client can invent the others.
            let (s, _) = call_from(&app1, "POST", "/v1/join", "", bad.clone(), "1.1.1.1, 9.9.9.9").await;
            assert_eq!(s, StatusCode::FORBIDDEN);
        }
        let (s, _) = call_from(&app1, "POST", "/v1/join", "", bad.clone(), "2.2.2.2, 9.9.9.9").await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
        let (s, _) = call_from(&app1, "POST", "/v1/join", "", bad.clone(), "9.9.9.9, 3.3.3.3").await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (_d, app2) = app("noproxy", "http://127.0.0.1:9", false);
        for i in 0..5 {
            call_from(&app2, "POST", "/v1/join", "", bad.clone(), &format!("5.5.5.{i}")).await;
        }
        let (s, _) = call_from(&app2, "POST", "/v1/join", "", bad, "6.6.6.6").await;
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "without a proxy the header is an invention");
    }

    // ------------------------------------------------------------ over real connections

    type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    async fn start(app: &App) -> SocketAddr {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(run(app.clone(), l, std::future::pending()));
        addr
    }

    async fn connect(addr: SocketAddr, token: &str, version: &str) -> Result<Socket, u16> {
        let mut r = format!("ws://{addr}/v1/connect?v={version}").into_client_request().unwrap();
        r.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
        match tokio_tungstenite::connect_async(r).await {
            Ok((s, _)) => Ok(s),
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("{e}"),
        }
    }

    /// The next message of a type; others are skipped.
    async fn next(s: &mut Socket, kind: &str) -> Value {
        let find = async {
            loop {
                if let Ws::Text(t) = s.next().await.expect("open").expect("no error") {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == kind {
                        return v;
                    }
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(8), find).await.unwrap_or_else(|_| panic!("no {kind}"))
    }
    async fn say(s: &mut Socket, v: Value) {
        s.send(Ws::Text(v.to_string().into())).await.unwrap();
    }
    async fn closed(s: &mut Socket, secs: u64) {
        let end = async { while let Some(Ok(_)) = s.next().await {} };
        tokio::time::timeout(Duration::from_secs(secs), end).await.expect("the connection must end");
    }

    #[tokio::test]
    async fn only_a_known_device_with_a_known_version_can_connect() {
        let (_d, app) = app("ws", "http://127.0.0.1:9", false);
        let (_, _, token) = device(&app, "Post 3").await;
        let addr = start(&app).await;
        assert_eq!(connect(addr, "wrong", "1").await.err(), Some(401));
        assert_eq!(connect(addr, ADMIN, "1").await.err(), Some(401));
        assert_eq!(connect(addr, &token, "2").await.err(), Some(426));
        let mut s = connect(addr, &token, "1").await.unwrap();
        assert_eq!(next(&mut s, "welcome").await["device"], "Post 3");
        say(&mut s, json!({"type": "from the future"})).await;
        say(&mut s, json!({"type": "floor_request", "id": 1})).await;
        assert_eq!(next(&mut s, "denied").await["reason"], "no_group", "the unknown message did no harm");
    }

    #[tokio::test]
    async fn a_flood_of_messages_ends_the_connection() {
        let (_d, app) = app("flood", "http://127.0.0.1:9", false);
        let (_, _, token) = device(&app, "Post 3").await;
        let mut s = connect(start(&app).await, &token, "1").await.unwrap();
        for i in 0..500 {
            if s.send(Ws::Text(json!({"type": "floor_renew", "id": i}).to_string().into())).await.is_err() {
                break;
            }
        }
        closed(&mut s, 5).await;
    }

    #[tokio::test]
    async fn stopping_writes_the_whole_audit_log() {
        let (d, app) = app("stop", "http://127.0.0.1:9", false);
        device(&app, "Post 3").await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        run(app, l, tokio::time::sleep(Duration::from_millis(100))).await.unwrap();
        let log = std::fs::read_to_string(d.0.join("audit.jsonl")).unwrap();
        for text in ["device Post 3 added", "Post 3 joined with a code", "voice server started", "voice server stopped"]
        {
            assert!(log.contains(text), "{text}: {log}");
        }
        radlink_service::audit_sink::verify(&d.0.join("audit.jsonl")).unwrap();
    }

    /// LiveKit started with the keys of the tests; see the workflow.
    fn real_livekit() -> Option<String> {
        let url = std::env::var("RADLINK_TEST_LIVEKIT").ok();
        if url.is_none() {
            eprintln!("skipped: RADLINK_TEST_LIVEKIT is not set");
        }
        url
    }

    async fn enter_room(livekit: &str, access: &Value) -> Result<Socket, u16> {
        let url = format!(
            "{}/rtc?protocol=15&access_token={}",
            livekit.replace("http", "ws"),
            access["token"].as_str().unwrap()
        );
        match tokio_tungstenite::connect_async(url).await {
            Ok((mut s, _)) => {
                s.next().await.unwrap().unwrap();
                Ok(s)
            }
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
            Err(e) => panic!("{e}"),
        }
    }

    #[tokio::test]
    async fn devices_join_and_talk_and_a_removed_one_is_out() {
        let Some(lk) = real_livekit() else { return };
        let (_d, app) = app("talk", &lk, false);
        let ((g, a, ta), (_, _, tb)) = (device(&app, "a").await, device(&app, "b").await);
        let addr = start(&app).await;
        let (mut wa, mut wb) = (connect(addr, &ta, "1").await.unwrap(), connect(addr, &tb, "1").await.unwrap());
        for s in [&mut wa, &mut wb] {
            say(s, json!({"type": "select", "group": g})).await;
        }
        let access = next(&mut wa, "access").await;
        assert_eq!(access["url"], "wss://live.example.org");
        let mut room = enter_room(&lk, &access).await.unwrap();
        // The first check of LiveKit may still be running.
        for id in 1.. {
            say(&mut wa, json!({"type": "floor_request", "id": id})).await;
            let v = tokio::select! { v = next(&mut wa, "granted") => v, _ = tokio::time::sleep(Duration::from_millis(500)) => Value::Null };
            if v["limit_secs"] == 60 {
                break;
            }
            assert!(id < 12, "the floor is never granted");
        }
        while next(&mut wb, "floor").await["holder"]["name"] != "a" {}

        assert_eq!(call(&app, "DELETE", &format!("/api/devices/{a}"), ADMIN, json!({})).await.0, StatusCode::OK);
        next(&mut wa, "removed").await;
        closed(&mut wa, 5).await;
        assert!(next(&mut wb, "floor").await["holder"].is_null());
        closed(&mut room, 8).await;
        assert_eq!(connect(addr, &ta, "1").await.err(), Some(401));
        let again = enter_room(&lk, &access).await;
        assert!(again.is_err(), "the earlier access must not work any more");
    }

    #[tokio::test]
    async fn a_stranger_is_put_out_of_the_room() {
        let Some(lk) = real_livekit() else { return };
        let (_d, app) = app("stranger", &lk, false);
        let (g, _, _) = device(&app, "a").await;
        start(&app).await;
        let token = livekit::access(&keys(), "d-unknown", "x", &g, true, livekit::unix_now());
        let mut room = enter_room(&lk, &json!({"token": token})).await.unwrap();
        closed(&mut room, 20).await;
    }

    #[tokio::test]
    async fn silence_on_the_line_frees_the_floor() {
        let Some(lk) = real_livekit() else { return };
        let (_d, app) = app("silence", &lk, false);
        let ((g, _, ta), (_, _, tb)) = (device(&app, "a").await, device(&app, "b").await);
        let addr = start(&app).await;
        let (mut wa, mut wb) = (connect(addr, &ta, "1").await.unwrap(), connect(addr, &tb, "1").await.unwrap());
        for s in [&mut wa, &mut wb] {
            say(s, json!({"type": "select", "group": g})).await;
        }
        while !lock(&app.core).hub.voice_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        say(&mut wa, json!({"type": "floor_request", "id": 1})).await;
        next(&mut wa, "granted").await;
        let t = Instant::now();
        while !next(&mut wb, "floor").await["holder"].is_null() || t.elapsed() < Duration::from_secs(1) {}
        let waited = t.elapsed();
        assert!((2900..4000).contains(&waited.as_millis()), "{waited:?}");
    }
}
