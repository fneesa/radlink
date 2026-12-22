//! `--central`: one overview of several gateways.
//!
//! It talks only to the PostgreSQL that the gateways report to, never to a gateway. So no gateway
//! needs an open port, and nothing here can key a radio: it shows what gateways reported, notices
//! when one stops reporting, and stores configuration proposals.

use std::collections::HashMap;
use std::error::Error;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{DefaultBodyLimit, Path as UrlPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    middleware,
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use radlink_config::{CentralConfig, RemoteAccess};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_postgres::Client;

use crate::alert::{self, Watch};
use crate::archive::{self, Res};
use crate::proposal::{self, Proposal};
use crate::{ApiError, ApiResult};
use radlink_service::auth::{Action, Auth, Identity};

const HTML: &str = include_str!("../static/central.html");
const JS: &str = include_str!("../static/central.js");
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// Checking the archive reads all of it.
const INTEGRITY_EVERY: Duration = Duration::from_secs(3600);
const MAX_CONFIG: usize = 64 * 1024;
const MAX_NOTE: usize = 500;

#[derive(Clone)]
struct App {
    config: Arc<CentralConfig>,
    auth: Arc<Auth>,
    db: Arc<tokio::sync::Mutex<Option<Arc<Client>>>>,
    /// Gateways with a damaged archive and the number of problems, from the last check.
    problems: Arc<Mutex<HashMap<String, i64>>>,
}

fn unavailable(e: &(dyn Error + 'static)) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("database: {}", archive::describe(e)))
}

struct Gateway {
    name: String,
    version: String,
    seen_secs: f64,
    status: Option<Value>,
    config: Option<String>,
    proposal: Option<(Proposal, String)>,
}

impl App {
    async fn client(&self) -> Res<Arc<Client>> {
        let mut slot = self.db.lock().await;
        if let Some(c) = slot.as_ref().filter(|c| !c.is_closed()) {
            return Ok(c.clone());
        }
        let c = archive::connect(&self.config.database).await?;
        archive::step(archive::check_schema(&c)).await?;
        let c = Arc::new(c);
        *slot = Some(c.clone());
        Ok(c)
    }

    /// Runs one piece of work. A database that does not answer gets a new connection next time.
    async fn ask<T, F: Future<Output = Res<T>>>(&self, f: impl FnOnce(Arc<Client>) -> F) -> Res<T> {
        let c = self.client().await?;
        let result = archive::step(f(c.clone())).await;
        if result.as_ref().is_err_and(|e| !e.is::<tokio_postgres::Error>()) || c.is_closed() {
            self.db.lock().await.take();
        }
        result
    }

    async fn gateways(&self) -> Res<Vec<Gateway>> {
        self.ask(|db| async move { gateways(&db).await }).await
    }

    fn online(&self, g: &Gateway) -> bool {
        g.seen_secs <= f64::from(self.config.offline_after_secs)
    }

    fn problems_of(&self, gateway: &str) -> i64 {
        crate::lock(&self.problems).get(gateway).copied().unwrap_or(0)
    }

    /// What is wrong with a gateway: a short key that changes only with the kind of problem, and a text.
    fn trouble(&self, g: &Gateway) -> Option<(String, String)> {
        let damaged = self.problems_of(&g.name);
        let mut found: Vec<(String, String)> = Vec::new();
        if !self.online(g) {
            let text = format!("offline, no report for more than {} s", self.config.offline_after_secs);
            found.push(("offline".into(), text));
        } else {
            match g.status.as_ref().map(|s| &s["health"]) {
                Some(h) if h["ready"] != true => match failing(h) {
                    v if v.is_empty() => found.push(("not ready".into(), "not ready".into())),
                    v => found.extend(v),
                },
                _ => {}
            }
        }
        if damaged > 0 {
            found.push(("archive".into(), format!("{damaged} audit records were modified or are missing")));
        }
        let (keys, texts): (Vec<_>, Vec<_>) = found.into_iter().unzip();
        (!keys.is_empty()).then(|| (keys.join(","), texts.join("; ")))
    }
}

/// The subsystems that are not well, from the `health` part of a gateway's status.
pub fn failing(health: &Value) -> Vec<(String, String)> {
    let all = health["subsystems"].as_object();
    all.into_iter()
        .flatten()
        .filter(|(_, c)| c["ok"] != true)
        .map(|(k, c)| (k.clone(), format!("{k}: {}", c["detail"].as_str().unwrap_or("not ready"))))
        .collect()
}

const TIME: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS"Z"'"#;

async fn gateways(db: &Client) -> Res<Vec<Gateway>> {
    let sql = format!(
        "SELECT g.gateway, g.version, extract(epoch FROM now() - g.last_seen)::float8, g.status::text, c.toml,
                p.author, p.note, p.base_sha256, p.toml, to_char(p.created AT TIME ZONE 'UTC', {TIME})
         FROM radlink.gateways g
         LEFT JOIN LATERAL (SELECT toml FROM radlink.config_history h
                            WHERE h.gateway = g.gateway ORDER BY id DESC LIMIT 1) c ON true
         LEFT JOIN LATERAL (SELECT * FROM radlink.config_proposals q
                            WHERE q.gateway = g.gateway ORDER BY id DESC LIMIT 1) p ON true
         ORDER BY g.gateway"
    );
    let rows = db.query(&sql, &[]).await?;
    let read = |r: &tokio_postgres::Row| {
        let status: Option<String> = r.get(3);
        let proposal = r
            .get::<_, Option<String>>(8)
            .map(|toml| (Proposal { author: r.get(5), note: r.get(6), base_sha256: r.get(7), toml }, r.get(9)));
        Gateway {
            name: r.get(0),
            version: r.get(1),
            seen_secs: r.get(2),
            status: status.and_then(|s| serde_json::from_str(&s).ok()),
            config: r.get(4),
            proposal,
        }
    };
    Ok(rows.iter().map(read).collect())
}

fn authorize(app: &App, headers: &HeaderMap, action: Action) -> Result<Identity, ApiError> {
    let token = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    let token = token.and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("");
    let who = app.auth.identify(token).ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid token".into()))?;
    if who.role < action.min_role() {
        return Err(ApiError(StatusCode::FORBIDDEN, "insufficient role".into()));
    }
    Ok(who)
}

async fn list(State(app): State<App>, headers: HeaderMap) -> ApiResult {
    authorize(&app, &headers, Action::View)?;
    let all = app.gateways().await.map_err(|e| unavailable(&*e))?;
    let rows: Vec<Value> = all
        .iter()
        .map(|g| {
            let proposal = g.proposal.as_ref().map(|(p, created)| {
                let state = p.state(g.config.as_deref().unwrap_or(""));
                json!({ "author": p.author, "note": p.note, "created": created, "state": state.text() })
            });
            json!({
                "gateway": g.name, "version": g.version, "online": app.online(g),
                "seen_secs_ago": g.seen_secs.max(0.0).round(), "status": g.status, "proposal": proposal,
                "trouble": app.trouble(g).map(|(_, text)| text), "audit_problems": app.problems_of(&g.name),
            })
        })
        .collect();
    Ok(Json(json!(rows)))
}

#[derive(Deserialize)]
struct EventQuery {
    gateway: Option<String>,
    /// Everything instead of only incidents.
    #[serde(default)]
    all: bool,
}

async fn events(State(app): State<App>, headers: HeaderMap, Query(q): Query<EventQuery>) -> ApiResult {
    authorize(&app, &headers, Action::View)?;
    let sql = format!(
        "SELECT gateway, to_char(ts AT TIME ZONE 'UTC', {TIME}), radio, kind, event FROM radlink.audit_records
         WHERE ($1::text IS NULL OR gateway = $1) AND ($2 OR kind <> ALL ($3)) ORDER BY ts DESC, id DESC LIMIT 200"
    );
    let rows = app
        .ask(|db| async move { Ok(db.query(&sql, &[&q.gateway, &q.all, &crate::NO_INCIDENT]).await?) })
        .await
        .map_err(|e| unavailable(&*e))?;
    let read = |r: &tokio_postgres::Row| {
        json!({ "gateway": r.get::<_, String>(0), "ts": r.get::<_, String>(1), "radio": r.get::<_, Option<i16>>(2),
                "kind": r.get::<_, String>(3), "event": r.get::<_, String>(4) })
    };
    Ok(Json(rows.iter().map(read).collect()))
}

/// The configuration a gateway runs with, and since when it ran with which.
async fn config(State(app): State<App>, headers: HeaderMap, UrlPath(gateway): UrlPath<String>) -> ApiResult {
    authorize(&app, &headers, Action::ReadConfig)?;
    let sql = format!(
        "SELECT to_char(since AT TIME ZONE 'UTC', {TIME}), toml FROM radlink.config_history
         WHERE gateway = $1 ORDER BY id DESC LIMIT 20"
    );
    let rows =
        app.ask(|db| async move { Ok(db.query(&sql, &[&gateway]).await?) }).await.map_err(|e| unavailable(&*e))?;
    let all: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    let (_, now) = all.first().ok_or(ApiError(StatusCode::NOT_FOUND, "unknown gateway".into()))?;
    let history: Vec<Value> = all.iter().map(|(since, toml)| json!({ "since": since, "toml": toml })).collect();
    Ok(Json(json!({ "toml": now, "sha256": proposal::sha256(now), "history": history })))
}

#[derive(Deserialize)]
struct ProposeReq {
    /// From `config`: what the author was looking at.
    base_sha256: String,
    toml: String,
    #[serde(default)]
    note: String,
}

async fn propose(
    State(app): State<App>,
    headers: HeaderMap,
    UrlPath(gateway): UrlPath<String>,
    Json(req): Json<ProposeReq>,
) -> ApiResult {
    let who = authorize(&app, &headers, Action::ProposeConfig)?;
    if !app.auth.allow(&who.label(), Instant::now()) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "too many requests".into()));
    }
    if req.toml.len() > MAX_CONFIG || req.note.len() > MAX_NOTE {
        return Err(ApiError(StatusCode::PAYLOAD_TOO_LARGE, "the configuration or note is too long".into()));
    }
    let all = app.gateways().await.map_err(|e| unavailable(&*e))?;
    let current = all.into_iter().find(|g| g.name == gateway).and_then(|g| g.config);
    let current = current.ok_or(ApiError(StatusCode::NOT_FOUND, "unknown gateway".into()))?;
    if proposal::sha256(&current) != req.base_sha256 {
        let m = "the gateway's configuration has changed in the meantime; load it again";
        return Err(ApiError(StatusCode::CONFLICT, m.into()));
    }
    let toml = proposal::check(&current, &req.toml).map_err(|m| ApiError(StatusCode::BAD_REQUEST, m))?;
    if toml == current {
        return Err(ApiError(StatusCode::BAD_REQUEST, "this changes nothing".into()));
    }
    let (author, note) = (who.label(), req.note.replace('\0', ""));
    let sql = "INSERT INTO radlink.config_proposals (gateway, author, note, base_sha256, toml)
               VALUES ($1, $2, $3, $4, $5)";
    app.ask(|db| async move { Ok(db.execute(sql, &[&gateway, &author, &note, &req.base_sha256, &toml]).await?) })
        .await
        .map_err(|e| unavailable(&*e))?;
    Ok(Json(json!({ "ok": true, "applied": false })))
}

async fn readyz(State(app): State<App>) -> impl IntoResponse {
    match app.ask(|db| async move { Ok(db.query_one("SELECT 1", &[]).await?) }).await {
        Ok(_) => (StatusCode::OK, "ready"),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "the database is not available"),
    }
}

fn router(app: App) -> Router {
    Router::new()
        .route("/", get(|| async { Html(HTML) }))
        .route("/central.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], JS) }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/api/gateways", get(list))
        .route("/api/gateways/{gateway}/config", get(config))
        .route("/api/gateways/{gateway}/proposal", post(propose))
        .route("/api/events", get(events))
        .layer(DefaultBodyLimit::max(crate::MAX_BODY))
        .layer(middleware::from_fn(radlink_service::http::guard_response))
        .with_state(app)
}

/// Compares each gateway with what people were told last and returns the new messages.
fn messages(
    app: &App,
    watches: &mut HashMap<String, Watch>,
    now: Instant,
    seen: Result<&[Gateway], &str>,
) -> Vec<String> {
    let mut out = Vec::new();
    // The empty name cannot be a gateway's: it stands for the database.
    let down = seen.err().map(str::to_string);
    if watches.entry(String::new()).or_default().changed(now, down.as_ref().map(|_| "database".into())) {
        out.push(match down {
            Some(e) => format!("RADLINK central: the database is not available, gateways are not watched: {e}"),
            None => "RADLINK central: the database is available again".into(),
        });
    }
    for g in seen.unwrap_or_default() {
        let trouble = app.trouble(g);
        let (key, text) = trouble.unzip();
        if watches.entry(g.name.clone()).or_default().changed(now, key) {
            out.push(match text {
                Some(t) => format!("RADLINK {}: {t}", g.name),
                None => format!("RADLINK {}: working again", g.name),
            });
        }
    }
    out
}

async fn watch(app: App, tell: impl Fn(String)) {
    let mut watches = HashMap::new();
    let mut checked: Option<Instant> = None;
    loop {
        if checked.is_none_or(|t| t.elapsed() >= INTEGRITY_EVERY) {
            let sql = "SELECT gateway, count(*) FROM radlink.audit_problems GROUP BY gateway";
            if let Ok(rows) = app.ask(|db| async move { Ok(db.query(sql, &[]).await?) }).await {
                *crate::lock(&app.problems) = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
                checked = Some(Instant::now());
            }
        }
        let seen = app.gateways().await.map_err(|e| archive::describe(&*e));
        for m in messages(&app, &mut watches, Instant::now(), seen.as_deref().map_err(String::as_str)) {
            tell(m);
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

pub fn load(path: &Path) -> Result<CentralConfig, String> {
    let shown = path.display();
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {shown}: {e} (copy central.example.toml and adjust it)"))?;
    radlink_config::parse_central(&text).map_err(|e| format!("{shown}: {e}"))
}

pub async fn serve(
    path: &Path,
    addr: SocketAddr,
    stop: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn Error>> {
    let config = load(path)?;
    radlink_service::http::check_bind(addr, config.network.remote_access == RemoteAccess::BehindTlsProxy)?;
    let auth = Auth::new([]);
    auth.watch_file(Path::new(&config.tokens_file))?;
    let alerts = config.alerts.as_ref().map(|a| alert::Target::load(a, "central")).transpose()?.map(alert::sender);
    let app =
        App { config: Arc::new(config), auth: Arc::new(auth), db: Default::default(), problems: Default::default() };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("RADLINK central overview at http://{addr}");

    let a = app.auth.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            match a.reload_file() {
                Some(Ok(n)) => eprintln!("token file reloaded, {n} credentials"),
                Some(Err(e)) => eprintln!("token file rejected, previous credentials stay valid: {e}"),
                None => {}
            }
        }
    });
    tokio::spawn(watch(app.clone(), move |m| {
        eprintln!("{m}");
        if let Some(a) = &alerts {
            let _ = a.send(m);
        }
    }));
    let server = axum::serve(listener, router(app)).with_graceful_shutdown(stop);
    Ok(server.await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use radlink_service::auth::hash_token;
    use tower::ServiceExt;

    const ADMIN: &str = "central-admin-0123456789";
    const OPER: &str = "central-operator-0123456789";

    fn app() -> App {
        let config = radlink_config::parse_central(include_str!("../../../configs/central.example.toml")).unwrap();
        let d = radlink_service::testing::tmp("central-auth");
        let f = d.0.join("tokens");
        let text = format!("admin dewi {}\noperator budi {}\n", hash_token(ADMIN), hash_token(OPER));
        radlink_service::testing::write_file(&f, &text);
        let auth = Auth::new([]);
        auth.watch_file(&f).unwrap();
        App { config: Arc::new(config), auth: Arc::new(auth), db: Default::default(), problems: Default::default() }
    }

    fn gateway(name: &str, seen_secs: f64, audio_ok: bool) -> Gateway {
        let status = json!({ "health": { "ready": audio_ok, "subsystems": {
            "ptt": { "ok": true, "detail": "fine" }, "audio": { "ok": audio_ok, "detail": "0 of 2 radios" } } } });
        let (version, status) = ("1".into(), Some(status));
        Gateway { name: name.into(), version, seen_secs, status, config: None, proposal: None }
    }

    #[test]
    fn people_hear_about_offline_unready_and_recovered_gateways() {
        let (app, mut w) = (app(), HashMap::new());
        let t = Instant::now();
        let mut at = |s: u64, g: Result<&[Gateway], &str>| messages(&app, &mut w, t + Duration::from_secs(s), g);
        let good = [gateway("a", 3.0, true), gateway("b", 3.0, true)];
        let bad = [gateway("a", 500.0, true), gateway("b", 3.0, false)];
        assert!(at(0, Ok(&good)).is_empty() && at(40, Ok(&good)).is_empty());
        assert!(at(50, Ok(&bad)).is_empty(), "may be over soon");
        let m = at(90, Ok(&bad));
        assert_eq!(m.len(), 2, "{m:?}");
        assert!(m[0].starts_with("RADLINK a: offline"), "{m:?}");
        assert_eq!(m[1], "RADLINK b: audio: 0 of 2 radios");
        assert!(at(100, Ok(&bad)).is_empty(), "only once");
        at(110, Ok(&good));
        assert_eq!(at(150, Ok(&good)), ["RADLINK a: working again", "RADLINK b: working again"]);
        at(160, Err("no route"));
        assert!(at(200, Err("no route"))[0].contains("not watched"));
        crate::lock(&app.problems).insert("a".into(), 2);
        assert!(app.trouble(&good[0]).unwrap().1.contains("2 audit records"));
    }

    async fn call(app: &App, path: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let b = Request::builder().uri(path).header("authorization", format!("Bearer {token}"));
        let req = match body {
            Some(v) => b.method("POST").header("content-type", "application/json").body(Body::from(v.to_string())),
            None => b.body(Body::empty()),
        };
        let r = router(app.clone()).oneshot(req.unwrap()).await.unwrap();
        let code = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn every_request_needs_the_right_role() {
        let app = app();
        for path in ["/api/gateways", "/api/events", "/api/gateways/x/config"] {
            assert_eq!(call(&app, path, "wrong", None).await.0, StatusCode::UNAUTHORIZED, "{path}");
        }
        assert_eq!(call(&app, "/api/gateways/x/config", OPER, None).await.0, StatusCode::FORBIDDEN);
        let body = json!({ "base_sha256": "", "toml": "" });
        assert_eq!(call(&app, "/api/gateways/x/proposal", OPER, Some(body)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(call(&app, "/api/gateways", OPER, None).await.0, StatusCode::SERVICE_UNAVAILABLE, "no database");
    }

    #[tokio::test]
    async fn a_proposal_goes_from_the_centre_to_the_gateway() {
        let Some(db) = archive::tests::database().await else { return };
        let gw = format!("central-{}", &hash_token(&format!("{:?}", std::time::SystemTime::now()))[..8]);
        let toml = proposal::tests::example().replace("gateway-01", &gw);
        let sql = "INSERT INTO radlink.gateways (gateway, version) VALUES ($1, 'v')";
        db.execute(sql, &[&gw]).await.unwrap();
        let sql = "INSERT INTO radlink.config_history (gateway, toml) VALUES ($1, $2)";
        db.execute(sql, &[&gw, &toml]).await.unwrap();
        // From here on with the rights of the central login.
        db.batch_execute("SET ROLE radlink_central").await.unwrap();
        let app = app();
        *app.db.lock().await = Some(Arc::new(db));

        let (_, all) = call(&app, "/api/gateways", OPER, None).await;
        let me = all.as_array().unwrap().iter().find(|g| g["gateway"] == gw.as_str()).unwrap();
        assert_eq!((&me["online"], &me["proposal"]), (&json!(true), &Value::Null));
        assert!(me.get("config").is_none(), "operators do not see configurations");

        let (config, propose) = (format!("/api/gateways/{gw}/config"), format!("/api/gateways/{gw}/proposal"));
        let (_, c) = call(&app, &config, ADMIN, None).await;
        assert_eq!(c["toml"], toml.as_str());
        let new = toml.replace("max_tx_secs = 60", "max_tx_secs = 30");
        let body = |base: &Value, toml: &str| Some(json!({ "base_sha256": base, "toml": toml, "note": "shorter" }));
        assert_eq!(call(&app, &propose, ADMIN, body(&json!("old"), &new)).await.0, StatusCode::CONFLICT);
        assert_eq!(call(&app, &propose, ADMIN, body(&c["sha256"], "x")).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(call(&app, &propose, ADMIN, body(&c["sha256"], &toml)).await.0, StatusCode::BAD_REQUEST);
        let (code, v) = call(&app, &propose, ADMIN, body(&c["sha256"], &new)).await;
        assert_eq!((code, &v["applied"]), (StatusCode::OK, &json!(false)));

        let db = app.client().await.unwrap();
        let p = proposal::newest(&db, &gw).await.unwrap().unwrap();
        assert_eq!((p.author.as_str(), p.state(&toml)), ("dewi", proposal::State::Waiting));
        assert_eq!(call(&app, &format!("/api/events?gateway={gw}&all=true"), OPER, None).await.1, json!([]));
        for sql in [
            "UPDATE radlink.gateways SET version = ''",
            "DELETE FROM radlink.config_proposals",
            "INSERT INTO radlink.config_history (gateway, toml) VALUES ('a', 'b')",
        ] {
            let e = db.batch_execute(sql).await.unwrap_err();
            assert_eq!(e.code(), Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE), "{sql}");
        }
    }
}
