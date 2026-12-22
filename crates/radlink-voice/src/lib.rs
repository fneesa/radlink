//! The parts of the voice server. A library only so that the tests of the gateway can start one.

pub mod config;
mod hub;
mod livekit;
mod registry;
pub mod server;
