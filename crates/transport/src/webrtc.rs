//! WebRTC session helpers using str0m.
//!
//! Thin convenience layer over [`str0m`]. Provides local IP detection and
//! re-exports the str0m types most commonly needed by callers.

use anyhow::{Context, Result};
use std::net::IpAddr;

/// Auto-detect the default local IP address by probing the default route.
///
/// This creates a temporary UDP socket, "connects" it to a public address
/// (no packets are sent), and checks which local address the OS selected.
pub fn detect_local_ip() -> Result<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").context("Failed to bind probe socket")?;
    socket
        .connect("8.8.8.8:80")
        .context("Failed to probe default route")?;
    let addr = socket.local_addr().context("Failed to get local address")?;
    Ok(addr.ip())
}
