//! Devices, groups and join codes.
//!
//! One JSON file holds everything except the codes, which live for minutes and only in memory.
//! A change is written first and counts only if that worked.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use radlink_service::auth::hash_token;
use serde::{Deserialize, Serialize};

pub type Id = String;

const VERSION: u32 = 1;
const MAX_NAME: usize = 40;
const CODE_LETTERS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 8;
const CODE_LIFE: Duration = Duration::from_secs(15 * 60);
const MAX_WRONG: u32 = 5;
const BLOCK: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub may_speak: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: Id,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: Id,
    pub name: String,
    /// SHA-256 of the token. None until the device has joined.
    pub token: Option<String>,
    pub members: BTreeMap<Id, Member>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    version: u32,
    groups: Vec<Group>,
    devices: Vec<Device>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    Wrong,
    Blocked,
    /// The server could not store the result.
    Failed,
}

pub struct Registry {
    path: PathBuf,
    now: Stored,
    /// Device, its newest code, and when that was made.
    codes: HashMap<Id, (String, Instant)>,
    /// Wrong codes per address, and the time of the last one.
    wrong: HashMap<String, (u32, Instant)>,
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("the system has no randomness");
    b
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_code() -> String {
    let n = CODE_LETTERS.len();
    let mut code = String::new();
    while code.len() < CODE_LENGTH {
        let [b] = random::<1>();
        // Leaves out the last bytes, so every letter is equally likely.
        if usize::from(b) < 256 / n * n {
            code.push(CODE_LETTERS[usize::from(b) % n].into());
        }
    }
    code
}

fn clean_name<'a>(name: &str, taken: impl Iterator<Item = &'a str>) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(format!("a name has 1 to {MAX_NAME} characters"));
    }
    let lower = name.to_lowercase();
    if taken.map(str::to_lowercase).any(|t| t == lower) {
        return Err(format!("the name {name} is used already"));
    }
    Ok(name.to_string())
}

fn write(path: &Path, s: &Stored) -> Result<(), String> {
    let run = || -> std::io::Result<()> {
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".new");
        let mut o = OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(s)?.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    run().map_err(|e| format!("{}: {e}", path.display()))
}

impl Registry {
    /// A missing file is a first start. A damaged one is an error: starting empty would lock out
    /// every device.
    pub fn open(path: &Path) -> Result<Self, String> {
        let bad = |e: String| format!("{}: {e}", path.display());
        let now = match fs::read_to_string(path) {
            Ok(text) => {
                let s: Stored = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
                if s.version != VERSION {
                    return Err(bad(format!("version {} is not supported", s.version)));
                }
                s
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = Stored { version: VERSION, groups: Vec::new(), devices: Vec::new() };
                write(path, &s)?;
                s
            }
            Err(e) => return Err(bad(e.to_string())),
        };
        Ok(Self { path: path.into(), now, codes: HashMap::new(), wrong: HashMap::new() })
    }

    fn change<T>(&mut self, f: impl FnOnce(&mut Stored) -> Result<T, String>) -> Result<T, String> {
        let mut next = self.now.clone();
        let result = f(&mut next)?;
        write(&self.path, &next)?;
        self.now = next;
        Ok(result)
    }

    pub fn groups(&self) -> &[Group] {
        &self.now.groups
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.now.groups.iter().find(|g| g.id == id)
    }

    pub fn devices(&self) -> &[Device] {
        &self.now.devices
    }

    pub fn device(&self, id: &str) -> Option<&Device> {
        self.now.devices.iter().find(|d| d.id == id)
    }

    pub fn member(&self, group: &str, device: &str) -> Option<Member> {
        self.device(device)?.members.get(group).copied()
    }

    pub fn add_group(&mut self, name: &str) -> Result<Id, String> {
        self.change(|s| {
            let name = clean_name(name, s.groups.iter().map(|g| g.name.as_str()))?;
            let id = format!("g-{}", hex(&random::<8>()));
            s.groups.push(Group { id: id.clone(), name });
            Ok(id)
        })
    }

    pub fn remove_group(&mut self, id: &str) -> Result<(), String> {
        self.change(|s| {
            let n = s.groups.len();
            s.groups.retain(|g| g.id != id);
            s.devices.iter_mut().for_each(|d| {
                d.members.remove(id);
            });
            if s.groups.len() == n {
                Err("no such group".into())
            } else {
                Ok(())
            }
        })
    }

    pub fn add_device(&mut self, name: &str, groups: &[Id]) -> Result<Id, String> {
        self.change(|s| {
            let name = clean_name(name, s.devices.iter().map(|d| d.name.as_str()))?;
            if groups.iter().any(|g| s.groups.iter().all(|x| x.id != *g)) {
                return Err("no such group".into());
            }
            let members = groups.iter().map(|g| (g.clone(), Member { may_speak: true })).collect();
            let id = format!("d-{}", hex(&random::<8>()));
            s.devices.push(Device { id: id.clone(), name, token: None, members });
            Ok(id)
        })
    }

    pub fn remove_device(&mut self, id: &str) -> Result<(), String> {
        self.change(|s| {
            let n = s.devices.len();
            s.devices.retain(|d| d.id != id);
            if s.devices.len() == n {
                Err("no such device".into())
            } else {
                Ok(())
            }
        })?;
        self.codes.remove(id);
        Ok(())
    }

    pub fn set_member(&mut self, group: &str, device: &str, member: Option<Member>) -> Result<(), String> {
        self.change(|s| {
            if s.groups.iter().all(|g| g.id != group) {
                return Err("no such group".into());
            }
            let d = s.devices.iter_mut().find(|d| d.id == device).ok_or("no such device")?;
            match member {
                Some(m) => d.members.insert(group.into(), m),
                None => d.members.remove(group),
            };
            Ok(())
        })
    }

    /// Replaces an earlier code of the device. Its token stays valid until the new code is used.
    pub fn new_code(&mut self, device: &str, now: Instant) -> Result<String, String> {
        self.device(device).ok_or("no such device")?;
        let code = random_code();
        self.codes.insert(device.into(), (code.clone(), now));
        Ok(code)
    }

    /// Exchanges a code for the token of the device.
    pub fn join(&mut self, code: &str, address: &str, now: Instant) -> Result<(Id, String), JoinError> {
        let age = |t: Instant| now.saturating_duration_since(t);
        self.wrong.retain(|_, (_, last)| age(*last) < BLOCK);
        self.codes.retain(|_, (_, made)| age(*made) < CODE_LIFE);
        if self.wrong.get(address).is_some_and(|(n, _)| *n >= MAX_WRONG) {
            return Err(JoinError::Blocked);
        }
        let code: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
        let Some(id) = self.codes.iter().find(|(_, (c, _))| *c == code).map(|(id, _)| id.clone()) else {
            let w = self.wrong.entry(address.into()).or_insert((0, now));
            *w = (w.0 + 1, now);
            return Err(JoinError::Wrong);
        };
        let token = hex(&random::<32>());
        let hash = hash_token(&token);
        let stored = self.change(|s| {
            let d = s.devices.iter_mut().find(|d| d.id == id).ok_or("no such device")?;
            d.token = Some(hash);
            Ok(())
        });
        if let Err(e) = stored {
            // The code stays valid, so the person can try again.
            eprintln!("a device could not join: {e}");
            return Err(JoinError::Failed);
        }
        self.codes.remove(&id);
        Ok((id, token))
    }

    /// Tokens are random, so comparing their hashes does not need constant time.
    pub fn identify(&self, token: &str) -> Option<Id> {
        let hash = hash_token(token);
        self.now.devices.iter().find(|d| d.token.as_ref() == Some(&hash)).map(|d| d.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_service::testing::{tmp, TempDir};
    use std::time::Duration;

    const MINUTE: Duration = Duration::from_secs(60);

    fn new(name: &str) -> (TempDir, PathBuf, Registry) {
        let d = tmp(name);
        let p = d.0.join("state.json");
        let r = Registry::open(&p).unwrap();
        (d, p, r)
    }

    #[test]
    fn devices_and_groups_survive_a_restart() {
        let (_d, p, mut r) = new("reg-restart");
        let ops = r.add_group("Operations").unwrap();
        let post = r.add_device("Post 3", std::slice::from_ref(&ops)).unwrap();
        let ear = r.add_device("Ear", &[]).unwrap();
        r.set_member(&ops, &ear, Some(Member { may_speak: false })).unwrap();
        let code = r.new_code(&post, Instant::now()).unwrap();
        let (id, token) = r.join(&code, "10.0.0.1", Instant::now()).unwrap();
        assert_eq!(id, post);
        let r = Registry::open(&p).unwrap();
        assert_eq!(r.identify(&token).as_deref(), Some(post.as_str()));
        assert_eq!(r.identify("something else"), None);
        assert_eq!(r.member(&ops, &post), Some(Member { may_speak: true }));
        assert_eq!(r.member(&ops, &ear), Some(Member { may_speak: false }));
        assert_eq!(r.device(&post).unwrap().name, "Post 3");
    }

    #[test]
    fn a_code_works_once_and_for_fifteen_minutes() {
        let (_d, _, mut r) = new("reg-code");
        let t = Instant::now();
        let dev = r.add_device("a", &[]).unwrap();
        let code = r.new_code(&dev, t).unwrap();
        assert_eq!(code.len(), 8);
        let typed = format!(" {}-{} ", code[..4].to_lowercase(), &code[4..]);
        r.join(&typed, "x", t + 14 * MINUTE).unwrap();
        assert_eq!(r.join(&code, "x", t + 14 * MINUTE).unwrap_err(), JoinError::Wrong);
        let code = r.new_code(&dev, t).unwrap();
        assert_eq!(r.join(&code, "x", t + 15 * MINUTE).unwrap_err(), JoinError::Wrong);
    }

    #[test]
    fn five_wrong_codes_block_only_that_address() {
        let (_d, _, mut r) = new("reg-block");
        let t = Instant::now();
        let dev = r.add_device("a", &[]).unwrap();
        let code = r.new_code(&dev, t).unwrap();
        for _ in 0..5 {
            assert_eq!(r.join("AAAAAAAA", "bad", t).unwrap_err(), JoinError::Wrong);
        }
        assert_eq!(r.join(&code, "bad", t + 14 * MINUTE).unwrap_err(), JoinError::Blocked);
        r.join(&code, "good", t + 14 * MINUTE).unwrap();
        let code = r.new_code(&dev, t + 15 * MINUTE).unwrap();
        r.join(&code, "bad", t + 15 * MINUTE).unwrap();
    }

    #[test]
    fn the_file_holds_no_token_or_code() {
        let (_d, p, mut r) = new("reg-secret");
        let dev = r.add_device("a", &[]).unwrap();
        let code = r.new_code(&dev, Instant::now()).unwrap();
        let (_, token) = r.join(&code, "x", Instant::now()).unwrap();
        r.new_code(&dev, Instant::now()).unwrap();
        r.add_group("b").unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains(&token) && !text.contains(&code));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_new_code_does_not_end_the_old_token_until_it_is_used() {
        let (_d, _, mut r) = new("reg-again");
        let t = Instant::now();
        let dev = r.add_device("a", &[]).unwrap();
        let first = r.new_code(&dev, t).unwrap();
        let (_, old) = r.join(&first, "x", t).unwrap();
        let unused = r.new_code(&dev, t).unwrap();
        let code = r.new_code(&dev, t).unwrap();
        assert_eq!(r.join(&unused, "x", t).unwrap_err(), JoinError::Wrong, "only the newest code counts");
        assert!(r.identify(&old).is_some());
        let (_, new) = r.join(&code, "x", t).unwrap();
        assert!(r.identify(&old).is_none() && r.identify(&new).is_some());
    }

    #[test]
    fn a_removed_device_has_no_token_and_no_code() {
        let (_d, _, mut r) = new("reg-remove");
        let t = Instant::now();
        let dev = r.add_device("a", &[]).unwrap();
        let code = r.new_code(&dev, t).unwrap();
        let (_, token) = r.join(&code, "x", t).unwrap();
        let code = r.new_code(&dev, t).unwrap();
        r.remove_device(&dev).unwrap();
        assert!(r.identify(&token).is_none());
        assert_eq!(r.join(&code, "x", t).unwrap_err(), JoinError::Wrong);
        assert!(r.new_code(&dev, t).is_err() && r.remove_device(&dev).is_err());
    }

    #[test]
    fn removing_a_group_removes_its_memberships() {
        let (_d, _, mut r) = new("reg-group");
        let g = r.add_group("Operations").unwrap();
        let dev = r.add_device("a", std::slice::from_ref(&g)).unwrap();
        r.remove_group(&g).unwrap();
        assert!(r.member(&g, &dev).is_none() && r.device(&dev).unwrap().members.is_empty());
        assert!(r.set_member(&g, &dev, Some(Member { may_speak: true })).is_err());
    }

    #[test]
    fn a_damaged_file_is_an_error_and_not_an_empty_start() {
        let (_d, p, mut r) = new("reg-damaged");
        r.add_group("Operations").unwrap();
        for bad in ["", "{", "{\"version\":2,\"groups\":[],\"devices\":[]}"] {
            std::fs::write(&p, bad).unwrap();
            let e = Registry::open(&p).err().unwrap();
            assert!(e.contains("state.json"), "{e}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), bad, "the file is left for the administrator");
        }
    }

    #[test]
    fn a_change_that_cannot_be_written_is_not_made() {
        let (d, _, mut r) = new("reg-write");
        let g = r.add_group("Operations").unwrap();
        std::fs::remove_dir_all(&d.0).unwrap();
        assert!(r.add_group("Other").is_err() && r.remove_group(&g).is_err());
        assert_eq!(r.groups().iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["Operations"]);
    }

    #[test]
    fn names_are_checked() {
        let (_d, _, mut r) = new("reg-names");
        let id = r.add_device("  Pos Jaga Ä1 ", &[]).unwrap();
        assert_eq!(r.device(&id).unwrap().name, "Pos Jaga Ä1");
        for bad in ["", "   ", "a\nb", &"x".repeat(41), "pos jaga ä1"] {
            assert!(r.add_device(bad, &[]).is_err(), "{bad:?}");
        }
        r.add_group(&"x".repeat(40)).unwrap();
        r.add_group("Pos Jaga Ä1").unwrap();
        assert!(r.add_group("Pos Jaga Ä1").is_err());
        assert!(r.add_device("b", &["no such group".into()]).is_err());
    }
}
