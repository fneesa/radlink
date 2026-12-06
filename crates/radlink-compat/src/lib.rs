//! Compatibility database: loads, validates, and identifies cables from VID/PID.
//!
//! Default data is bundled from `data/compatibility/` at build time. Other versions can be loaded
//! from another directory via [`CompatDb::load_dir`]. A database that fails validation is
//! rejected as a whole; no entry is silently skipped.

use std::fmt;
use std::path::Path;

use radlink_domain::{CableIdentification, Confidence};
use serde::Deserialize;

const BUNDLED_MANIFEST: &str = include_str!("../../../data/compatibility/manifest.toml");
const BUNDLED_CHIPSETS: &str = include_str!("../../../data/compatibility/chipsets.toml");
const BUNDLED_CABLES: &str = include_str!("../../../data/compatibility/cables.toml");

/// Verification status (docs/programming/02, section 2). Used for cables; chipsets are limited to `Experimental`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Experimental,
    PartiallyVerified,
    Verified,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub data_version: String,
    pub released_on: String,
    pub source_summary: String,
    #[serde(default)]
    pub changelog: Vec<String>,
}

/// USB signature as hexadecimal text, e.g. `"1A86"`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Signature {
    pub vid: String,
    pub pid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Chipset {
    pub id: String,
    pub name: String,
    pub status: Status,
    /// Source or reason for the entry. Required.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub signatures: Vec<Signature>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Cable {
    pub id: String,
    pub name: String,
    pub chipset_id: String,
    pub status: Status,
    /// Evidence or reason for the entry. Required.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub signatures: Vec<Signature>,
}

#[derive(Deserialize)]
struct ChipsetsFile {
    #[serde(default)]
    chipset: Vec<Chipset>,
}

#[derive(Deserialize)]
struct CablesFile {
    #[serde(default)]
    cable: Vec<Cable>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub entry: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatError {
    Io { file: String, message: String },
    Parse { file: String, message: String },
    Invalid(Vec<ValidationIssue>),
}

impl fmt::Display for CompatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompatError::Io { file, message } => write!(f, "failed to read {file}: {message}"),
            CompatError::Parse { file, message } => write!(f, "invalid format in {file}: {message}"),
            CompatError::Invalid(issues) => {
                write!(f, "invalid database ({} issues)", issues.len())?;
                for issue in issues {
                    write!(f, "; {}: {}", issue.entry, issue.message)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for CompatError {}

#[derive(Debug, Clone)]
pub struct CompatDb {
    manifest: Manifest,
    chipsets: Vec<Chipset>,
    cables: Vec<Cable>,
}

impl CompatDb {
    /// The database bundled with the application.
    pub fn bundled() -> Result<Self, CompatError> {
        Self::from_sources(BUNDLED_MANIFEST, BUNDLED_CHIPSETS, BUNDLED_CABLES)
    }

    /// Loads `manifest.toml`, `chipsets.toml`, and `cables.toml` from a directory.
    pub fn load_dir(dir: &Path) -> Result<Self, CompatError> {
        let read = |name: &str| -> Result<String, CompatError> {
            let path = dir.join(name);
            std::fs::read_to_string(&path).map_err(|e| CompatError::Io {
                file: name.to_string(),
                message: e.to_string(),
            })
        };
        Self::from_sources(&read("manifest.toml")?, &read("chipsets.toml")?, &read("cables.toml")?)
    }

    /// Parses and validates from raw text. Fails if there is any issue at all.
    pub fn from_sources(manifest: &str, chipsets: &str, cables: &str) -> Result<Self, CompatError> {
        let manifest: Manifest = toml::from_str(manifest).map_err(|e| CompatError::Parse {
            file: "manifest.toml".into(),
            message: e.message().to_string(),
        })?;
        let chipsets: ChipsetsFile = toml::from_str(chipsets).map_err(|e| CompatError::Parse {
            file: "chipsets.toml".into(),
            message: e.message().to_string(),
        })?;
        let cables: CablesFile = toml::from_str(cables).map_err(|e| CompatError::Parse {
            file: "cables.toml".into(),
            message: e.message().to_string(),
        })?;

        let db = Self {
            manifest,
            chipsets: chipsets.chipset,
            cables: cables.cable,
        };
        let issues = db.validate();
        if issues.is_empty() {
            Ok(db)
        } else {
            Err(CompatError::Invalid(issues))
        }
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn chipsets(&self) -> &[Chipset] {
        &self.chipsets
    }

    pub fn cables(&self) -> &[Cable] {
        &self.cables
    }

    /// Validation rules (docs/programming/02, section 3).
    pub fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let mut issue = |entry: String, message: &str| {
            issues.push(ValidationIssue {
                entry,
                message: message.to_string(),
            })
        };

        // A chipset is a USB-level thing. It must not be declared verified for a radio.
        check_unique_ids(self.chipsets.iter().map(|c| c.id.as_str()), "chipset", &mut issue);
        for chipset in &self.chipsets {
            let entry = format!("chipset {}", chipset.id);
            if chipset.status != Status::Experimental {
                issue(entry.clone(), "a chipset may only have status experimental (USB level)");
            }
            if chipset.source.trim().is_empty() {
                issue(entry.clone(), "source is required");
            }
            check_signatures(&entry, &chipset.signatures, &mut issue);
        }
        check_duplicate_signatures(
            "chipset",
            self.chipsets.iter().flat_map(|c| c.signatures.iter().map(move |s| (c.id.as_str(), s))),
            &mut issue,
        );

        // A cable must reference an existing chipset and must have evidence.
        check_unique_ids(self.cables.iter().map(|c| c.id.as_str()), "cable", &mut issue);
        for cable in &self.cables {
            let entry = format!("cable {}", cable.id);
            if !self.chipsets.iter().any(|c| c.id == cable.chipset_id) {
                issue(entry.clone(), "chipset_id is not in chipsets.toml");
            }
            if cable.source.trim().is_empty() {
                issue(entry.clone(), "source (evidence) is required");
            }
            check_signatures(&entry, &cable.signatures, &mut issue);
        }
        check_duplicate_signatures(
            "cable",
            self.cables.iter().flat_map(|c| c.signatures.iter().map(move |s| (c.id.as_str(), s))),
            &mut issue,
        );

        issues
    }

    /// Identifies a cable from VID/PID. A cable with evidence takes priority over a chipset.
    pub fn identify_cable(&self, vid: u16, pid: u16) -> CableIdentification {
        for cable in &self.cables {
            if signatures_contain(&cable.signatures, vid, pid) {
                return CableIdentification::Identified {
                    cable_id: cable.id.clone(),
                    cable_name: cable.name.clone(),
                    confidence: confidence_for(cable.status),
                };
            }
        }
        for chipset in &self.chipsets {
            if signatures_contain(&chipset.signatures, vid, pid) {
                return CableIdentification::ChipsetOnly {
                    chipset_id: chipset.id.clone(),
                    chipset_name: chipset.name.clone(),
                    confidence: Confidence::Low,
                };
            }
        }
        CableIdentification::Unknown
    }
}

fn confidence_for(status: Status) -> Confidence {
    match status {
        Status::Verified => Confidence::High,
        Status::PartiallyVerified => Confidence::Medium,
        Status::Experimental | Status::Unsupported => Confidence::Low,
    }
}

/// Parses `"1A86"` or `"0x1A86"` into `u16`.
pub fn parse_hex16(text: &str) -> Option<u16> {
    let t = text.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    if t.len() != 4 {
        return None;
    }
    u16::from_str_radix(t, 16).ok()
}

fn signatures_contain(signatures: &[Signature], vid: u16, pid: u16) -> bool {
    signatures
        .iter()
        .any(|s| parse_hex16(&s.vid) == Some(vid) && parse_hex16(&s.pid) == Some(pid))
}

fn check_unique_ids<'a>(ids: impl Iterator<Item = &'a str>, kind: &str, issue: &mut impl FnMut(String, &str)) {
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id) {
            issue(format!("{kind} {id}"), "duplicate id");
        }
    }
}

fn check_signatures(entry: &str, signatures: &[Signature], issue: &mut impl FnMut(String, &str)) {
    for sig in signatures {
        if parse_hex16(&sig.vid).is_none() || parse_hex16(&sig.pid).is_none() {
            issue(entry.to_string(), "VID/PID must be 4 hexadecimal digits");
        }
    }
}

/// The same VID/PID on two entries at one level makes identification ambiguous.
fn check_duplicate_signatures<'a>(
    kind: &str,
    entries: impl Iterator<Item = (&'a str, &'a Signature)>,
    issue: &mut impl FnMut(String, &str),
) {
    let mut seen: Vec<((u16, u16), &str)> = Vec::new();
    for (id, sig) in entries {
        let (Some(vid), Some(pid)) = (parse_hex16(&sig.vid), parse_hex16(&sig.pid)) else {
            continue;
        };
        if let Some((_, other)) = seen.iter().find(|(key, _)| *key == (vid, pid)) {
            issue(
                format!("{kind} {id}"),
                &format!("VID/PID {vid:04X}:{pid:04X} is also owned by {other}; identification is ambiguous"),
            );
        } else {
            seen.push(((vid, pid), id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
schema_version = 1
data_version = "t"
released_on = "2026-01-01"
source_summary = "test"
"#;

    #[test]
    fn bundled_database_loads_and_validates() {
        let db = CompatDb::bundled().expect("bundled database must be valid");
        assert_eq!(db.manifest().data_version, "0.1.0");
        assert!(db.cables().is_empty(), "no cable may exist without evidence");
    }

    #[test]
    fn chipset_match_is_low_confidence_chipset_only() {
        let db = CompatDb::bundled().unwrap();
        match db.identify_cable(0x1A86, 0x5523) {
            CableIdentification::ChipsetOnly { chipset_id, confidence, .. } => {
                assert_eq!(chipset_id, "ch340");
                assert_eq!(confidence, Confidence::Low);
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(db.identify_cable(0x0001, 0x0002), CableIdentification::Unknown);
    }

    #[test]
    fn hex_parser_accepts_prefix_and_rejects_garbage() {
        assert_eq!(parse_hex16("1A86"), Some(0x1A86));
        assert_eq!(parse_hex16("0x10c4"), Some(0x10C4));
        assert_eq!(parse_hex16("1A8"), None);
        assert_eq!(parse_hex16("ZZZZ"), None);
    }

    #[test]
    fn verified_chipset_is_rejected() {
        let chipsets = r#"
[[chipset]]
id = "x"
name = "X"
status = "verified"
source = "klaim"
signatures = [{ vid = "1234", pid = "0001" }]
"#;
        let err = CompatDb::from_sources(MANIFEST, chipsets, "").unwrap_err();
        assert!(matches!(err, CompatError::Invalid(ref v) if v.iter().any(|i| i.message.contains("experimental"))));
    }

    #[test]
    fn chipset_without_source_is_rejected() {
        let chipsets = r#"
[[chipset]]
id = "x"
name = "X"
status = "experimental"
signatures = [{ vid = "1234", pid = "0001" }]
"#;
        let err = CompatDb::from_sources(MANIFEST, chipsets, "").unwrap_err();
        assert!(matches!(err, CompatError::Invalid(ref v) if v.iter().any(|i| i.message.contains("source"))));
    }

    #[test]
    fn duplicate_vid_pid_across_chipsets_is_ambiguous_and_rejected() {
        let chipsets = r#"
[[chipset]]
id = "a"
name = "A"
status = "experimental"
source = "s"
signatures = [{ vid = "1234", pid = "0001" }]

[[chipset]]
id = "b"
name = "B"
status = "experimental"
source = "s"
signatures = [{ vid = "1234", pid = "0001" }]
"#;
        let err = CompatDb::from_sources(MANIFEST, chipsets, "").unwrap_err();
        assert!(matches!(err, CompatError::Invalid(ref v) if v.iter().any(|i| i.message.contains("ambigu"))));
    }

    #[test]
    fn cable_with_unknown_chipset_is_rejected() {
        let cables = r#"
[[cable]]
id = "k1"
name = "Cable"
chipset_id = "does_not_exist"
status = "experimental"
source = "test"
signatures = [{ vid = "1234", pid = "0002" }]
"#;
        let err = CompatDb::from_sources(MANIFEST, "", cables).unwrap_err();
        assert!(matches!(err, CompatError::Invalid(ref v) if v.iter().any(|i| i.message.contains("chipset_id"))));
    }

    #[test]
    fn verified_cable_wins_over_chipset_and_reports_high_confidence() {
        let chipsets = r#"
[[chipset]]
id = "c"
name = "C"
status = "experimental"
source = "s"
signatures = [{ vid = "1234", pid = "0001" }]
"#;
        let cables = r#"
[[cable]]
id = "k1"
name = "Test Cable"
chipset_id = "c"
status = "verified"
source = "test log 2026-01-01"
signatures = [{ vid = "1234", pid = "0001" }]
"#;
        let db = CompatDb::from_sources(MANIFEST, chipsets, cables).unwrap();
        match db.identify_cable(0x1234, 0x0001) {
            CableIdentification::Identified { cable_id, confidence, .. } => {
                assert_eq!(cable_id, "k1");
                assert_eq!(confidence, Confidence::High);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
