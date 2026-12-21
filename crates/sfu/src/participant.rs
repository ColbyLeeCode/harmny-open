//! Per-participant state within the SFU.

use std::collections::HashMap;
use std::time::Instant;

use str0m::media::Mid;
use str0m::Rtc;

/// Maximum number of other participants whose audio can be forwarded.
pub const MAX_SEND_SLOTS: usize = 9;

/// Maximum number of active speakers forwarded to each listener.
pub const TOP_K_SPEAKERS: usize = 3;

/// Tracks the WebRTC session and routing state for a single participant.
pub struct Participant {
    /// Unique participant ID assigned by the SFU.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// The str0m WebRTC session for this participant.
    pub rtc: Rtc,
    /// Whether ICE is connected.
    pub connected: bool,
    /// Mid for receiving this participant's audio (RecvOnly at SFU).
    pub recv_mid: Option<Mid>,
    /// Pre-allocated Mids for sending audio from other participants (SendOnly at SFU).
    /// Index = slot number.
    pub send_mids: Vec<Mid>,
    /// Maps source participant ID → send slot index.
    pub slot_map: HashMap<u32, usize>,
    /// Next available send slot.
    pub next_slot: usize,
    /// Whether SDP answer has been accepted (DTLS initialized).
    pub sdp_complete: bool,
    /// Next timeout from last Rtc poll.
    pub next_timeout: Instant,
    /// Outbound media timestamp counter (per slot).
    pub media_counters: Vec<u64>,

    // ── Speaking state (Phase 10) ─────────────────────────────────
    /// Current speaking level reported by the client (0.0 = silence).
    pub speaking_level: f32,
    /// Instant of last non-zero speaking level report.
    pub last_speaking: Instant,
    /// Whether the participant is considered an active speaker right now.
    pub is_active_speaker: bool,
}

impl Participant {
    /// Create a new participant with a fresh Rtc instance and pre-allocated send slots.
    pub fn new(id: u32, name: String) -> Self {
        let now = Instant::now();
        Self {
            id,
            name,
            rtc: Rtc::new(now),
            connected: false,
            sdp_complete: false,
            recv_mid: None,
            send_mids: Vec::with_capacity(MAX_SEND_SLOTS),
            slot_map: HashMap::new(),
            next_slot: 0,
            next_timeout: now,
            media_counters: vec![0u64; MAX_SEND_SLOTS],
            speaking_level: 0.0,
            last_speaking: now,
            is_active_speaker: false,
        }
    }

    /// Assign a send slot for forwarding audio from `source_id`.
    /// Returns the slot index, or None if all slots are full.
    pub fn assign_slot(&mut self, source_id: u32) -> Option<usize> {
        if self.next_slot >= self.send_mids.len() {
            return None;
        }
        let slot = self.next_slot;
        self.slot_map.insert(source_id, slot);
        self.next_slot += 1;
        Some(slot)
    }

    /// Get the send Mid for a given source participant.
    pub fn send_mid_for(&self, source_id: u32) -> Option<Mid> {
        self.slot_map
            .get(&source_id)
            .and_then(|&slot| self.send_mids.get(slot).copied())
    }

    /// Update speaking level from a client's Speaking message.
    pub fn update_speaking(&mut self, level: f32) {
        self.speaking_level = level;
        if level > 0.01 {
            self.last_speaking = Instant::now();
            self.is_active_speaker = true;
        }
    }

    /// Decay speaking state: if the participant hasn't reported speaking in
    /// `hold_duration`, mark them as inactive.
    pub fn decay_speaking(&mut self, hold_duration: std::time::Duration) {
        if self.is_active_speaker && self.last_speaking.elapsed() > hold_duration {
            self.is_active_speaker = false;
            self.speaking_level = 0.0;
        }
    }
}

/// Compute the top-K active speaker IDs from a set of participants,
/// excluding a given listener. Returns IDs ordered by level (highest first).
pub fn top_k_speakers(
    participants: &HashMap<u32, Participant>,
    exclude_id: u32,
    k: usize,
) -> Vec<u32> {
    let mut speakers: Vec<(u32, f32)> = participants
        .values()
        .filter(|p| p.id != exclude_id && p.connected && p.is_active_speaker)
        .map(|p| (p.id, p.speaking_level))
        .collect();

    // Sort by level descending.
    speakers.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    speakers.truncate(k);
    speakers.into_iter().map(|(id, _)| id).collect()
}
