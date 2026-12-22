//! Gateway audio layer: device enumeration (CPAL), stable device selection,
//! level analysis, clipping/silence detection, latency-measured buffering, and a synthetic test source.
//!
//! Limitations:
//! - Selection by `by_path`/`usb_serial` only matches the ID/address reported by CPAL.
//!   Not yet tested with a real USB soundcard (none on the development machine).
//! - Capture and playback streams exist ([`stream`]) and are tested with a synthetic backend and
//!   ALSA's `null` device only. That is not evidence that any soundcard or radio works.

pub mod analysis;
pub mod devices;
pub mod monitor;
pub mod stream;
