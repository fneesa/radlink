//! Configurations suggested by the central overview.
//!
//! The centre can only suggest. A person applies the suggestion on the gateway's own computer, after
//! seeing what changes. A suggestion made from an outdated configuration is refused, so it cannot
//! silently undo a local change.

use std::error::Error;
use std::io::Write;
use std::path::Path;

use radlink_config::{ConfigError, GatewayConfig, PttMethod};
use tokio_postgres::Client;

use crate::archive::{self, Res};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub author: String,
    pub note: String,
    pub base_sha256: String,
    pub toml: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The gateway runs with it.
    Applied,
    Waiting,
    /// The gateway's configuration has changed since the proposal was made.
    Conflict,
    Invalid(String),
}

impl State {
    pub fn text(&self) -> String {
        match self {
            State::Applied => "applied".into(),
            State::Waiting => "waiting to be applied on the gateway".into(),
            State::Conflict => "conflict: the gateway's configuration was changed after it was made".into(),
            State::Invalid(m) => format!("cannot be used: {m}"),
        }
    }

    /// For the gateway's own dashboard: only what someone there should know.
    pub fn to_do(&self) -> Option<String> {
        (*self != State::Applied).then(|| self.text())
    }
}

pub fn sha256(text: &str) -> String {
    radlink_service::auth::hash_token(text)
}

/// The form in which configurations are compared: without comments, defaults spelled out.
pub fn canonical(c: &GatewayConfig) -> Result<String, String> {
    toml::to_string(c).map_err(|e| e.to_string())
}

fn parse(text: &str) -> Result<GatewayConfig, String> {
    radlink_config::parse(text).map_err(|e| match e {
        ConfigError::Parse(m) => m,
        ConfigError::Invalid(v) => {
            v.iter().map(|i| format!("{}: {}", i.path, i.message)).collect::<Vec<_>>().join("; ")
        }
    })
}

/// Checks a proposal against the configuration it would replace and returns its canonical form.
pub fn check(current: &str, proposed: &str) -> Result<String, String> {
    let (old, new) = (parse(current)?, parse(proposed)?);
    if let Some(m) = crate::gateway_refusals(&new).into_iter().next() {
        return Err(m);
    }
    // Who may log in, from where, and where data goes is decided at the gateway only.
    for (what, same) in [
        ("gateway_id", old.gateway_id == new.gateway_id),
        ("[auth]", old.auth == new.auth),
        ("[network]", old.network == new.network),
        ("[archive]", old.archive == new.archive),
        ("[alerts]", old.alerts == new.alerts),
        ("[voice]", old.voice == new.voice),
    ] {
        if !same {
            return Err(format!("{what} can only be changed on the gateway itself"));
        }
    }
    // Whoever sets up the PTT has to be at the radio.
    let ptt = |c: &GatewayConfig, id| c.radios.iter().find(|r| r.id == id).map(|r| r.ptt.clone());
    if new.radios.iter().any(|r| r.ptt != ptt(&old, r.id).unwrap_or(PttMethod::Unverified)) {
        return Err("the PTT of a radio can only be changed on the gateway itself".into());
    }
    canonical(&new)
}

impl Proposal {
    /// `current` is the gateway's configuration in canonical form.
    pub fn state(&self, current: &str) -> State {
        if self.toml == current {
            State::Applied
        } else if self.base_sha256 != sha256(current) {
            State::Conflict
        } else {
            check(current, &self.toml).map_or_else(State::Invalid, |_| State::Waiting)
        }
    }
}

pub async fn newest(db: &Client, gateway: &str) -> Res<Option<Proposal>> {
    let sql = "SELECT author, note, base_sha256, toml FROM radlink.config_proposals
               WHERE gateway = $1 ORDER BY id DESC LIMIT 1";
    Ok(db.query_opt(sql, &[&gateway]).await?.map(|r| Proposal {
        author: r.get(0),
        note: r.get(1),
        base_sha256: r.get(2),
        toml: r.get(3),
    }))
}

/// Lines that differ, marked with `-` and `+`, each under the section and radio it belongs to.
fn diff(old: &str, new: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // Longest common subsequence; configurations have a few hundred lines at most.
    let mut len = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            len[i][j] = if a[i] == b[j] { len[i + 1][j + 1] + 1 } else { len[i + 1][j].max(len[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    // Unchanged headings, shown only if a change follows.
    let mut heading: Vec<&str> = Vec::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            if a[i].starts_with('[') {
                heading = vec![a[i]];
            } else if a[i].starts_with("name = ") {
                heading.push(a[i]);
            }
            (i, j) = (i + 1, j + 1);
            continue;
        }
        for h in heading.drain(..) {
            out += &format!("  {h}\n");
        }
        if j == b.len() || (i < a.len() && len[i + 1][j] >= len[i][j + 1]) {
            out += &format!("- {}\n", a[i]);
            i += 1;
        } else {
            out += &format!("+ {}\n", b[j]);
            j += 1;
        }
    }
    out
}

/// `--apply-proposal`: shows the newest proposal and, if confirmed, writes it to the file.
pub fn apply(path: &Path) -> Result<(), Box<dyn Error>> {
    let shown = path.display();
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let config = parse(&text)?;
    let database = config.archive.as_ref().ok_or("this gateway has no [archive], so it gets no proposals")?;
    let found = tokio::runtime::Runtime::new()?.block_on(async {
        let db = archive::connect(database).await?;
        archive::step(async {
            archive::check_schema(&db).await?;
            newest(&db, &config.gateway_id).await
        })
        .await
    });
    let Some(p) = found.map_err(|e| archive::describe(&*e))? else {
        println!("There is no proposal for {}.", config.gateway_id);
        return Ok(());
    };
    let current = canonical(&config)?;
    match p.state(&current) {
        State::Waiting => {}
        State::Applied => {
            println!("The newest proposal is what {shown} says already.");
            return Ok(());
        }
        s => return Err(format!("{}. Nothing was changed.", s.text()).into()),
    }
    let new = check(&current, &p.toml)?;
    println!("Proposed by {:?}: {:?}\n\n{}", p.author, p.note, diff(&current, &new));
    println!("Comments in {shown} are lost; they stay in the .bak file.");
    print!("Write this to {shown}? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        println!("Nothing was changed.");
        return Ok(());
    }
    crate::setup::replace(path, &new)?;
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn example() -> String {
        canonical(&parse(include_str!("../../../configs/gateway.example.toml")).unwrap()).unwrap()
    }

    fn proposal(base: &str, toml: String) -> Proposal {
        Proposal { author: "dewi".into(), note: String::new(), base_sha256: sha256(base), toml }
    }

    #[test]
    fn a_proposal_is_used_only_if_nothing_changed_locally() {
        let old = example();
        let new = old.replace("max_tx_secs = 60", "max_tx_secs = 30");
        let p = proposal(&old, new.clone());
        assert_eq!(p.state(&old), State::Waiting);
        assert_eq!(p.state(&new), State::Applied);
        let local = old.replace("Radio VHF", "Repeater VHF");
        assert_eq!(p.state(&local), State::Conflict);
        assert_eq!(State::Applied.to_do(), None);
    }

    #[test]
    fn a_proposal_cannot_touch_access_or_enable_a_radio() {
        let old = example();
        let old = old.replace("capture = false", "capture = true");
        for (from, to, word) in [
            ("gateway_id = \"gateway-01\"", "gateway_id = \"other\"", "gateway_id"),
            ("RADLINK_ADMIN_TOKEN", "RADLINK_X_TOKEN", "[auth]"),
            ("remote_access = \"disabled\"", "remote_access = \"behind_tls_proxy\"", "[network]"),
            (
                "[[radios]]",
                "[voice]\nserver = \"https://v.example.org\"\n[[voice.radios]]\nradio = 1\n[[radios]]",
                "[voice]",
            ),
            ("monitor_only", "controlled_bridge", "controlled_bridge"),
            ("max_tx_secs = 60", "max_tx_secs = 0", "max_tx_secs"),
            (
                "kind = \"unverified\"",
                "kind = \"serial\"\nport = \"COM3\"\nline = \"rts\"",
                "PTT of a radio can only be changed on the gateway",
            ),
        ] {
            let new = old.replacen(from, to, 1);
            assert_ne!(old, new, "{from}");
            match proposal(&old, new).state(&old) {
                State::Invalid(m) => assert!(m.contains(word), "{m}"),
                s => panic!("{from}: {s:?}"),
            }
        }
    }

    #[test]
    fn the_difference_shows_what_changes_and_where() {
        let old = example();
        let d = diff(&old, &old.replacen("max_tx_secs = 60", "max_tx_secs = 30", 1));
        assert_eq!(d, "  [[radios]]\n  name = \"Radio VHF\"\n- max_tx_secs = 60\n+ max_tx_secs = 30\n");
    }
}
