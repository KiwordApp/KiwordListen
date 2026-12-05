// Kaldi-compatible fbank feature extraction for the CAM++ speaker embedding
// pipeline (task 3.4).
//
// Reproduces the exact feature path sherpa-onnx uses for 3d-speaker models:
// knf::OnlineFbank configured from FeatureExtractorConfig defaults plus the
// bundled model metadata (16 kHz, 80 mel bins, low=20 Hz, high=7600 Hz,
// povey window, dither=0, snip_edges=false, preemph=0.97,
// remove_dc_offset=true, log with hard floor at FLT_EPSILON). Verified
// against kaldi-native-fbank 1.23.3 Python output with max abs error
// <= 1e-3 (reference fixture in testdata/, see the test below).

use std::sync::Arc;

use rustfft::{num_complex::Complex, Fft, FftPlanner};

// Pipeline parameters fixed to the bundled CAM++ model; they are the
// sherpa-onnx defaults baked into the 3d-speaker ONNX metadata, so they are
// constants rather than options (see design D9).
const SAMPLE_RATE: f32 = 16000.0;
const FRAME_LENGTH_MS: f32 = 25.0;
const FRAME_SHIFT_MS: f32 = 10.0;
const NUM_MEL_BINS: usize = 80;
const LOW_FREQ: f32 = 20.0;
// Negative values are added to the Nyquist frequency (knf convention).
const HIGH_FREQ: f32 = -400.0;
const PREEMPH_COEFF: f32 = 0.97;
// round_to_power_of_two=true (sherpa-onnx default).
const WINDOW_SIZE: usize = (SAMPLE_RATE * FRAME_LENGTH_MS / 1000.0) as usize; // 400
const WINDOW_SHIFT: usize = (SAMPLE_RATE * FRAME_SHIFT_MS / 1000.0) as usize; // 160
const PADDED_SIZE: usize = WINDOW_SIZE.next_power_of_two(); // 512

/// Log-mel fbank extractor for one input sample rate (16 kHz).
pub struct Fbank {
    window: Vec<f32>,
    // Per mel bin: (offset into the power spectrum, triangle weights).
    mel_bins: Vec<(usize, Vec<f32>)>,
    fft: Arc<dyn Fft<f32>>,
}

impl Default for Fbank {
    fn default() -> Self {
        Self::new()
    }
}

impl Fbank {
    pub fn new() -> Self {
        // Povey window: (0.5 - 0.5*cos(2*pi*i/(N-1)))^0.85, as in knf
        // GetWindow("povey").
        let a = 2.0 * std::f32::consts::PI / (WINDOW_SIZE - 1) as f32;
        let window: Vec<f32> = (0..WINDOW_SIZE)
            .map(|i| (0.5 - 0.5 * (a * i as f32).cos()).powf(0.85))
            .collect();
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(PADDED_SIZE);
        Self {
            window,
            mel_bins: build_mel_bins(),
            fft,
        }
    }

    /// Compute log-mel fbank frames: one 80-dim vector per frame, matching
    /// sherpa-onnx after `input_finished()` (flushed trailing frames,
    /// num_frames = (num_samples + shift/2) / shift, snip_edges=false).
    pub fn compute(&self, samples: &[f32]) -> Vec<Vec<f32>> {
        let n = samples.len();
        let num_frames = (n + WINDOW_SHIFT / 2) / WINDOW_SHIFT;
        let mut out = Vec::with_capacity(num_frames);
        let mut fft_buf = vec![Complex::new(0.0, 0.0); PADDED_SIZE];
        let mut window = vec![0.0f32; WINDOW_SIZE];
        let mut power = vec![0.0f32; PADDED_SIZE / 2 + 1];

        for frame in 0..num_frames {
            // Midpoint-aligned frame start (knf FirstSampleOfFrame with
            // snip_edges=false).
            let start = (frame * WINDOW_SHIFT + WINDOW_SHIFT / 2) as isize
                - (WINDOW_SIZE / 2) as isize;

            // Extract with reflective padding, as in knf ExtractWindow.
            for (i, slot) in window.iter_mut().enumerate() {
                let mut s = start + i as isize;
                while s < 0 || s >= n as isize {
                    if s < 0 {
                        s = -s - 1;
                    } else {
                        s = 2 * n as isize - 1 - s;
                    }
                }
                *slot = samples[s as usize];
            }

            // ProcessWindow order: dither is disabled (0), then DC removal,
            // pre-emphasis, windowing.
            let mean = window.iter().sum::<f32>() / WINDOW_SIZE as f32;
            for w in &mut window {
                *w -= mean;
            }
            for i in (1..WINDOW_SIZE).rev() {
                window[i] -= PREEMPH_COEFF * window[i - 1];
            }
            window[0] -= PREEMPH_COEFF * window[0];
            for (w, &wf) in window.iter_mut().zip(&self.window) {
                *w *= wf;
            }

            // Zero-extend to the padded FFT size and run the forward FFT
            // (unscaled, like kiss_fftr).
            for (i, c) in fft_buf.iter_mut().enumerate() {
                *c = Complex::new(if i < WINDOW_SIZE { window[i] } else { 0.0 }, 0.0);
            }
            self.fft.process(&mut fft_buf);

            // Power spectrum (knf ComputePowerSpectrum on the packed layout
            // [re0, reN/2, re1, im1, ...]).
            let half = PADDED_SIZE / 2;
            power[0] = fft_buf[0].re * fft_buf[0].re;
            power[half] = fft_buf[half].re * fft_buf[half].re;
            for i in 1..half {
                power[i] = fft_buf[i].re * fft_buf[i].re + fft_buf[i].im * fft_buf[i].im;
            }

            // Mel energies, then log with a hard floor at f32::EPSILON
            // (= FLT_EPSILON, knf use_log_floor default).
            let mut feature = Vec::with_capacity(NUM_MEL_BINS);
            feature.resize(NUM_MEL_BINS, 0.0);
            for (bin, (offset, weights)) in self.mel_bins.iter().enumerate() {
                let mut energy = 0.0f32;
                for (k, &weight) in weights.iter().enumerate() {
                    energy += weight * power[k + offset];
                }
                feature[bin] = energy.max(f32::EPSILON).ln();
            }
            out.push(feature);
        }
        out
    }
}

/// HTK mel scale used by the kaldi-style mel filterbank.
fn mel_scale(hz: f32) -> f32 {
    1127.0 * (1.0 + hz / 700.0).ln()
}

/// Build kaldi-style triangular mel filterbanks (knf InitKaldiMelBanks with
/// vtln_warp_factor = 1.0). Bins whose triangle contains no FFT bin get an
/// empty weight list (all-zero filter, as knf/librosa do).
fn build_mel_bins() -> Vec<(usize, Vec<f32>)> {
    let fft_bin_width = SAMPLE_RATE / PADDED_SIZE as f32;
    let mel_low = mel_scale(LOW_FREQ);
    let mel_high = mel_scale(0.5 * SAMPLE_RATE + HIGH_FREQ);
    let delta = (mel_high - mel_low) / (NUM_MEL_BINS + 1) as f32;
    let half_bins = PADDED_SIZE / 2;

    let mut bins = Vec::with_capacity(NUM_MEL_BINS);
    for bin in 0..NUM_MEL_BINS {
        let left = mel_low + bin as f32 * delta;
        let center = mel_low + (bin as f32 + 1.0) * delta;
        let right = mel_low + (bin as f32 + 2.0) * delta;

        let mut weights = vec![0.0f32; half_bins];
        let mut first = None;
        let mut last = 0;
        for (i, w) in weights.iter_mut().enumerate() {
            // Strict inequalities, matching knf; edge-aligned FFT bins stay
            // zero-weighted.
            let m = mel_scale(fft_bin_width * i as f32);
            if m > left && m < right {
                *w = if m <= center {
                    (m - left) / (center - left)
                } else {
                    (right - m) / (right - center)
                };
                if first.is_none() {
                    first = Some(i);
                }
                last = i;
            }
        }
        match first {
            Some(first) => bins.push((first, weights[first..=last].to_vec())),
            None => bins.push((0, Vec::new())),
        }
    }
    bins
}

/// framework="3d-speaker" feature normalization, read from the bundled model
/// metadata (feature_normalize_type=global-mean): subtract the per-dimension
/// mean across all frames, in place (mirrors sherpa-onnx SubtractGlobalMean).
pub fn subtract_global_mean(features: &mut [Vec<f32>]) {
    if features.is_empty() {
        return;
    }
    let dim = features[0].len();
    let mut mean = vec![0.0f32; dim];
    for frame in features.iter() {
        for (m, &v) in mean.iter_mut().zip(frame) {
            *m += v;
        }
    }
    let n = features.len() as f32;
    for m in &mut mean {
        *m /= n;
    }
    for frame in features.iter_mut() {
        for (v, &m) in frame.iter_mut().zip(&mean) {
            *v -= m;
        }
    }
}

#[cfg(test)]
pub(crate) fn test_signal() -> Vec<f32> {
    // Shared with the embedding.rs reference-consistency test so both
    // fixtures describe the same input. The LCG noise is integer-only
    // arithmetic, so both sides stay bit-identical; it fills every mel bin
    // with real energy so no bin sits at the log floor where kiss-fft vs
    // rustfft rounding differences would blow up.
    const N: usize = 8000;
    let mut state: u64 = 20241130;
    let mut next_noise = || {
        state = (state * 1103515245 + 12345) & 0x7FFF_FFFF;
        2.0 * (state as f64 / 2147483648.0) - 1.0
    };
    (0..N)
        .map(|i| {
            let t = i as f64 / 16000.0;
            let two_pi = 2.0 * std::f64::consts::PI;
            let mut v = 0.5 * (two_pi * 220.0 * t).sin()
                + 0.3 * (two_pi * 1350.0 * t + 0.7).sin()
                + 0.2 * (two_pi * 3800.0 * t).sin()
                + 0.35 * (two_pi * (500.0 + 2000.0 * t) * t).sin();
            v += 0.2 * next_noise();
            v *= 0.6 + 0.4 * (two_pi * 1.7 * t).sin();
            v as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reference output of kaldi-native-fbank 1.23.3 (Python) for the same
    // signal and options; regenerate with testdata/generate_fbank_reference.py.
    const REFERENCE: &str = include_str!("testdata/fbank_reference.txt");

    #[test]
    fn matches_python_knf_reference() {
        let frames = Fbank::new().compute(&test_signal());
        let expected: Vec<Vec<f32>> = REFERENCE
            .lines()
            .map(|line| {
                line.split_whitespace()
                    .map(|v| v.parse().expect("bad reference value"))
                    .collect()
            })
            .collect();
        assert_eq!(frames.len(), expected.len(), "frame count mismatch");
        let mut max_err = 0.0f32;
        for (got, want) in frames.iter().zip(&expected) {
            assert_eq!(got.len(), want.len(), "feature dim mismatch");
            for (g, &w) in got.iter().zip(want) {
                max_err = max_err.max((g - w).abs());
            }
        }
        assert!(
            max_err <= 1e-3,
            "fbank deviates from kaldi-native-fbank: max abs error {max_err}"
        );
        eprintln!("fbank vs knf reference: max abs error {max_err}");
    }

    #[test]
    fn global_mean_is_zero_after_subtraction() {
        let mut frames = Fbank::new().compute(&test_signal());
        subtract_global_mean(&mut frames);
        let dim = frames[0].len();
        for d in 0..dim {
            let sum: f32 = frames.iter().map(|f| f[d]).sum();
            assert!(sum.abs() < 1e-2, "column {d} mean not zero: {sum}");
        }
    }
}
