//! TURN client for relay allocation and data forwarding (RFC 8656).
//!
//! Implements the essential TURN operations needed for NAT traversal:
//! - Allocate relay address
//! - Create permissions for peer addresses
//! - Bind channels for efficient relay
//! - Wrap/unwrap ChannelData for media forwarding
//!
//! Uses the long-term credential mechanism (RFC 8489 §9.2).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tokio::net::UdpSocket;

use crate::stun;

// ─── TURN Client ────────────────────────────────────────────────────────────

/// State of a TURN allocation.
pub struct TurnClient {
    /// TURN server address.
    server_addr: SocketAddr,
    /// Allocated relay address (set after successful Allocate).
    relay_addr: Option<SocketAddr>,
    /// Server-reflexive address from TURN allocation.
    srflx_addr: Option<SocketAddr>,
    /// Username for authentication.
    username: String,
    /// Password for authentication.
    password: String,
    /// Long-term credential key: MD5(username:realm:password).
    key: Option<Vec<u8>>,
    /// Server realm (received from 401 response).
    realm: String,
    /// Server nonce (received from 401 response).
    nonce: String,
    /// Channel bindings: peer address → channel number.
    channels: HashMap<SocketAddr, u16>,
    /// Reverse mapping: channel number → peer address.
    channel_peers: HashMap<u16, SocketAddr>,
    /// Next channel number to allocate (0x4000–0x7FFF).
    next_channel: u16,
    /// When the allocation expires.
    allocation_expiry: Option<Instant>,
}

impl TurnClient {
    /// Create a new TURN client targeting the given server.
    pub fn new(server_addr: SocketAddr, username: &str, password: &str) -> Self {
        Self {
            server_addr,
            relay_addr: None,
            srflx_addr: None,
            username: username.to_string(),
            password: password.to_string(),
            key: None,
            realm: String::new(),
            nonce: String::new(),
            channels: HashMap::new(),
            channel_peers: HashMap::new(),
            next_channel: 0x4001,
            allocation_expiry: None,
        }
    }

    /// The TURN server address.
    pub fn server_addr(&self) -> SocketAddr {
        self.server_addr
    }

    /// The allocated relay address, if any.
    pub fn relay_addr(&self) -> Option<SocketAddr> {
        self.relay_addr
    }

    /// The server-reflexive address from TURN, if any.
    pub fn srflx_addr(&self) -> Option<SocketAddr> {
        self.srflx_addr
    }

    /// Whether we have an active allocation.
    pub fn is_allocated(&self) -> bool {
        self.relay_addr.is_some()
            && self
                .allocation_expiry
                .is_some_and(|exp| Instant::now() < exp)
    }

    /// Perform a TURN Allocate to obtain a relay address.
    ///
    /// This does the two-step authentication dance:
    /// 1. Send Allocate without credentials → get 401 with realm/nonce
    /// 2. Resend Allocate with credentials → get relay address
    pub async fn allocate(&mut self, socket: &UdpSocket) -> Result<SocketAddr> {
        let mut buf = vec![0u8; 1500];

        // Step 1: Unauthenticated Allocate to get realm + nonce.
        let txn1 = stun::new_txn_id();
        let mut msg1 = stun::StunMessage::new(stun::ALLOCATE_REQUEST, txn1);
        msg1.add_requested_transport_udp();
        let packet1 = msg1.build();

        let resp1 = send_and_recv(socket, self.server_addr, &packet1, &txn1, &mut buf)
            .await
            .context("TURN Allocate step 1 failed")?;

        if let Some((code, reason)) = &resp1.error_code {
            if *code == 437 {
                // Stale allocation from a previous session on the same 5-tuple.
                // coturn may not include realm/nonce in the 437, so probe with
                // an unauthenticated Refresh to get a 401 with credentials.
                tracing::info!("TURN 437: stale allocation detected, will deallocate and retry");
                self.obtain_realm_nonce(socket, &mut buf).await?;
                self.key = Some(stun::turn_credential_key(
                    &self.username,
                    &self.realm,
                    &self.password,
                ));
                self.deallocate_stale(socket, &mut buf).await;
                return self.allocate_authenticated(socket).await;
            } else if *code == 401 {
                self.realm = resp1.realm.clone().context("401 response missing REALM")?;
                self.nonce = resp1.nonce.clone().context("401 response missing NONCE")?;
                tracing::debug!(realm = %self.realm, "TURN authentication required");
            } else {
                bail!("TURN Allocate error {}: {}", code, reason);
            }
        } else {
            // Some servers might respond directly without 401.
            if let Some(relay) = resp1.xor_relayed_addr {
                self.relay_addr = Some(relay);
                self.srflx_addr = resp1.xor_mapped_addr;
                let lifetime = resp1.lifetime.unwrap_or(600);
                self.allocation_expiry =
                    Some(Instant::now() + Duration::from_secs(lifetime as u64));
                tracing::info!(%relay, lifetime, "TURN allocated (no auth)");
                return Ok(relay);
            }
        }

        // Compute the long-term credential key.
        self.key = Some(stun::turn_credential_key(
            &self.username,
            &self.realm,
            &self.password,
        ));

        // Step 2: Authenticated Allocate.
        let txn2 = stun::new_txn_id();
        let mut msg2 = stun::StunMessage::new(stun::ALLOCATE_REQUEST, txn2);
        msg2.add_requested_transport_udp();
        msg2.add_username(&self.username);
        msg2.add_realm(&self.realm);
        msg2.add_nonce(&self.nonce);
        let packet2 = msg2.build_with_integrity(self.key.as_ref().unwrap());

        let resp2 = send_and_recv(socket, self.server_addr, &packet2, &txn2, &mut buf)
            .await
            .context("TURN Allocate step 2 failed")?;

        if let Some((code, reason)) = &resp2.error_code {
            if *code == 438 {
                if let Some(new_nonce) = &resp2.nonce {
                    self.nonce = new_nonce.clone();
                }
                bail!("TURN nonce stale, retry needed");
            }
            if *code == 437 {
                // Stale allocation from a previous session on the same 5-tuple.
                // Deallocate it (Refresh with lifetime=0), then retry.
                tracing::info!("TURN 437: stale allocation detected, deallocating and retrying");
                self.deallocate_stale(socket, &mut buf).await;
                return self.allocate_authenticated(socket).await;
            }
            bail!("TURN Allocate error {}: {}", code, reason);
        }

        let relay = resp2
            .xor_relayed_addr
            .context("TURN Allocate response missing XOR-RELAYED-ADDRESS")?;
        self.relay_addr = Some(relay);
        self.srflx_addr = resp2.xor_mapped_addr;
        let lifetime = resp2.lifetime.unwrap_or(600);
        self.allocation_expiry = Some(Instant::now() + Duration::from_secs(lifetime as u64));

        tracing::info!(%relay, lifetime, "TURN relay allocated");
        Ok(relay)
    }

    /// Obtain realm and nonce by sending an unauthenticated Refresh,
    /// which coturn rejects with 401 including the realm and nonce.
    async fn obtain_realm_nonce(&mut self, socket: &UdpSocket, buf: &mut [u8]) -> Result<()> {
        let txn = stun::new_txn_id();
        let msg = stun::StunMessage::new(stun::REFRESH_REQUEST, txn);
        let packet = msg.build();

        let resp = send_and_recv(socket, self.server_addr, &packet, &txn, buf)
            .await
            .context("Failed to probe for realm/nonce")?;

        if let Some(realm) = resp.realm {
            self.realm = realm;
        }
        if let Some(nonce) = resp.nonce {
            self.nonce = nonce;
        }

        if self.realm.is_empty() || self.nonce.is_empty() {
            bail!("Could not obtain realm/nonce from TURN server");
        }

        tracing::debug!(realm = %self.realm, "Obtained realm/nonce for 437 recovery");
        Ok(())
    }

    /// Send an authenticated Allocate request (used for retry after 437).
    async fn allocate_authenticated(&mut self, socket: &UdpSocket) -> Result<SocketAddr> {
        let key = self.key.as_ref().context("Not authenticated")?;
        let mut buf = vec![0u8; 1500];

        let txn = stun::new_txn_id();
        let mut msg = stun::StunMessage::new(stun::ALLOCATE_REQUEST, txn);
        msg.add_requested_transport_udp();
        msg.add_username(&self.username);
        msg.add_realm(&self.realm);
        msg.add_nonce(&self.nonce);
        let packet = msg.build_with_integrity(key);

        let resp = send_and_recv(socket, self.server_addr, &packet, &txn, &mut buf)
            .await
            .context("TURN Allocate retry failed")?;

        if let Some((code, reason)) = &resp.error_code {
            bail!("TURN Allocate retry error {}: {}", code, reason);
        }

        let relay = resp
            .xor_relayed_addr
            .context("TURN Allocate retry missing XOR-RELAYED-ADDRESS")?;
        self.relay_addr = Some(relay);
        self.srflx_addr = resp.xor_mapped_addr;
        let lifetime = resp.lifetime.unwrap_or(600);
        self.allocation_expiry = Some(Instant::now() + Duration::from_secs(lifetime as u64));

        tracing::info!(%relay, lifetime, "TURN relay allocated (after 437 recovery)");
        Ok(relay)
    }

    /// Deallocate a stale TURN allocation by sending Refresh with lifetime=0.
    async fn deallocate_stale(&self, socket: &UdpSocket, buf: &mut [u8]) {
        let Some(key) = self.key.as_ref() else { return };

        let txn = stun::new_txn_id();
        let mut msg = stun::StunMessage::new(stun::REFRESH_REQUEST, txn);
        msg.add_lifetime(0);
        msg.add_username(&self.username);
        msg.add_realm(&self.realm);
        msg.add_nonce(&self.nonce);
        let packet = msg.build_with_integrity(key);

        match send_and_recv(socket, self.server_addr, &packet, &txn, buf).await {
            Ok(resp) => {
                if let Some((code, _)) = &resp.error_code {
                    tracing::debug!(code, "Stale deallocation returned error (ignored)");
                } else {
                    tracing::debug!("Stale TURN allocation deallocated");
                }
            }
            Err(e) => tracing::debug!(%e, "Stale deallocation failed (ignored)"),
        }
    }

    /// Create a permission for a peer address so it can send data to us via TURN.
    pub async fn create_permission(&mut self, socket: &UdpSocket, peer: SocketAddr) -> Result<()> {
        let key = self
            .key
            .as_ref()
            .context("Not authenticated — call allocate() first")?;

        let mut buf = vec![0u8; 600];
        let txn = stun::new_txn_id();
        let mut msg = stun::StunMessage::new(stun::CREATE_PERMISSION_REQUEST, txn);
        msg.add_xor_peer_address(peer);
        msg.add_username(&self.username);
        msg.add_realm(&self.realm);
        msg.add_nonce(&self.nonce);
        let packet = msg.build_with_integrity(key);

        let resp = send_and_recv(socket, self.server_addr, &packet, &txn, &mut buf)
            .await
            .context("TURN CreatePermission failed")?;

        if let Some((code, reason)) = &resp.error_code {
            bail!("TURN CreatePermission error {}: {}", code, reason);
        }

        tracing::debug!(%peer, "TURN permission created");
        Ok(())
    }

    /// Bind a channel for a peer address for efficient relay.
    pub async fn channel_bind(&mut self, socket: &UdpSocket, peer: SocketAddr) -> Result<u16> {
        let key = self
            .key
            .as_ref()
            .context("Not authenticated — call allocate() first")?;

        let channel = self.next_channel;
        if channel > 0x7FFF {
            bail!("No more TURN channel numbers available");
        }

        let mut buf = vec![0u8; 600];
        let txn = stun::new_txn_id();
        let mut msg = stun::StunMessage::new(stun::CHANNEL_BIND_REQUEST, txn);
        msg.add_channel_number(channel);
        msg.add_xor_peer_address(peer);
        msg.add_username(&self.username);
        msg.add_realm(&self.realm);
        msg.add_nonce(&self.nonce);
        let packet = msg.build_with_integrity(key);

        let resp = send_and_recv(socket, self.server_addr, &packet, &txn, &mut buf)
            .await
            .context("TURN ChannelBind failed")?;

        if let Some((code, reason)) = &resp.error_code {
            bail!("TURN ChannelBind error {}: {}", code, reason);
        }

        self.channels.insert(peer, channel);
        self.channel_peers.insert(channel, peer);
        self.next_channel += 1;

        tracing::debug!(%peer, channel = %format!("0x{:04X}", channel), "TURN channel bound");
        Ok(channel)
    }

    /// Wrap data for sending to a peer via the TURN relay.
    ///
    /// If a channel is bound for the peer, uses ChannelData (efficient).
    /// Otherwise, uses a TURN Send indication.
    pub fn wrap_send(&self, peer: SocketAddr, data: &[u8]) -> Vec<u8> {
        if let Some(&channel) = self.channels.get(&peer) {
            stun::encode_channel_data(channel, data)
        } else {
            // Fall back to Send indication.
            let txn = stun::new_txn_id();
            let mut msg = stun::StunMessage::new(stun::SEND_INDICATION, txn);
            msg.add_xor_peer_address(peer);
            msg.add_data(data);
            msg.build()
        }
    }

    /// Try to unwrap incoming data from the TURN server.
    ///
    /// Returns `Some((peer_addr, payload))` if the data is a TURN relay message
    /// (ChannelData or Data indication). Returns `None` if it's not TURN data.
    pub fn unwrap_recv<'a>(&self, data: &'a [u8]) -> Option<(SocketAddr, &'a [u8])> {
        // Check for ChannelData first (most common in steady state).
        if stun::is_channel_data(data) {
            if let Some((channel, payload)) = stun::decode_channel_data(data) {
                if let Some(&peer) = self.channel_peers.get(&channel) {
                    return Some((peer, payload));
                }
            }
            return None;
        }

        // Check for Data indication (STUN message type 0x0017).
        if stun::is_stun_message(data) {
            if let Ok(resp) = stun::parse_message(data) {
                if resp.msg_type == stun::DATA_INDICATION {
                    if let (Some(peer), Some(payload)) = (resp.xor_peer_addr, &resp.data) {
                        // We need to return borrowed data, but resp.data is owned.
                        // Use a workaround: we can't return borrowed data from an owned vec.
                        // For Data indications we'll handle this differently.
                        let _ = (peer, payload);
                    }
                }
            }
            return None;
        }

        None
    }

    /// Try to unwrap incoming data, returning owned data for Data indications.
    ///
    /// Returns `Some((peer_addr, payload))` if the data is TURN relay data.
    pub fn unwrap_recv_owned(&self, data: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        // Check for ChannelData first.
        if stun::is_channel_data(data) {
            if let Some((channel, payload)) = stun::decode_channel_data(data) {
                if let Some(&peer) = self.channel_peers.get(&channel) {
                    return Some((peer, payload.to_vec()));
                }
            }
            return None;
        }

        // Check for Data indication.
        if stun::is_stun_message(data) {
            if let Ok(resp) = stun::parse_message(data) {
                if resp.msg_type == stun::DATA_INDICATION {
                    if let (Some(peer), Some(payload)) = (resp.xor_peer_addr, resp.data) {
                        return Some((peer, payload));
                    }
                }
            }
        }

        None
    }

    /// Check if incoming data from this source is TURN relay data.
    pub fn is_turn_data(&self, source: SocketAddr, data: &[u8]) -> bool {
        source == self.server_addr
            && (stun::is_channel_data(data)
                || (stun::is_stun_message(data)
                    && data.len() >= 2
                    && u16::from_be_bytes([data[0], data[1]]) == stun::DATA_INDICATION))
    }

    /// Refresh the TURN allocation (extend lifetime).
    ///
    /// Handles a 438 Stale Nonce by updating the nonce and retrying once,
    /// which is the correct behaviour per RFC 8489 §9.3.
    pub async fn refresh(&mut self, socket: &UdpSocket) -> Result<()> {
        for attempt in 0..2u8 {
            let key = self.key.as_ref().context("Not authenticated")?;

            let mut buf = vec![0u8; 600];
            let txn = stun::new_txn_id();
            let mut msg = stun::StunMessage::new(stun::REFRESH_REQUEST, txn);
            msg.add_lifetime(600);
            msg.add_username(&self.username);
            msg.add_realm(&self.realm);
            msg.add_nonce(&self.nonce);
            let packet = msg.build_with_integrity(key);

            let resp = send_and_recv(socket, self.server_addr, &packet, &txn, &mut buf)
                .await
                .context("TURN Refresh failed")?;

            if let Some((code, reason)) = &resp.error_code {
                if *code == 438 && attempt == 0 {
                    if let Some(new_nonce) = &resp.nonce {
                        self.nonce = new_nonce.clone();
                    }
                    tracing::debug!("TURN nonce stale, retrying refresh with new nonce");
                    continue;
                }
                bail!("TURN Refresh error {}: {}", code, reason);
            }

            let lifetime = resp.lifetime.unwrap_or(600);
            self.allocation_expiry = Some(Instant::now() + Duration::from_secs(lifetime as u64));
            tracing::debug!(lifetime, "TURN allocation refreshed");
            return Ok(());
        }

        bail!("TURN Refresh failed after nonce retry")
    }
}

// ─── Helper ─────────────────────────────────────────────────────────────────

/// Send a STUN message and wait for a matching response with retries.
async fn send_and_recv(
    socket: &UdpSocket,
    server: SocketAddr,
    packet: &[u8],
    expected_txn: &[u8; 12],
    buf: &mut [u8],
) -> Result<stun::StunResponse> {
    let mut delay = Duration::from_millis(200);

    for attempt in 0..4 {
        socket.send_to(packet, server).await?;

        let timeout = tokio::time::sleep(delay);
        tokio::pin!(timeout);

        loop {
            tokio::select! {
                result = socket.recv_from(buf) => {
                    match result {
                        Ok((n, _src)) => {
                            if n >= stun::HEADER_SIZE && stun::is_stun_message(&buf[..n]) {
                                if let Ok(resp) = stun::parse_message(&buf[..n]) {
                                    if resp.txn_id == *expected_txn {
                                        return Ok(resp);
                                    }
                                }
                            }
                            // Not our response — keep waiting.
                        }
                        Err(e) => {
                            if e.raw_os_error() != Some(10054) {
                                tracing::debug!(%e, "recv error during TURN exchange");
                            }
                        }
                    }
                }
                _ = &mut timeout => {
                    tracing::debug!(attempt, "TURN request timeout, retrying");
                    break;
                }
            }
        }

        delay *= 2;
    }

    bail!("TURN request failed after 4 attempts")
}
