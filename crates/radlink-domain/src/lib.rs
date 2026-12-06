//! Model domain netral merek untuk tahap 1 (deteksi USB, kabel, dan status).
//!
//! Modul ini tidak melakukan I/O dan tidak menyimpan database. Hasil identifikasi kabel
//! diterima sebagai input dari lapisan kompatibilitas (`radlink-compat`).

use serde::Serialize;

/// Satu perangkat USB yang sedang terhubung, sebagaimana dilaporkan sumber perangkat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsbDeviceInfo {
    /// ID instans unik dari OS (mis. `USB\VID_1A86&PID_7523\...`).
    pub instance_id: String,
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
    pub description: String,
    /// Nama COM port bila driver membuatnya, mis. `COM3`.
    pub com_port: Option<String>,
    /// Kode masalah Device Manager; `None` berarti tidak ada masalah yang dilaporkan.
    pub problem_code: Option<u32>,
}

/// Tingkat keyakinan identifikasi. Bukan boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

/// Status satu tahap deteksi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StepStatus {
    Done { detail: String },
    Warning { detail: String },
    Failed { detail: String },
    Pending { detail: String },
    /// Tahap ini belum tersedia di rilis saat ini (mis. identifikasi radio, tahap 2).
    NotAvailable { detail: String },
}

/// Hasil evaluasi lengkap untuk satu perangkat USB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectionReport {
    pub instance_id: String,
    pub usb: StepStatus,
    pub driver: StepStatus,
    pub port: StepStatus,
    pub cable: StepStatus,
    pub radio: StepStatus,
    /// Ringkasan satu baris untuk label utama.
    pub summary: String,
}

/// Hasil identifikasi kabel dari database kompatibilitas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CableIdentification {
    /// VID/PID tidak ada di database.
    Unknown,
    /// Hanya chipset yang dikenali. Kabel belum dapat dipastikan.
    ChipsetOnly {
        chipset_id: String,
        chipset_name: String,
        confidence: Confidence,
    },
    /// Kabel dikenali dari entri database yang berbukti.
    Identified {
        cable_id: String,
        cable_name: String,
        confidence: Confidence,
    },
}

/// Evaluasi satu perangkat menjadi laporan bertahap. Tidak pernah mengirim byte ke perangkat.
pub fn evaluate(device: &UsbDeviceInfo, cable: &CableIdentification) -> DetectionReport {
    let usb = StepStatus::Done {
        detail: format!("VID {:04X} PID {:04X}", device.vid, device.pid),
    };

    let (driver, port) = match device.problem_code {
        Some(code) => (
            StepStatus::Failed {
                detail: format!("Driver bermasalah (kode {code}). Periksa driver chipset."),
            },
            StepStatus::Pending {
                detail: "Menunggu driver".into(),
            },
        ),
        None => {
            let driver = StepStatus::Done {
                detail: "Tidak ada masalah yang dilaporkan".into(),
            };
            let port = match &device.com_port {
                Some(name) => StepStatus::Done {
                    detail: format!("Port {name}"),
                },
                None => StepStatus::Warning {
                    detail: "Tidak ada COM port untuk perangkat ini".into(),
                },
            };
            (driver, port)
        }
    };

    let cable_step = if device.problem_code.is_some() {
        StepStatus::Pending {
            detail: "Menunggu driver".into(),
        }
    } else {
        match cable {
            CableIdentification::Unknown => StepStatus::Warning {
                detail: "Kabel belum dikenal".into(),
            },
            CableIdentification::ChipsetOnly {
                chipset_name,
                confidence,
                ..
            } => StepStatus::Warning {
                detail: format!(
                    "Kemungkinan chipset {chipset_name} (keyakinan {}). Kabel belum dapat dipastikan.",
                    confidence_label(*confidence)
                ),
            },
            CableIdentification::Identified {
                cable_name,
                confidence,
                ..
            } => StepStatus::Done {
                detail: format!(
                    "Kabel {cable_name} (keyakinan {})",
                    confidence_label(*confidence)
                ),
            },
        }
    };

    let radio = StepStatus::NotAvailable {
        detail: "Identifikasi radio belum tersedia (tahap 2)".into(),
    };

    let summary = summarize(&usb, &driver, &port, &cable_step, cable);

    DetectionReport {
        instance_id: device.instance_id.clone(),
        usb,
        driver,
        port,
        cable: cable_step,
        radio,
        summary,
    }
}

fn confidence_label(c: Confidence) -> &'static str {
    match c {
        Confidence::Low => "rendah",
        Confidence::Medium => "sedang",
        Confidence::High => "tinggi",
    }
}

fn summarize(
    usb: &StepStatus,
    driver: &StepStatus,
    port: &StepStatus,
    cable_step: &StepStatus,
    cable: &CableIdentification,
) -> String {
    if matches!(driver, StepStatus::Failed { .. }) {
        return "Driver bermasalah — lihat petunjuk".into();
    }
    if matches!(port, StepStatus::Warning { .. }) {
        return "USB terdeteksi, port COM belum tersedia".into();
    }
    if let CableIdentification::Identified { cable_name, .. } = cable {
        return format!("Kabel {cable_name} teridentifikasi — radio belum diidentifikasi");
    }
    if matches!(cable_step, StepStatus::Warning { detail } if detail.starts_with("Kemungkinan")) {
        return "Kabel kemungkinan terdeteksi — belum dapat dipastikan".into();
    }
    if matches!(usb, StepStatus::Done { .. }) {
        return "Perangkat terdeteksi, kabel belum dikenal".into();
    }
    "Menunggu perangkat".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(vid: u16, pid: u16, port: Option<&str>, problem: Option<u32>) -> UsbDeviceInfo {
        UsbDeviceInfo {
            instance_id: format!("USB\\VID_{vid:04X}&PID_{pid:04X}\\TEST"),
            vid,
            pid,
            serial: None,
            description: "test".into(),
            com_port: port.map(str::to_string),
            problem_code: problem,
        }
    }

    fn chipset_only() -> CableIdentification {
        CableIdentification::ChipsetOnly {
            chipset_id: "ch340".into(),
            chipset_name: "CH340/CH341".into(),
            confidence: Confidence::Low,
        }
    }

    #[test]
    fn chipset_only_is_reported_as_possible_never_certain() {
        let report = evaluate(&device(0x1A86, 0x7523, Some("COM3"), None), &chipset_only());
        assert!(matches!(report.cable, StepStatus::Warning { .. }));
        assert!(report.summary.starts_with("Kabel kemungkinan"));
    }

    #[test]
    fn identified_cable_is_done_but_radio_still_not_available() {
        let cable = CableIdentification::Identified {
            cable_id: "c1".into(),
            cable_name: "Kabel Uji".into(),
            confidence: Confidence::Medium,
        };
        let report = evaluate(&device(0x1A86, 0x7523, Some("COM3"), None), &cable);
        assert!(matches!(report.cable, StepStatus::Done { .. }));
        assert!(matches!(report.radio, StepStatus::NotAvailable { .. }));
        assert!(report.summary.contains("radio belum diidentifikasi"));
    }

    #[test]
    fn unknown_cable_is_reported_as_unknown() {
        let report = evaluate(&device(0xDEAD, 0xBEEF, Some("COM9"), None), &CableIdentification::Unknown);
        assert_eq!(
            report.cable,
            StepStatus::Warning {
                detail: "Kabel belum dikenal".into()
            }
        );
    }

    #[test]
    fn driver_problem_blocks_port_and_cable_steps() {
        let report = evaluate(&device(0x1A86, 0x7523, None, Some(28)), &chipset_only());
        assert!(matches!(report.driver, StepStatus::Failed { .. }));
        assert!(matches!(report.port, StepStatus::Pending { .. }));
        assert!(matches!(report.cable, StepStatus::Pending { .. }));
        assert_eq!(report.summary, "Driver bermasalah — lihat petunjuk");
    }

    #[test]
    fn missing_com_port_is_a_warning_not_a_success() {
        let report = evaluate(&device(0x10C4, 0xEA60, None, None), &CableIdentification::Unknown);
        assert!(matches!(report.port, StepStatus::Warning { .. }));
        assert_eq!(report.summary, "USB terdeteksi, port COM belum tersedia");
    }

    #[test]
    fn radio_step_is_never_reported_as_identified() {
        let report = evaluate(&device(0x1A86, 0x7523, Some("COM3"), None), &chipset_only());
        assert!(matches!(report.radio, StepStatus::NotAvailable { .. }));
    }
}
