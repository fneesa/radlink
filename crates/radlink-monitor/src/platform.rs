//! Sumber perangkat untuk sistem operasi nyata.
//!
//! - Windows: enumerasi perangkat USB lewat SetupAPI + status Configuration Manager
//!   (lihat `platform/setupapi.rs`). Hanya membaca; tidak membuka port dan tidak menulis.
//! - Platform lain: `Unsupported`.
//!
//! Parser string di modul ini bersifat murni dan diuji di semua platform.

use radlink_domain::UsbDeviceInfo;

use crate::{DeviceSource, SourceError};

#[cfg(windows)]
mod setupapi;

pub struct PlatformSource;

impl DeviceSource for PlatformSource {
    fn snapshot(&mut self) -> Result<Vec<UsbDeviceInfo>, SourceError> {
        #[cfg(windows)]
        {
            setupapi::enumerate_usb()
        }
        #[cfg(not(windows))]
        {
            Err(SourceError::Unsupported(
                "Deteksi perangkat nyata hanya tersedia di Windows. Gunakan mode demo (--demo).".into(),
            ))
        }
    }
}

/// Mengambil VID dan PID dari ID instans PnP, mis. `USB\VID_1A86&PID_7523\5&1`.
pub fn parse_vid_pid(instance_id: &str) -> Option<(u16, u16)> {
    let upper = instance_id.to_ascii_uppercase();
    let vid = field_after(&upper, "VID_")?;
    let pid = field_after(&upper, "PID_")?;
    Some((
        u16::from_str_radix(vid, 16).ok()?,
        u16::from_str_radix(pid, 16).ok()?,
    ))
}

fn field_after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = text.find(key)? + key.len();
    let rest = &text[start..];
    let end = rest.find(['&', '\\']).unwrap_or(rest.len());
    let value = &rest[..end];
    (value.len() == 4).then_some(value)
}

/// Serial number dianggap ada hanya jika segmen terakhir ID instans tidak berisi `&`.
/// Segmen yang berisi `&` adalah ID yang dibuat Windows, bukan serial pabrik.
pub fn parse_serial(instance_id: &str) -> Option<String> {
    let last = instance_id.rsplit('\\').next()?;
    if last.is_empty() || last.contains('&') {
        None
    } else {
        Some(last.to_string())
    }
}

/// Mengambil `COMn` dari nama perangkat seperti `USB-SERIAL CH340 (COM3)`.
pub fn parse_com_port(friendly_name: &str) -> Option<String> {
    let open = friendly_name.rfind("(COM")?;
    let inner = &friendly_name[open + 1..];
    let close = inner.find(')')?;
    let name = &inner[..close];
    let digits = name.strip_prefix("COM")?;
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vid_pid_from_usb_instance_id() {
        assert_eq!(parse_vid_pid(r"USB\VID_1A86&PID_7523\5&1A2B3C&0&2"), Some((0x1A86, 0x7523)));
        assert_eq!(parse_vid_pid(r"usb\vid_10c4&pid_ea60\0001"), Some((0x10C4, 0xEA60)));
    }

    #[test]
    fn rejects_non_usb_or_malformed_ids() {
        assert_eq!(parse_vid_pid(r"ACPI\PNP0501\0"), None);
        assert_eq!(parse_vid_pid(r"USB\VID_1A8&PID_7523\x"), None);
    }

    #[test]
    fn serial_only_when_last_segment_is_not_windows_generated() {
        assert_eq!(parse_serial(r"USB\VID_1A86&PID_7523\A10B2C"), Some("A10B2C".into()));
        assert_eq!(parse_serial(r"USB\VID_1A86&PID_7523\5&1A2B3C&0&2"), None);
    }

    #[test]
    fn extracts_com_port_from_friendly_name() {
        assert_eq!(parse_com_port("USB-SERIAL CH340 (COM3)"), Some("COM3".into()));
        assert_eq!(parse_com_port("Silicon Labs CP210x (COM12)"), Some("COM12".into()));
        assert_eq!(parse_com_port("USB Serial Device"), None);
        assert_eq!(parse_com_port("Something (COMX)"), None);
    }
}
