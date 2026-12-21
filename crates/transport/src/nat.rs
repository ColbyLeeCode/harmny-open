//! High-level NAT traversal socket.
//!
//! [`NatSocket`] wraps a UDP socket and optional TURN client, providing:
//! - Host candidate from the local socket
//! - Server-reflexive candidate via STUN
//! - Relay candidate via TURN
//! - Transparent routing of outbound data (direct or via TURN)
//! - Demultiplexing of inbound data (TURN ChannelData vs direct)

use std::net::SocketAddr;
use std::time::Instant;

use anyhow::{Context, Result};
use tokio::net::UdpSocket;

use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Input};

use crate::stun;
use crate::turn::TurnClient;
use crate::webrtc::detect_local_ip;

/// A UDP socket with optional STUN/TURN support for NAT traversal.
pub struct NatSocket {
    /// The underlying UDP socket.
    socket: UdpSocket,
    /// Local candidate address (real IP, not 0.0.0.0).
    host_addr: SocketAddr,
    /// Server-reflexive address discovered via STUN.
    srflx_addr: Option<SocketAddr>,
    /// TURN client state (if TURN is configured).
    turn: Option<TurnClient>,
}

impl NatSocket {
    /// Create a NatSocket by binding a UDP socket.
    ///
    /// Auto-detects the local IP. Use `host_override` to specify a different IP.
    pub async fn bind(port: u16, host_override: Option<std::net::IpAddr>) -> Result<Self> {
        let bind_addr: SocketAddr = format!("0.0.0.0:{}", port).parse().unwrap();
        let socket = UdpSocket::bind(bind_addr)
            .await
            .context("Failed to bind UDP socket")?;
        let local_addr = socket.local_addr()?;

        let local_ip = match host_override {
            Some(ip) => ip,
            None => detect_local_ip()?,
        };
        let host_addr: SocketAddr = (local_ip, local_addr.port()).into();

        tracing::info!(%local_addr, %host_addr, "NatSocket bound");

        Ok(Self {
            socket,
            host_addr,
            srflx_addr: None,
            turn: None,
        })
    }

    /// The local host candidate address.
    pub fn host_addr(&self) -> SocketAddr {
        self.host_addr
    }

    /// The server-reflexive address, if discovered.
    pub fn srflx_addr(&self) -> Option<SocketAddr> {
        self.srflx_addr
    }

    /// The TURN relay address, if allocated.
    pub fn relay_addr(&self) -> Option<SocketAddr> {
        self.turn.as_ref().and_then(|t| t.relay_addr())
    }

    /// Reference to the underlying UdpSocket.
    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    /// Gather a server-reflexive candidate by contacting a STUN server.
    pub async fn gather_srflx(&mut self, stun_server: SocketAddr) -> Result<SocketAddr> {
        let addr = stun::gather_srflx(&self.socket, stun_server)
            .await
            .context("STUN server-reflexive gathering failed")?;
        self.srflx_addr = Some(addr);
        tracing::info!(%addr, "Server-reflexive address discovered");
        Ok(addr)
    }

    /// Allocate a TURN relay and optionally bind a channel for a peer.
    pub async fn allocate_turn(
        &mut self,
        turn_server: SocketAddr,
        username: &str,
        password: &str,
    ) -> Result<SocketAddr> {
        let mut client = TurnClient::new(turn_server, username, password);
        let relay = client
            .allocate(&self.socket)
            .await
            .context("TURN allocation failed")?;
        self.turn = Some(client);
        Ok(relay)
    }

    /// Create a TURN permission and channel binding for a peer address.
    ///
    /// Call this after the remote peer's address is known (e.g., from ICE candidates).
    pub async fn bind_turn_peer(&mut self, peer: SocketAddr) -> Result<()> {
        if let Some(ref mut turn) = self.turn {
            turn.create_permission(&self.socket, peer).await?;
            turn.channel_bind(&self.socket, peer).await?;
        }
        Ok(())
    }

    /// Build ICE candidates for all discovered addresses.
    pub fn candidates(&self) -> Vec<Candidate> {
        let mut cands = Vec::new();

        // Host candidate (always present).
        if let Ok(c) = Candidate::host(self.host_addr, "udp") {
            cands.push(c);
        }

        // Server-reflexive candidate.
        if let Some(srflx) = self.srflx_addr {
            if let Ok(c) = Candidate::server_reflexive(srflx, self.host_addr, "udp") {
                cands.push(c);
            }
        }

        // Relay candidate.
        if let Some(ref turn) = self.turn {
            if let Some(relay) = turn.relay_addr() {
                if let Ok(c) = Candidate::relayed(relay, self.host_addr, "udp") {
                    cands.push(c);
                }
            }
        }

        cands
    }

    /// Send data based on str0m's Transmit instruction.
    ///
    /// Routes through TURN if the source address matches the relay candidate.
    pub async fn send(
        &self,
        source: SocketAddr,
        destination: SocketAddr,
        contents: &[u8],
    ) -> Result<()> {
        // Check if this should go through TURN.
        if let Some(ref turn) = self.turn {
            if Some(source) == turn.relay_addr() {
                // Route via TURN relay.
                let wrapped = turn.wrap_send(destination, contents);
                self.socket
                    .send_to(&wrapped, turn.server_addr())
                    .await
                    .context("TURN send failed")?;
                return Ok(());
            }
        }

        // Direct send.
        self.socket
            .send_to(contents, destination)
            .await
            .context("Direct send failed")?;
        Ok(())
    }

    /// Receive a datagram, automatically unwrapping TURN relay data.
    ///
    /// Returns `(size, source_addr, is_relayed)` and writes payload into `buf`.
    /// For TURN ChannelData, `source_addr` is the original peer address.
    pub async fn recv(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr, bool)> {
        loop {
            let (n, source) = self
                .socket
                .recv_from(buf)
                .await
                .context("recv_from failed")?;

            // Check if this is TURN relay data.
            if let Some(ref turn) = self.turn {
                if turn.is_turn_data(source, &buf[..n]) {
                    if let Some((peer, payload)) = turn.unwrap_recv_owned(&buf[..n]) {
                        let len = payload.len().min(buf.len());
                        buf[..len].copy_from_slice(&payload[..len]);
                        return Ok((len, peer, true));
                    }
                    // Unrecognized TURN data — skip and receive again.
                    continue;
                }
            }

            // Direct data or STUN/DTLS for str0m.
            // Truncate buf to actual received size.
            return Ok((n, source, false));
        }
    }

    /// Create an str0m Input::Receive from received data.
    ///
    /// Uses the relay address as destination for TURN-relayed data,
    /// or the host address for direct data.
    pub fn make_receive<'a>(
        &self,
        data: &'a [u8],
        source: SocketAddr,
        is_relayed: bool,
    ) -> Input<'a> {
        let destination = if is_relayed {
            // TURN data: the "local" address is the relay address.
            self.turn
                .as_ref()
                .and_then(|t| t.relay_addr())
                .unwrap_or(self.host_addr)
        } else {
            self.host_addr
        };

        Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source,
                destination,
                contents: data.try_into().expect("valid datagram"),
            },
        )
    }

    /// Refresh the TURN allocation if needed (call periodically).
    pub async fn refresh_turn(&mut self) -> Result<()> {
        if let Some(ref mut turn) = self.turn {
            if turn.is_allocated() {
                turn.refresh(&self.socket).await?;
            }
        }
        Ok(())
    }
}
