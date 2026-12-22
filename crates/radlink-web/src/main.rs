//! RADLINK web frontend: tokio + axum server on top of `radlink-core`.
//!
//! Run:
//!   cargo run -p radlink-web -- --demo            (simulated source)
//!   cargo run -p radlink-web                       (real device source)
//!   cargo run -p radlink-web -- --addr 127.0.0.1:9000 --log-dir logs

use std::convert::Infallible;
use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use radlink_compat::CompatDb;
use radlink_core::{JournalEntry, Service, Snapshot};
use radlink_monitor::{demo::DemoSource, platform::PlatformSource, start, MonitorEvent};
use radlink_profile::{Band, CompatStatus, RadioProfile, SCHEMA_VERSION};
use radlink_tone::Tone;
use serde::Deserialize;
use tokio_stream::{wrappers::BroadcastStream, Stream, StreamExt};

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const STYLE_CSS: &str = include_str!("../static/style.css");

#[derive(Clone)]
struct AppState {
    service: Service,
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn app_js() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], APP_JS)
}

async fn style_css() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE_CSS)
}

async fn api_state(State(app): State<AppState>) -> Json<Snapshot> {
    Json(app.service.snapshot())
}

async fn api_journal(State(app): State<AppState>) -> Json<Vec<JournalEntry>> {
    Json(app.service.journal())
}

async fn api_export(State(app): State<AppState>) -> Response {
    match app.service.export_redacted() {
        Ok(body) => (
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"radlink-export.json\""),
            ],
            body,
        )
            .into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

/// What a person knows about their radio. Nothing is read from it, so nothing here claims that.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileForm {
    name: String,
    model: String,
    band: Band,
    /// `88.5`, `D023N` or empty.
    #[serde(default)]
    rx_tone: String,
    #[serde(default)]
    tx_tone: String,
    /// Who set or checked the tones on the radio.
    #[serde(default)]
    confirmed_by: String,
}

impl ProfileForm {
    fn profile(self) -> Result<RadioProfile, Vec<String>> {
        let mut wrong = Vec::new();
        let mut tone = |field: &str, text: &str| match text.trim() {
            "" => Tone::None,
            t => radlink_tone::parse(t).unwrap_or_else(|e| {
                wrong.push(format!("{field}: {e}"));
                Tone::None
            }),
        };
        let some = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let p = RadioProfile {
            schema_version: SCHEMA_VERSION,
            rx_tone: tone("rx_tone", &self.rx_tone),
            tx_tone: tone("tx_tone", &self.tx_tone),
            name: self.name.trim().into(),
            model: self.model.trim().into(),
            band: self.band,
            compat_status: CompatStatus::Unverified,
            evidence: None,
            tone_confirmed_by: some(self.confirmed_by),
        };
        wrong.extend(p.validate().into_iter().map(|i| format!("{}: {}", i.field, i.message)));
        if wrong.is_empty() {
            Ok(p)
        } else {
            Err(wrong)
        }
    }
}

/// Makes the profile file that the Gateway imports. Nothing is stored here.
async fn api_profile(Json(form): Json<ProfileForm>) -> Response {
    let text = form.profile().and_then(|p| radlink_profile::to_toml(&p).map_err(|e| vec![e]));
    match text {
        Ok(text) => (
            [
                (header::CONTENT_TYPE, "application/toml; charset=utf-8"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"radio-profile.toml\""),
            ],
            text,
        )
            .into_response(),
        Err(issues) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "issues": issues }))).into_response(),
    }
}

/// SSE stream: every monitor event is sent as `monitor`. If a client falls behind,
/// `resync` is sent so the client re-fetches `/api/state`.
async fn api_events(State(app): State<AppState>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = BroadcastStream::new(app.service.subscribe()).filter_map(|msg| match msg {
        Ok(event) => Some(to_sse(&event)),
        Err(_lagged) => Some(Ok(Event::default().event("resync").data("lagged"))),
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn to_sse(event: &MonitorEvent) -> Result<Event, Infallible> {
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    Ok(Event::default().event("monitor").data(data))
}

pub fn router(service: Service) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/api/state", get(api_state))
        .route("/api/journal", get(api_journal))
        .route("/api/export", get(api_export))
        .route("/api/events", get(api_events))
        .route("/api/profile", post(api_profile))
        .with_state(AppState { service })
}

struct Args {
    demo: bool,
    addr: SocketAddr,
    log_dir: PathBuf,
}

fn parse_args(args: &[String]) -> Result<Args, Box<dyn Error>> {
    let demo = args.iter().any(|a| a == "--demo");
    let addr = match args.iter().position(|a| a == "--addr") {
        Some(i) => args.get(i + 1).ok_or("--addr requires a value, e.g. 127.0.0.1:8090")?.parse()?,
        None => "127.0.0.1:8090".parse()?,
    };
    let log_dir = match args.iter().position(|a| a == "--log-dir") {
        Some(i) => PathBuf::from(args.get(i + 1).ok_or("--log-dir requires a path")?),
        None => PathBuf::from("logs"),
    };
    Ok(Args { demo, addr, log_dir })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = parse_args(&args)?;

    let db = CompatDb::bundled()?;
    let poll = Duration::from_millis(500);
    let stable = Duration::from_millis(800);
    let (monitor, mode) = if cfg.demo {
        (start(DemoSource::new(), poll, stable), "demo")
    } else {
        (start(PlatformSource, poll, stable), "device")
    };
    let service = Service::new(monitor, db, mode, Some(&cfg.log_dir))?;

    let listener = tokio::net::TcpListener::bind(cfg.addr).await?;
    println!("RADLINK web running at http://{} (mode: {mode}, log: {})", cfg.addr, cfg.log_dir.display());

    axum::serve(listener, router(service))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct Failing;
    impl radlink_monitor::DeviceSource for Failing {
        fn snapshot(&mut self) -> Result<Vec<radlink_domain::UsbDeviceInfo>, radlink_monitor::SourceError> {
            Err(radlink_monitor::SourceError::Unsupported("none".into()))
        }
    }

    fn service_with(source_ok: bool) -> Service {
        let handle = if source_ok {
            start(radlink_monitor::platform::PlatformSource, Duration::from_millis(10), Duration::from_millis(10))
        } else {
            start(Failing, Duration::from_millis(10), Duration::from_millis(10))
        };
        Service::new(handle, CompatDb::bundled().unwrap(), "device", None).unwrap()
    }

    async fn get_json(service: Service, path: &str) -> serde_json::Value {
        let resp = router(service).oneshot(Request::get(path).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn state_reports_source_error_without_devices() {
        let service = service_with(false);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let json = get_json(service, "/api/state").await;
        assert_eq!(json["source_ok"], false);
        assert_eq!(json["mode"], "device");
        assert_eq!(json["devices"].as_array().unwrap().len(), 0);
        assert_eq!(json["db_version"], "0.1.0");
    }

    #[tokio::test]
    async fn journal_records_source_error() {
        let service = service_with(false);
        tokio::time::sleep(Duration::from_millis(80)).await;
        let json = get_json(service, "/api/journal").await;
        assert!(json.as_array().unwrap().iter().any(|e| e["level"] == "error"));
    }

    #[tokio::test]
    async fn index_page_is_served() {
        let resp = router(service_with(true)).oneshot(Request::get("/").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("RADLINK"));
    }

    async fn profile(body: &str) -> (StatusCode, String) {
        let req = Request::post("/api/profile").header("content-type", "application/json");
        let resp = router(service_with(true)).oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let code = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (code, String::from_utf8_lossy(&body).into())
    }

    #[tokio::test]
    async fn an_exported_profile_is_what_the_gateway_reads() {
        let (code, text) = profile(
            r#"{"name":" Radio VHF ","model":"SCOM FC10 PRO","band":"vhf","rx_tone":"88.5","tx_tone":"D023N","confirmed_by":"dewi"}"#,
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{text}");
        let p = radlink_profile::parse(&text).unwrap();
        assert_eq!((p.name.as_str(), p.rx_tone), ("Radio VHF", Tone::Ctcss { deci_hz: 885 }));
        assert_eq!(p.tx_tone, Tone::Dcs { code: 23, inverted: false });
        assert_eq!(p.compat_status, CompatStatus::Unverified, "typing something in is no evidence");
    }

    #[tokio::test]
    async fn a_profile_with_mistakes_names_all_of_them() {
        let (code, text) = profile(r#"{"name":"","model":"X","band":"uhf","rx_tone":"abc","tx_tone":"88.5"}"#).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        for field in ["name:", "rx_tone:", "tone_confirmed_by:"] {
            assert!(text.contains(field), "{field} in {text}");
        }
        let (code, _) = profile(r#"{"name":"a","model":"X","band":"uhf","compat_status":"supported"}"#).await;
        assert!(code.is_client_error(), "a status cannot be claimed");
    }

    #[test]
    fn args_default_to_port_8090_and_logs_dir() {
        let cfg = parse_args(&[]).unwrap();
        assert_eq!(cfg.addr.port(), 8090);
        assert_eq!(cfg.log_dir, PathBuf::from("logs"));
        assert!(!cfg.demo);
    }

    #[test]
    fn args_reject_missing_addr_value() {
        assert!(parse_args(&["--addr".to_string()]).is_err());
    }
}
