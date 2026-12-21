//! Reference ring buffer for passing playback audio to AEC from the playback thread.

use crate::codec::FRAME_SIZE;

/// A simple ring buffer for passing playback audio to the AEC as reference.
pub struct ReferenceRingBuffer {
    data: Vec<f32>,
    write_pos: usize,
    read_pos: usize,
    len: usize,
}

pub const REF_BUF_CAPACITY: usize = FRAME_SIZE * 20;

impl ReferenceRingBuffer {
    pub fn new() -> Self {
        Self {
            data: vec![0.0; REF_BUF_CAPACITY],
            write_pos: 0,
            read_pos: 0,
            len: 0,
        }
    }

    /// Write playback samples into the buffer (called from playback thread).
    pub fn write(&mut self, samples: &[f32]) {
        for &s in samples {
            if self.len == REF_BUF_CAPACITY {
                self.read_pos = (self.read_pos + 1) % REF_BUF_CAPACITY;
            } else {
                self.len += 1;
            }
            self.data[self.write_pos] = s;
            self.write_pos = (self.write_pos + 1) % REF_BUF_CAPACITY;
        }
    }

    /// Read up to `count` samples from the buffer (called from capture/DSP thread).
    pub fn read(&mut self, out: &mut [f32]) -> usize {
        let mut read = 0;
        while read < out.len() && self.len > 0 {
            out[read] = self.data[self.read_pos];
            self.read_pos = (self.read_pos + 1) % REF_BUF_CAPACITY;
            self.len -= 1;
            read += 1;
        }
        for s in &mut out[read..] {
            *s = 0.0;
        }
        read
    }

    pub fn available(&self) -> usize {
        self.len
    }
}

impl Default for ReferenceRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}
