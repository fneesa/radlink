//! What a sound card physically is, read from Linux's `/sys/class/sound`.
//!
//! ALSA's own names are not enough: two USB sound cards of the same model get the same name and an
//! ID that depends on which one was found first. The port they are plugged into does not change.

use std::fs;
use std::path::{Path, PathBuf};

use crate::devices::{Bus, Direction};

pub const SYSFS: &str = "/sys/class/sound";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    dir: PathBuf,
    index: u32,
    pub bus: Bus,
    /// Where it is connected, such as `pci-0000:00:14.0-usb-2.3` or `pci-0000:00:1f.3`.
    pub path: Option<String>,
    pub serial: Option<String>,
}

fn read(p: PathBuf) -> Option<String> {
    let s = fs::read_to_string(p).ok()?;
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// `0000:00:1f.3`
fn is_pci_address(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b':',
            10 => *c == b'.',
            _ => c.is_ascii_hexdigit(),
        })
}

impl Card {
    /// Finds a card by its ALSA index (`0`) or ID (`PCH`).
    pub fn find(sysfs: &Path, card: &str) -> Option<Self> {
        let index = match card.parse::<u32>() {
            Ok(n) => n,
            Err(_) => fs::read_dir(sysfs).ok()?.flatten().find_map(|e| {
                let n = e.file_name().to_str()?.strip_prefix("card")?.parse().ok()?;
                (read(e.path().join("id"))? == card).then_some(n)
            })?,
        };
        let dir = sysfs.join(format!("card{index}"));
        if !dir.exists() {
            return None;
        }
        let mut found = Self { dir, index, bus: Bus::Unknown, path: None, serial: None };
        // Cards without a device, and the test drivers snd-dummy and snd-aloop, are not hardware.
        let Ok(device) = found.dir.join("device").canonicalize() else {
            found.bus = Bus::Virtual;
            return Some(found);
        };
        let name = device.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let pci = device.ancestors().find(|a| a.file_name().and_then(|n| n.to_str()).is_some_and(is_pci_address));
        let pci_address = pci.and_then(|p| p.file_name()?.to_str());
        if let Some(usb) = device.ancestors().find(|a| a.join("idVendor").exists()) {
            // 46f4 is the vendor ID of QEMU's emulated USB devices.
            found.bus = if read(usb.join("idVendor")).as_deref() == Some("46f4") { Bus::Virtual } else { Bus::Usb };
            found.serial = read(usb.join("serial"));
            found.path = read(usb.join("devpath")).map(|port| match pci_address {
                Some(p) => format!("pci-{p}-usb-{port}"),
                None => format!("usb-{port}"),
            });
        } else if let (Some(pci), Some(address)) = (pci, pci_address) {
            // 1af4 marks the emulated sound card of a QEMU or Proxmox VM: nothing is connected to it.
            let emulated = read(pci.join("subsystem_vendor")).as_deref() == Some("0x1af4");
            found.bus = if emulated { Bus::Virtual } else { Bus::Internal };
            found.path = Some(format!("pci-{address}"));
        } else {
            found.bus = if name.starts_with("snd_") { Bus::Virtual } else { Bus::Internal };
            found.path = Some(format!("platform-{name}"));
        }
        Some(found)
    }

    /// Whether the card can really record or play on this subdevice, or on any of them.
    pub fn has(&self, device: Option<u32>, direction: Direction) -> bool {
        let end = if direction == Direction::Input { 'c' } else { 'p' };
        let start = match device {
            Some(d) => format!("pcmC{}D{d}{end}", self.index),
            None => format!("pcmC{}D", self.index),
        };
        fs::read_dir(&self.dir).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.starts_with(&start) && n.ends_with(end)
            })
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Tree(PathBuf);
    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    impl Tree {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("radlink-sysfs-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("class")).unwrap();
            Tree(d)
        }
        fn file(&self, path: &str, text: &str) {
            let p = self.0.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, format!("{text}\n")).unwrap();
        }
        fn card(&self, index: u32, id: &str, device: Option<&str>, pcms: &[&str]) {
            let c = format!("class/card{index}");
            self.file(&format!("{c}/id"), id);
            for p in pcms {
                fs::create_dir_all(self.0.join(&c).join(format!("pcmC{index}{p}"))).unwrap();
            }
            if let Some(d) = device {
                let d = self.0.join("devices").join(d);
                fs::create_dir_all(&d).unwrap();
                std::os::unix::fs::symlink(d, self.0.join(c).join("device")).unwrap();
            }
        }
        fn find(&self, card: &str) -> Option<Card> {
            Card::find(&self.0.join("class"), card)
        }
    }

    #[test]
    fn equal_usb_cards_differ_by_port_and_serial() {
        let t = Tree::new("usb");
        for (i, id, port, serial) in [(1, "Device", "2", None), (2, "Device_1", "3.1", Some("A77"))] {
            let usb = format!("pci0000:00/0000:00:14.0/usb1/1-{port}");
            t.file(&format!("devices/{usb}/idVendor"), "0d8c");
            t.file(&format!("devices/{usb}/devpath"), port);
            if let Some(s) = serial {
                t.file(&format!("devices/{usb}/serial"), s);
            }
            t.card(i, id, Some(&format!("{usb}/1-{port}:1.0")), &["D0c", "D0p"]);
        }
        let (a, b) = (t.find("Device").unwrap(), t.find("Device_1").unwrap());
        assert_eq!((a.bus, a.path.as_deref(), a.serial), (Bus::Usb, Some("pci-0000:00:14.0-usb-2"), None));
        assert_eq!((b.bus, b.path.as_deref()), (Bus::Usb, Some("pci-0000:00:14.0-usb-3.1")));
        assert_eq!(b.serial.as_deref(), Some("A77"));
        assert_eq!(t.find("2").unwrap().path, b.path, "by index too");
        assert_eq!(t.find("Other"), None);
    }

    #[test]
    fn internal_cards_and_their_real_directions() {
        let t = Tree::new("pci");
        t.file("devices/pci0000:00/0000:00:1f.3/subsystem_vendor", "0x1028");
        t.card(0, "PCH", Some("pci0000:00/0000:00:1f.3"), &["D0c", "D0p", "D3p"]);
        t.card(1, "Headphones", Some("platform/bcm2835_audio"), &["D0p"]);
        let c = t.find("PCH").unwrap();
        assert_eq!((c.bus, c.path.as_deref()), (Bus::Internal, Some("pci-0000:00:1f.3")));
        assert!(c.has(Some(0), Direction::Input) && c.has(Some(3), Direction::Output));
        assert!(!c.has(Some(3), Direction::Input) && !c.has(Some(1), Direction::Output));
        let c = t.find("Headphones").unwrap();
        assert_eq!((c.bus, c.path.as_deref()), (Bus::Internal, Some("platform-bcm2835_audio")));
        assert!(!c.has(None, Direction::Input) && c.has(None, Direction::Output));
    }

    #[test]
    fn emulated_cards_are_told_apart_from_real_ones() {
        let t = Tree::new("virt");
        t.file("devices/pci0000:00/0000:00:1b.0/subsystem_vendor", "0x1af4");
        t.card(0, "Intel", Some("pci0000:00/0000:00:1b.0"), &["D0c"]);
        t.card(1, "Loopback", Some("platform/snd_aloop.0"), &["D0c"]);
        t.card(2, "Nothing", None, &["D0c"]);
        for card in ["Intel", "Loopback", "Nothing"] {
            assert_eq!(t.find(card).unwrap().bus, Bus::Virtual, "{card}");
        }
    }
}
