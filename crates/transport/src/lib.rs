//! Transport layer for rip-disc voice communication.
//!
//! This crate provides:
//! - [`rtp`]: RTP packet framing (serialize/deserialize)
//! - [`jitter`]: Adaptive jitter buffer for reordering and playout timing
//! - [`webrtc`]: WebRTC session management using str0m (ICE, DTLS, SRTP)
//! - [`stun`]: STUN message encoding/decoding for candidate gathering
//! - [`turn`]: TURN client for relay allocation and data forwarding
//! - [`nat`]: High-level NAT traversal socket (STUN + TURN + direct)
//! - [`ice`]: ICE restart support for network change recovery

pub mod ice;
pub mod jitter;
pub mod nat;
pub mod rtp;
pub mod stun;
pub mod turn;
pub mod webrtc;

// Re-export str0m for downstream crates.
pub use str0m;
