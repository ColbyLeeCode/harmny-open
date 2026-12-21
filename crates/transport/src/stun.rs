//! Minimal STUN message encoding/decoding (RFC 8489).
//!
//! Provides just enough to:
//! - Send STUN Binding Requests and parse responses (server-reflexive gathering)
//! - Build TURN messages with authentication attributes
//!
//! Does **not** implement the full STUN spec — only the subset needed for
//! ICE candidate gathering and TURN allocation.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::{bail, Context, Result};

// ─── Constants ──────────────────────────────────────────────────────────────

pub const MAGIC_COOKIE: u32 = 0x2112_A442;
pub const HEADER_SIZE: usize = 20;

// Message types (method | class)
pub const BINDING_REQUEST: u16 = 0x0001;
pub const BINDING_RESPONSE: u16 = 0x0101;
pub const BINDING_ERROR: u16 = 0x0111;

// TURN methods
pub const ALLOCATE_REQUEST: u16 = 0x0003;
pub const ALLOCATE_RESPONSE: u16 = 0x0103;
pub const ALLOCATE_ERROR: u16 = 0x0113;
pub const REFRESH_REQUEST: u16 = 0x0004;
pub const REFRESH_RESPONSE: u16 = 0x0104;
pub const CREATE_PERMISSION_REQUEST: u16 = 0x0008;
pub const CREATE_PERMISSION_RESPONSE: u16 = 0x0108;
pub const CHANNEL_BIND_REQUEST: u16 = 0x0009;
pub const CHANNEL_BIND_RESPONSE: u16 = 0x0109;
pub const SEND_INDICATION: u16 = 0x0016;
pub const DATA_INDICATION: u16 = 0x0017;

// Attribute types
pub const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
pub const ATTR_LIFETIME: u16 = 0x000D;
pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

// Address families
const FAMILY_IPV4: u8 = 0x01;
const FAMILY_IPV6: u8 = 0x02;

// ─── Transaction ID ─────────────────────────────────────────────────────────

/// Generate a random 12-byte transaction ID.
pub fn new_txn_id() -> [u8; 12] {
    use rand::Rng;
    let mut id = [0u8; 12];
    rand::thread_rng().fill(&mut id);
    id
}

// ─── Message builder ────────────────────────────────────────────────────────

/// Builder for STUN/TURN messages.
pub struct StunMessage {
    msg_type: u16,
    txn_id: [u8; 12],
    attrs: Vec<u8>,
}

impl StunMessage {
    pub fn new(msg_type: u16, txn_id: [u8; 12]) -> Self {
        Self {
            msg_type,
            txn_id,
            attrs: Vec::new(),
        }
    }

    /// Add a raw attribute (type + value). Handles 4-byte padding.
    pub fn add_attr(&mut self, attr_type: u16, value: &[u8]) {
        self.attrs.extend_from_slice(&attr_type.to_be_bytes());
        self.attrs
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.attrs.extend_from_slice(value);
        // Pad to 4-byte boundary.
        let pad = (4 - (value.len() % 4)) % 4;
        for _ in 0..pad {
            self.attrs.push(0);
        }
    }

    /// Add USERNAME attribute.
    pub fn add_username(&mut self, username: &str) {
        self.add_attr(ATTR_USERNAME, username.as_bytes());
    }

    /// Add REALM attribute.
    pub fn add_realm(&mut self, realm: &str) {
        self.add_attr(ATTR_REALM, realm.as_bytes());
    }

    /// Add NONCE attribute.
    pub fn add_nonce(&mut self, nonce: &str) {
        self.add_attr(ATTR_NONCE, nonce.as_bytes());
    }

    /// Add REQUESTED-TRANSPORT (UDP = 17).
    pub fn add_requested_transport_udp(&mut self) {
        self.add_attr(ATTR_REQUESTED_TRANSPORT, &[17, 0, 0, 0]);
    }

    /// Add LIFETIME attribute.
    pub fn add_lifetime(&mut self, seconds: u32) {
        self.add_attr(ATTR_LIFETIME, &seconds.to_be_bytes());
    }

    /// Add CHANNEL-NUMBER attribute.
    pub fn add_channel_number(&mut self, channel: u16) {
        let mut val = [0u8; 4];
        val[0..2].copy_from_slice(&channel.to_be_bytes());
        self.add_attr(ATTR_CHANNEL_NUMBER, &val);
    }

    /// Add XOR-PEER-ADDRESS attribute.
    pub fn add_xor_peer_address(&mut self, addr: SocketAddr) {
        self.add_attr(ATTR_XOR_PEER_ADDRESS, &xor_encode_addr(addr, &self.txn_id));
    }

    /// Add DATA attribute (for Send indication).
    pub fn add_data(&mut self, data: &[u8]) {
        self.add_attr(ATTR_DATA, data);
    }

    /// Serialize without MESSAGE-INTEGRITY.
    pub fn build(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(HEADER_SIZE + self.attrs.len());
        buf.extend_from_slice(&self.msg_type.to_be_bytes());
        buf.extend_from_slice(&(self.attrs.len() as u16).to_be_bytes());
        buf.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        buf.extend_from_slice(&self.txn_id);
        buf.extend_from_slice(&self.attrs);
        buf
    }

    /// Serialize with MESSAGE-INTEGRITY (HMAC-SHA1).
    ///
    /// The integrity covers the header + all attributes before it.
    /// The header's length field is adjusted to include the integrity attr.
    pub fn build_with_integrity(&self, key: &[u8]) -> Vec<u8> {
        use hmac::{Hmac, Mac};
        use sha1::Sha1;

        // Build the message first (without integrity).
        let mut buf = self.build();

        // Adjust length to include MESSAGE-INTEGRITY (4 header + 20 HMAC).
        let new_len = (buf.len() - HEADER_SIZE + 24) as u16;
        buf[2..4].copy_from_slice(&new_len.to_be_bytes());

        // Compute HMAC-SHA1 over the adjusted message.
        let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(&buf);
        let hmac_result = mac.finalize().into_bytes();

        // Restore original length to include integrity attribute in the final message.
        buf[2..4].copy_from_slice(&new_len.to_be_bytes());

        // Append MESSAGE-INTEGRITY attribute.
        buf.extend_from_slice(&ATTR_MESSAGE_INTEGRITY.to_be_bytes());
        buf.extend_from_slice(&20u16.to_be_bytes());
        buf.extend_from_slice(&hmac_result);

        buf
    }
}

// ─── XOR address encoding/decoding ──────────────────────────────────────────

fn xor_encode_addr(addr: SocketAddr, txn_id: &[u8; 12]) -> Vec<u8> {
    let port = addr.port() ^ (MAGIC_COOKIE >> 16) as u16;
    match addr.ip() {
        IpAddr::V4(ip) => {
            let xored = u32::from(ip) ^ MAGIC_COOKIE;
            let mut buf = vec![0u8; 8];
            buf[1] = FAMILY_IPV4;
            buf[2..4].copy_from_slice(&port.to_be_bytes());
            buf[4..8].copy_from_slice(&xored.to_be_bytes());
            buf
        }
        IpAddr::V6(ip) => {
            let mut xor_key = [0u8; 16];
            xor_key[0..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            xor_key[4..16].copy_from_slice(txn_id);
            let octets = ip.octets();
            let mut xored = [0u8; 16];
            for i in 0..16 {
                xored[i] = octets[i] ^ xor_key[i];
            }
            let mut buf = vec![0u8; 20];
            buf[1] = FAMILY_IPV6;
            buf[2..4].copy_from_slice(&port.to_be_bytes());
            buf[4..20].copy_from_slice(&xored);
            buf
        }
    }
}

fn xor_decode_addr(value: &[u8], txn_id: &[u8; 12]) -> Result<SocketAddr> {
    if value.len() < 8 {
        bail!("XOR address too short");
    }
    let family = value[1];
    let port = u16::from_be_bytes([value[2], value[3]]) ^ (MAGIC_COOKIE >> 16) as u16;
    match family {
        FAMILY_IPV4 => {
            let xored = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
            let ip = Ipv4Addr::from(xored ^ MAGIC_COOKIE);
            Ok(SocketAddr::new(IpAddr::V4(ip), port))
        }
        FAMILY_IPV6 => {
            if value.len() < 20 {
                bail!("XOR IPv6 address too short");
            }
            let mut xor_key = [0u8; 16];
            xor_key[0..4].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
            xor_key[4..16].copy_from_slice(txn_id);
            let mut octets = [0u8; 16];
            for i in 0..16 {
                octets[i] = value[4 + i] ^ xor_key[i];
            }
            let ip = Ipv6Addr::from(octets);
            Ok(SocketAddr::new(IpAddr::V6(ip), port))
        }
        _ => bail!("Unknown address family: {}", family),
    }
}

// ─── Response parsing ───────────────────────────────────────────────────────

/// Parsed STUN/TURN response.
#[derive(Debug)]
pub struct StunResponse {
    pub msg_type: u16,
    pub txn_id: [u8; 12],
    pub xor_mapped_addr: Option<SocketAddr>,
    pub xor_relayed_addr: Option<SocketAddr>,
    pub mapped_addr: Option<SocketAddr>,
    pub error_code: Option<(u16, String)>,
    pub realm: Option<String>,
    pub nonce: Option<String>,
    pub lifetime: Option<u32>,
    pub data: Option<Vec<u8>>,
    pub xor_peer_addr: Option<SocketAddr>,
}

/// Parse a STUN/TURN message from raw bytes.
pub fn parse_message(data: &[u8]) -> Result<StunResponse> {
    if data.len() < HEADER_SIZE {
        bail!("Message too short ({} bytes)", data.len());
    }

    let msg_type = u16::from_be_bytes([data[0], data[1]]);
    let msg_len = u16::from_be_bytes([data[2], data[3]]) as usize;
    let cookie = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);

    if cookie != MAGIC_COOKIE {
        bail!("Invalid STUN magic cookie: 0x{:08X}", cookie);
    }

    let mut txn_id = [0u8; 12];
    txn_id.copy_from_slice(&data[8..20]);

    if data.len() < HEADER_SIZE + msg_len {
        bail!(
            "Truncated message: expected {} bytes, got {}",
            HEADER_SIZE + msg_len,
            data.len()
        );
    }

    let mut resp = StunResponse {
        msg_type,
        txn_id,
        xor_mapped_addr: None,
        xor_relayed_addr: None,
        mapped_addr: None,
        error_code: None,
        realm: None,
        nonce: None,
        lifetime: None,
        data: None,
        xor_peer_addr: None,
    };

    // Parse attributes.
    let mut offset = HEADER_SIZE;
    let end = HEADER_SIZE + msg_len;

    while offset + 4 <= end {
        let attr_type = u16::from_be_bytes([data[offset], data[offset + 1]]);
        let attr_len = u16::from_be_bytes([data[offset + 2], data[offset + 3]]) as usize;
        let value_start = offset + 4;
        let value_end = value_start + attr_len;

        if value_end > end {
            break; // Truncated attribute
        }

        let value = &data[value_start..value_end];

        match attr_type {
            ATTR_XOR_MAPPED_ADDRESS => {
                resp.xor_mapped_addr = xor_decode_addr(value, &txn_id).ok();
            }
            ATTR_XOR_RELAYED_ADDRESS => {
                resp.xor_relayed_addr = xor_decode_addr(value, &txn_id).ok();
            }
            ATTR_MAPPED_ADDRESS => {
                resp.mapped_addr = parse_mapped_addr(value).ok();
            }
            ATTR_ERROR_CODE => {
                if value.len() >= 4 {
                    let class = (value[2] & 0x07) as u16;
                    let number = value[3] as u16;
                    let code = class * 100 + number;
                    let reason = String::from_utf8_lossy(&value[4..]).to_string();
                    resp.error_code = Some((code, reason));
                }
            }
            ATTR_REALM => {
                resp.realm = Some(String::from_utf8_lossy(value).to_string());
            }
            ATTR_NONCE => {
                resp.nonce = Some(String::from_utf8_lossy(value).to_string());
            }
            ATTR_LIFETIME => {
                if value.len() >= 4 {
                    resp.lifetime =
                        Some(u32::from_be_bytes([value[0], value[1], value[2], value[3]]));
                }
            }
            ATTR_DATA => {
                resp.data = Some(value.to_vec());
            }
            ATTR_XOR_PEER_ADDRESS => {
                resp.xor_peer_addr = xor_decode_addr(value, &txn_id).ok();
            }
            _ => {
                // Skip unknown attributes.
            }
        }

        // Advance past value + padding.
        let padded_len = (attr_len + 3) & !3;
        offset = value_start + padded_len;
    }

    Ok(resp)
}

fn parse_mapped_addr(value: &[u8]) -> Result<SocketAddr> {
    if value.len() < 8 {
        bail!("MAPPED-ADDRESS too short");
    }
    let family = value[1];
    let port = u16::from_be_bytes([value[2], value[3]]);
    match family {
        FAMILY_IPV4 => {
            let ip = Ipv4Addr::new(value[4], value[5], value[6], value[7]);
            Ok(SocketAddr::new(IpAddr::V4(ip), port))
        }
        FAMILY_IPV6 if value.len() >= 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&value[4..20]);
            let ip = Ipv6Addr::from(octets);
            Ok(SocketAddr::new(IpAddr::V6(ip), port))
        }
        _ => bail!("Unknown/short address family: {}", family),
    }
}

// ─── STUN binding convenience ───────────────────────────────────────────────

/// Send a STUN Binding Request to `stun_server` via `socket` and return the
/// server-reflexive address. Retries up to 3 times with exponential backoff.
pub async fn gather_srflx(
    socket: &tokio::net::UdpSocket,
    stun_server: SocketAddr,
) -> Result<SocketAddr> {
    let txn_id = new_txn_id();
    let msg = StunMessage::new(BINDING_REQUEST, txn_id);
    let packet = msg.build();

    let mut buf = vec![0u8; 600];
    let mut delay = std::time::Duration::from_millis(100);

    for attempt in 0..3 {
        socket
            .send_to(&packet, stun_server)
            .await
            .context("STUN send failed")?;

        match tokio::time::timeout(delay, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, _src))) => {
                let resp = parse_message(&buf[..n]).context("Failed to parse STUN response")?;

                // Verify transaction ID.
                if resp.txn_id != txn_id {
                    tracing::debug!("STUN txn ID mismatch, retrying");
                    continue;
                }

                if let Some(addr) = resp.xor_mapped_addr.or(resp.mapped_addr) {
                    return Ok(addr);
                }
                bail!("STUN response has no mapped address");
            }
            Ok(Err(e)) => {
                tracing::debug!(attempt, %e, "STUN recv error");
            }
            Err(_) => {
                tracing::debug!(attempt, "STUN timeout");
            }
        }

        delay *= 2;
    }

    bail!("STUN binding request failed after 3 attempts")
}

// ─── TURN credential helper ─────────────────────────────────────────────────

/// Compute the TURN long-term credential key: MD5(username:realm:password).
pub fn turn_credential_key(username: &str, realm: &str, password: &str) -> Vec<u8> {
    use md5::{Digest, Md5};
    let input = format!("{}:{}:{}", username, realm, password);
    let result = Md5::digest(input.as_bytes());
    result.to_vec()
}

/// Generate time-limited TURN credentials from a shared secret.
///
/// Returns `(username, password)` where:
/// - username = `"{expiry_timestamp}:{name}"`
/// - password = `base64(HMAC-SHA1(secret, username))`
///
/// Compatible with coturn's `--use-auth-secret` mode.
pub fn generate_turn_credentials(
    shared_secret: &str,
    name: &str,
    lifetime_secs: u64,
) -> (String, String) {
    use base64::Engine;
    use hmac::{Hmac, Mac};
    use sha1::Sha1;

    let expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + lifetime_secs;

    let username = format!("{}:{}", expiry, name);

    let mut mac = Hmac::<Sha1>::new_from_slice(shared_secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(username.as_bytes());
    let result = mac.finalize().into_bytes();

    let password = base64::engine::general_purpose::STANDARD.encode(result);

    (username, password)
}

// ─── ChannelData helpers ────────────────────────────────────────────────────

/// Encode a ChannelData message (4-byte header + payload).
///
/// Channel numbers are in the range 0x4000–0x7FFF.
pub fn encode_channel_data(channel: u16, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&channel.to_be_bytes());
    buf.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    buf.extend_from_slice(payload);
    // Pad to 4-byte boundary for TURN framing.
    let pad = (4 - (payload.len() % 4)) % 4;
    buf.resize(buf.len() + pad, 0);
    buf
}

/// Decode a ChannelData message. Returns `(channel, payload)`.
pub fn decode_channel_data(data: &[u8]) -> Option<(u16, &[u8])> {
    if data.len() < 4 {
        return None;
    }
    let channel = u16::from_be_bytes([data[0], data[1]]);
    if !(0x4000..=0x7FFF).contains(&channel) {
        return None; // Not a ChannelData message
    }
    let length = u16::from_be_bytes([data[2], data[3]]) as usize;
    if data.len() < 4 + length {
        return None;
    }
    Some((channel, &data[4..4 + length]))
}

/// Check if a datagram looks like a ChannelData message (first two bits = 01).
pub fn is_channel_data(data: &[u8]) -> bool {
    if data.len() < 4 {
        return false;
    }
    // ChannelData: first byte's top 2 bits = 01 (channel range 0x4000-0x7FFF)
    (data[0] & 0xC0) == 0x40
}

/// Check if a datagram looks like a STUN message (first two bits = 00, magic cookie present).
pub fn is_stun_message(data: &[u8]) -> bool {
    if data.len() < HEADER_SIZE {
        return false;
    }
    // First two bits must be 00
    if (data[0] & 0xC0) != 0x00 {
        return false;
    }
    let cookie = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    cookie == MAGIC_COOKIE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_request_roundtrip() {
        let txn_id = [1u8; 12];
        let msg = StunMessage::new(BINDING_REQUEST, txn_id);
        let packet = msg.build();

        assert_eq!(packet.len(), HEADER_SIZE);
        assert_eq!(packet[0..2], BINDING_REQUEST.to_be_bytes());
        assert_eq!(packet[2..4], 0u16.to_be_bytes()); // no attributes
        assert_eq!(
            u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]),
            MAGIC_COOKIE
        );
        assert_eq!(&packet[8..20], &txn_id);
    }

    #[test]
    fn xor_address_roundtrip_v4() {
        let txn_id = [0xABu8; 12];
        let addr: SocketAddr = "93.184.216.34:12345".parse().unwrap();
        let encoded = xor_encode_addr(addr, &txn_id);
        let decoded = xor_decode_addr(&encoded, &txn_id).unwrap();
        assert_eq!(decoded, addr);
    }

    #[test]
    fn xor_address_roundtrip_v6() {
        let txn_id = [0x42u8; 12];
        let addr: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let encoded = xor_encode_addr(addr, &txn_id);
        let decoded = xor_decode_addr(&encoded, &txn_id).unwrap();
        assert_eq!(decoded, addr);
    }

    #[test]
    fn channel_data_roundtrip() {
        let channel = 0x4001u16;
        let payload = b"hello world";
        let encoded = encode_channel_data(channel, payload);
        let (ch, data) = decode_channel_data(&encoded).unwrap();
        assert_eq!(ch, channel);
        assert_eq!(data, payload);
    }

    #[test]
    fn is_channel_data_check() {
        let data = encode_channel_data(0x4001, b"test");
        assert!(is_channel_data(&data));
        assert!(!is_stun_message(&data));
    }

    #[test]
    fn is_stun_message_check() {
        let msg = StunMessage::new(BINDING_REQUEST, [0u8; 12]);
        let data = msg.build();
        assert!(is_stun_message(&data));
        assert!(!is_channel_data(&data));
    }

    #[test]
    fn turn_credentials_generated() {
        let (username, password) = generate_turn_credentials("my_secret", "alice", 3600);
        assert!(username.contains(':'));
        assert!(!password.is_empty());
    }
}
