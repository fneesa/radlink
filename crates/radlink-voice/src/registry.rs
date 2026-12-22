//! Devices, groups and join codes.
//!
//! One JSON file holds everything except the codes, which live for minutes and only in memory.
//! A change is written first and counts only if that worked.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use radlink_service::auth::hash_token;
use serde::{Deserialize, Serialize};

pub type Id = String;

const VERSION: u32 = 1;
const MAX_NAME: usize = 40;
/// Leaves room for the name of the radio.
const MAX_GATEWAY_NAME: usize = 24;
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
    /// Set for a radio of a gateway that has joined as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<GatewayRadio>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayRadio {
    pub name: String,
    /// The number of the radio in the configuration of the gateway.
    pub radio: u8,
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
    /// A code for a gateway was used for one device, or the other way round.
    Kind,
    /// The server could not store the result.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Device(Id),
    /// The radios of the gateway with this name. New ones start in the group.
    Gateway {
        name: String,
        group: Id,
    },
}

struct Code {
    text: String,
    made: Instant,
    target: Target,
}

pub struct Registry {
    path: PathBuf,
    now: Stored,
    /// At most one for each device and each gateway.
    codes: Vec<Code>,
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

/// A free name as close to `wanted` as possible. The person who enters the code cannot choose another.
fn fit_name(wanted: &str, taken: &[Device]) -> String {
    (1..)
        .map(|n| {
            let end = if n == 1 { String::new() } else { format!(" {n}") };
            let start: String = wanted.chars().take(MAX_NAME - end.len()).collect();
            format!("{}{end}", start.trim_end())
        })
        .find(|name| taken.iter().all(|d| d.name.to_lowercase() != name.to_lowercase()))
        .expect("there is always another number")
}

fn write(path: &Path, s: &Stored) -> Result<(), String> {
    let bad = |e: String| format!("{}: {e}", path.display());
    let text = serde_json::to_string_pretty(s).map_err(|e| bad(e.to_string()))?;
    radlink_service::write_private(path, text.as_bytes()).map_err(|e| bad(e.to_string()))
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
        Ok(Self { path: path.into(), now, codes: Vec::new(), wrong: HashMap::new() })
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
        })?;
        self.codes.retain(|c| !matches!(&c.target, Target::Gateway { group, .. } if group == id));
        Ok(())
    }

    pub fn add_device(&mut self, name: &str, groups: &[Id]) -> Result<Id, String> {
        self.change(|s| {
            let name = clean_name(name, s.devices.iter().map(|d| d.name.as_str()))?;
            if groups.iter().any(|g| s.groups.iter().all(|x| x.id != *g)) {
                return Err("no such group".into());
            }
            let members = groups.iter().map(|g| (g.clone(), Member { may_speak: true })).collect();
            let id = format!("d-{}", hex(&random::<8>()));
            s.devices.push(Device { id: id.clone(), name, token: None, members, gateway: None });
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
        self.codes.retain(|c| c.target != Target::Device(id.into()));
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
        let target = Target::Device(device.into());
        self.codes.retain(|c| c.target != target);
        Ok(self.add_code(target, now))
    }

    /// A code for all radios of a gateway. A gateway that has joined before is known by its name.
    pub fn new_gateway_code(&mut self, name: &str, group: &str, now: Instant) -> Result<String, String> {
        let name = clean_name(name, std::iter::empty())?;
        if name.chars().count() > MAX_GATEWAY_NAME {
            return Err(format!("the name of a gateway has 1 to {MAX_GATEWAY_NAME} characters"));
        }
        self.group(group).ok_or("no such group")?;
        let same = |other: &str| other.to_lowercase() == name.to_lowercase();
        self.codes.retain(|c| !matches!(&c.target, Target::Gateway { name, .. } if same(name)));
        let known = self.now.devices.iter().filter_map(|d| d.gateway.as_ref()).find(|g| same(&g.name));
        let name = known.map_or(name.clone(), |g| g.name.clone());
        Ok(self.add_code(Target::Gateway { name, group: group.into() }, now))
    }

    fn add_code(&mut self, target: Target, now: Instant) -> String {
        let text = random_code();
        self.codes.push(Code { text: text.clone(), made: now, target });
        text
    }

    /// The position of a valid code. Counts wrong ones.
    fn find_code(&mut self, code: &str, address: &str, now: Instant) -> Result<usize, JoinError> {
        let age = |t: Instant| now.saturating_duration_since(t);
        self.wrong.retain(|_, (_, last)| age(*last) < BLOCK);
        self.codes.retain(|c| age(c.made) < CODE_LIFE);
        if self.wrong.get(address).is_some_and(|(n, _)| *n >= MAX_WRONG) {
            return Err(JoinError::Blocked);
        }
        let code: String = code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_uppercase();
        self.codes.iter().position(|c| c.text == code).ok_or_else(|| {
            let w = self.wrong.entry(address.into()).or_insert((0, now));
            *w = (w.0 + 1, now);
            JoinError::Wrong
        })
    }

    /// Stores a change that a code allows, and uses the code up.
    fn redeem<T>(&mut self, code: usize, f: impl FnOnce(&mut Stored) -> Result<T, String>) -> Result<T, JoinError> {
        let result = self.change(f).map_err(|e| {
            // The code stays valid, so the person can try again.
            eprintln!("a device could not join: {e}");
            JoinError::Failed
        })?;
        self.codes.remove(code);
        Ok(result)
    }

    /// Exchanges a code for the token of the device.
    pub fn join(&mut self, code: &str, address: &str, now: Instant) -> Result<(Id, String), JoinError> {
        let code = self.find_code(code, address, now)?;
        let Target::Device(id) = self.codes[code].target.clone() else { return Err(JoinError::Kind) };
        let token = hex(&random::<32>());
        let hash = hash_token(&token);
        self.redeem(code, |s| {
            let d = s.devices.iter_mut().find(|d| d.id == id).ok_or("no such device")?;
            d.token = Some(hash);
            Ok((id, token))
        })
    }

    /// Exchanges a code for a device and a token for each radio (number and name) of a gateway. A
    /// radio that has joined before stays the same device, with the name and groups it has here.
    pub fn join_gateway(
        &mut self,
        code: &str,
        radios: &[(u8, String)],
        address: &str,
        now: Instant,
    ) -> Result<Vec<(u8, Id, String)>, JoinError> {
        let code = self.find_code(code, address, now)?;
        let Target::Gateway { name, group } = self.codes[code].target.clone() else { return Err(JoinError::Kind) };
        self.redeem(code, |s| {
            let mut made = Vec::new();
            for (radio, called) in radios {
                let token = hex(&random::<32>());
                let hash = Some(hash_token(&token));
                let place = Some(GatewayRadio { name: name.clone(), radio: *radio });
                let id = if let Some(d) = s.devices.iter_mut().find(|d| d.gateway == place) {
                    d.token = hash;
                    d.id.clone()
                } else {
                    let called: String = called.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                    let called = if called.trim().is_empty() { format!("Radio {radio}") } else { called };
                    let id = format!("d-{}", hex(&random::<8>()));
                    s.devices.push(Device {
                        id: id.clone(),
                        name: fit_name(&format!("{name} {}", called.trim()), &s.devices),
                        token: hash,
                        members: [(group.clone(), Member { may_speak: true })].into(),
                        gateway: place,
                    });
                    id
                };
                made.push((*radio, id, token));
            }
            Ok(made)
        })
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

    fn radios(names: &[&str]) -> Vec<(u8, String)> {
        (1..).zip(names.iter().map(|n| n.to_string())).collect()
    }

    fn names(r: &Registry) -> Vec<&str> {
        r.devices().iter().map(|d| d.name.as_str()).collect()
    }

    #[test]
    fn one_code_makes_a_device_for_each_radio_of_a_gateway() {
        let (_d, p, mut r) = new("reg-gateway");
        let t = Instant::now();
        let ops = r.add_group("Operations").unwrap();
        let code = r.new_gateway_code(" Site 1 ", &ops, t).unwrap();
        let made = r.join_gateway(&code, &radios(&["Radio VHF", "Radio UHF"]), "x", t).unwrap();
        assert_eq!(names(&r), ["Site 1 Radio VHF", "Site 1 Radio UHF"]);
        let r2 = Registry::open(&p).unwrap();
        for (n, (radio, id, token)) in (1..).zip(&made) {
            assert_eq!(*radio, n);
            assert_eq!(r2.identify(token).as_ref(), Some(id), "after a restart, too");
            assert_eq!(r2.member(&ops, id), Some(Member { may_speak: true }));
            assert_eq!(r2.device(id).unwrap().gateway, Some(GatewayRadio { name: "Site 1".into(), radio: n }));
        }
        assert_ne!(made[0].2, made[1].2);
        assert_eq!(r.join_gateway(&code, &radios(&["Radio VHF"]), "x", t).unwrap_err(), JoinError::Wrong, "once");
        let code = r.new_gateway_code("Site 1", &ops, t).unwrap();
        let late = r.join_gateway(&code, &radios(&["Radio VHF"]), "x", t + 15 * MINUTE);
        assert_eq!(late.unwrap_err(), JoinError::Wrong);
    }

    #[test]
    fn a_gateway_that_joins_again_keeps_its_devices() {
        let (_d, _, mut r) = new("reg-gateway-again");
        let t = Instant::now();
        let (ops, shop) = (r.add_group("Operations").unwrap(), r.add_group("Workshop").unwrap());
        let join = |r: &mut Registry, name: &str, group: &str, list: &[&str]| {
            let code = r.new_gateway_code(name, group, t).unwrap();
            r.join_gateway(&code, &radios(list), "x", t).unwrap()
        };
        let first = join(&mut r, "Site 1", &ops, &["Radio VHF"]);
        let other = join(&mut r, "Site 2", &ops, &["Radio VHF"]);
        r.set_member(&ops, &first[0].1, None).unwrap();
        r.set_member(&shop, &first[0].1, Some(Member { may_speak: false })).unwrap();

        let again = join(&mut r, "site 1", &ops, &["Renamed", "Radio UHF"]);
        assert_eq!(again[0].1, first[0].1);
        assert!(r.identify(&first[0].2).is_none() && r.identify(&again[0].2).is_some(), "only the new token counts");
        assert_eq!(r.member(&shop, &first[0].1), Some(Member { may_speak: false }));
        assert!(r.member(&ops, &first[0].1).is_none(), "what the administrator has chosen stays");
        assert!(r.member(&ops, &again[1].1).is_some());
        assert_eq!(names(&r), ["Site 1 Radio VHF", "Site 2 Radio VHF", "Site 1 Radio UHF"]);
        assert!(r.identify(&other[0].2).is_some());
    }

    #[test]
    fn a_name_that_does_not_fit_is_made_to_fit() {
        let (_d, _, mut r) = new("reg-gateway-names");
        let t = Instant::now();
        let ops = r.add_group("Operations").unwrap();
        r.add_device("Site 1 Radio VHF", &[]).unwrap();
        let code = r.new_gateway_code("Site 1", &ops, t).unwrap();
        let long = "ä".repeat(60);
        let list = radios(&["Radio VHF", "Radio VHF", &long, &long, "  ", "a\nb"]);
        r.join_gateway(&code, &list, "x", t).unwrap();
        let names = names(&r);
        assert_eq!(names[1..3], ["Site 1 Radio VHF 2", "Site 1 Radio VHF 3"]);
        assert_eq!(names[3], format!("Site 1 {}", "ä".repeat(33)));
        assert_eq!(names[4], format!("Site 1 {} 2", "ä".repeat(31)));
        assert_eq!(names[5..], ["Site 1 Radio 5", "Site 1 a b"]);
        for bad in ["", " ", "a\nb", &"x".repeat(25)] {
            assert!(r.new_gateway_code(bad, &ops, t).is_err(), "{bad:?}");
        }
        assert!(r.new_gateway_code("Site 2", "no such group", t).is_err());
    }

    #[test]
    fn a_code_of_the_wrong_kind_says_so_and_stays_valid() {
        let (_d, _, mut r) = new("reg-gateway-kind");
        let t = Instant::now();
        let ops = r.add_group("Operations").unwrap();
        let phone = r.add_device("Post 3", &[]).unwrap();
        let (for_phone, for_gateway) = (r.new_code(&phone, t).unwrap(), r.new_gateway_code("Site 1", &ops, t).unwrap());
        for _ in 0..6 {
            assert_eq!(r.join(&for_gateway, "x", t).unwrap_err(), JoinError::Kind);
            assert_eq!(r.join_gateway(&for_phone, &radios(&["a"]), "x", t).unwrap_err(), JoinError::Kind);
        }
        r.join(&for_phone, "x", t).unwrap();
        r.join_gateway(&for_gateway, &radios(&["a"]), "x", t).unwrap();
    }

    #[test]
    fn only_the_newest_code_of_a_gateway_counts_and_none_without_its_group() {
        let (_d, _, mut r) = new("reg-gateway-codes");
        let t = Instant::now();
        let ops = r.add_group("Operations").unwrap();
        let old = r.new_gateway_code("Site 1", &ops, t).unwrap();
        let other = r.new_gateway_code("Site 2", &ops, t).unwrap();
        let new = r.new_gateway_code("SITE 1", &ops, t).unwrap();
        assert_eq!(r.join_gateway(&old, &radios(&["a"]), "x", t).unwrap_err(), JoinError::Wrong);
        r.join_gateway(&other, &radios(&["a"]), "x", t).unwrap();
        r.remove_group(&ops).unwrap();
        assert_eq!(r.join_gateway(&new, &radios(&["a"]), "x", t).unwrap_err(), JoinError::Wrong);
    }

    #[test]
    fn wrong_gateway_codes_block_an_address_and_a_failed_write_uses_no_code() {
        let (d, _, mut r) = new("reg-gateway-write");
        let t = Instant::now();
        let ops = r.add_group("Operations").unwrap();
        let code = r.new_gateway_code("Site 1", &ops, t).unwrap();
        for _ in 0..5 {
            assert_eq!(r.join_gateway("AAAAAAAA", &radios(&["a"]), "bad", t).unwrap_err(), JoinError::Wrong);
        }
        assert_eq!(r.join_gateway(&code, &radios(&["a"]), "bad", t).unwrap_err(), JoinError::Blocked);
        std::fs::remove_dir_all(&d.0).unwrap();
        assert_eq!(r.join_gateway(&code, &radios(&["a", "b"]), "x", t).unwrap_err(), JoinError::Failed);
        assert!(r.devices().is_empty());
        std::fs::create_dir_all(&d.0).unwrap();
        assert_eq!(r.join_gateway(&code, &radios(&["a", "b"]), "x", t).unwrap().len(), 2);
    }

    #[test]
    fn a_file_from_before_gateways_is_read_and_devices_are_written_as_before() {
        let (_d, p, _) = new("reg-gateway-old");
        let old = r#"{"version":1,"groups":[],"devices":[{"id":"d-1","name":"Post 3","token":null,"members":{}}]}"#;
        std::fs::write(&p, old).unwrap();
        let mut r = Registry::open(&p).unwrap();
        assert_eq!(r.device("d-1").unwrap().gateway, None);
        r.add_group("Operations").unwrap();
        assert!(!std::fs::read_to_string(&p).unwrap().contains("gateway"));
    }
}
