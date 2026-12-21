//! ICE restart support for network change recovery.
//!
//! When the network changes (e.g., WiFi reconnect after sleep, switching
//! between WiFi and Ethernet), the existing ICE candidates become invalid.
//! This module provides utilities to detect when an ICE restart is needed
//! and to execute the restart by gathering new candidates.

use anyhow::{Context, Result};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

// ─── ICE restart state ──────────────────────────────────────────────────────

/// Tracks whether an ICE restart is needed and manages restart cooldowns.
pub struct IceRestartController {
    /// Minimum time between restart attempts.
    cooldown: Duration,
    /// Last time we performed an ICE restart.
    last_restart: Option<Instant>,
    /// Number of restarts performed.
    pub restart_count: u32,
    /// Last known local IP, used to detect network changes.
    last_local_ip: Option<IpAddr>,
}

impl IceRestartController {
    pub fn new() -> Self {
        Self {
            cooldown: Duration::from_secs(5),
            last_restart: None,
            restart_count: 0,
            last_local_ip: None,
        }
    }

    pub fn with_cooldown(mut self, cooldown: Duration) -> Self {
        self.cooldown = cooldown;
        self
    }

    /// Record the current local IP. Should be called after establishing
    /// the initial connection.
    pub fn set_current_ip(&mut self, ip: IpAddr) {
        self.last_local_ip = Some(ip);
    }

    /// Check if the local IP has changed, indicating a network switch.
    /// Returns `true` if a restart should be triggered.
    pub fn check_ip_changed(&mut self, current_ip: IpAddr) -> bool {
        match self.last_local_ip {
            Some(prev) if prev != current_ip => {
                info!(old = %prev, new = %current_ip, "Local IP changed — ICE restart needed");
                true
            }
            None => {
                self.last_local_ip = Some(current_ip);
                false
            }
            _ => false,
        }
    }

    /// Whether we can restart now (respects cooldown).
    pub fn can_restart(&self) -> bool {
        match self.last_restart {
            Some(t) => t.elapsed() >= self.cooldown,
            None => true,
        }
    }

    /// Mark that a restart was performed.
    pub fn mark_restarted(&mut self, new_ip: IpAddr) {
        self.last_restart = Some(Instant::now());
        self.last_local_ip = Some(new_ip);
        self.restart_count += 1;
        info!(count = self.restart_count, ip = %new_ip, "ICE restart completed");
    }
}

impl Default for IceRestartController {
    fn default() -> Self {
        Self::new()
    }
}

// ─── Candidate gathering ────────────────────────────────────────────────────

/// Result of gathering fresh ICE candidates after a network change.
#[derive(Debug)]
pub struct FreshCandidates {
    /// The new local IP address.
    pub local_ip: IpAddr,
    /// Host candidate address (local_ip:port).
    pub host_addr: SocketAddr,
    /// Server-reflexive address from STUN (if available).
    pub srflx_addr: Option<SocketAddr>,
}

/// Gather fresh ICE candidates after a network change.
///
/// This re-detects the local IP, and optionally gathers a server-reflexive
/// candidate via STUN. The caller is responsible for feeding these new
/// candidates into the WebRTC session.
pub async fn gather_fresh_candidates(
    udp_socket: &tokio::net::UdpSocket,
    stun_server: Option<&str>,
) -> Result<FreshCandidates> {
    let local_ip =
        crate::webrtc::detect_local_ip().context("Failed to detect local IP for ICE restart")?;
    let local_port = udp_socket.local_addr()?.port();
    let host_addr: SocketAddr = (local_ip, local_port).into();

    debug!(%host_addr, "Gathered host candidate for ICE restart");

    let srflx_addr = if let Some(stun_str) = stun_server {
        match resolve_host(stun_str).await {
            Ok(stun_addr) => match crate::stun::gather_srflx(udp_socket, stun_addr).await {
                Ok(srflx) => {
                    debug!(%srflx, "Gathered srflx candidate for ICE restart");
                    Some(srflx)
                }
                Err(e) => {
                    warn!(%e, "STUN gathering failed during ICE restart");
                    None
                }
            },
            Err(e) => {
                warn!(%e, "Failed to resolve STUN server during ICE restart");
                None
            }
        }
    } else {
        None
    };

    Ok(FreshCandidates {
        local_ip,
        host_addr,
        srflx_addr,
    })
}

async fn resolve_host(s: &str) -> Result<SocketAddr> {
    use tokio::net::lookup_host;
    let addrs: Vec<SocketAddr> = lookup_host(s)
        .await
        .context(format!("Failed to resolve {}", s))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .context(format!("No addresses found for {}", s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn controller_detects_ip_change() {
        let mut ctrl = IceRestartController::new();
        let ip1 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 100));
        let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 50));

        ctrl.set_current_ip(ip1);
        assert!(!ctrl.check_ip_changed(ip1)); // same IP — no change
        assert!(ctrl.check_ip_changed(ip2)); // different IP — restart needed
    }

    #[test]
    fn controller_respects_cooldown() {
        let mut ctrl = IceRestartController::new().with_cooldown(Duration::from_secs(60));
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));

        assert!(ctrl.can_restart());
        ctrl.mark_restarted(ip);
        assert!(!ctrl.can_restart()); // within cooldown
    }
}
