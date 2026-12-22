//! What the RADLINK servers share: who may do what, the audit log, and HTTP basics.

pub mod audit_sink;
pub mod auth;
pub mod http;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// Replaces a file as a whole: after a crash it is the old one or the new one. Only the owner can
/// read it.
pub fn write_private(path: &std::path::Path, text: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    f.write_all(text)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// Releases are numbered by the build; a local build has the version from Cargo.toml.
pub const VERSION: &str = match option_env!("RADLINK_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
