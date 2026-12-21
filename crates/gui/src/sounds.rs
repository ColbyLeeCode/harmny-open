//! Notification tones for voice-chat events.
//!
//! Each function spawns a short-lived thread that opens an audio output,
//! plays one or two sine-wave tones, and exits.  This is fine for
//! infrequent UI notifications — no persistent audio stream needed.
//!
//! The `volume` parameter (0.0–1.0) scales the per-tone amplitude so the
//! user can control notification loudness from the settings screen.

use rodio::source::{SineWave, Source};
use rodio::{OutputStreamBuilder, Sink};
use std::time::Duration;

/// Rising two-tone chime — a participant joined the channel.
pub fn join(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 523.25,
                dur_ms: 80,
                amp: 0.20,
            }, // C5
            Tone {
                freq: 659.25,
                dur_ms: 100,
                amp: 0.20,
            }, // E5
        ],
    );
}

/// Falling two-tone — a participant left the channel.
pub fn leave(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 659.25,
                dur_ms: 80,
                amp: 0.18,
            }, // E5
            Tone {
                freq: 392.00,
                dur_ms: 120,
                amp: 0.18,
            }, // G4
        ],
    );
}

/// Short low blip — microphone muted.
pub fn mute(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 349.23,
                dur_ms: 70,
                amp: 0.15,
            }, // F4
        ],
    );
}

/// Short higher blip — microphone unmuted.
pub fn unmute(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 587.33,
                dur_ms: 70,
                amp: 0.15,
            }, // D5
        ],
    );
}

/// Two quick low blips — audio deafened.
pub fn deafen(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 349.23,
                dur_ms: 55,
                amp: 0.15,
            },
            Tone {
                freq: 293.66,
                dur_ms: 75,
                amp: 0.15,
            },
        ],
    );
}

/// Two quick higher blips — audio undeafened.
pub fn undeafen(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 493.88,
                dur_ms: 55,
                amp: 0.15,
            },
            Tone {
                freq: 587.33,
                dur_ms: 75,
                amp: 0.15,
            },
        ],
    );
}

/// Descending two-tone — host migration has started (reconnecting).
pub fn migration_start(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 523.25,
                dur_ms: 80,
                amp: 0.18,
            }, // C5
            Tone {
                freq: 392.00,
                dur_ms: 100,
                amp: 0.18,
            }, // G4
        ],
    );
}

/// Ascending two-tone — host migration completed successfully.
pub fn migration_success(volume: f32) {
    spawn_tones(
        volume,
        &[
            Tone {
                freq: 392.00,
                dur_ms: 80,
                amp: 0.18,
            }, // G4
            Tone {
                freq: 523.25,
                dur_ms: 100,
                amp: 0.18,
            }, // C5
        ],
    );
}

// ─── internals ───────────────────────────────────────────────────────────────

struct Tone {
    freq: f32,
    dur_ms: u64,
    amp: f32,
}

fn spawn_tones(volume: f32, tones: &[Tone]) {
    if volume <= 0.0 {
        return;
    }
    let vol = volume.clamp(0.0, 1.0);
    let params: Vec<(f32, u64, f32)> = tones
        .iter()
        .map(|t| (t.freq, t.dur_ms, t.amp * vol))
        .collect();

    std::thread::spawn(move || {
        let Ok(stream) = OutputStreamBuilder::open_default_stream() else {
            return;
        };
        let sink = Sink::connect_new(stream.mixer());

        for (freq, dur_ms, amp) in params {
            let tone = SineWave::new(freq)
                .take_duration(Duration::from_millis(dur_ms))
                .amplify(amp);
            sink.append(tone);
        }

        sink.sleep_until_end();
    });
}
