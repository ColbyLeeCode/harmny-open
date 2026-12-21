//! Jitter buffer for RTP packet reordering and playout timing.
//!
//! The buffer stores incoming RTP payloads indexed by sequence number
//! and releases them in order after an initial buffering delay. This
//! smooths out network jitter and recovers from mild packet reordering.
//!
//! Packet Loss Concealment (PLC) is built-in: when a packet is missing,
//! [`JitterBuffer::pop_with_plc`] returns a faded repetition of the last
//! good packet instead of silence, giving the Opus decoder (or any
//! downstream consumer) a better signal to work with.
//!
//! ## Adaptive delay
//!
//! The target playout delay is updated automatically based on inter-arrival
//! jitter measured using an exponential moving average (RFC 3550 §A.8).
//! Every [`ADAPT_INTERVAL`] received frames the buffer recomputes a desired
//! delay of `ceil(jitter_ms / 20) + SAFETY_FRAMES` frames, clamped to
//! `[MIN_DELAY_FRAMES, MAX_DELAY_FRAMES]`.  When the desired delay grows,
//! playout is briefly paused to let the buffer refill; when it shrinks, the
//! lower target takes effect gradually as the buffer naturally drains.
//!
//! # Usage
//!
//! 1. Push arriving packets with [`JitterBuffer::push`].
//! 2. On a regular 20 ms timer, call [`JitterBuffer::pop`] or
//!    [`JitterBuffer::pop_with_plc`] to get the next frame.

use std::collections::HashMap;
use std::time::Instant;
use tracing::{debug, trace};

/// Maximum consecutive concealment frames before we output silence.
const MAX_PLC_REPEATS: u32 = 5;
/// Per-frame fade factor applied to PLC output to avoid artifacts.
const PLC_FADE: f32 = 0.65;

// ─── Adaptive delay constants ─────────────────────────────────────────────────

/// Expected frame duration in milliseconds (20 ms for Opus).
const FRAME_MS: f64 = 20.0;
/// EWMA weight for the jitter estimator (RFC 3550 recommends 1/16).
const JITTER_ALPHA: f64 = 0.125;
/// Extra frames added on top of the jitter estimate as a safety margin.
const SAFETY_FRAMES: usize = 2;
/// Minimum playout delay: never go below 40 ms (2 frames).
const MIN_DELAY_FRAMES: usize = 2;
/// Maximum playout delay: cap at 300 ms (15 frames).
const MAX_DELAY_FRAMES: usize = 15;
/// Adapt every N received frames (~2 s at 50 fps).
const ADAPT_INTERVAL: u64 = 100;
/// Give up waiting for buffer growth after this many blocked pops.
const MAX_GROWTH_WAIT_POPS: u32 = 20;

/// Jitter buffer that reorders RTP packets and provides adaptive-delay playout.
pub struct JitterBuffer {
    /// Packets waiting to be played, keyed by sequence number.
    buffer: HashMap<u16, Vec<u8>>,
    /// Next sequence number we expect to pop.
    next_seq: u16,
    /// Number of frames to accumulate before first playout (adaptive).
    target_delay: usize,
    /// Whether we are still in the initial buffering phase.
    buffering: bool,

    // --- PLC state ---
    /// Last successfully popped payload (for repetition-based PLC).
    last_good_payload: Option<Vec<u8>>,
    /// How many consecutive loss frames we have concealed.
    plc_repeat_count: u32,

    // --- Adaptive delay state ---
    /// Wall-clock time of the previous `push` call (for jitter measurement).
    last_push_instant: Option<Instant>,
    /// EWMA inter-arrival jitter estimate in milliseconds.
    jitter_ms: f64,
    /// Total packets pushed (drives the periodic adaptation check).
    frames_pushed: u64,
    /// True while we are pausing playout to let the buffer grow to a new target.
    waiting_for_growth: bool,
    /// Counts blocked pops during a growth wait (limits maximum stall duration).
    growth_wait_pops: u32,

    // --- Stats ---
    /// Total packets received (including late/dup).
    pub received: u64,
    /// Packets that arrived too late (already played their slot).
    pub late: u64,
    /// Gaps where pop found no packet (loss or still missing).
    pub lost: u64,
    /// Frames concealed by PLC.
    pub concealed: u64,
}

impl JitterBuffer {
    /// Create a new jitter buffer.
    ///
    /// `target_delay_frames` is the number of 20 ms frames to buffer before
    /// starting playout. 3 = 60 ms, 4 = 80 ms. The value adapts automatically
    /// based on observed inter-arrival jitter, bounded by
    /// [`MIN_DELAY_FRAMES`] and [`MAX_DELAY_FRAMES`].
    pub fn new(target_delay_frames: usize) -> Self {
        let clamped = target_delay_frames.clamp(MIN_DELAY_FRAMES, MAX_DELAY_FRAMES);
        debug!(target_delay_frames = clamped, "Jitter buffer created");
        Self {
            buffer: HashMap::with_capacity(clamped * 4),
            next_seq: 0,
            target_delay: clamped,
            buffering: true,
            last_good_payload: None,
            plc_repeat_count: 0,
            last_push_instant: None,
            jitter_ms: 0.0,
            frames_pushed: 0,
            waiting_for_growth: false,
            growth_wait_pops: 0,
            received: 0,
            late: 0,
            lost: 0,
            concealed: 0,
        }
    }

    /// Push an arriving packet into the buffer.
    ///
    /// Duplicate or late packets (sequence already played) are silently dropped.
    /// Updates the inter-arrival jitter estimate and periodically adapts the
    /// target delay.
    pub fn push(&mut self, sequence: u16, payload: Vec<u8>) {
        self.received += 1;
        self.update_jitter();

        if !self.buffering {
            let age = self.next_seq.wrapping_sub(sequence);
            if age > 0 && age < 0x8000 {
                self.late += 1;
                trace!(sequence, next_seq = self.next_seq, "Dropping late packet");
                return;
            }
        }

        self.buffer.insert(sequence, payload);

        if self.buffering && self.buffer.len() >= self.target_delay {
            self.buffering = false;
            self.next_seq = self.find_lowest_seq();
            debug!(
                start_seq = self.next_seq,
                buffered = self.buffer.len(),
                target_delay = self.target_delay,
                "Jitter buffer ready, starting playout"
            );
        }

        self.frames_pushed += 1;
        if self.frames_pushed % ADAPT_INTERVAL == 0 && !self.buffering {
            self.maybe_adapt();
        }
    }

    /// Pop the next frame for playout.
    ///
    /// Returns `Some(payload)` if the next expected packet is available,
    /// or `None` if still buffering, waiting for a delay-growth refill,
    /// or the packet is missing (packet loss).
    ///
    /// Call this on a regular 20 ms interval.
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        if self.buffering {
            return None;
        }
        if self.check_growth_wait() {
            return None;
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);

        match self.buffer.remove(&seq) {
            Some(payload) => {
                trace!(sequence = seq, "Playing packet");
                self.last_good_payload = Some(payload.clone());
                self.plc_repeat_count = 0;
                Some(payload)
            }
            None => {
                self.lost += 1;
                trace!(sequence = seq, "Packet loss (gap)");
                None
            }
        }
    }

    /// Pop the next frame with Packet Loss Concealment.
    ///
    /// On a gap, instead of returning `None`, this returns a faded copy of
    /// the last good payload for up to [`MAX_PLC_REPEATS`] consecutive
    /// frames. After that it returns `None` (silence).
    ///
    /// The `fade_payload` closure receives the raw payload bytes and a fade
    /// factor (0.0–1.0) and should return the concealment output. For Opus,
    /// this typically means decoding the packet and scaling the PCM.
    pub fn pop_with_plc(&mut self) -> PlcResult {
        if self.buffering {
            return PlcResult::Buffering;
        }
        if self.check_growth_wait() {
            return PlcResult::Buffering;
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);

        match self.buffer.remove(&seq) {
            Some(payload) => {
                trace!(sequence = seq, "Playing packet");
                self.last_good_payload = Some(payload.clone());
                self.plc_repeat_count = 0;
                PlcResult::Packet(payload)
            }
            None => {
                self.lost += 1;
                if self.plc_repeat_count < MAX_PLC_REPEATS {
                    if let Some(ref last) = self.last_good_payload {
                        self.plc_repeat_count += 1;
                        self.concealed += 1;
                        let fade = PLC_FADE.powi(self.plc_repeat_count as i32);
                        trace!(
                            sequence = seq,
                            repeat = self.plc_repeat_count,
                            fade,
                            "PLC concealment"
                        );
                        return PlcResult::Concealment {
                            payload: last.clone(),
                            fade,
                        };
                    }
                }
                trace!(sequence = seq, "Packet loss (gap, no PLC available)");
                PlcResult::Missing
            }
        }
    }

    /// Whether the buffer is still in the initial fill phase.
    pub fn is_buffering(&self) -> bool {
        self.buffering
    }

    /// Number of packets currently held in the buffer.
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Returns true if the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// Reset the buffer (e.g. on SSRC change or reconnection).
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.next_seq = 0;
        self.buffering = true;
        self.last_good_payload = None;
        self.plc_repeat_count = 0;
        self.last_push_instant = None;
        self.jitter_ms = 0.0;
        self.frames_pushed = 0;
        self.waiting_for_growth = false;
        self.growth_wait_pops = 0;
        debug!("Jitter buffer reset");
    }

    /// Return `(received, late, lost, concealed)` stats.
    pub fn stats(&self) -> (u64, u64, u64, u64) {
        (self.received, self.late, self.lost, self.concealed)
    }

    /// Current inter-arrival jitter estimate in milliseconds.
    pub fn jitter_ms(&self) -> f64 {
        self.jitter_ms
    }

    /// Current adaptive playout delay in frames.
    pub fn target_delay_frames(&self) -> usize {
        self.target_delay
    }

    // ─── Private helpers ──────────────────────────────────────────────────────

    /// Update the inter-arrival jitter EWMA using the current wall-clock time.
    fn update_jitter(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_push_instant {
            let gap_ms = now.duration_since(prev).as_secs_f64() * 1000.0;
            let deviation = (gap_ms - FRAME_MS).abs();
            self.jitter_ms += (deviation - self.jitter_ms) * JITTER_ALPHA;
        }
        self.last_push_instant = Some(now);
    }

    /// Recompute the desired target delay and apply it if it differs.
    fn maybe_adapt(&mut self) {
        let desired = ((self.jitter_ms / FRAME_MS).ceil() as usize + SAFETY_FRAMES)
            .clamp(MIN_DELAY_FRAMES, MAX_DELAY_FRAMES);

        if desired == self.target_delay {
            return;
        }

        let growing = desired > self.target_delay;
        debug!(
            old = self.target_delay,
            new = desired,
            jitter_ms = self.jitter_ms,
            growing,
            "Jitter buffer adapting target delay"
        );
        self.target_delay = desired;

        if growing {
            // Pause playout briefly so the buffer can refill to the new depth,
            // which prevents an immediate burst of late-drop packet losses.
            self.waiting_for_growth = true;
            self.growth_wait_pops = 0;
        }
        // Shrinking: the lower target takes effect gradually as the buffer
        // drains; no immediate action is needed.
    }

    /// Returns `true` (and advances the growth-wait counter) when playout
    /// should be paused for a delay-growth refill.
    fn check_growth_wait(&mut self) -> bool {
        if !self.waiting_for_growth {
            return false;
        }
        if self.buffer.len() >= self.target_delay {
            self.waiting_for_growth = false;
            self.growth_wait_pops = 0;
            return false;
        }
        self.growth_wait_pops += 1;
        if self.growth_wait_pops >= MAX_GROWTH_WAIT_POPS {
            // Network isn't delivering; give up waiting to avoid indefinite stall.
            self.waiting_for_growth = false;
            self.growth_wait_pops = 0;
            return false;
        }
        true
    }

    /// Find the lowest sequence number in the buffer (wrapping-aware).
    fn find_lowest_seq(&self) -> u16 {
        self.buffer
            .keys()
            .copied()
            .min_by(|&a, &b| {
                let diff = a.wrapping_sub(b) as i16;
                diff.cmp(&0)
            })
            .unwrap_or(0)
    }
}

/// Result from [`JitterBuffer::pop_with_plc`].
#[derive(Debug, Clone)]
pub enum PlcResult {
    /// Normal packet available.
    Packet(Vec<u8>),
    /// Packet was lost but PLC produced a concealment frame.
    /// Downstream should decode the payload and scale PCM by `fade`.
    Concealment { payload: Vec<u8>, fade: f32 },
    /// Packet lost and no concealment available (too many consecutive losses).
    Missing,
    /// Still in initial buffering phase (or paused for delay-growth refill).
    Buffering,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_playout() {
        let mut jb = JitterBuffer::new(3);

        jb.push(0, vec![0]);
        jb.push(1, vec![1]);
        assert!(jb.is_buffering());
        jb.push(2, vec![2]);
        assert!(!jb.is_buffering());

        assert_eq!(jb.pop(), Some(vec![0]));
        assert_eq!(jb.pop(), Some(vec![1]));
        assert_eq!(jb.pop(), Some(vec![2]));
        assert_eq!(jb.pop(), None);
    }

    #[test]
    fn reorder_recovery() {
        let mut jb = JitterBuffer::new(3);

        jb.push(2, vec![2]);
        jb.push(0, vec![0]);
        jb.push(1, vec![1]);

        assert_eq!(jb.pop(), Some(vec![0]));
        assert_eq!(jb.pop(), Some(vec![1]));
        assert_eq!(jb.pop(), Some(vec![2]));
    }

    #[test]
    fn packet_loss_gap() {
        let mut jb = JitterBuffer::new(3);

        jb.push(0, vec![0]);
        jb.push(1, vec![1]);
        jb.push(3, vec![3]);

        assert_eq!(jb.pop(), Some(vec![0]));
        assert_eq!(jb.pop(), Some(vec![1]));
        assert_eq!(jb.pop(), None);
        assert_eq!(jb.pop(), Some(vec![3]));
        assert_eq!(jb.lost, 1);
    }

    #[test]
    fn late_packets_dropped() {
        let mut jb = JitterBuffer::new(2);

        jb.push(0, vec![0]);
        jb.push(1, vec![1]);

        jb.pop();
        jb.pop();

        jb.push(0, vec![0]);
        assert_eq!(jb.late, 1);
    }

    #[test]
    fn wrapping_sequence() {
        let mut jb = JitterBuffer::new(2);

        jb.push(u16::MAX - 1, vec![1]);
        jb.push(u16::MAX, vec![2]);

        assert!(!jb.is_buffering());
        assert_eq!(jb.pop(), Some(vec![1]));
        assert_eq!(jb.pop(), Some(vec![2]));

        jb.push(0, vec![3]);
        assert_eq!(jb.pop(), Some(vec![3]));
    }

    #[test]
    fn reset_clears_state() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![0]);
        jb.push(1, vec![1]);
        assert!(!jb.is_buffering());

        jb.reset();
        assert!(jb.is_buffering());
        assert!(jb.is_empty());
        assert_eq!(jb.jitter_ms(), 0.0);
    }

    #[test]
    fn plc_conceals_single_loss() {
        let mut jb = JitterBuffer::new(3);
        jb.push(0, vec![10]);
        jb.push(1, vec![20]);
        jb.push(2, vec![30]);
        jb.push(4, vec![50]);

        assert!(matches!(jb.pop_with_plc(), PlcResult::Packet(_)));
        assert!(matches!(jb.pop_with_plc(), PlcResult::Packet(_)));
        assert!(matches!(jb.pop_with_plc(), PlcResult::Packet(_)));

        match jb.pop_with_plc() {
            PlcResult::Concealment { payload, fade } => {
                assert_eq!(payload, vec![30]);
                assert!(fade > 0.0 && fade <= 1.0);
            }
            other => panic!("Expected Concealment, got {:?}", other),
        }
        assert_eq!(jb.concealed, 1);

        assert!(matches!(jb.pop_with_plc(), PlcResult::Packet(_)));
    }

    #[test]
    fn plc_stops_after_max_repeats() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![1]);
        jb.push(1, vec![2]);

        jb.pop_with_plc();
        jb.pop_with_plc();

        for _ in 0..MAX_PLC_REPEATS {
            assert!(matches!(jb.pop_with_plc(), PlcResult::Concealment { .. }));
        }
        assert!(matches!(jb.pop_with_plc(), PlcResult::Missing));
    }

    #[test]
    fn delay_clamped_to_bounds() {
        let jb_min = JitterBuffer::new(0);
        assert_eq!(jb_min.target_delay_frames(), MIN_DELAY_FRAMES);

        let jb_max = JitterBuffer::new(100);
        assert_eq!(jb_max.target_delay_frames(), MAX_DELAY_FRAMES);
    }

    #[test]
    fn growth_wait_eventually_gives_up() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![0]);
        jb.push(1, vec![1]);
        assert!(!jb.is_buffering());

        // Force a growth wait manually.
        jb.waiting_for_growth = true;
        jb.target_delay = 20; // impossible to fill naturally

        // Should unblock after MAX_GROWTH_WAIT_POPS attempts.
        for _ in 0..MAX_GROWTH_WAIT_POPS {
            let result = jb.pop();
            // While waiting, we get None.
            assert!(result.is_none() || !jb.waiting_for_growth);
        }
        // After exceeding the limit the flag clears.
        assert!(!jb.waiting_for_growth);
    }
}
