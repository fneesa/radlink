//! Gateway audio layer: device enumeration (CPAL), stable device selection,
//! level analysis, clipping/silence detection, latency-measured buffering, and a synthetic test source.
//!
//! Limitations:
//! - Selection by `by_path`/`usb_serial` only matches the ID/address reported by CPAL.
//!   Not yet tested with a real USB soundcard (none on the development machine).
//! - There is no capture/playback stream to a radio yet. What exists: enumeration, analysis, and a
//!   synthetic loopback test. No sound is sent to any device.

pub mod analysis;
pub mod devices;
pub mod monitor;
