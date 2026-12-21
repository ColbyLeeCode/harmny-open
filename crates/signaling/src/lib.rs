//! Signaling server for rip-disc voice sessions.
//!
//! Provides:
//! - REST API for group/channel directory management
//! - WebSocket relay for SFU host ↔ client signaling
//! - Session presence tracking with heartbeat TTL
//!
//! ## Architecture
//!
//! ```text
//!  Client A ──WS──> Signaling Server <──WS── SFU Host
//!  Client B ──WS──>
//!  Client C ──WS──>
//!                    │
//!                    ├── REST: /api/groups, /api/groups/:id/channels
//!                    └── WS:  /ws/host, /ws/client
//! ```
//!
//! Media (UDP) flows directly between clients and the SFU host.
//! The signaling server only relays signaling messages.

pub mod beta_keys;
pub mod protocol;
pub mod routes;
pub mod state;
pub mod ws;
