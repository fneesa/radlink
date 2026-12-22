//! First-time setup of a data directory: configuration, credentials and folders.

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use radlink_service::auth::hash_token;

const EXAMPLE: &str = include_str!("../../../configs/gateway.example.toml");
/// The line in the example that is replaced by the real path.
const TOKENS_LINE: &str = "# tokens_file = \"configs/tokens\"";

/// Where everything lives when the gateway runs with `--data-dir`.
pub struct DataDir(pub PathBuf);

impl DataDir {
    pub fn config(&self) -> PathBuf {
        self.0.join("gateway.toml")
    }
    pub fn tokens(&self) -> PathBuf {
        self.0.join("tokens")
    }
    pub fn audit(&self) -> PathBuf {
        self.0.join("audit")
    }
    /// Holds the generated tokens in clear text until the owner deletes it.
    pub fn first_login(&self) -> PathBuf {
        self.0.join("FIRST-LOGIN.txt")
    }

    /// Creates what is missing and never changes what exists. Returns true if tokens were made.
    pub fn init(&self) -> Result<bool, Box<dyn Error>> {
        std::fs::create_dir_all(self.audit())?;
        let made = if self.tokens().exists() {
            false
        } else {
            let (admin, operator) = (random_token()?, random_token()?);
            // The clear text goes first: a hash without its token would lock everyone out.
            create(
                &self.first_login(),
                &format!(
                    "RADLINK gateway tokens. Store them safely, then delete this file.\r\n\r\n\
                     admin: {admin}\r\noperator: {operator}\r\n"
                ),
            )?;
            let (admin, operator) = (hash_token(&admin), hash_token(&operator));
            create(&self.tokens(), &format!("admin admin {admin}\noperator operator {operator}\n"))?;
            true
        };
        if !self.config().exists() {
            let path = self.tokens().to_str().ok_or("the data directory is not valid Unicode")?.to_string();
            let line = format!("tokens_file = {}", toml::Value::String(path));
            create(&self.config(), &EXAMPLE.replace(TOKENS_LINE, &line))?;
        }
        Ok(made)
    }
}

/// Writes a new file; an existing one is an error, so nothing is ever overwritten.
fn create(path: &Path, text: &str) -> Result<(), Box<dyn Error>> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path).map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => format!("{} exists already; move it away first", path.display()),
        _ => format!("cannot create {}: {e}", path.display()),
    })?;
    f.write_all(text.as_bytes())?;
    Ok(f.sync_all()?)
}

fn random_token() -> Result<String, Box<dyn Error>> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| format!("no random numbers from the system: {e}"))?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// Changes the configuration file and keeps the previous one next to it.
pub fn replace(path: &Path, new: &str) -> std::io::Result<()> {
    let mut backup = path.as_os_str().to_owned();
    backup.push(".bak");
    std::fs::copy(path, &backup)?;
    // Written in place: a replaced file would lose its owner and permissions.
    std::fs::write(path, new)?;
    let (path, backup) = (path.display(), Path::new(&backup).display());
    println!("\nSaved in {path}; the previous file is {backup}. Restart the gateway now.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_service::auth::{Auth, Role};

    fn fresh(name: &str) -> DataDir {
        let d = std::env::temp_dir().join(format!("radlink setup' {name} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        DataDir(d)
    }

    fn login(d: &DataDir, role: &str) -> String {
        let text = std::fs::read_to_string(d.first_login()).unwrap();
        let line = text.lines().find_map(|l| l.strip_prefix(&format!("{role}: ")));
        line.unwrap().to_string()
    }

    #[test]
    fn a_new_directory_gets_a_config_that_accepts_the_generated_tokens() {
        let d = fresh("new");
        assert!(d.init().unwrap());
        assert!(d.audit().is_dir());
        let cfg = radlink_config::parse(&std::fs::read_to_string(d.config()).unwrap()).unwrap();
        assert_eq!(cfg.auth.tokens_file.as_deref(), d.tokens().to_str(), "spaces and quotes in the path survive");
        let auth = Auth::new([]);
        auth.watch_file(&d.tokens()).unwrap();
        assert_eq!(auth.identify(&login(&d, "admin")).unwrap().role, Role::Admin);
        assert_eq!(auth.identify(&login(&d, "operator")).unwrap().role, Role::Operator);
        assert_ne!(login(&d, "admin"), login(&d, "operator"));
        assert!(login(&d, "admin").len() >= 64);
        assert!(!std::fs::read_to_string(d.tokens()).unwrap().contains(&login(&d, "admin")), "only hashes");
        std::fs::remove_dir_all(&d.0).unwrap();
    }

    #[test]
    fn a_second_run_changes_nothing() {
        let d = fresh("again");
        d.init().unwrap();
        std::fs::remove_file(d.first_login()).unwrap();
        std::fs::write(d.config(), "mine").unwrap();
        let tokens = std::fs::read(d.tokens()).unwrap();
        assert!(!d.init().unwrap());
        assert_eq!(std::fs::read_to_string(d.config()).unwrap(), "mine");
        assert_eq!(std::fs::read(d.tokens()).unwrap(), tokens);
        assert!(!d.first_login().exists());
        std::fs::remove_dir_all(&d.0).unwrap();
    }
}
