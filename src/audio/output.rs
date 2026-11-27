use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter::Adapter;
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{Async, FixedAsync, PolynomialDegree, Resampler};

use crate::audio::spectrum::SpectrumAnalyzer;

/// Shared lock-free audio output device backed by CPAL + HeapRb.
pub struct AudioOutput {
    _stream: Stream,
    pub sample_rate: u32,
    pub channels: usize,
    producer: Mutex<HeapProd<f32>>,
    paused: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    played_frames: Arc<AtomicU64>,
    flush_requested: Arc<AtomicBool>,
    spectrum: Arc<Mutex<SpectrumAnalyzer>>,
}

impl AudioOutput {
    pub fn open_default(initial_volume: u8) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default audio output device found"))?;
        let supported = device
            .default_output_config()
            .context("failed querying default output config")?;

        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();
        let sample_rate = config.sample_rate;
        let channels = config.channels.max(1) as usize;

        // 4 seconds of interleaved f32 ring buffer capacity.
        let capacity = (sample_rate as usize) * channels * 4;
        let rb = HeapRb::<f32>::new(capacity);
        let (producer, consumer) = rb.split();

        let paused = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(volume_to_gain(initial_volume).to_bits()));
        let played_frames = Arc::new(AtomicU64::new(0));
        let flush_requested = Arc::new(AtomicBool::new(false));
        let spectrum = Arc::new(Mutex::new(SpectrumAnalyzer::new(sample_rate)));

        let stream = match sample_format {
            SampleFormat::F32 => build_typed_stream::<f32>(
                &device,
                config,
                consumer,
                paused.clone(),
                volume_bits.clone(),
                played_frames.clone(),
                flush_requested.clone(),
                spectrum.clone(),
            )?,
            SampleFormat::I16 => build_typed_stream::<i16>(
                &device,
                config,
                consumer,
                paused.clone(),
                volume_bits.clone(),
                played_frames.clone(),
                flush_requested.clone(),
                spectrum.clone(),
            )?,
            SampleFormat::U16 => build_typed_stream::<u16>(
                &device,
                config,
                consumer,
                paused.clone(),
                volume_bits.clone(),
                played_frames.clone(),
                flush_requested.clone(),
                spectrum.clone(),
            )?,
            other => {
                return Err(anyhow!("unsupported audio sample format: {other:?}"));
            }
        };

        stream.play().context("failed starting CPAL output stream")?;

        Ok(Self {
            _stream: stream,
            sample_rate,
            channels,
            producer: Mutex::new(producer),
            paused,
            volume_bits,
            played_frames,
            flush_requested,
            spectrum,
        })
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: u8) {
        let gain = volume_to_gain(volume);
        self.volume_bits.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub fn request_flush(&self) {
        self.flush_requested.store(true, Ordering::SeqCst);
        self.played_frames.store(0, Ordering::SeqCst);
    }

    pub fn played_ms(&self) -> u64 {
        let frames = self.played_frames.load(Ordering::Relaxed);
        (frames * 1000) / (self.sample_rate as u64).max(1)
    }

    pub fn buffered_samples(&self) -> usize {
        self.producer
            .lock()
            .map(|p| p.occupied_len())
            .unwrap_or(0)
    }

    pub fn spectrum_bins(&self) -> [f32; 24] {
        self.spectrum
            .lock()
            .map(|s| s.latest_bins())
            .unwrap_or([0.0; 24])
    }

    /// Push interleaved `f32` samples (already matching `self.sample_rate` and `self.channels`)
    /// into the ring buffer, yielding briefly while full unless `abort` turns true.
    pub async fn push_blocking(&self, samples: &[f32], abort: &AtomicBool) -> bool {
        let mut offset = 0usize;
        while offset < samples.len() {
            if abort.load(Ordering::Relaxed) {
                return false;
            }
            let pushed = {
                let Ok(mut prod) = self.producer.lock() else {
                    return false;
                };
                prod.push_slice(&samples[offset..])
            };
            offset += pushed;
            if offset < samples.len() {
                tokio::time::sleep(std::time::Duration::from_millis(8)).await;
            }
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn build_typed_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut consumer: HeapCons<f32>,
    paused: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    played_frames: Arc<AtomicU64>,
    flush_requested: Arc<AtomicBool>,
    spectrum: Arc<Mutex<SpectrumAnalyzer>>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let channels = config.channels.max(1) as usize;
    let mut mono_scratch = Vec::<f32>::with_capacity(2048);
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            if flush_requested.swap(false, Ordering::SeqCst) {
                consumer.clear();
                for out in data.iter_mut() {
                    *out = T::EQUILIBRIUM;
                }
                return;
            }
            if paused.load(Ordering::Relaxed) {
                for out in data.iter_mut() {
                    *out = T::EQUILIBRIUM;
                }
                return;
            }

            let gain = f32::from_bits(volume_bits.load(Ordering::Relaxed));
            let mut popped_samples = 0usize;
            mono_scratch.clear();

            for frame in data.chunks_mut(channels) {
                let mut acc = 0.0f32;
                let mut got = 0usize;
                for ch_out in frame.iter_mut() {
                    if let Some(s) = consumer.try_pop() {
                        *ch_out = T::from_sample(s * gain);
                        acc += s;
                        got += 1;
                        popped_samples += 1;
                    } else {
                        *ch_out = T::EQUILIBRIUM;
                    }
                }
                if got > 0 {
                    mono_scratch.push(acc / got as f32);
                }
            }

            let frames_played = popped_samples / channels;
            if frames_played > 0 {
                played_frames.fetch_add(frames_played as u64, Ordering::Relaxed);
                if let Ok(mut spec) = spectrum.try_lock() {
                    spec.push_mono_samples(&mono_scratch);
                }
            }
        },
        move |err| {
            tracing::warn!("cpal output error: {err}");
        },
        None,
    )?;
    Ok(stream)
}

/// Perceptual volume curve (`0..=100` -> `0.0..=1.0`).
pub fn volume_to_gain(volume: u8) -> f32 {
    let norm = (volume.min(100) as f32) / 100.0;
    norm * norm
}

/// Stateful channel + sample-rate converter wrapping `rubato::Async<f32>`.
pub struct PcmConverter {
    src_rate: u32,
    dst_rate: u32,
    dst_channels: usize,
    resampler: Option<Async<f32>>,
    planar_pending: Vec<Vec<f32>>,
}

impl PcmConverter {
    pub fn new(src_rate: u32, dst_rate: u32, dst_channels: usize) -> Result<Self> {
        let dst_channels = dst_channels.max(1);
        let resampler = if src_rate != dst_rate {
            let ratio = (dst_rate as f64) / (src_rate.max(1) as f64);
            Some(
                Async::<f32>::new_poly(
                    ratio,
                    1.05,
                    PolynomialDegree::Cubic,
                    1024,
                    dst_channels,
                    FixedAsync::Input,
                )
                .context("failed creating rubato resampler")?,
            )
        } else {
            None
        };

        Ok(Self {
            src_rate,
            dst_rate,
            dst_channels,
            resampler,
            planar_pending: vec![Vec::new(); dst_channels],
        })
    }

    pub fn matches(&self, src_rate: u32, dst_rate: u32, dst_channels: usize) -> bool {
        self.src_rate == src_rate && self.dst_rate == dst_rate && self.dst_channels == dst_channels
    }

    /// Convert interleaved source samples `(src_channels)` into interleaved destination samples `(dst_rate, dst_channels)`.
    pub fn process_interleaved(&mut self, src: &[f32], src_channels: usize) -> Result<Vec<f32>> {
        let src_channels = src_channels.max(1);
        let frames = src.len() / src_channels;
        if frames == 0 {
            return Ok(Vec::new());
        }

        // Convert channels into planar buffers.
        for frame in src.chunks_exact(src_channels) {
            match (src_channels, self.dst_channels) {
                (1, 2) => {
                    self.planar_pending[0].push(frame[0]);
                    self.planar_pending[1].push(frame[0]);
                }
                (s, 1) => {
                    let avg = frame.iter().copied().sum::<f32>() / (s as f32);
                    self.planar_pending[0].push(avg);
                }
                (_, d) => {
                    for (ch, dst_ch) in self.planar_pending.iter_mut().enumerate().take(d) {
                        let sample = frame.get(ch).copied().unwrap_or(frame[0]);
                        dst_ch.push(sample);
                    }
                }
            }
        }

        let Some(ref mut resampler) = self.resampler else {
            let out = interleave_planar(&self.planar_pending);
            for ch in &mut self.planar_pending {
                ch.clear();
            }
            return Ok(out);
        };

        let mut interleaved_out = Vec::new();
        loop {
            let needed = resampler.input_frames_next();
            if self.planar_pending[0].len() < needed {
                break;
            }
            let chunk: Vec<Vec<f32>> = self
                .planar_pending
                .iter_mut()
                .map(|ch| ch.drain(..needed).collect())
                .collect();
            let adapter = SequentialSliceOfVecs::new(&chunk, self.dst_channels, needed)
                .map_err(|e| anyhow!("resampler input adapter error: {e}"))?;
            let out = resampler
                .process(&adapter, None)
                .map_err(|e| anyhow!("rubato process error: {e}"))?;
            let out_frames = out.frames();
            for f in 0..out_frames {
                for ch in 0..self.dst_channels {
                    let v = rubato::audioadapter::Adapter::read_sample(&out, ch, f).unwrap_or(0.0);
                    interleaved_out.push(v.clamp(-1.0, 1.0));
                }
            }
        }

        Ok(interleaved_out)
    }
}

fn interleave_planar(planar: &[Vec<f32>]) -> Vec<f32> {
    if planar.is_empty() || planar[0].is_empty() {
        return Vec::new();
    }
    let chs = planar.len();
    let frames = planar[0].len();
    let mut out = Vec::with_capacity(frames * chs);
    for f in 0..frames {
        for ch in planar {
            out.push(ch[f]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_44100_mono_to_48000_stereo() {
        let mut conv = PcmConverter::new(44_100, 48_000, 2).unwrap();
        let mono_input = vec![0.25f32; 4096];
        let out = conv.process_interleaved(&mono_input, 1).unwrap();
        assert!(!out.is_empty());
        assert_eq!(out.len() % 2, 0);
        // Should stay close to 0.25 amplitude on both channels after startup filter.
        let tail = &out[out.len() / 2..];
        assert!(tail.iter().any(|&v| (v - 0.25).abs() < 0.08));
    }
}
