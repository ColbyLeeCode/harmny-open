//! Shared protocol types for rip-disc.
//!
//! This crate defines message types, serialization formats, and constants
//! shared between the client, SFU, and signaling components.

pub mod version;

/// Protocol version for compatibility negotiation.
pub const PROTOCOL_VERSION: u32 = version::CURRENT_VERSION;
