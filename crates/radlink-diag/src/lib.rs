//! Diagnostik: log file append-only, penyamaran serial number, dan redaksi ekspor.
//!
//! Serial number adalah data perangkat pribadi. Di luar aplikasi (ekspor, tampilan log)
//! hanya 4 karakter terakhir yang ditampilkan.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use radlink_domain::UsbDeviceInfo;

const LOG_FILE_NAME: &str = "radlink.log";

/// Menyamarkan serial: `****ABCD`. Serial pendek sepenuhnya disamarkan.
pub fn mask_serial(serial: &str) -> String {
    let chars: Vec<char> = serial.chars().collect();
    if chars.len() <= 4 {
        "****".to_string()
    } else {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("****{tail}")
    }
}

/// Salinan perangkat yang aman untuk ekspor: serial dan segmennya di ID instans disamarkan.
pub fn redact_device(device: &UsbDeviceInfo) -> UsbDeviceInfo {
    let mut out = device.clone();
    if let Some(serial) = &device.serial {
        let masked = mask_serial(serial);
        out.instance_id = out.instance_id.replace(serial.as_str(), &masked);
        out.serial = Some(masked);
    }
    out
}

/// Waktu UTC sekarang dalam format `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc(secs)
}

/// Mengubah detik sejak epoch menjadi `YYYY-MM-DDTHH:MM:SSZ` (kalender Gregorian proleptik).
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Algoritma tanggal dari Howard Hinnant: hari sejak 1970-01-01 -> (tahun, bulan, hari).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Log file yang hanya menambah baris. Tidak pernah menimpa berkas lama.
#[derive(Debug, Clone)]
pub struct FileJournal {
    path: PathBuf,
}

impl FileJournal {
    /// Membuka (membuat bila belum ada) log di dalam `dir`.
    pub fn open(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(LOG_FILE_NAME);
        // Uji bahwa berkas dapat ditulis sejak awal, agar kegagalan terlihat saat start.
        OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, level: &str, message: &str) -> io::Result<()> {
        let mut file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        // Satu baris per event; baris baru di dalam pesan dihapus agar log tetap satu baris.
        let clean = message.replace(['\r', '\n'], " ");
        writeln!(file, "{} [{level}] {clean}", utc_now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(serial: Option<&str>) -> UsbDeviceInfo {
        UsbDeviceInfo {
            instance_id: match serial {
                Some(s) => format!(r"USB\VID_1A86&PID_7523\{s}"),
                None => r"USB\VID_1A86&PID_7523\5&1&0&2".into(),
            },
            vid: 0x1A86,
            pid: 0x7523,
            serial: serial.map(str::to_string),
            description: "t".into(),
            com_port: None,
            problem_code: None,
        }
    }

    #[test]
    fn serial_is_masked_to_last_four() {
        assert_eq!(mask_serial("A10B2C3D"), "****2C3D");
        assert_eq!(mask_serial("ABCD"), "****");
        assert_eq!(mask_serial("AB"), "****");
    }

    #[test]
    fn redaction_removes_serial_from_instance_id() {
        let red = redact_device(&device(Some("A10B2C3D")));
        assert_eq!(red.serial.as_deref(), Some("****2C3D"));
        assert!(!red.instance_id.contains("A10B2C3D"));
        assert!(red.instance_id.ends_with("****2C3D"));
    }

    #[test]
    fn redaction_keeps_devices_without_serial_unchanged() {
        let d = device(None);
        assert_eq!(redact_device(&d), d);
    }

    #[test]
    fn utc_formatting_matches_known_instants() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_709_251_199), "2024-02-29T23:59:59Z");
    }

    #[test]
    fn journal_appends_single_line_entries() {
        let dir = std::env::temp_dir().join(format!("radlink-diag-test-{}", std::process::id()));
        let journal = FileJournal::open(&dir).unwrap();
        journal.append("info", "baris pertama\nbaris kedua").unwrap();
        journal.append("error", "kedua").unwrap();
        let text = fs::read_to_string(journal.path()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("[info] baris pertama baris kedua"));
        assert!(lines[1].contains("[error] kedua"));
        let _ = fs::remove_dir_all(&dir);
    }
}
