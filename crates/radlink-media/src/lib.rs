//! A LiveKit room, reduced to sound: publish one track, hear the others.
//!
//! str0m does the WebRTC part and libopus the codec. This crate connects both with LiveKit's
//! signalling, for which it uses LiveKit's own message definitions. A broken connection is not
//! repaired: the room ends, and the caller joins again.

mod peer;
mod room;
mod sdp;

pub use room::{connect, Event, Room, Socket};
pub use tokio_tungstenite::tungstenite::Message;

/// Samples per second of all sound here, mono.
pub const RATE: u32 = 48_000;
/// Samples in one packet of 20 ms.
pub const FRAME: usize = 960;
