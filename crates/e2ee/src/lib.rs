//! End-to-end encryption for media frames.
//!
//! Provides an SFrame-inspired envelope that encrypts audio (or future video/screen)
//! payloads with AES-256-GCM. The SFU forwards ciphertext it cannot decrypt.
//!
//! ## Envelope format
//!
//! ```text
//! ┌──────────┬───────────┬─────────────────────────────┐
//! │ key_id   │ counter   │ ciphertext + GCM auth tag   │
//! │ (1 byte) │ (4 bytes) │ (N + 16 bytes)              │
//! └──────────┴───────────┴─────────────────────────────┘
//! ```
//!
//! - **key_id** (u8): Identifies the sender/key epoch. Allows multiple keys
//!   to coexist during rekey transitions (Phase 7).
//! - **counter** (u32 big-endian): Monotonically increasing per-sender frame
//!   counter. Combined with key_id to form the 12-byte GCM nonce.
//! - **ciphertext + tag**: AES-256-GCM output (plaintext.len() + 16 bytes).
//!
//! ## Nonce derivation
//!
//! The 12-byte GCM nonce is constructed as:
//!
//! ```text
//! [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, key_id, counter_be[0..4]]
//! ```
//!
//! This guarantees nonce uniqueness as long as (key_id, counter) pairs are
//! unique, which they are since counter is strictly monotonic per sender.
//!
//! ## Overhead
//!
//! 1 (key_id) + 4 (counter) + 16 (GCM tag) = **21 bytes** per frame.
//! For typical 20ms Opus voice frames (40–100 bytes), this is ~20–50% overhead,
//! which is acceptable for voice traffic.

pub mod frame;
pub mod identity;
pub mod keystore;

pub use frame::{FrameCryptor, FrameDecryptor};
pub use identity::Identity;
pub use keystore::KeyStore;

/// Header size: 1 byte key_id + 4 bytes counter.
pub const HEADER_SIZE: usize = 5;

/// GCM authentication tag size.
pub const TAG_SIZE: usize = 16;

/// Total overhead added by encryption: header + tag.
pub const OVERHEAD: usize = HEADER_SIZE + TAG_SIZE;
