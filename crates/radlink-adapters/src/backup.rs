//! Verifiable radio backups. A write needs one of these, not just a "backup saved" checkbox.
//!
//! Each backup is two new files: the raw image (`.bin`) and its metadata (`.toml`) with the device
//! identity, time, size and SHA-256. Existing files are never overwritten.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::RawImage;

/// Identifies one physical radio. Every part is required: a backup of "some UV-K5" is not proof
/// that this particular radio was backed up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceIdentity {
    family: String,
    model: String,
    unit_id: String,
}

impl DeviceIdentity {
    /// `unit_id` is whatever tells two units of the same model apart (serial number, radio ID).
    pub fn new(family: &str, model: &str, unit_id: &str) -> Option<Self> {
        let clean = |s: &str| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        Some(Self { family: clean(family)?, model: clean(model)?, unit_id: clean(unit_id)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    Io(String),
    /// Metadata cannot be parsed.
    Malformed(String),
    Empty,
    /// Size or checksum differs from the metadata.
    Corrupt,
    WrongDevice,
}

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    schema_version: u32,
    image_file: String,
    created_unix: u64,
    size: u64,
    sha256: String,
    device: DeviceIdentity,
}

/// Reference to a backup on disk. Holding one proves nothing by itself; [`BackupArtifact::load`]
/// re-reads and checks the file every time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupArtifact {
    metadata_path: PathBuf,
    image_path: PathBuf,
    meta: Metadata,
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

impl BackupArtifact {
    /// Saves the image and its metadata, then reads both back before returning.
    pub fn save(dir: &Path, device: &DeviceIdentity, image: &RawImage) -> Result<Self, BackupError> {
        if image.0.is_empty() {
            return Err(BackupError::Empty);
        }
        fs::create_dir_all(dir)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let sha256 = sha256_hex(&image.0);
        let stem = format!("backup-{}-{}", now.as_nanos(), &sha256[..12]);
        let image_file = format!("{stem}.bin");
        let meta = Metadata {
            schema_version: 1,
            image_file: image_file.clone(),
            created_unix: now.as_secs(),
            size: image.0.len() as u64,
            sha256,
            device: device.clone(),
        };
        let text = toml::to_string(&meta).map_err(|e| BackupError::Malformed(e.to_string()))?;
        write_new(&dir.join(image_file), &image.0)?;
        let metadata_path = dir.join(format!("{stem}.toml"));
        write_new(&metadata_path, text.as_bytes())?;
        let saved = Self::open(&metadata_path)?;
        saved.load(device)?;
        Ok(saved)
    }

    /// Opens a backup from its metadata file. The image is only checked by [`Self::load`].
    pub fn open(metadata_path: &Path) -> Result<Self, BackupError> {
        let text = fs::read_to_string(metadata_path)?;
        let meta: Metadata = toml::from_str(&text).map_err(|e| BackupError::Malformed(e.to_string()))?;
        if meta.schema_version != 1 {
            return Err(BackupError::Malformed(format!("unsupported schema_version {}", meta.schema_version)));
        }
        // The image must sit next to its metadata; a path here could point anywhere.
        if Path::new(&meta.image_file).file_name().and_then(|n| n.to_str()) != Some(meta.image_file.as_str()) {
            return Err(BackupError::Malformed("image_file must be a plain file name".into()));
        }
        let image_path = metadata_path.with_file_name(&meta.image_file);
        Ok(Self { metadata_path: metadata_path.to_path_buf(), image_path, meta })
    }

    /// Reads the image back and checks that it is intact and belongs to `device`.
    pub fn load(&self, device: &DeviceIdentity) -> Result<RawImage, BackupError> {
        if self.meta.device != *device {
            return Err(BackupError::WrongDevice);
        }
        let data = fs::read(&self.image_path)?;
        if data.is_empty() {
            return Err(BackupError::Empty);
        }
        if data.len() as u64 != self.meta.size || sha256_hex(&data) != self.meta.sha256 {
            return Err(BackupError::Corrupt);
        }
        Ok(RawImage(data))
    }

    pub fn image_path(&self) -> &Path {
        &self.image_path
    }
    pub fn metadata_path(&self) -> &Path {
        &self.metadata_path
    }
    pub fn created_unix(&self) -> u64 {
        self.meta.created_unix
    }
}
