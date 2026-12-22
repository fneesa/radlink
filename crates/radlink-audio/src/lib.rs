//! Gateway audio layer: device enumeration (CPAL), stable device selection,
//! level analysis, clipping/silence detection, latency-measured buffering, and a synthetic test source.
//!
//! Limitations:
//! - `by_path` with a physical place and `usb_serial` work on Linux only. On Windows `by_path` takes
//!   the endpoint ID, which Windows keeps per port.
//! - Not yet tested with a real sound card (none on the development machine).
//! - Capture and playback streams exist ([`stream`]) and are tested with a synthetic backend and
//!   ALSA's `null` device only. That is not evidence that any soundcard or radio works.

pub mod analysis;
pub mod devices;
#[cfg(target_os = "linux")]
mod hardware;
pub mod monitor;
pub mod shared;
pub mod stream;
