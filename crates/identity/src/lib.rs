//! Decentralized identity, permissions, and credential management.
//!
//! Pure cryptography and file I/O — no GUI or network dependencies.

pub mod channel;
pub mod credential;
pub mod delegation;
pub mod invite;
pub mod keypair;
pub mod permissions;
pub mod profile;
pub mod revocation;
pub mod role;
pub mod serde_helpers;
pub mod storage;
