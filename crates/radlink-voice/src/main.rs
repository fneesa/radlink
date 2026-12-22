//! `radlink-voice`: the server behind the RADLINK app. It decides who may speak in which group and
//! gives access to LiveKit, which carries the voice.

mod config;
mod hub;
mod livekit;
mod registry;
mod server;

use std::error::Error;
use std::io::Read;
use std::net::SocketAddr;
use std::path::Path;

use radlink_config::RemoteAccess;
use radlink_service::http::{check_bind, stop_signal};
use radlink_service::{audit_sink, auth};

const USAGE: &str = "usage: radlink-voice --config <file> [--addr 127.0.0.1:8300]
       radlink-voice --check <file>          checks a configuration file
       radlink-voice --hash-token            reads a token, prints its hash for the token file
       radlink-voice --verify-audit <file>   checks the audit log";

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    if args.iter().any(|a| a == "--hash-token") {
        let mut token = String::new();
        std::io::stdin().read_to_string(&mut token)?;
        if token.trim().len() < 16 {
            return Err("a token needs at least 16 characters; use: openssl rand -hex 32".into());
        }
        println!("{}", auth::hash_token(token.trim()));
        return Ok(());
    }
    if let Some(file) = arg(args, "--verify-audit") {
        let r = audit_sink::verify(Path::new(&file)).map_err(|e| format!("audit log is NOT intact: {e}"))?;
        println!("audit chain intact: {} records", r.records);
        return Ok(());
    }
    let check = arg(args, "--check");
    let path = check.clone().or_else(|| arg(args, "--config")).ok_or(USAGE)?;
    let addr: SocketAddr = arg(args, "--addr").unwrap_or_else(|| "127.0.0.1:8300".into()).parse()?;
    let config = config::parse(&std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?)
        .map_err(|e| format!("{path}: {e}"))?;
    if check.is_some() {
        println!("{path} is valid");
        return Ok(());
    }
    check_bind(addr, config.network.remote_access == RemoteAccess::BehindTlsProxy)?;
    let file = &config.livekit.keys_file;
    let keys = config::parse_keys(&std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?)
        .map_err(|e| format!("{file}: {e}"))?;
    let app = server::App::new(config, keys)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("RADLINK voice server at http://{addr}");
        server::run(app, listener, stop_signal()).await
    })?;
    Ok(())
}
