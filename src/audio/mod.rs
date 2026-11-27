pub mod decoder;
pub mod hls;
pub mod output;
pub mod spectrum;
pub mod ts_demux;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use reqwest::Client;
use tokio::sync::mpsc;

use crate::audio::decoder::decode_audio_bytes;
use crate::audio::hls::{HlsError, HlsPlaylistPlan, fetch_hls_plan};
use crate::audio::output::{AudioOutput, PcmConverter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Stopped,
    Buffering,
    Playing,
    Paused,
}

#[derive(Debug)]
pub enum AudioCommand {
    PlayHls {
        track_id: u64,
        manifest_url: String,
        duration_ms: u64,
    },
    PlayProgressive {
        track_id: u64,
        url: String,
        mime_type: String,
        duration_ms: u64,
    },
    Pause,
    Resume,
    Stop,
    SeekMs(u64),
    SetVolume(u8),
}

#[derive(Debug, Clone)]
pub enum AudioEvent {
    Status(PlaybackStatus),
    Progress {
        track_id: u64,
        position_ms: u64,
        duration_ms: u64,
        spectrum: [f32; 24],
    },
    TrackEnded(u64),
    DrmEncountered(String),
    Error(String),
}

/// Handle for driving the pure-Rust HLS + Symphonia + CPAL audio worker.
#[derive(Clone)]
pub struct AudioEngineHandle {
    tx: mpsc::UnboundedSender<AudioCommand>,
}

impl AudioEngineHandle {
    pub fn spawn(http: Client, initial_volume: u8, events: mpsc::UnboundedSender<AudioEvent>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(run_audio_worker(http, initial_volume, rx, events));
        Self { tx }
    }

    pub fn send(&self, cmd: AudioCommand) {
        let _ = self.tx.send(cmd);
    }
}

struct ActiveStreamTask {
    abort: Arc<AtomicBool>,
    handle: tokio::task::JoinHandle<()>,
    track_id: u64,
    duration_ms: u64,
    base_offset_ms: u64,
    source: StreamSource,
    paused: bool,
    ended_sent: bool,
}

#[derive(Clone)]
enum StreamSource {
    Hls {
        plan: HlsPlaylistPlan,
    },
    Progressive {
        url: String,
        ext_hint: Option<String>,
    },
}

async fn run_audio_worker(
    http: Client,
    initial_volume: u8,
    mut rx: mpsc::UnboundedReceiver<AudioCommand>,
    events: mpsc::UnboundedSender<AudioEvent>,
) {
    let output = match AudioOutput::open_default(initial_volume) {
        Ok(o) => Arc::new(o),
        Err(err) => {
            let _ = events.send(AudioEvent::Error(format!(
                "Failed opening audio output device: {err:#}"
            )));
            return;
        }
    };

    let mut active: Option<ActiveStreamTask> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(120));

    loop {
        tokio::select! {
            maybe_cmd = rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    if let Some(a) = active.take() {
                        a.abort.store(true, Ordering::SeqCst);
                        a.handle.abort();
                    }
                    break;
                };

                match cmd {
                    AudioCommand::PlayHls { track_id, manifest_url, duration_ms } => {
                        stop_active(&mut active, &output).await;
                        let _ = events.send(AudioEvent::Status(PlaybackStatus::Buffering));
                        match fetch_hls_plan(&http, &manifest_url).await {
                            Ok(plan) => {
                                let effective_dur = if duration_ms > 0 {
                                    duration_ms
                                } else {
                                    (plan.total_duration_secs * 1000.0) as u64
                                };
                                start_hls_from(
                                    &mut active,
                                    &http,
                                    &output,
                                    &events,
                                    track_id,
                                    plan,
                                    effective_dur,
                                    0,
                                );
                            }
                            Err(err) => {
                                if let Some(HlsError::EncryptedDrm(proto)) = err.downcast_ref::<HlsError>() {
                                    let _ = events.send(AudioEvent::DrmEncountered(proto.clone()));
                                } else {
                                    let _ = events.send(AudioEvent::Error(format!("HLS load error: {err:#}")));
                                }
                                let _ = events.send(AudioEvent::Status(PlaybackStatus::Stopped));
                            }
                        }
                    }
                    AudioCommand::PlayProgressive { track_id, url, mime_type, duration_ms } => {
                        stop_active(&mut active, &output).await;
                        let _ = events.send(AudioEvent::Status(PlaybackStatus::Buffering));
                        let ext_hint = if mime_type.contains("mpeg") {
                            Some("mp3".to_string())
                        } else if mime_type.contains("mp4") {
                            Some("mp4".to_string())
                        } else {
                            None
                        };
                        start_progressive(
                            &mut active,
                            &http,
                            &output,
                            &events,
                            track_id,
                            url,
                            ext_hint,
                            duration_ms,
                        );
                    }
                    AudioCommand::Pause => {
                        output.set_paused(true);
                        if let Some(ref mut a) = active {
                            a.paused = true;
                        }
                        let _ = events.send(AudioEvent::Status(PlaybackStatus::Paused));
                    }
                    AudioCommand::Resume => {
                        output.set_paused(false);
                        if let Some(ref mut a) = active {
                            a.paused = false;
                            let _ = events.send(AudioEvent::Status(PlaybackStatus::Playing));
                        }
                    }
                    AudioCommand::Stop => {
                        stop_active(&mut active, &output).await;
                        let _ = events.send(AudioEvent::Status(PlaybackStatus::Stopped));
                    }
                    AudioCommand::SeekMs(target_ms) => {
                        if let Some(prev) = active.take() {
                            prev.abort.store(true, Ordering::SeqCst);
                            prev.handle.abort();
                            let _ = prev.handle.await;
                            output.request_flush();
                            output.set_paused(prev.paused);

                            match prev.source {
                                StreamSource::Hls { plan } => {
                                    let clamped = target_ms.min(prev.duration_ms);
                                    start_hls_from(
                                        &mut active,
                                        &http,
                                        &output,
                                        &events,
                                        prev.track_id,
                                        plan,
                                        prev.duration_ms,
                                        clamped,
                                    );
                                    if prev.paused {
                                        let _ = events.send(AudioEvent::Status(PlaybackStatus::Paused));
                                    }
                                }
                                StreamSource::Progressive { url, ext_hint } => {
                                    // Restart progressive stream (or future range seek).
                                    start_progressive(
                                        &mut active,
                                        &http,
                                        &output,
                                        &events,
                                        prev.track_id,
                                        url,
                                        ext_hint,
                                        prev.duration_ms,
                                    );
                                }
                            }
                        }
                    }
                    AudioCommand::SetVolume(vol) => {
                        output.set_volume(vol);
                    }
                }
            }
            _ = tick.tick() => {
                if let Some(ref mut a) = active {
                    let pos_ms = a.base_offset_ms + output.played_ms();
                    let _ = events.send(AudioEvent::Progress {
                        track_id: a.track_id,
                        position_ms: pos_ms.min(a.duration_ms.max(pos_ms)),
                        duration_ms: a.duration_ms,
                        spectrum: output.spectrum_bins(),
                    });
                    if a.handle.is_finished() && output.buffered_samples() == 0 && !a.ended_sent {
                        a.ended_sent = true;
                        let ended_id = a.track_id;
                        let _ = events.send(AudioEvent::Status(PlaybackStatus::Stopped));
                        let _ = events.send(AudioEvent::TrackEnded(ended_id));
                    }
                }
            }
        }
    }
}

async fn stop_active(active: &mut Option<ActiveStreamTask>, output: &AudioOutput) {
    if let Some(prev) = active.take() {
        prev.abort.store(true, Ordering::SeqCst);
        prev.handle.abort();
        let _ = prev.handle.await;
    }
    output.set_paused(false);
    output.request_flush();
}

#[allow(clippy::too_many_arguments)]
fn start_hls_from(
    active: &mut Option<ActiveStreamTask>,
    http: &Client,
    output: &Arc<AudioOutput>,
    events: &mpsc::UnboundedSender<AudioEvent>,
    track_id: u64,
    plan: HlsPlaylistPlan,
    duration_ms: u64,
    start_ms: u64,
) {
    let abort = Arc::new(AtomicBool::new(false));
    let abort_clone = abort.clone();
    let http_clone = http.clone();
    let output_clone = output.clone();
    let events_clone = events.clone();
    let plan_clone = plan.clone();

    let target_secs = (start_ms as f64) / 1000.0;
    let (start_idx, intra_offset_secs) = plan.segment_for_time(target_secs).unwrap_or((0, 0.0));
    let actual_start_ms = start_ms;

    let handle = tokio::spawn(async move {
        let mut init_cache: HashMap<String, Vec<u8>> = HashMap::new();
        let mut converter: Option<PcmConverter> = None;
        let mut announced_playing = false;

        // Bounded lookahead prefetch pipeline using tokio JoinHandle for next segment.
        let mut next_fetch: Option<(usize, tokio::task::JoinHandle<Result<Vec<u8>>>)> = None;

        for idx in start_idx..plan_clone.segments.len() {
            if abort_clone.load(Ordering::Relaxed) {
                return;
            }
            let seg = &plan_clone.segments[idx];

            // Fetch init segment if `#EXT-X-MAP` is present and not cached yet.
            let init_bytes: Option<Vec<u8>> = if let Some(ref init_url) = seg.init_url {
                if let Some(cached) = init_cache.get(init_url) {
                    Some(cached.clone())
                } else {
                    match fetch_bytes(&http_clone, init_url).await {
                        Ok(b) => {
                            init_cache.insert(init_url.clone(), b.clone());
                            Some(b)
                        }
                        Err(err) => {
                            let _ = events_clone.send(AudioEvent::Error(format!(
                                "HLS init segment fetch error: {err:#}"
                            )));
                            return;
                        }
                    }
                }
            } else {
                None
            };

            let seg_bytes = if let Some((pref_idx, handle)) = next_fetch.take()
                && pref_idx == idx
            {
                match handle.await {
                    Ok(Ok(b)) => b,
                    Ok(Err(err)) => {
                        let _ = events_clone.send(AudioEvent::Error(format!(
                            "HLS segment {idx} error: {err:#}"
                        )));
                        return;
                    }
                    Err(_) => return,
                }
            } else {
                match fetch_bytes(&http_clone, &seg.url).await {
                    Ok(b) => b,
                    Err(err) => {
                        let _ = events_clone.send(AudioEvent::Error(format!(
                            "HLS segment {idx} fetch error: {err:#}"
                        )));
                        return;
                    }
                }
            };

            // Kick off prefetch of segment idx + 1 while decoding/pushing idx.
            if idx + 1 < plan_clone.segments.len() && !abort_clone.load(Ordering::Relaxed) {
                let next_url = plan_clone.segments[idx + 1].url.clone();
                let next_http = http_clone.clone();
                next_fetch = Some((
                    idx + 1,
                    tokio::spawn(async move { fetch_bytes(&next_http, &next_url).await }),
                ));
            }

            let decoded = match tokio::task::spawn_blocking(move || {
                decode_audio_bytes(init_bytes.as_deref(), &seg_bytes, None)
            })
            .await
            {
                Ok(Ok(pcm)) => pcm,
                Ok(Err(err)) => {
                    let _ = events_clone.send(AudioEvent::Error(format!(
                        "Decode error on segment {idx}: {err:#}"
                    )));
                    return;
                }
                Err(_) => return,
            };

            // Trim intra-segment seek offset on the first decoded segment.
            let sample_slice = if idx == start_idx && intra_offset_secs > 0.01 {
                let skip_frames = ((intra_offset_secs * decoded.sample_rate as f64) as usize)
                    .saturating_mul(decoded.channels);
                if skip_frames < decoded.samples.len() {
                    &decoded.samples[skip_frames..]
                } else {
                    &[][..]
                }
            } else {
                &decoded.samples[..]
            };

            if sample_slice.is_empty() {
                continue;
            }

            let need_new = converter
                .as_ref()
                .map(|c| !c.matches(decoded.sample_rate, output_clone.sample_rate, output_clone.channels))
                .unwrap_or(true);
            if need_new {
                match PcmConverter::new(
                    decoded.sample_rate,
                    output_clone.sample_rate,
                    output_clone.channels,
                ) {
                    Ok(c) => converter = Some(c),
                    Err(err) => {
                        let _ = events_clone.send(AudioEvent::Error(format!(
                            "Resampler error: {err:#}"
                        )));
                        return;
                    }
                }
            }

            let out_pcm = match converter
                .as_mut()
                .expect("converter initialized")
                .process_interleaved(sample_slice, decoded.channels)
            {
                Ok(p) => p,
                Err(err) => {
                    let _ = events_clone.send(AudioEvent::Error(format!(
                        "Resample error: {err:#}"
                    )));
                    return;
                }
            };

            if !announced_playing {
                announced_playing = true;
                let _ = events_clone.send(AudioEvent::Status(PlaybackStatus::Playing));
            }

            if !output_clone.push_blocking(&out_pcm, &abort_clone).await {
                return;
            }
        }
    });

    *active = Some(ActiveStreamTask {
        abort,
        handle,
        track_id,
        duration_ms,
        base_offset_ms: actual_start_ms,
        source: StreamSource::Hls { plan },
        paused: false,
        ended_sent: false,
    });
}

#[allow(clippy::too_many_arguments)]
fn start_progressive(
    active: &mut Option<ActiveStreamTask>,
    http: &Client,
    output: &Arc<AudioOutput>,
    events: &mpsc::UnboundedSender<AudioEvent>,
    track_id: u64,
    url: String,
    ext_hint: Option<String>,
    duration_ms: u64,
) {
    let abort = Arc::new(AtomicBool::new(false));
    let abort_clone = abort.clone();
    let http_clone = http.clone();
    let output_clone = output.clone();
    let events_clone = events.clone();
    let url_clone = url.clone();
    let ext_clone = ext_hint.clone();

    let handle = tokio::spawn(async move {
        let bytes = match fetch_bytes(&http_clone, &url_clone).await {
            Ok(b) => b,
            Err(err) => {
                let _ = events_clone.send(AudioEvent::Error(format!(
                    "Progressive audio fetch error: {err:#}"
                )));
                return;
            }
        };
        let decoded = match tokio::task::spawn_blocking(move || {
            decode_audio_bytes(None, &bytes, ext_clone.as_deref())
        })
        .await
        {
            Ok(Ok(d)) => d,
            Ok(Err(err)) => {
                let _ = events_clone.send(AudioEvent::Error(format!("Decode error: {err:#}")));
                return;
            }
            Err(_) => return,
        };
        let mut conv = match PcmConverter::new(
            decoded.sample_rate,
            output_clone.sample_rate,
            output_clone.channels,
        ) {
            Ok(c) => c,
            Err(err) => {
                let _ = events_clone.send(AudioEvent::Error(format!("Resampler error: {err:#}")));
                return;
            }
        };
        let out_pcm = match conv.process_interleaved(&decoded.samples, decoded.channels) {
            Ok(p) => p,
            Err(err) => {
                let _ = events_clone.send(AudioEvent::Error(format!("Resample error: {err:#}")));
                return;
            }
        };
        let _ = events_clone.send(AudioEvent::Status(PlaybackStatus::Playing));
        let _ = output_clone.push_blocking(&out_pcm, &abort_clone).await;
    });

    *active = Some(ActiveStreamTask {
        abort,
        handle,
        track_id,
        duration_ms,
        base_offset_ms: 0,
        source: StreamSource::Progressive { url, ext_hint },
        paused: false,
        ended_sent: false,
    });
}

async fn fetch_bytes(http: &Client, url: &str) -> Result<Vec<u8>> {
    let mut last_err = None;
    for attempt in 0..3 {
        match http.get(url).send().await {
            Ok(resp) => match resp.error_for_status() {
                Ok(ok) => return Ok(ok.bytes().await?.to_vec()),
                Err(e) => last_err = Some(anyhow::Error::from(e)),
            },
            Err(e) => last_err = Some(anyhow::Error::from(e)),
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(180 * (attempt as u64 + 1))).await;
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failed fetching {url}")))
}
