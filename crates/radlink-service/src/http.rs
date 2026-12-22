//! What the HTTP servers have in common.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{extract::Request, http::HeaderValue, middleware::Next, response::Response};
use sha2::{Digest, Sha256};

/// Random enough to tell runs apart; not a secret.
pub fn boot_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let h = Sha256::digest(format!("{t}-{}", std::process::id()));
        h[..4].iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// Gives every request an ID (replacing any the client sent) and every response its security headers.
pub async fn guard_response(mut req: Request, next: Next) -> Response {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    let id = format!("{}-{}", boot_id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let id = HeaderValue::from_str(&id).expect("hex and digits");
    req.headers_mut().insert("x-request-id", id.clone());
    let mut resp = next.run(req).await;
    let h = resp.headers_mut();
    h.insert("x-request-id", id);
    for (k, v) in [
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'unsafe-inline'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
    ] {
        h.insert(k, HeaderValue::from_static(v));
    }
    resp
}

/// Bearer tokens would cross the network in clear text, so a non-local address needs a decision.
pub fn check_bind(addr: SocketAddr, behind_proxy: bool) -> Result<(), String> {
    if addr.ip().is_loopback() || behind_proxy {
        return Ok(());
    }
    Err(format!(
        "refusing to listen on {addr}: RADLINK has no TLS of its own. Put a TLS reverse proxy in front of it \
         and set [network] remote_access = \"behind_tls_proxy\""
    ))
}

/// Completes when the system asks the process to stop. systemd sends SIGTERM, not Ctrl+C.
pub async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_close, ctrl_shutdown};
        match (ctrl_close(), ctrl_shutdown()) {
            (Ok(mut close), Ok(mut down)) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = close.recv() => {}
                    _ = down.recv() => {}
                }
            }
            _ => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
