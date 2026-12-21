//! RTP packet framing.
//!
//! Implements a minimal RTP header (RFC 3550) for audio transport:
//!
//! ```text
//!  0                   1                   2                   3
//!  0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! |V=2|P|X|  CC   |M|     PT      |       sequence number         |
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! |                           timestamp                           |
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! |                synchronization source (SSRC)                  |
//! +-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
//! ```
//!
//! Fixed 12-byte header followed by the Opus payload.

/// RTP header size in bytes.
pub const RTP_HEADER_SIZE: usize = 12;

/// Opus dynamic payload type (conventional).
pub const PT_OPUS: u8 = 111;

/// Maximum safe UDP payload size (well under typical MTU).
pub const MAX_UDP_PAYLOAD: usize = 1400;

/// Parsed RTP header fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeader {
    /// Packet sequence number (wraps at 65535).
    pub sequence: u16,
    /// Timestamp in sample units (increments by frame size per packet).
    pub timestamp: u32,
    /// Synchronization source identifier — unique per sender.
    pub ssrc: u32,
    /// RTP payload type.
    pub payload_type: u8,
    /// Marker bit (e.g. first packet after silence).
    pub marker: bool,
}

/// An RTP packet: header + payload bytes.
#[derive(Debug, Clone)]
pub struct RtpPacket {
    pub header: RtpHeader,
    /// Opus-encoded audio payload.
    pub payload: Vec<u8>,
}

impl RtpPacket {
    /// Create a new RTP packet for an Opus audio frame.
    pub fn new_opus(sequence: u16, timestamp: u32, ssrc: u32, payload: Vec<u8>) -> Self {
        Self {
            header: RtpHeader {
                sequence,
                timestamp,
                ssrc,
                payload_type: PT_OPUS,
                marker: false,
            },
            payload,
        }
    }

    /// Serialize the packet to bytes for sending over UDP.
    pub fn serialize(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(RTP_HEADER_SIZE + self.payload.len());

        // Byte 0: V=2 (bits 6-7), P=0, X=0, CC=0 → 0x80
        buf.push(0x80);

        // Byte 1: M (bit 7) + PT (bits 0-6)
        let byte1 =
            if self.header.marker { 0x80 } else { 0x00 } | (self.header.payload_type & 0x7F);
        buf.push(byte1);

        // Bytes 2-3: sequence number (network byte order)
        buf.extend_from_slice(&self.header.sequence.to_be_bytes());

        // Bytes 4-7: timestamp
        buf.extend_from_slice(&self.header.timestamp.to_be_bytes());

        // Bytes 8-11: SSRC
        buf.extend_from_slice(&self.header.ssrc.to_be_bytes());

        // Payload
        buf.extend_from_slice(&self.payload);

        buf
    }

    /// Deserialize an RTP packet from raw bytes.
    ///
    /// Returns `None` if the data is too short or has wrong version.
    pub fn deserialize(data: &[u8]) -> Option<Self> {
        if data.len() < RTP_HEADER_SIZE {
            return None;
        }

        // Check version = 2
        let version = data[0] >> 6;
        if version != 2 {
            return None;
        }

        let marker = (data[1] & 0x80) != 0;
        let payload_type = data[1] & 0x7F;
        let sequence = u16::from_be_bytes([data[2], data[3]]);
        let timestamp = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let ssrc = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
        let payload = data[RTP_HEADER_SIZE..].to_vec();

        Some(Self {
            header: RtpHeader {
                sequence,
                timestamp,
                ssrc,
                payload_type,
                marker,
            },
            payload,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let pkt = RtpPacket::new_opus(42, 960, 0xDEADBEEF, vec![1, 2, 3, 4]);
        let bytes = pkt.serialize();
        let decoded = RtpPacket::deserialize(&bytes).unwrap();

        assert_eq!(decoded.header.sequence, 42);
        assert_eq!(decoded.header.timestamp, 960);
        assert_eq!(decoded.header.ssrc, 0xDEADBEEF);
        assert_eq!(decoded.header.payload_type, PT_OPUS);
        assert!(!decoded.header.marker);
        assert_eq!(decoded.payload, vec![1, 2, 3, 4]);
    }

    #[test]
    fn marker_bit() {
        let mut pkt = RtpPacket::new_opus(0, 0, 1, vec![0xFF]);
        pkt.header.marker = true;
        let bytes = pkt.serialize();
        let decoded = RtpPacket::deserialize(&bytes).unwrap();
        assert!(decoded.header.marker);
    }

    #[test]
    fn too_short() {
        assert!(RtpPacket::deserialize(&[0; 11]).is_none());
    }

    #[test]
    fn wrong_version() {
        let mut bytes = RtpPacket::new_opus(0, 0, 0, vec![]).serialize();
        bytes[0] = 0x00; // version 0
        assert!(RtpPacket::deserialize(&bytes).is_none());
    }

    #[test]
    fn sequence_wrap() {
        let pkt = RtpPacket::new_opus(u16::MAX, 0, 0, vec![]);
        let bytes = pkt.serialize();
        let decoded = RtpPacket::deserialize(&bytes).unwrap();
        assert_eq!(decoded.header.sequence, u16::MAX);
    }
}
