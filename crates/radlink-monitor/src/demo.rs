//! Sumber simulasi untuk pengembangan UI. Hasilnya TIDAK boleh dihitung sebagai bukti
//! deteksi perangkat nyata.

use std::time::{Duration, Instant};

use radlink_domain::UsbDeviceInfo;

use crate::{DeviceSource, SourceError};

/// Menampilkan satu kabel CH340 simulasi secara berkala: hadir, lalu hilang, lalu hadir lagi.
pub struct DemoSource {
    started: Instant,
    cycle: Duration,
    present_for: Duration,
}

impl DemoSource {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            cycle: Duration::from_secs(30),
            present_for: Duration::from_secs(20),
        }
    }
}

impl Default for DemoSource {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceSource for DemoSource {
    fn snapshot(&mut self) -> Result<Vec<UsbDeviceInfo>, SourceError> {
        let phase = self.started.elapsed().as_millis() % self.cycle.as_millis();
        if phase < self.present_for.as_millis() {
            Ok(vec![UsbDeviceInfo {
                instance_id: r"USB\VID_1A86&PID_7523\DEMO0001".into(),
                vid: 0x1A86,
                pid: 0x7523,
                serial: Some("DEMO0001".into()),
                description: "USB-SERIAL CH340 (simulasi)".into(),
                com_port: Some("COM3".into()),
                problem_code: None,
            }])
        } else {
            Ok(vec![])
        }
    }
}
