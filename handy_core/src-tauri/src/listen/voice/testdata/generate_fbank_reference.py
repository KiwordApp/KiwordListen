# Generate reference fbank features with kaldi-native-fbank (PyPI), matching
# the sherpa-onnx feature configuration used by the bundled 3d-speaker CAM++
# model (FeatureExtractorConfig defaults + model metadata):
#   16 kHz, 80 mel bins, low_freq=20, high_freq=-400 (i.e. 7600),
#   dither=0, snip_edges=false, povey window, preemph=0.97, remove_dc=true.
#
# Usage: pip install numpy kaldi-native-fbank && python generate_fbank_reference.py
# Output: fbank_reference.txt, one frame per line, 80 space-separated
# values in %.6e format. The Rust test in ../fbank.rs reads this file via
# include_str! and asserts max abs error <= 1e-3.

import os

import numpy as np
import kaldi_native_fbank as knf

SR = 16000
N = 8000  # 0.5 s of audio
NOISE_AMP = 0.2


def lcg_noise(n: int) -> np.ndarray:
    # Deterministic LCG white noise in [-1, 1). Integer arithmetic only, so
    # the Rust-side generator (same constants, u64 & 0x7FFFFFFF) produces
    # bit-identical samples; this fills every mel bin with real energy so no
    # bin sits at the log floor where FFT rounding differences blow up.
    out = np.empty(n, dtype=np.float64)
    state = 20241130
    for i in range(n):
        state = (state * 1103515245 + 12345) % (1 << 31)
        out[i] = 2.0 * (state / float(1 << 31)) - 1.0
    return out


def signal() -> np.ndarray:
    # Deterministic test signal: multi-tone + chirp + slow AM envelope +
    # LCG white noise. The Rust test generates the identical formula in f64
    # and casts to f32, so both sides see bit-identical samples.
    t = np.arange(N, dtype=np.float64) / SR
    x = (
        0.5 * np.sin(2 * np.pi * 220.0 * t)
        + 0.3 * np.sin(2 * np.pi * 1350.0 * t + 0.7)
        + 0.2 * np.sin(2 * np.pi * 3800.0 * t)
        + 0.35 * np.sin(2 * np.pi * (500.0 + 2000.0 * t) * t)
    )
    x += NOISE_AMP * lcg_noise(N)
    x *= 0.6 + 0.4 * np.sin(2 * np.pi * 1.7 * t)
    return x.astype(np.float32)


def main() -> None:
    opts = knf.FbankOptions()
    opts.frame_opts.samp_freq = SR
    opts.frame_opts.dither = 0.0
    opts.frame_opts.snip_edges = False
    opts.mel_opts.num_bins = 80
    opts.mel_opts.low_freq = 20.0
    opts.mel_opts.high_freq = -400.0

    fb = knf.OnlineFbank(opts)
    fb.accept_waveform(SR, signal())
    # sherpa-onnx speaker embedding calls input_finished() before Compute(),
    # which flushes the trailing frame (NumFrames with flush=true).
    fb.input_finished()

    out_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fbank_reference.txt")
    frames = [fb.get_frame(i) for i in range(fb.num_frames_ready)]
    with open(out_path, "w") as f:
        for frame in frames:
            f.write(" ".join(f"{v:.6e}" for v in frame) + "\n")
    print(f"frames: {len(frames)}, dim: {len(frames[0])} -> {out_path}")


if __name__ == "__main__":
    main()
