//! Brand-neutral domain model for stage 1 (USB detection, cable, and status).
//!
//! This module performs no I/O and stores no database. Cable identification results
//! are received as input from the compatibility layer (`radlink-compat`).

use serde::Serialize;

/// A connected USB device, as reported by the device source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsbDeviceInfo {
    /// Unique OS instance ID (e.g. `USB\VID_1A86&PID_7523\...`).
    pub instance_id: String,
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
    pub description: String,
    /// COM port name if the driver created one, e.g. `COM3`.
    pub com_port: Option<String>,
    /// Device Manager problem code; `None` means no problem was reported.
    pub problem_code: Option<u32>,
}

/// Identification confidence level. Not a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

/// Status of a single detection step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StepStatus {
    Done { detail: String },
    Warning { detail: String },
    Failed { detail: String },
    Pending { detail: String },
    /// This step is not available in the current release (e.g. radio identification, stage 2).
    NotAvailable { detail: String },
}

/// Full evaluation result for one USB device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetectionReport {
    pub instance_id: String,
    pub usb: StepStatus,
    pub driver: StepStatus,
    pub port: StepStatus,
    pub cable: StepStatus,
    pub radio: StepStatus,
    /// One-line summary for the main label.
    pub summary: String,
}

/// Cable identification result from the compatibility database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CableIdentification {
    /// VID/PID is not in the database.
    Unknown,
    /// Only the chipset is recognised. The cable cannot be confirmed yet.
    ChipsetOnly {
        chipset_id: String,
        chipset_name: String,
        confidence: Confidence,
    },
    /// Cable recognised from a database entry that has evidence.
    Identified {
        cable_id: String,
        cable_name: String,
        confidence: Confidence,
    },
}

/// Evaluates one device into a step-by-step report. Never sends bytes to the device.
pub fn evaluate(device: &UsbDeviceInfo, cable: &CableIdentification) -> DetectionReport {
    let usb = StepStatus::Done {
        detail: format!("VID {:04X} PID {:04X}", device.vid, device.pid),
    };

    let (driver, port) = match device.problem_code {
        Some(code) => (
            StepStatus::Failed {
                detail: format!("Driver problem (code {code}). Check the chipset driver."),
            },
            StepStatus::Pending {
                detail: "Waiting for driver".into(),
            },
        ),
        None => {
            let driver = StepStatus::Done {
                detail: "No problem reported".into(),
            };
            let port = match &device.com_port {
                Some(name) => StepStatus::Done {
                    detail: format!("Port {name}"),
                },
                None => StepStatus::Warning {
                    detail: "No COM port for this device".into(),
                },
            };
            (driver, port)
        }
    };

    let cable_step = if device.problem_code.is_some() {
        StepStatus::Pending {
            detail: "Waiting for driver".into(),
        }
    } else {
        match cable {
            CableIdentification::Unknown => StepStatus::Warning {
                detail: "Cable not recognised".into(),
            },
            CableIdentification::ChipsetOnly {
                chipset_name,
                confidence,
                ..
            } => StepStatus::Warning {
                detail: format!(
                    "Possibly a {chipset_name} chipset (confidence {}). The cable cannot be confirmed yet.",
                    confidence_label(*confidence)
                ),
            },
            CableIdentification::Identified {
                cable_name,
                confidence,
                ..
            } => StepStatus::Done {
                detail: format!(
                    "Cable {cable_name} (confidence {})",
                    confidence_label(*confidence)
                ),
            },
        }
    };

    let radio = StepStatus::NotAvailable {
        detail: "Radio identification not available yet (stage 2)".into(),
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
        Confidence::Low => "low",
        Confidence::Medium => "medium",
        Confidence::High => "high",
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
        return "Driver problem — see instructions".into();
    }
    if matches!(port, StepStatus::Warning { .. }) {
        return "USB detected, COM port not available yet".into();
    }
    if let CableIdentification::Identified { cable_name, .. } = cable {
        return format!("Cable {cable_name} identified — radio not yet identified");
    }
    if matches!(cable_step, StepStatus::Warning { detail } if detail.starts_with("Possibly")) {
        return "Cable possibly detected — cannot be confirmed yet".into();
    }
    if matches!(usb, StepStatus::Done { .. }) {
        return "Device detected, cable not recognised".into();
    }
    "Waiting for device".into()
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
        assert!(report.summary.starts_with("Cable possibly"));
    }

    #[test]
    fn identified_cable_is_done_but_radio_still_not_available() {
        let cable = CableIdentification::Identified {
            cable_id: "c1".into(),
            cable_name: "Test Cable".into(),
            confidence: Confidence::Medium,
        };
        let report = evaluate(&device(0x1A86, 0x7523, Some("COM3"), None), &cable);
        assert!(matches!(report.cable, StepStatus::Done { .. }));
        assert!(matches!(report.radio, StepStatus::NotAvailable { .. }));
        assert!(report.summary.contains("radio not yet identified"));
    }

    #[test]
    fn unknown_cable_is_reported_as_unknown() {
        let report = evaluate(&device(0xDEAD, 0xBEEF, Some("COM9"), None), &CableIdentification::Unknown);
        assert_eq!(
            report.cable,
            StepStatus::Warning {
                detail: "Cable not recognised".into()
            }
        );
    }

    #[test]
    fn driver_problem_blocks_port_and_cable_steps() {
        let report = evaluate(&device(0x1A86, 0x7523, None, Some(28)), &chipset_only());
        assert!(matches!(report.driver, StepStatus::Failed { .. }));
        assert!(matches!(report.port, StepStatus::Pending { .. }));
        assert!(matches!(report.cable, StepStatus::Pending { .. }));
        assert_eq!(report.summary, "Driver problem — see instructions");
    }

    #[test]
    fn missing_com_port_is_a_warning_not_a_success() {
        let report = evaluate(&device(0x10C4, 0xEA60, None, None), &CableIdentification::Unknown);
        assert!(matches!(report.port, StepStatus::Warning { .. }));
        assert_eq!(report.summary, "USB detected, COM port not available yet");
    }

    #[test]
    fn radio_step_is_never_reported_as_identified() {
        let report = evaluate(&device(0x1A86, 0x7523, Some("COM3"), None), &chipset_only());
        assert!(matches!(report.radio, StepStatus::NotAvailable { .. }));
    }
}
