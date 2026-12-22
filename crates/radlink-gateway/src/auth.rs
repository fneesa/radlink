//! Who may do what: credentials, roles per action, and rate limits.
//!
//! Only SHA-256 digests of tokens are kept in memory and in the token file. Tokens must be random
//! (for example `openssl rand -hex 32`); a plain digest does not protect a guessable password.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

pub const RATE_MAX: usize = 20;
pub const RATE_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
pub enum Role {
    Operator,
    Admin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    View,
    Transmit,
    Release,
    Simulate,
    Tone,
    ReadConfig,
    CheckConfig,
    ExportAudit,
    ClearFault,
    ProposeConfig,
}

impl Action {
    pub fn min_role(self) -> Role {
        match self {
            Self::View | Self::Transmit | Self::Release | Self::Simulate | Self::Tone => Role::Operator,
            Self::ReadConfig | Self::CheckConfig | Self::ExportAudit | Self::ClearFault | Self::ProposeConfig => {
                Role::Admin
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub role: Role,
    /// Set for named credentials. The shared environment tokens have no name of their own.
    pub name: Option<String>,
}

impl Identity {
    pub fn label(&self) -> String {
        match (&self.name, self.role) {
            (Some(n), _) => n.clone(),
            (None, Role::Admin) => "shared admin token".into(),
            (None, Role::Operator) => "shared operator token".into(),
        }
    }
}

type Hash = [u8; 32];

#[derive(Clone)]
struct Credential {
    hash: Hash,
    identity: Identity,
}

fn digest(token: &str) -> Hash {
    Sha256::digest(token.as_bytes()).into()
}

/// The form a token takes in the token file.
pub fn hash_token(token: &str) -> String {
    digest(token).iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_hash(s: &str) -> Option<Hash> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Compares every byte, so the time taken does not depend on where two digests differ.
fn same(a: &Hash, b: &Hash) -> bool {
    a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// One credential per line: `<admin|operator> <name> <sha256 hex>`; `#` starts a comment line.
/// Errors name the line but never repeat its content, which may be a mistyped secret.
fn parse_file(text: &str) -> Result<Vec<Credential>, String> {
    let mut out: Vec<Credential> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = |m: &str| format!("line {}: {m}", i + 1);
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [role, name, hash] = parts[..] else {
            return Err(bad("expected `<admin|operator> <name> <sha256>`"));
        };
        let role = match role {
            "admin" => Role::Admin,
            "operator" => Role::Operator,
            _ => return Err(bad("role must be admin or operator")),
        };
        let hash = parse_hash(hash).ok_or_else(|| bad("the last field must be a SHA-256 in hex, not the token"))?;
        if out.iter().any(|c| c.hash == hash || c.identity.name.as_deref() == Some(name)) {
            return Err(bad("name or token is used twice"));
        }
        out.push(Credential { hash, identity: Identity { role, name: Some(name.to_string()) } });
    }
    Ok(out)
}

fn read_file(path: &Path) -> Result<String, String> {
    let shown = path.display();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).map_err(|e| format!("{shown}: {e}"))?.permissions().mode();
        if mode & 0o022 != 0 {
            return Err(format!("{shown} can be changed by other users; run chmod 600 on it"));
        }
    }
    std::fs::read_to_string(path).map_err(|e| format!("{shown}: {e}"))
}

struct TokenFile {
    path: PathBuf,
    /// Last text or error seen, so only changes are acted on and reported.
    seen: Result<String, String>,
    credentials: Vec<Credential>,
}

pub struct Auth {
    fixed: Vec<Credential>,
    file: Mutex<Option<TokenFile>>,
    recent: Mutex<HashMap<String, VecDeque<Instant>>>,
    known: Mutex<HashSet<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Auth {
    /// `fixed`: the shared tokens from the environment, valid until the process ends.
    pub fn new<'a>(fixed: impl IntoIterator<Item = (Role, &'a str)>) -> Self {
        let fixed = fixed
            .into_iter()
            .map(|(role, t)| Credential { hash: digest(t), identity: Identity { role, name: None } })
            .collect();
        Self { fixed, file: Mutex::default(), recent: Mutex::default(), known: Mutex::default() }
    }

    /// Loads the token file. Unlike a later reload, a problem here is an error.
    pub fn watch_file(&self, path: &Path) -> Result<(), String> {
        let text = read_file(path)?;
        let credentials = parse_file(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        *lock(&self.file) = Some(TokenFile { path: path.to_path_buf(), seen: Ok(text), credentials });
        Ok(())
    }

    /// Re-reads the token file. `None` if nothing changed. On a problem the previous credentials
    /// stay valid, so a typo cannot lock out the person who has to release a radio.
    pub fn reload_file(&self) -> Option<Result<usize, String>> {
        let mut guard = lock(&self.file);
        let f = guard.as_mut()?;
        let now = read_file(&f.path);
        if now == f.seen {
            return None;
        }
        f.seen = now.clone();
        Some(now.and_then(|text| parse_file(&text)).map(|c| {
            f.credentials = c;
            f.credentials.len()
        }))
    }

    pub fn has_admin(&self) -> bool {
        let file = lock(&self.file);
        self.fixed.iter().chain(file.iter().flat_map(|f| &f.credentials)).any(|c| c.identity.role == Role::Admin)
    }

    pub fn identify(&self, token: &str) -> Option<Identity> {
        let hash = digest(token);
        let file = lock(&self.file);
        let mut found = None;
        for c in self.fixed.iter().chain(file.iter().flat_map(|f| &f.credentials)) {
            if same(&hash, &c.hash) && found.is_none() {
                found = Some(c.identity.clone());
            }
        }
        found
    }

    /// True the first time an identity is seen by this process.
    pub fn first_use(&self, who: &Identity) -> bool {
        lock(&self.known).insert(who.label())
    }

    /// Never use this for releasing PTT.
    pub fn allow(&self, key: &str, now: Instant) -> bool {
        let mut map = lock(&self.recent);
        let q = map.entry(key.to_string()).or_default();
        while q.front().is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW) {
            q.pop_front();
        }
        if q.len() >= RATE_MAX {
            return false;
        }
        q.push_back(now);
        true
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Writes a token file that is not writable by others, whatever the umask.
    pub fn write_file(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    const T1: &str = "token-one-0123456789";
    const T2: &str = "token-two-0123456789";

    #[test]
    fn a_token_must_match_exactly() {
        let a = Auth::new([(Role::Operator, T1)]);
        assert!(a.identify(T1).is_some());
        for bad in ["", "token-one-012345678", "token-one-01234567890", "Token-one-0123456789", T2] {
            assert!(a.identify(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn operators_cannot_do_admin_actions() {
        for a in [Action::View, Action::Transmit, Action::Release, Action::Simulate] {
            assert_eq!(a.min_role(), Role::Operator);
        }
        for a in
            [Action::ReadConfig, Action::CheckConfig, Action::ExportAudit, Action::ClearFault, Action::ProposeConfig]
        {
            assert_eq!(a.min_role(), Role::Admin);
        }
    }

    #[test]
    fn token_file_lines_are_checked_strictly() {
        let h = hash_token(T1);
        let ok = parse_file(&format!("# comment\n\nadmin budi {h}\noperator dewi {}\n", hash_token(T2))).unwrap();
        assert_eq!(ok.len(), 2);
        for bad in [
            "admin budi".to_string(),
            format!("root budi {h}"),
            "admin budi 1234".to_string(),
            format!("admin budi {T1}"),
            format!("admin budi {h} extra"),
            format!("admin budi {h}\noperator budi {}", hash_token(T2)),
            format!("admin a {h}\noperator b {h}"),
        ] {
            let e = parse_file(&bad).err().unwrap();
            assert!(e.contains("line") && !e.contains(T1), "{e}");
        }
    }

    #[test]
    fn a_broken_token_file_keeps_the_previous_credentials_and_reports_it_once() {
        let d = crate::audit_sink::tests::tmp("auth-broken");
        let f = d.0.join("t");
        write_file(&f, &format!("operator dewi {}\n", hash_token(T1)));
        let a = Auth::new([]);
        a.watch_file(&f).unwrap();
        assert!(a.reload_file().is_none(), "unchanged");
        write_file(&f, "nonsense");
        assert!(a.reload_file().unwrap().is_err());
        assert!(a.reload_file().is_none(), "the same problem is not reported again");
        assert!(a.identify(T1).is_some());
        write_file(&f, &format!("operator dewi {}\n", hash_token(T2)));
        assert!(a.reload_file().unwrap().is_ok());
        assert!(a.identify(T1).is_none() && a.identify(T2).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_token_file_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let d = crate::audit_sink::tests::tmp("auth-perm");
        let f = d.0.join("t");
        write_file(&f, &format!("operator dewi {}\n", hash_token(T1)));
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o622)).unwrap();
        assert!(Auth::new([]).watch_file(&f).unwrap_err().contains("chmod"));
    }

    #[test]
    fn rate_limit_is_per_identity_and_recovers() {
        let a = Auth::new([]);
        let t = Instant::now();
        assert!((0..RATE_MAX).all(|_| a.allow("x", t)));
        assert!(!a.allow("x", t));
        assert!(a.allow("y", t));
        assert!(a.allow("x", t + RATE_WINDOW));
    }
}
