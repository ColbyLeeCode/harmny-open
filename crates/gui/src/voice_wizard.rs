//! Voice wizard: local loopback for voice quality testing.
//!
//! Runs capture → encode → E2EE → delay → decrypt → decode → playback
//! without touching the network. Uses the same pipeline as in-call.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Debug log state for the voice wizard, updated by the loopback thread.
#[derive(Clone)]
pub struct WizardLogState {
    session_start: Instant,
    frames_captured: u64,
    frames_encoded: u64,
    frames_decoded: u64,
    frames_played: u64,
    capture_buffer_avg: f32,
    capture_buffer_max: usize,
    events: VecDeque<String>,
    /// Time-series of unit metrics (timestamp, capture activity, snapshot).
    unit_metrics_history: VecDeque<UnitMetricsEntry>,
}

#[allow(dead_code)]
const MAX_EVENTS: usize = 50;

/// Max unit-metrics history entries (~30s at 100ms sampling).
const MAX_UNIT_METRICS_HISTORY: usize = 300;

impl WizardLogState {
    pub fn new() -> Self {
        Self {
            session_start: Instant::now(),
            frames_captured: 0,
            frames_encoded: 0,
            frames_decoded: 0,
            frames_played: 0,
            capture_buffer_avg: 0.0,
            capture_buffer_max: 0,
            events: VecDeque::new(),
            unit_metrics_history: VecDeque::new(),
        }
    }

    pub fn format_report(&self, config: &LoopbackConfig) -> String {
        let elapsed = self.session_start.elapsed().as_secs_f64();
        let cap_fps = if elapsed > 0.0 {
            self.frames_captured as f64 / elapsed
        } else {
            0.0
        };

        let mut out = String::new();
        out.push_str("=== Voice Wizard Debug Log ===\n");
        out.push_str(&format!("Session: {:.1}s\n", elapsed));
        out.push_str(&format!(
            "Config: delay={}ms vad={}% noise={}% echo={} speaker={}\n",
            config.delay_ms,
            (config.vad_sensitivity * 100.0).round() as u32,
            (config.noise_suppression_amount * 100.0).round() as u32,
            if config.echo_cancellation {
                "on"
            } else {
                "off"
            },
            if config.speaker_safe_mode {
                "on"
            } else {
                "off"
            }
        ));
        out.push_str(&format!(
            "Devices: input={} output={}\n\n",
            config.input_device.as_deref().unwrap_or("default"),
            config.output_device.as_deref().unwrap_or("default")
        ));

        out.push_str("--- Capture ---\n");
        out.push_str(&format!(
            "Frames: {} ({:.1}s) | ~{:.0} fps\n",
            self.frames_captured, elapsed, cap_fps
        ));
        out.push_str(&format!(
            "Buffer avg: {:.1} frames | max: {}\n\n",
            self.capture_buffer_avg, self.capture_buffer_max
        ));

        out.push_str("--- Pipeline ---\n");
        out.push_str(&format!(
            "Encoded: {} | Decoded: {} | Played: {}\n",
            self.frames_encoded, self.frames_decoded, self.frames_played
        ));
        let drift = self.frames_captured.saturating_sub(self.frames_played) as i64;
        out.push_str(&format!("Drift: capture {} frames ahead\n\n", drift));

        if !self.events.is_empty() {
            out.push_str("--- Events ---\n");
            for ev in &self.events {
                out.push_str(ev);
                out.push('\n');
            }
        }

        if !self.unit_metrics_history.is_empty() {
            out.push_str("\n--- Units (every 100ms, last ~30s) ---\n");
            for entry in &self.unit_metrics_history {
                out.push_str(&entry.format_entry());
            }
        }

        out
    }
}

use anyhow::Result;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;

use rip_audio::capture::AudioCapture;
use rip_audio::codec::{OpusDecoder, OpusEncoder, FRAME_SIZE, MAX_PACKET_SIZE};
use rip_audio::dsp;
use rip_audio::metrics::{UnitMetricsEntry, UnitMetricsSnapshot};
use rip_audio::playback::AudioPlayback;
use rip_audio::voice_pipeline::{VoicePipeline, VoicePipelineConfig};

use rip_e2ee::KeyStore;

use crate::voice_engine::AudioConfig;

fn push_playback_frame(prod: &mut impl Producer<Item = f32>, samples: &[f32]) -> bool {
    prod.push_slice(samples) == samples.len()
}

/// Live-updatable params for the voice wizard loopback.
#[derive(Clone)]
pub struct LoopbackLiveParams {
    pub vad_sensitivity: Arc<AtomicU32>,
    pub echo_cancellation: Arc<AtomicBool>,
    pub speaker_safe_mode: Arc<AtomicBool>,
    pub noise_suppression_amount: Arc<AtomicU32>,
}

/// Run the voice wizard loopback until `stop` is set.
/// When `log` is `Some`, updates it periodically with capture/pipeline stats.
pub fn run_loopback(
    config: LoopbackConfig,
    live: LoopbackLiveParams,
    stop: Arc<AtomicBool>,
    log: Option<Arc<Mutex<WizardLogState>>>,
) -> Result<()> {
    let delay = Duration::from_millis(config.delay_ms as u64);

    let mut key_store = KeyStore::new(1);
    key_store.add_peer_key(1, key_store.my_epoch(), *key_store.my_sender_key());

    let capture_rb = HeapRb::<f32>::new(FRAME_SIZE * 20);
    let (capture_prod, mut capture_cons) = capture_rb.split();
    let capture_prod = Arc::new(Mutex::new(capture_prod));

    let playback_rb = HeapRb::<f32>::new(FRAME_SIZE * 40);
    let (mut playback_prod, playback_cons) = playback_rb.split();
    let playback_cons = Arc::new(Mutex::new(playback_cons));

    let input_vol = config.input_volume;
    let capture_prod_cb = capture_prod.clone();
    let mut _capture = AudioCapture::start(config.input_device.as_deref(), move |samples| {
        if let Ok(mut prod) = capture_prod_cb.try_lock() {
            if input_vol >= 0.999 {
                prod.push_slice(samples);
            } else {
                let scaled: Vec<f32> = samples.iter().map(|&s| s * input_vol).collect();
                prod.push_slice(&scaled);
            }
        }
    })?;

    let output_vol = config.output_volume;
    let playback_cons_cb = playback_cons.clone();
    let aec_ref_buf = dsp::new_shared_ref_buffer();
    let aec_ref_playback = aec_ref_buf.clone();
    let mut _playback = AudioPlayback::start(config.output_device.as_deref(), move |buf| {
        if let Ok(mut cons) = playback_cons_cb.try_lock() {
            let read = cons.pop_slice(buf);
            if read < buf.len() {
                buf[read..].fill(0.0);
            }
            for s in buf.iter_mut() {
                *s *= output_vol;
            }
        } else {
            buf.fill(0.0);
        }
        if let Ok(mut rb) = aec_ref_playback.try_lock() {
            rb.write(buf);
        }
    })?;

    let mut pipeline = VoicePipeline::new(VoicePipelineConfig {
        vad_sensitivity: f32::from_bits(live.vad_sensitivity.load(Ordering::Relaxed)),
        echo_cancellation: live.echo_cancellation.load(Ordering::Relaxed),
        speaker_safe_mode: live.speaker_safe_mode.load(Ordering::Relaxed),
        noise_suppression_amount: f32::from_bits(
            live.noise_suppression_amount.load(Ordering::Relaxed),
        ),
        ..VoicePipelineConfig::default()
    });

    let mut encoder = OpusEncoder::new()?;
    let mut decoder = OpusDecoder::new()?;
    let mut pcm_in = vec![0.0f32; FRAME_SIZE];
    let mut pcm_out = vec![0.0f32; FRAME_SIZE];
    let mut opus_buf = vec![0u8; MAX_PACKET_SIZE];

    let mut playback_dsp = dsp::PlaybackProcessor::new();
    let mut delay_queue: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
    let mut dsp_ref_frame = vec![0.0f32; FRAME_SIZE];
    let silence = [0.0f32; FRAME_SIZE];
    for _ in 0..4 {
        let _ = push_playback_frame(&mut playback_prod, &silence);
    }

    const LOOP_SLEEP: Duration = Duration::from_millis(5);
    const UPDATE_LOG_EVERY: u32 = 20; // ~100ms at 5ms/iter

    let mut iter = 0u32;
    let mut frames_captured: u64 = 0;
    let mut frames_captured_prev: u64 = 0;
    let mut frames_encoded: u64 = 0;
    let mut frames_decoded: u64 = 0;
    let mut frames_played: u64 = 0;
    let mut capture_occ_sum: usize = 0;
    let mut capture_occ_count: u32 = 0;
    let mut capture_occ_max: usize = 0;

    while !stop.load(Ordering::Relaxed) {
        while capture_cons.occupied_len() >= FRAME_SIZE {
            let occ = capture_cons.occupied_len() / FRAME_SIZE;
            capture_occ_sum += occ;
            capture_occ_count += 1;
            capture_occ_max = capture_occ_max.max(occ);

            let read = capture_cons.pop_slice(&mut pcm_in);
            debug_assert_eq!(read, FRAME_SIZE);
            frames_captured += 1;

            if let Ok(mut rb) = aec_ref_buf.try_lock() {
                let n = rb.read(&mut dsp_ref_frame);
                if n < FRAME_SIZE {
                    dsp_ref_frame[n..].fill(0.0);
                }
            } else {
                dsp_ref_frame.fill(0.0);
            }
            pipeline.feed_playback_reference(&dsp_ref_frame);

            pipeline.update_vad_sensitivity(f32::from_bits(
                live.vad_sensitivity.load(Ordering::Relaxed),
            ));
            pipeline.update_echo_cancellation(live.echo_cancellation.load(Ordering::Relaxed));
            pipeline.update_speaker_safe_mode(live.speaker_safe_mode.load(Ordering::Relaxed));
            pipeline.update_noise_suppression_amount(f32::from_bits(
                live.noise_suppression_amount.load(Ordering::Relaxed),
            ));

            let _speech_state = pipeline.process_capture_frame(&pcm_in, config.vad_gate_enabled);

            while pipeline.pop_transmit_frame(&mut pcm_in) {
                if !pcm_in.iter().all(|s| s.is_finite()) {
                    pipeline.clear_pending_audio();
                    pipeline.reset_aec();
                    continue;
                }
                let encoded_len = encoder.encode(&pcm_in, &mut opus_buf)?;
                let payload = key_store.encrypt(&opus_buf[..encoded_len]);
                delay_queue.push_back((Instant::now(), payload));
                frames_encoded += 1;
            }
        }

        let now = Instant::now();
        while let Some(&(push_time, _)) = delay_queue.front() {
            if now >= push_time + delay {
                let (_, payload) = delay_queue.pop_front().unwrap();
                if let Ok(pt) = key_store.decrypt(&payload) {
                    if let Ok(samples) = decoder.decode(&pt, &mut pcm_out) {
                        if samples == FRAME_SIZE {
                            frames_decoded += 1;
                            playback_dsp.process(&mut pcm_out);
                            if push_playback_frame(&mut playback_prod, &pcm_out) {
                                frames_played += 1;
                            }
                        }
                    }
                }
            } else {
                break;
            }
        }

        iter += 1;
        if iter % UPDATE_LOG_EVERY == 0 {
            if let Some(ref log) = log {
                if let Ok(mut state) = log.try_lock() {
                    state.frames_captured = frames_captured;
                    state.frames_encoded = frames_encoded;
                    state.frames_decoded = frames_decoded;
                    state.frames_played = frames_played;
                    state.capture_buffer_avg = if capture_occ_count > 0 {
                        capture_occ_sum as f32 / capture_occ_count as f32
                    } else {
                        0.0
                    };
                    state.capture_buffer_max = capture_occ_max;
                    let elapsed_secs = state.session_start.elapsed().as_secs_f64();
                    let frames_in_window =
                        (frames_captured - frames_captured_prev).min(u64::from(u32::MAX)) as u32;
                    frames_captured_prev = frames_captured;
                    let playback_occ = playback_prod.occupied_len() / FRAME_SIZE;
                    let mut snapshot = UnitMetricsSnapshot::default();
                    pipeline.fill_metrics(&mut snapshot, playback_occ);
                    let entry = UnitMetricsEntry {
                        elapsed_secs,
                        frames_in_window,
                        snapshot,
                    };
                    state.unit_metrics_history.push_back(entry);
                    while state.unit_metrics_history.len() > MAX_UNIT_METRICS_HISTORY {
                        state.unit_metrics_history.pop_front();
                    }
                }
            }
        }

        std::thread::sleep(LOOP_SLEEP);
    }

    Ok(())
}

/// Configuration for the voice wizard loopback.
#[derive(Debug, Clone)]
#[allow(dead_code)] // pipeline params come from LoopbackLiveParams
pub struct LoopbackConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub input_volume: f32,
    pub output_volume: f32,
    pub vad_gate_enabled: bool,
    pub vad_sensitivity: f32,
    pub echo_cancellation: bool,
    pub speaker_safe_mode: bool,
    pub noise_suppression_amount: f32,
    pub delay_ms: u32,
}

impl LoopbackConfig {
    pub fn from_audio_config(config: &AudioConfig, delay_ms: u32) -> Self {
        Self {
            input_device: config.input_device.clone(),
            output_device: config.output_device.clone(),
            input_volume: config.input_volume,
            output_volume: config.output_volume,
            vad_gate_enabled: config.vad_gate_enabled,
            vad_sensitivity: config.vad_sensitivity,
            echo_cancellation: config.echo_cancellation,
            speaker_safe_mode: config.speaker_safe_mode,
            noise_suppression_amount: config.noise_suppression_amount,
            delay_ms,
        }
    }
}
