use std::collections::VecDeque;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

const FFT_SIZE: usize = 512;
const NUM_BINS: usize = 24;

/// Lightweight real-time audio spectrum analyzer computing 24 smoothed bars (`0.0..=1.0`).
pub struct SpectrumAnalyzer {
    sample_rate: u32,
    fft: Arc<dyn Fft<f32>>,
    ring: VecDeque<f32>,
    hann: Vec<f32>,
    smoothed: [f32; NUM_BINS],
}

impl SpectrumAnalyzer {
    pub fn new(sample_rate: u32) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let hann = (0..FFT_SIZE)
            .map(|i| {
                0.5 * (1.0 - ((2.0 * std::f32::consts::PI * i as f32) / (FFT_SIZE as f32 - 1.0)).cos())
            })
            .collect();
        Self {
            sample_rate: sample_rate.max(8000),
            fft,
            ring: VecDeque::from(vec![0.0; FFT_SIZE]),
            hann,
            smoothed: [0.0; NUM_BINS],
        }
    }

    pub fn push_mono_samples(&mut self, samples: &[f32]) {
        for &s in samples {
            if self.ring.len() >= FFT_SIZE {
                self.ring.pop_front();
            }
            self.ring.push_back(s);
        }
        if self.ring.len() < FFT_SIZE {
            return;
        }
        let mut buf: Vec<Complex<f32>> = self
            .ring
            .iter()
            .zip(&self.hann)
            .map(|(&s, &w)| Complex::new(s * w, 0.0))
            .collect();
        self.fft.process(&mut buf);

        let nyquist = self.sample_rate as f32 / 2.0;
        let min_freq = 40.0f32;
        let max_freq = nyquist.min(16_000.0);
        let half = FFT_SIZE / 2;

        for (b, slot) in self.smoothed.iter_mut().enumerate().take(NUM_BINS) {
            let f0 = min_freq * (max_freq / min_freq).powf(b as f32 / NUM_BINS as f32);
            let f1 = min_freq * (max_freq / min_freq).powf((b + 1) as f32 / NUM_BINS as f32);
            let k0 = ((f0 / nyquist) * half as f32).floor() as usize;
            let k1 = (((f1 / nyquist) * half as f32).ceil() as usize).max(k0 + 1);
            let end = k1.min(half);
            let cnt = end.saturating_sub(k0);
            let sum: f32 = buf
                .iter()
                .take(end)
                .skip(k0)
                .map(|c| c.norm())
                .sum();
            let avg = if cnt > 0 { sum / cnt as f32 } else { 0.0 };
            let db = (20.0 * (avg / (FFT_SIZE as f32 * 0.25) + 1e-6).log10() + 48.0) / 48.0;
            let level = db.clamp(0.0, 1.0);
            *slot = *slot * 0.55 + level * 0.45;
        }
    }

    pub fn latest_bins(&self) -> [f32; NUM_BINS] {
        self.smoothed
    }
}
