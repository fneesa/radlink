//! What the RADLINK servers share: who may do what, and the audit log.

pub mod audit_sink;
pub mod auth;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

/// Releases are numbered by the build; a local build has the version from Cargo.toml.
pub const VERSION: &str = match option_env!("RADLINK_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};
