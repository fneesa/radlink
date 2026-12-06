//! Service inti RADLINK: menggabungkan monitor, database kompatibilitas, dan jurnal.
//!
//! UI (web maupun desktop) hanya membaca dari [`Service`]. Tidak ada logika identifikasi
//! di lapisan UI. Service ini tidak pernah mengirim byte ke perangkat.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use radlink_compat::CompatDb;
use radlink_diag::{FileJournal, redact_device, utc_now};
use radlink_domain::{CableIdentification, DetectionReport, UsbDeviceInfo, evaluate};
use radlink_monitor::{MonitorEvent, MonitorHandle};
use serde::Serialize;
use tokio::sync::broadcast::{self, error::RecvError};

const MAX_JOURNAL: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JournalEntry {
    pub at: String,
    pub level: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceView {
    pub device: UsbDeviceInfo,
    pub cable: CableIdentification,
    pub report: DetectionReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub mode: &'static str,
    pub source_ok: bool,
    pub source_message: String,
    pub db_version: String,
    pub devices: Vec<DeviceView>,
}

#[derive(Debug, Serialize)]
struct ExportReport<'a> {
    generated_at: String,
    mode: &'a str,
    db_version: &'a str,
    devices: Vec<DeviceView>,
}

struct Journal {
    entries: VecDeque<JournalEntry>,
    file: Option<FileJournal>,
}

#[derive(Clone)]
pub struct Service {
    monitor: MonitorHandle,
    db: Arc<CompatDb>,
    mode: &'static str,
    journal: Arc<Mutex<Journal>>,
}

impl Service {
    /// Membuat service dan mulai mencatat event monitor ke jurnal.
    /// Bila `log_dir` diisi, setiap entri juga ditulis ke `radlink.log` di direktori itu.
    pub fn new(
        monitor: MonitorHandle,
        db: CompatDb,
        mode: &'static str,
        log_dir: Option<&Path>,
    ) -> std::io::Result<Self> {
        let file = match log_dir {
            Some(dir) => Some(FileJournal::open(dir)?),
            None => None,
        };
        let journal = Arc::new(Mutex::new(Journal {
            entries: VecDeque::new(),
            file,
        }));
        // Status awal sumber sudah ada sebelum berlangganan; catat agar tidak hilang dari jurnal.
        let initial = monitor.state();
        if initial.source_ok {
            record(&journal, "info", initial.source_message.clone());
        } else {
            record(&journal, "error", initial.source_message.clone());
        }

        let service = Self {
            monitor,
            db: Arc::new(db),
            mode,
            journal,
        };
        service.spawn_journal_thread();
        Ok(service)
    }

    fn spawn_journal_thread(&self) {
        let mut rx = self.monitor.subscribe();
        let journal = self.journal.clone();
        std::thread::Builder::new()
            .name("radlink-journal".into())
            .spawn(move || loop {
                match rx.blocking_recv() {
                    Ok(event) => {
                        let (level, message) = describe(&event);
                        record(&journal, level, message);
                    }
                    Err(RecvError::Lagged(missed)) => {
                        record(&journal, "warn", format!("{missed} event terlewat"));
                    }
                    Err(RecvError::Closed) => break,
                }
            })
            .expect("spawn radlink-journal thread");
    }

    /// Keadaan saat ini: setiap perangkat stabil beserta identifikasi kabel dan laporan bertahap.
    pub fn snapshot(&self) -> Snapshot {
        let state = self.monitor.state();
        let devices = state
            .devices
            .into_iter()
            .map(|device| self.view(device))
            .collect();
        Snapshot {
            mode: self.mode,
            source_ok: state.source_ok,
            source_message: state.source_message,
            db_version: self.db.manifest().data_version.clone(),
            devices,
        }
    }

    /// Entri jurnal, terbaru di depan.
    pub fn journal(&self) -> Vec<JournalEntry> {
        lock(&self.journal).entries.iter().cloned().collect()
    }

    /// Event mentah dari monitor untuk konsumen yang butuh aliran langsung (mis. SSE).
    pub fn subscribe(&self) -> broadcast::Receiver<MonitorEvent> {
        self.monitor.subscribe()
    }

    /// Laporan JSON untuk dibagikan. Serial disamarkan.
    pub fn export_redacted(&self) -> Result<String, serde_json::Error> {
        let snap = self.snapshot();
        let devices = snap
            .devices
            .into_iter()
            .map(|view| {
                let device = redact_device(&view.device);
                let report = evaluate(&device, &view.cable);
                DeviceView {
                    device,
                    cable: view.cable,
                    report,
                }
            })
            .collect();
        serde_json::to_string_pretty(&ExportReport {
            generated_at: utc_now(),
            mode: snap.mode,
            db_version: &snap.db_version,
            devices,
        })
    }

    fn view(&self, device: UsbDeviceInfo) -> DeviceView {
        let cable = self.db.identify_cable(device.vid, device.pid);
        let report = evaluate(&device, &cable);
        DeviceView {
            device,
            cable,
            report,
        }
    }
}

fn describe(event: &MonitorEvent) -> (&'static str, String) {
    match event {
        MonitorEvent::Arrived { device } => ("info", format!("Perangkat stabil terdeteksi: {}", device.description)),
        MonitorEvent::Removed { .. } => ("info", "Perangkat dilepas".into()),
        MonitorEvent::SourceStatus { message, ok } => (if *ok { "info" } else { "error" }, message.clone()),
    }
}

fn record(journal: &Mutex<Journal>, level: &'static str, message: String) {
    let entry = JournalEntry {
        at: utc_now(),
        level,
        message,
    };
    let mut j = lock(journal);
    if let Some(file) = &j.file {
        // Kegagalan menulis berkas tidak boleh menghentikan jurnal in-memory.
        let _ = file.append(level, &entry.message);
    }
    j.entries.push_front(entry);
    j.entries.truncate(MAX_JOURNAL);
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use radlink_monitor::{DeviceSource, SourceError};
    use std::time::Duration;

    struct Fixed(Vec<UsbDeviceInfo>);
    impl DeviceSource for Fixed {
        fn snapshot(&mut self) -> Result<Vec<UsbDeviceInfo>, SourceError> {
            Ok(self.0.clone())
        }
    }

    fn ch340() -> UsbDeviceInfo {
        UsbDeviceInfo {
            instance_id: r"USB\VID_1A86&PID_7523\A10B2C3D".into(),
            vid: 0x1A86,
            pid: 0x7523,
            serial: Some("A10B2C3D".into()),
            description: "USB-SERIAL CH340".into(),
            com_port: Some("COM3".into()),
            problem_code: None,
        }
    }

    #[test]
    fn snapshot_identifies_chipset_and_journal_records_arrival() {
        let handle = radlink_monitor::start(Fixed(vec![ch340()]), Duration::from_millis(20), Duration::from_millis(40));
        let service = Service::new(handle, CompatDb::bundled().unwrap(), "demo", None).unwrap();

        // Tunggu hingga perangkat stabil muncul di snapshot.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while service.snapshot().devices.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        let snap = service.snapshot();
        assert_eq!(snap.devices.len(), 1);
        assert!(matches!(snap.devices[0].cable, CableIdentification::ChipsetOnly { .. }));
        let journal = service.journal();
        assert!(
            journal.iter().any(|e| e.message.contains("Perangkat stabil terdeteksi: USB-SERIAL CH340")),
            "jurnal: {journal:?}"
        );
    }

    #[test]
    fn export_does_not_contain_full_serial() {
        let handle = radlink_monitor::start(Fixed(vec![ch340()]), Duration::from_millis(20), Duration::from_millis(40));
        let service = Service::new(handle, CompatDb::bundled().unwrap(), "demo", None).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while service.snapshot().devices.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let export = service.export_redacted().unwrap();
        assert!(!export.contains("A10B2C3D"));
        assert!(export.contains("****2C3D"));
        assert!(export.contains("\"db_version\": \"0.1.0\""));
    }
}
