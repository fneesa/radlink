//! Copies the audit log to a central PostgreSQL.
//!
//! The local file stays the one that counts: this task only reads it, holds no lock that PTT needs,
//! and catches up after an outage. Where to continue is asked from the database, so nothing has to
//! be remembered locally. The schema is in `packaging/postgres/schema.sql`.

use std::error::Error;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use radlink_config::ArchiveConfig;
use rustls::pki_types::{pem::PemObject, CertificateDer};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::{Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::proposal;
use radlink_service::audit_sink::{read_after, Sealed};

/// The oldest schema with everything this gateway needs. Newer ones only add to it.
const SCHEMA_VERSION: i32 = 2;
const POLL: Duration = Duration::from_secs(5);
const SEEN_EVERY: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A step that takes longer counts as a lost connection.
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const BATCH: usize = 1000;

pub type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

#[derive(Debug, Default)]
pub struct Status {
    /// Everything in the local log was in the database at this time.
    pub synced: Option<Instant>,
    pub sent: u64,
    /// Why it is not working right now.
    pub error: Option<String>,
    /// Records were deleted locally before they could be copied.
    pub gap: bool,
    /// What the newest configuration proposal is waiting for, if there is one to act on.
    pub proposal: Option<String>,
}

impl Status {
    pub fn json(&self, now: Instant) -> Value {
        json!({
            "ok": self.error.is_none() && self.synced.is_some(), "error": self.error, "sent": self.sent,
            "gap": self.gap, "proposal": self.proposal,
            "synced_secs_ago": self.synced.map(|t| now.saturating_duration_since(t).as_secs()),
        })
    }
}

pub type Shared = Arc<Mutex<Status>>;

fn lock(s: &Shared) -> std::sync::MutexGuard<'_, Status> {
    s.lock().unwrap_or_else(|p| p.into_inner())
}

pub struct Archive {
    pub config: ArchiveConfig,
    pub gateway: String,
    /// The running configuration, for the history in the database.
    pub toml: String,
    pub audit: PathBuf,
    pub status: Shared,
    /// What `/api/status` says, for the central overview.
    pub snapshot: Box<dyn Fn() -> Value + Send + Sync>,
}

impl Archive {
    /// Runs until the process ends. `changed` hears about the first failure and each recovery.
    pub async fn run(self, changed: impl Fn(String)) {
        let mut wait = POLL;
        let mut reported = false;
        loop {
            let before = lock(&self.status).synced;
            let e = match self.session(&changed, &mut reported).await {
                Ok(never) => match never {},
                Err(e) => describe(&*e),
            };
            // Anything that worked for a while starts with a short wait again.
            wait = if lock(&self.status).synced != before { POLL } else { (wait * 2).min(MAX_BACKOFF) };
            lock(&self.status).error = Some(e.clone());
            if !reported {
                reported = true;
                changed(format!("central archive not available, records are kept locally: {e}"));
            }
            tokio::time::sleep(wait).await;
        }
    }

    /// One connection. Ends only with an error.
    async fn session(&self, changed: &impl Fn(String), reported: &mut bool) -> Res<std::convert::Infallible> {
        let db = connect(&self.config).await?;
        let mut cursor = step(self.greet(&db)).await?;
        let mut seen: Option<Instant> = None;
        loop {
            let (path, after) = (self.audit.clone(), cursor.clone());
            let tail = tokio::task::spawn_blocking(move || read_after(&path, after.as_deref())).await??;
            if tail.gap && !lock(&self.status).gap {
                lock(&self.status).gap = true;
                changed("central archive: older records were deleted locally before they were copied, or another gateway uses the same gateway_id".into());
            }
            for batch in tail.records.chunks(BATCH) {
                let n = step(insert(&db, batch)).await?;
                lock(&self.status).sent += n;
                cursor = batch.last().map(|r| r.hash.clone());
            }
            if seen.is_none_or(|t| t.elapsed() >= SEEN_EVERY) {
                step(self.report(&db)).await?;
                let state = step(proposal::newest(&db, &self.gateway)).await?.map(|p| p.state(&self.toml));
                lock(&self.status).proposal = state.and_then(|s| s.to_do());
                seen = Some(Instant::now());
            }
            {
                let mut s = lock(&self.status);
                s.synced = Some(Instant::now());
                s.error = None;
            }
            if std::mem::take(reported) {
                changed("central archive available again".into());
            }
            tokio::time::sleep(POLL).await;
            if db.is_closed() {
                return Err("the database closed the connection".into());
            }
        }
    }

    /// Tells the central overview how the gateway is.
    async fn report(&self, db: &Client) -> Res<()> {
        // PostgreSQL cannot store NUL, not even escaped.
        let status = (self.snapshot)().to_string().replace("\\u0000", "");
        let sql = "UPDATE radlink.gateways SET last_seen = now(), status = $2::text::jsonb WHERE gateway = $1";
        db.execute(sql, &[&self.gateway, &status]).await?;
        Ok(())
    }

    /// Checks the schema, registers the gateway and returns the newest record the database has.
    async fn greet(&self, db: &Client) -> Res<Option<String>> {
        check_schema(db).await?;
        db.execute(
            "INSERT INTO radlink.gateways (gateway, version) VALUES ($1, $2)
             ON CONFLICT (gateway) DO UPDATE SET version = excluded.version, last_seen = now()",
            &[&self.gateway, &radlink_service::VERSION],
        )
        .await?;
        db.execute(
            "INSERT INTO radlink.config_history (gateway, toml) SELECT $1, $2 WHERE $2 IS DISTINCT FROM
             (SELECT toml FROM radlink.config_history WHERE gateway = $1 ORDER BY id DESC LIMIT 1)",
            &[&self.gateway, &self.toml],
        )
        .await?;
        let last = "SELECT hash FROM radlink.audit_records WHERE gateway = $1 ORDER BY id DESC LIMIT 1";
        Ok(db.query_opt(last, &[&self.gateway]).await?.map(|r| r.get(0)))
    }
}

pub async fn check_schema(db: &Client) -> Res<()> {
    let version: i32 = db
        .query_one("SELECT max(version) FROM radlink.schema_version", &[])
        .await
        .map_err(|e| format!("cannot read the schema version, was schema.sql loaded? {}", describe(&e)))?
        .try_get(0)?;
    if version < SCHEMA_VERSION {
        return Err(format!(
            "the database has schema version {version}, {SCHEMA_VERSION} is needed: load the new schema.sql"
        )
        .into());
    }
    Ok(())
}

pub async fn step<T>(f: impl std::future::Future<Output = Res<T>>) -> Res<T> {
    tokio::time::timeout(STEP_TIMEOUT, f).await.map_err(|_| "the database does not answer")?
}

/// PostgreSQL errors keep the useful part in their source. The URL is never part of them.
pub fn describe(e: &dyn Error) -> String {
    match e.source() {
        Some(s) => format!("{e}: {s}"),
        None => e.to_string(),
    }
}

#[derive(Deserialize)]
struct Columns {
    prev: String,
    gateway: String,
    boot: String,
    seq: i64,
    ts: String,
    radio: Option<i16>,
    kind: String,
    operator: Option<String>,
    correlation_id: Option<String>,
    event: String,
    version: String,
}

/// Stores records in order and returns how many were new. Records that are there already are skipped.
async fn insert(db: &Client, batch: &[Sealed]) -> Res<u64> {
    let mut rows = Vec::with_capacity(batch.len());
    for r in batch {
        rows.push(serde_json::from_str::<Columns>(&r.line)?);
    }
    // PostgreSQL cannot store NUL in text. The original line has it escaped.
    let text = |f: &dyn Fn(&Columns) -> &str| rows.iter().map(|r| f(r).replace('\0', "")).collect::<Vec<_>>();
    let opt = |f: &dyn Fn(&Columns) -> &Option<String>| {
        rows.iter().map(|r| f(r).as_ref().map(|s| s.replace('\0', ""))).collect::<Vec<_>>()
    };
    let n = db
        .execute(
            "INSERT INTO radlink.audit_records
               (hash, line, prev, gateway, boot, seq, ts, radio, kind, operator, correlation_id, event, version)
             SELECT hash, line, prev, gateway, boot, seq, ts::timestamptz, radio, kind, operator, corr, event, version
             FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::int8[], $7::text[],
                         $8::int2[], $9::text[], $10::text[], $11::text[], $12::text[], $13::text[]) WITH ORDINALITY
               AS r (hash, line, prev, gateway, boot, seq, ts, radio, kind, operator, corr, event, version, n)
             ORDER BY n
             ON CONFLICT (hash) DO NOTHING",
            &[
                &batch.iter().map(|r| r.hash.as_str()).collect::<Vec<_>>(),
                &batch.iter().map(|r| r.line.as_str()).collect::<Vec<_>>(),
                &text(&|r| &r.prev),
                &text(&|r| &r.gateway),
                &text(&|r| &r.boot),
                &rows.iter().map(|r| r.seq).collect::<Vec<_>>(),
                &text(&|r| &r.ts),
                &rows.iter().map(|r| r.radio).collect::<Vec<_>>(),
                &text(&|r| &r.kind),
                &opt(&|r| &r.operator),
                &opt(&|r| &r.correlation_id),
                &text(&|r| &r.event),
                &text(&|r| &r.version),
            ],
        )
        .await?;
    Ok(n)
}

// ---------------------------------------------------------------- connecting

fn read_url(path: &Path) -> Res<Config> {
    let shown = path.display();
    let text = std::fs::read_to_string(path).map_err(|e| format!("{shown}: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(path)?.permissions().mode() & 0o007 != 0 {
            return Err(format!("{shown} is open to other users; run chmod 640 on it").into());
        }
    }
    // The parser's own message could repeat parts of the secret.
    let mut c: Config = text.trim().parse().map_err(|_| format!("{shown} does not contain a valid postgres:// URL"))?;
    if c.get_hosts().is_empty() {
        return Err(format!("{shown} names no host").into());
    }
    if needs_tls(&c) {
        // Whatever the URL says: never a password in clear text over a network.
        c.ssl_mode(SslMode::Require);
    }
    c.connect_timeout(CONNECT_TIMEOUT).application_name("radlink-gateway");
    Ok(c)
}

/// Only connections that stay on this machine may go without TLS.
fn needs_tls(c: &Config) -> bool {
    let local = |h: &Host| match h {
        Host::Tcp(name) => name == "localhost" || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
        #[cfg(unix)]
        Host::Unix(_) => true,
    };
    // `hostaddr` decides where a connection really goes.
    !c.get_hosts().iter().all(local) || !c.get_hostaddrs().iter().all(IpAddr::is_loopback)
}

fn tls(ca_file: Option<&str>) -> Res<MakeRustlsConnect> {
    let mut roots = rustls::RootCertStore::empty();
    match ca_file {
        Some(f) => {
            for cert in CertificateDer::pem_file_iter(f).map_err(|e| format!("{f}: {e}"))? {
                roots.add(cert.map_err(|e| format!("{f}: {e}"))?)?;
            }
        }
        None => {
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        }
    }
    if roots.is_empty() {
        return Err("no trusted CA certificates found".into());
    }
    // Deprecated only for lacking post-quantum key exchange; the alternative needs a C toolchain
    // with CMake and NASM on every build machine.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

pub async fn connect(cfg: &ArchiveConfig) -> Res<Client> {
    let c = read_url(Path::new(&cfg.url_file))?;
    if needs_tls(&c) {
        let (client, connection) = step(async { Ok(c.connect(tls(cfg.ca_file.as_deref())?).await?) }).await?;
        tokio::spawn(connection);
        Ok(client)
    } else {
        let (client, connection) = step(async { Ok(c.connect(NoTls).await?) }).await?;
        tokio::spawn(connection);
        Ok(client)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use radlink_service::audit_sink::{AuditRecord, AuditSink, JsonlFileSink, Rotation, SinkMeta};
    use radlink_service::testing::{tmp, TempDir};

    fn url_file(d: &TempDir, url: &str) -> PathBuf {
        let p = d.0.join("url");
        std::fs::write(&p, url).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        p
    }

    #[test]
    fn a_remote_database_always_gets_tls() {
        let d = tmp("archive-tls");
        let tls = |url: &str| {
            let c = read_url(&url_file(&d, url)).unwrap();
            assert_eq!(needs_tls(&c), c.get_ssl_mode() == SslMode::Require);
            needs_tls(&c)
        };
        assert!(tls("postgres://g:pw@db.example.org/radlink?sslmode=disable"));
        assert!(tls("postgres://g:pw@10.0.0.5/radlink"));
        assert!(tls("host=localhost hostaddr=10.0.0.5 user=g"), "the address decides, not the name");
        assert!(tls("host=localhost,db.example.org user=g"));
        assert!(!tls("postgres://g:pw@127.0.0.1:5432/radlink\n"));
        assert!(!tls("postgres://g:pw@localhost/radlink"));
    }

    #[test]
    fn a_bad_url_file_is_explained_without_its_content() {
        let d = tmp("archive-url");
        let e = read_url(&url_file(&d, "postgres://g:hunter2@h:notaport/x")).unwrap_err().to_string();
        assert!(e.contains("valid") && !e.contains("hunter2"), "{e}");
        assert!(read_url(&url_file(&d, "user=g")).is_err());
        #[cfg(unix)]
        {
            let p = url_file(&d, "postgres://g@localhost/x");
            std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
            assert!(read_url(&p).unwrap_err().to_string().contains("chmod"));
        }
    }

    /// Needs a database with schema.sql loaded and a superuser URL in RADLINK_TEST_DATABASE_URL.
    /// CI provides one; without it these tests only say that they were skipped.
    pub async fn database() -> Option<Client> {
        let Ok(url) = std::env::var("RADLINK_TEST_DATABASE_URL") else {
            eprintln!("skipped: RADLINK_TEST_DATABASE_URL is not set");
            return None;
        };
        let (client, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
        tokio::spawn(connection);
        // What a real gateway login may do.
        client.batch_execute("SET ROLE radlink_writer").await.unwrap();
        Some(client)
    }

    struct Local {
        sink: JsonlFileSink,
        archive: Archive,
        _dir: TempDir,
    }

    /// A gateway of its own per test, so that tests can share one database.
    fn local(name: &str, rotation: Rotation) -> Local {
        let dir = tmp(name);
        let boot: String =
            radlink_service::auth::hash_token(&format!("{name}{:?}", std::time::SystemTime::now()))[..8].into();
        let gateway = format!("{name}-{boot}");
        let audit = dir.0.join("a.jsonl");
        let sink = JsonlFileSink::open(&audit, SinkMeta { gateway: gateway.clone(), boot }, rotation).unwrap();
        let config = ArchiveConfig { url_file: "unused".into(), ca_file: None };
        let archive = Archive {
            config,
            gateway,
            toml: "a = 1".into(),
            audit,
            status: Shared::default(),
            snapshot: Box::new(|| json!({ "health": { "ready": true }, "name": "a\0b" })),
        };
        Local { sink, archive, _dir: dir }
    }

    fn event(id: u64, text: &str) -> AuditRecord {
        AuditRecord {
            id,
            ts: "2026-12-22T01:02:03Z".into(),
            radio: Some(1),
            kind: "tx",
            operator: Some("O'Neil \0 ü".into()),
            correlation: None,
            event: text.into(),
        }
    }

    async fn sync(db: &Client, l: &Local) -> (u64, bool) {
        let cursor = l.archive.greet(db).await.unwrap();
        let tail = read_after(&l.archive.audit, cursor.as_deref()).unwrap();
        let n = if tail.records.is_empty() { 0 } else { insert(db, &tail.records).await.unwrap() };
        (n, tail.gap)
    }

    /// Asks as the administrator: gateway logins may not read the views.
    async fn count(db: &Client, sql: &str, gateway: &str) -> i64 {
        db.batch_execute("RESET ROLE").await.unwrap();
        let n = db.query_one(sql, &[&gateway]).await.unwrap().get(0);
        db.batch_execute("SET ROLE radlink_writer").await.unwrap();
        n
    }

    const PROBLEMS: &str = "SELECT count(*) FROM radlink.audit_problems WHERE gateway = $1";

    #[tokio::test]
    async fn records_are_copied_once_and_the_copy_resumes_where_it_stopped() {
        let Some(db) = database().await else { return };
        let mut l = local("copy", Rotation::default());
        l.sink.write(&[event(1, "one"), event(2, "two \0 with NUL")]).unwrap();
        assert_eq!(sync(&db, &l).await, (2, false));
        assert_eq!(sync(&db, &l).await, (0, false));
        l.sink.write(&[event(3, "three")]).unwrap();
        assert_eq!(sync(&db, &l).await, (1, false));
        // As after a lost answer: the same records again.
        let all = read_after(&l.archive.audit, None).unwrap();
        assert_eq!(insert(&db, &all.records).await.unwrap(), 0);
        let gw = &l.archive.gateway;
        assert_eq!(count(&db, PROBLEMS, gw).await, 0, "the database confirms hashes and order");
        assert_eq!(count(&db, "SELECT count(*) FROM radlink.config_history WHERE gateway = $1", gw).await, 1);
        let line = "SELECT line FROM radlink.audit_records WHERE gateway = $1 ORDER BY id DESC LIMIT 1";
        assert_eq!(db.query_one(line, &[gw]).await.unwrap().get::<_, String>(0), all.records[2].line);
    }

    #[tokio::test]
    async fn the_status_reaches_the_database() {
        let Some(db) = database().await else { return };
        let l = local("status", Rotation::default());
        sync(&db, &l).await;
        l.archive.report(&db).await.unwrap();
        let sql = "SELECT status->>'name' FROM radlink.gateways WHERE gateway = $1";
        assert_eq!(db.query_one(sql, &[&l.archive.gateway]).await.unwrap().get::<_, String>(0), "ab");
    }

    #[tokio::test]
    async fn records_lost_before_copying_show_up_as_a_problem() {
        let Some(db) = database().await else { return };
        let mut l = local("gap", Rotation { max_bytes: 700, keep: 1 });
        l.sink.write(&[event(1, "first")]).unwrap();
        assert_eq!(sync(&db, &l).await, (1, false));
        for i in 2..12 {
            l.sink.write(&[event(i, "during the outage")]).unwrap();
        }
        assert!(sync(&db, &l).await.1);
        assert_eq!(count(&db, PROBLEMS, &l.archive.gateway).await, 1);
    }

    #[tokio::test]
    async fn a_gateway_login_cannot_change_or_delete_records() {
        let Some(db) = database().await else { return };
        for sql in [
            "UPDATE radlink.audit_records SET event = 'x'",
            "DELETE FROM radlink.audit_records",
            "DELETE FROM radlink.config_history",
            "DELETE FROM radlink.gateways",
            "TRUNCATE radlink.audit_records",
            "INSERT INTO radlink.config_proposals (gateway, author, note, base_sha256, toml) VALUES ('g', '', '', '', '')",
        ] {
            let e = db.batch_execute(sql).await.unwrap_err();
            assert_eq!(e.code(), Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE), "{sql}");
        }
    }
}
