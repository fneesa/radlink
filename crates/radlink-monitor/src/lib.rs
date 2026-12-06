//! Device Monitor: memantau perangkat USB, men-debounce event, dan menyiarkannya ke konsumen.
//!
//! Aturan keamanan: trait [`DeviceSource`] hanya menyediakan pembacaan (`snapshot`).
//! Tidak ada metode tulis, sehingga deteksi tidak dapat mengirim byte ke perangkat.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use radlink_domain::UsbDeviceInfo;
use serde::Serialize;
use tokio::sync::broadcast;

pub mod demo;
pub mod platform;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// Sumber belum tersedia di platform/build ini.
    Unsupported(String),
    /// Kegagalan saat membaca daftar perangkat.
    Failed(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::Unsupported(m) | SourceError::Failed(m) => f.write_str(m),
        }
    }
}

/// Sumber daftar perangkat USB. Hanya membaca; tidak ada operasi tulis.
pub trait DeviceSource: Send + 'static {
    fn snapshot(&mut self) -> Result<Vec<UsbDeviceInfo>, SourceError>;
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MonitorEvent {
    /// Perangkat stabil terlihat selama minimal `stable_for`.
    Arrived { device: UsbDeviceInfo },
    /// Perangkat stabil tidak terlihat selama minimal `stable_for`.
    Removed { instance_id: String },
    /// Status sumber berubah (mis. tidak didukung atau gagal baca).
    SourceStatus { message: String, ok: bool },
}

/// Debounce berbasis waktu. Pure: waktu disuntikkan dari luar agar dapat diuji.
pub struct Debouncer {
    stable_for: Duration,
    /// Perangkat yang terlihat tetapi belum stabil: id -> waktu pertama terlihat.
    arriving: HashMap<String, (Instant, UsbDeviceInfo)>,
    /// Perangkat yang sudah diumumkan: id -> info terakhir.
    announced: BTreeMap<String, UsbDeviceInfo>,
    /// Perangkat yang sudah diumumkan tetapi hilang: id -> waktu pertama hilang.
    departing: HashMap<String, Instant>,
}

impl Debouncer {
    pub fn new(stable_for: Duration) -> Self {
        Self {
            stable_for,
            arriving: HashMap::new(),
            announced: BTreeMap::new(),
            departing: HashMap::new(),
        }
    }

    /// Memproses satu snapshot. Mengembalikan event yang sudah stabil.
    pub fn observe(&mut self, now: Instant, present: &[UsbDeviceInfo]) -> Vec<MonitorEvent> {
        let mut events = Vec::new();
        let present_ids: std::collections::HashSet<&str> =
            present.iter().map(|d| d.instance_id.as_str()).collect();

        // 1. Perangkat yang hadir.
        for device in present {
            let id = device.instance_id.clone();
            self.departing.remove(&id);

            if let Some(known) = self.announced.get_mut(&id) {
                // Sudah diumumkan: perbarui info (mis. COM port berubah) tanpa event baru.
                *known = device.clone();
                continue;
            }

            let first_seen = match self.arriving.get_mut(&id) {
                Some((first, info)) => {
                    *info = device.clone();
                    *first
                }
                None => {
                    self.arriving.insert(id.clone(), (now, device.clone()));
                    now
                }
            };

            if now.duration_since(first_seen) >= self.stable_for {
                self.arriving.remove(&id);
                self.announced.insert(id, device.clone());
                events.push(MonitorEvent::Arrived {
                    device: device.clone(),
                });
            }
        }

        // 2. Perangkat yang belum stabil lalu hilang: batalkan tanpa event.
        self.arriving.retain(|id, _| present_ids.contains(id.as_str()));

        // 3. Perangkat yang sudah diumumkan lalu hilang.
        let missing: Vec<String> = self
            .announced
            .keys()
            .filter(|id| !present_ids.contains(id.as_str()))
            .cloned()
            .collect();
        for id in missing {
            let first_missing = *self.departing.entry(id.clone()).or_insert(now);
            if now.duration_since(first_missing) >= self.stable_for {
                self.departing.remove(&id);
                self.announced.remove(&id);
                events.push(MonitorEvent::Removed { instance_id: id });
            }
        }

        events
    }

    /// Daftar perangkat yang sudah stabil dan diumumkan.
    pub fn announced(&self) -> Vec<UsbDeviceInfo> {
        self.announced.values().cloned().collect()
    }
}

/// Keadaan yang dibaca oleh web/UI.
#[derive(Debug, Default, Clone, Serialize)]
pub struct MonitorState {
    pub devices: Vec<UsbDeviceInfo>,
    pub source_ok: bool,
    pub source_message: String,
}

/// Handle monitor: event untuk langganan, state untuk pembacaan langsung.
#[derive(Clone)]
pub struct MonitorHandle {
    events: broadcast::Sender<MonitorEvent>,
    state: Arc<RwLock<MonitorState>>,
}

impl MonitorHandle {
    pub fn subscribe(&self) -> broadcast::Receiver<MonitorEvent> {
        self.events.subscribe()
    }

    pub fn state(&self) -> MonitorState {
        self.state.read().expect("monitor state lock").clone()
    }
}

/// Satu siklus pembacaan sumber: memperbarui state dan menyiarkan event yang sudah stabil.
struct Poller<S: DeviceSource> {
    source: S,
    debouncer: Debouncer,
    state: Arc<RwLock<MonitorState>>,
    events: broadcast::Sender<MonitorEvent>,
    last_status: Option<(bool, String)>,
}

impl<S: DeviceSource> Poller<S> {
    fn tick(&mut self, now: Instant) {
        match self.source.snapshot() {
            Ok(present) => {
                let events_now = self.debouncer.observe(now, &present);
                let announced = self.debouncer.announced();
                {
                    let mut st = self.state.write().expect("monitor state lock");
                    st.devices = announced;
                    st.source_ok = true;
                    st.source_message = "Sumber perangkat aktif".into();
                }
                if self.last_status.as_ref().map(|s| s.0) != Some(true) {
                    let msg = "Sumber perangkat aktif".to_string();
                    let _ = self.events.send(MonitorEvent::SourceStatus { message: msg.clone(), ok: true });
                    self.last_status = Some((true, msg));
                }
                for ev in events_now {
                    // Tidak ada subscriber bukan error; event hanya tidak terkirim.
                    let _ = self.events.send(ev);
                }
            }
            Err(err) => {
                let msg = err.to_string();
                {
                    let mut st = self.state.write().expect("monitor state lock");
                    st.devices.clear();
                    st.source_ok = false;
                    st.source_message = msg.clone();
                }
                if self.last_status.as_ref() != Some(&(false, msg.clone())) {
                    let _ = self.events.send(MonitorEvent::SourceStatus { message: msg.clone(), ok: false });
                    self.last_status = Some((false, msg));
                }
            }
        }
    }
}

/// Menjalankan monitor pada thread latar. Thread ini hanya membaca sumber dan menyiarkan event.
///
/// Pembacaan pertama dilakukan sinkron sebelum fungsi ini kembali, sehingga `state()` sudah
/// terisi saat pemanggil mulai berlangganan. Thread sengaja tidak memakai runtime tokio:
/// pembacaan perangkat bersifat blocking (SetupAPI).
pub fn start<S: DeviceSource>(source: S, poll_every: Duration, stable_for: Duration) -> MonitorHandle {
    let (events, _) = broadcast::channel(256);
    let state = Arc::new(RwLock::new(MonitorState::default()));
    let handle = MonitorHandle {
        events: events.clone(),
        state: state.clone(),
    };

    let mut poller = Poller {
        source,
        debouncer: Debouncer::new(stable_for),
        state,
        events,
        last_status: None,
    };
    poller.tick(Instant::now());

    std::thread::Builder::new()
        .name("radlink-monitor".into())
        .spawn(move || loop {
            std::thread::sleep(poll_every);
            poller.tick(Instant::now());
        })
        .expect("spawn radlink-monitor thread");

    handle
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, com: Option<&str>) -> UsbDeviceInfo {
        UsbDeviceInfo {
            instance_id: id.into(),
            vid: 0x1A86,
            pid: 0x7523,
            serial: None,
            description: "test".into(),
            com_port: com.map(str::to_string),
            problem_code: None,
        }
    }

    const STABLE: Duration = Duration::from_millis(800);

    #[test]
    fn arrival_is_announced_only_after_stable_period() {
        let mut d = Debouncer::new(STABLE);
        let t0 = Instant::now();
        let present = [dev("A", Some("COM3"))];
        assert!(d.observe(t0, &present).is_empty());
        assert!(d.observe(t0 + Duration::from_millis(400), &present).is_empty());
        let ev = d.observe(t0 + STABLE, &present);
        assert_eq!(ev.len(), 1);
        assert!(matches!(ev[0], MonitorEvent::Arrived { .. }));
    }

    #[test]
    fn flicker_shorter_than_stable_period_emits_nothing() {
        let mut d = Debouncer::new(STABLE);
        let t0 = Instant::now();
        assert!(d.observe(t0, &[dev("A", None)]).is_empty());
        assert!(d.observe(t0 + Duration::from_millis(300), &[]).is_empty());
        assert!(d.observe(t0 + Duration::from_millis(900), &[dev("A", None)]).is_empty());
        assert!(d.announced().is_empty());
    }

    #[test]
    fn device_is_announced_exactly_once() {
        let mut d = Debouncer::new(STABLE);
        let t0 = Instant::now();
        let present = [dev("A", None)];
        d.observe(t0, &present);
        assert_eq!(d.observe(t0 + STABLE, &present).len(), 1);
        assert!(d.observe(t0 + STABLE * 3, &present).is_empty());
    }

    #[test]
    fn removal_is_announced_after_stable_absence() {
        let mut d = Debouncer::new(STABLE);
        let t0 = Instant::now();
        let present = [dev("A", None)];
        d.observe(t0, &present);
        d.observe(t0 + STABLE, &present);
        assert!(d.observe(t0 + STABLE * 2, &[]).is_empty());
        let ev = d.observe(t0 + STABLE * 3, &[]);
        assert_eq!(ev, vec![MonitorEvent::Removed { instance_id: "A".into() }]);
        assert!(d.announced().is_empty());
    }

    #[test]
    fn com_port_change_updates_info_without_new_event() {
        let mut d = Debouncer::new(STABLE);
        let t0 = Instant::now();
        d.observe(t0, &[dev("A", None)]);
        d.observe(t0 + STABLE, &[dev("A", None)]);
        assert!(d.observe(t0 + STABLE * 2, &[dev("A", Some("COM5"))]).is_empty());
        assert_eq!(d.announced()[0].com_port.as_deref(), Some("COM5"));
    }

    #[test]
    fn monitor_broadcasts_arrival_from_fake_source() {
        struct Fake(Vec<UsbDeviceInfo>);
        impl DeviceSource for Fake {
            fn snapshot(&mut self) -> Result<Vec<UsbDeviceInfo>, SourceError> {
                Ok(self.0.clone())
            }
        }
        let handle = start(
            Fake(vec![dev("X", Some("COM7"))]),
            Duration::from_millis(20),
            Duration::from_millis(40),
        );
        let mut rx = handle.subscribe();
        let got = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(MonitorEvent::Arrived { device }) = rx.blocking_recv() {
                    return Some(device);
                }
            }
            None
        })
        .join()
        .unwrap();
        assert_eq!(got.map(|d| d.instance_id), Some("X".to_string()));
        assert_eq!(handle.state().devices.len(), 1);
    }
}
