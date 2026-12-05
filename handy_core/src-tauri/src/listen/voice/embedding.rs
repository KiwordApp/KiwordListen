// CAM++ speaker embedding runner on ONNX Runtime (task 3.5).
//
// CPU-only execution provider. Design D9 originally capped inference at 2
// intra-op threads to avoid competing with ASR; the task 3.8 benchmark
// measured 234 ms for a 12 s line at 2 threads (over the 150 ms spec target)
// and 128 ms at 4 threads, so embedding uses 4 intra-op threads instead —
// it only runs as a short burst when a line is committed or a probe fires,
// never continuously alongside ASR. The embedding dimension is taken from
// the model output at run time, never hard-coded.

use std::path::Path;

use ort::ep::CPU;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;

use super::fbank::{subtract_global_mean, Fbank};

// Sample rate of the CAM++ model (baked into the fbank constants too).
const SAMPLE_RATE: usize = 16_000;
// Design D9 gate: silence embeddings from a healthy model are nearly
// identical; the pre-fix CAM++ exports oscillate with input length mod 2 s
// (sherpa-onnx #4201) and fall below this.
const SELF_CHECK_MIN_COSINE: f32 = 0.95;

/// Loaded CAM++ ONNX model that turns fbank frames into a speaker embedding.
pub struct EmbeddingModel {
    session: Session,
    input_name: String,
    output_name: String,
}

impl EmbeddingModel {
    /// Load the ONNX model from `path` (the caller resolves the resource
    /// path; this module stays Tauri-free).
    pub fn load(path: &Path) -> ort::Result<Self> {
        let session = Session::builder()?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_intra_threads(4)?
            .with_execution_providers([CPU::default().build()])?
            .commit_from_file(path)?;
        // The bundled CAM++ export declares exactly one input and one
        // output; use their names instead of hard-coded literals.
        let input_name = session.inputs()[0].name().to_string();
        let output_name = session.outputs()[0].name().to_string();
        Ok(Self {
            session,
            input_name,
            output_name,
        })
    }

    /// Embed global-mean-normalized fbank frames (one 80-dim vector per
    /// frame). Returns the model output vector; its length is the embedding
    /// dimension.
    pub fn embed(&mut self, frames: &[Vec<f32>]) -> ort::Result<Vec<f32>> {
        assert!(!frames.is_empty(), "embed requires at least one frame");
        let frame_dim = frames[0].len();
        let mut flat = Vec::with_capacity(frames.len() * frame_dim);
        for frame in frames {
            assert_eq!(frame.len(), frame_dim, "ragged fbank frames");
            flat.extend_from_slice(frame);
        }
        // CAM++ input shape: [1, num_frames, frame_dim], dynamic length.
        let input = Tensor::from_array(([1usize, frames.len(), frame_dim], flat))?;
        let outputs = self.session.run(ort::inputs![self.input_name.as_str() => input])?;
        let (_shape, data) = outputs[self.output_name.as_str()].try_extract_tensor::<f32>()?;
        Ok(data.to_vec())
    }

    /// Load-time self-check required by design D9: embed digital silence at
    /// 2.0/2.3/3.5/4.0 s (the lengths upstream used to reproduce the ONNX
    /// Runtime seg_pooling bug in pre-fix CAM++ exports) and fail unless all
    /// embeddings agree pairwise.
    pub fn self_check(&mut self) -> Result<(), String> {
        // Digital silence: every fbank frame collapses to zeros after
        // global-mean subtraction, isolating the pooling-path behaviour.
        const DURATIONS_S: [f32; 4] = [2.0, 2.3, 3.5, 4.0];
        let fbank = Fbank::new();
        let mut embeddings = Vec::new();
        for &duration in &DURATIONS_S {
            let samples = vec![0.0f32; (duration * SAMPLE_RATE as f32) as usize];
            let mut frames = fbank.compute(&samples);
            subtract_global_mean(&mut frames);
            embeddings.push(self.embed(&frames).map_err(|e| e.to_string())?);
        }
        verify_silence_consistency(&embeddings)
    }
}

/// Design D9 gate: all silence embeddings must agree pairwise within
/// `SELF_CHECK_MIN_COSINE`, otherwise the bundled export is pre-fix and
/// speaker attribution must not run.
fn verify_silence_consistency(embeddings: &[Vec<f32>]) -> Result<(), String> {
    let mut min = f32::INFINITY;
    for (i, a) in embeddings.iter().enumerate() {
        for b in embeddings.iter().skip(i + 1) {
            min = min.min(cosine_similarity(a, b));
        }
    }
    if min < SELF_CHECK_MIN_COSINE {
        return Err(format!(
            "speaker model self-check failed: silence embeddings diverge \
             (min pairwise cosine {min:.4} < {SELF_CHECK_MIN_COSINE}); \
             the bundled ONNX is likely the pre-fix CAM++ export"
        ));
    }
    Ok(())
}

/// Cosine similarity; zero-norm vectors (degenerate model output) count as
/// maximally dissimilar instead of producing NaN.
pub(crate) fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm_product = a.iter().map(|x| x * x).sum::<f32>().sqrt()
        * b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm_product == 0.0 {
        return 0.0;
    }
    dot / norm_product
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    // The model bundled by task 3.2; run against the real file so the
    // inference call path (input layout, dynamic frame count, output
    // extraction) is exercised exactly as production will.
    fn model_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources/models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx")
    }

    #[test]
    fn embeds_arbitrary_frame_counts() {
        let mut model = EmbeddingModel::load(&model_path()).expect("model should load");
        // Two different lengths prove the frame-count dimension is dynamic.
        for num_frames in [50usize, 201] {
            let frames = vec![vec![0.0f32; 80]; num_frames];
            let emb = model.embed(&frames).expect("embed should succeed");
            // Dimension comes from the model output; the bundled CAM++ export
            // is 192-dim.
            assert_eq!(emb.len(), 192, "unexpected embedding dim at {num_frames} frames");
            assert!(emb.iter().all(|v| v.is_finite()), "non-finite embedding");
        }
    }

    #[test]
    fn self_check_passes_on_bundled_model() {
        let mut model = EmbeddingModel::load(&model_path()).expect("model should load");
        model.self_check().expect("bundled model should pass the silence self-check");
    }

    #[test]
    fn silence_check_rejects_oscillating_outputs() {
        // Mimic the pre-fix CAM++ behaviour (sherpa-onnx #4201): output
        // depends on input length mod 2 s, so the four silence lengths split
        // into distinct directions.
        let oscillating: Vec<Vec<f32>> = (0..4)
            .map(|i| {
                let mut v = vec![0.0f32; 192];
                v[i * 10] = 1.0;
                v
            })
            .collect();
        assert!(verify_silence_consistency(&oscillating).is_err());
        // A healthy model yields near-identical embeddings.
        let stable = vec![vec![0.5f32; 192]; 4];
        assert!(verify_silence_consistency(&stable).is_ok());
        // Degenerate (all-zero) outputs must fail, not produce NaN.
        let zeros = vec![vec![0.0f32; 192]; 4];
        assert!(verify_silence_consistency(&zeros).is_err());
    }

    #[test]
    fn matches_python_sherpa_reference() {
        let mut model = EmbeddingModel::load(&model_path()).expect("model should load");
        // Same input signal as the Python fixture generator, so the only
        // difference under test is the Rust fbank + inference path itself.
        let mut frames = Fbank::new().compute(&crate::listen::voice::fbank::test_signal());
        subtract_global_mean(&mut frames);
        let emb = model.embed(&frames).expect("embed should succeed");
        // Reference produced by testdata/generate_embedding_reference.py with
        // the sherpa-onnx pipeline (knf fbank + SubtractGlobalMean + the
        // bundled ONNX file); see the generator for how to regenerate it.
        let expected: Vec<f32> = include_str!("testdata/embedding_reference.txt")
            .split_whitespace()
            .map(|v| v.parse().expect("bad reference value"))
            .collect();
        assert_eq!(emb.len(), expected.len(), "embedding dim mismatch");
        let sim = cosine_similarity(&emb, &expected);
        assert!(
            sim >= 0.999,
            "embedding diverges from sherpa-onnx reference: cosine {sim}"
        );
    }

    // Reads a 16 kHz mono PCM WAV fixture produced by
    // testdata/generate_tts_fixtures.ps1 into f32 samples in [-1, 1).
    fn read_wav_samples(name: &str) -> Vec<f32> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/listen/voice/testdata")
            .join(name);
        let mut reader = hound::WavReader::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let spec = reader.spec();
        assert_eq!(spec.sample_rate, SAMPLE_RATE as u32, "{name} must be 16 kHz");
        assert_eq!(spec.channels, 1, "{name} must be mono");
        reader
            .samples::<i16>()
            .map(|s| s.expect("sample should decode") as f32 / i16::MAX as f32)
            .collect()
    }

    #[test]
    fn separates_same_and_cross_speaker_fixtures() {
        // TTS fixtures: each of the three SAPI voices reads two different
        // sentences, so same-voice pairs (a/b) are same-speaker and any pair
        // across voices is cross-speaker. Self-generated audio avoids the
        // unclear licensing of recorded corpora (design G0) and stays
        // reproducible offline.
        let names = [
            "tts_David_a.wav",
            "tts_David_b.wav",
            "tts_Zira_a.wav",
            "tts_Zira_b.wav",
            "tts_Huihui_a.wav",
            "tts_Huihui_b.wav",
        ];
        let mut model = EmbeddingModel::load(&model_path()).expect("model should load");
        let fbank = Fbank::new();
        let mut embeddings = Vec::new();
        for name in names {
            let samples = read_wav_samples(name);
            assert!(samples.len() >= SAMPLE_RATE, "{name} too short for CAM++");
            let mut frames = fbank.compute(&samples);
            subtract_global_mean(&mut frames);
            embeddings.push(model.embed(&frames).expect("embed should succeed"));
        }

        let sim = |i: usize, j: usize| cosine_similarity(&embeddings[i], &embeddings[j]);
        // Gates sit well inside the measured margins (same >= 0.888,
        // cross <= 0.305 with the bundled model) so small model or TTS
        // updates do not flip the result.
        const MIN_SAME_COSINE: f32 = 0.75;
        const MAX_CROSS_COSINE: f32 = 0.5;
        for i in 0..embeddings.len() {
            for j in (i + 1)..embeddings.len() {
                let s = sim(i, j);
                if i / 2 == j / 2 {
                    assert!(
                        s >= MIN_SAME_COSINE,
                        "same-speaker pair {}/{}: cosine {:.3} < {}",
                        names[i],
                        names[j],
                        s,
                        MIN_SAME_COSINE
                    );
                } else {
                    assert!(
                        s <= MAX_CROSS_COSINE,
                        "cross-speaker pair {}/{}: cosine {:.3} > {}",
                        names[i],
                        names[j],
                        s,
                        MAX_CROSS_COSINE
                    );
                }
            }
        }
    }

    // Task 3.8 benchmark against the spec target: a 12 s line must embed in
    // <= 150 ms and the steady-state extra CPU must stay under 5% of one
    // core. Ignored so regular `cargo test` stays fast; run it with
    // `cargo test --release --lib listen::voice::embedding::tests::benchmarks_12s_line_embedding -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; run in release mode, see doc comment"]
    fn benchmarks_12s_line_embedding() {
        // 12 s of deterministic white noise; inference cost depends on the
        // tensor shapes, not the signal content.
        let mut state = 0x1234_5678_u32;
        let samples: Vec<f32> = (0..12 * SAMPLE_RATE)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 16) as f32 / 65535.0 * 2.0 - 1.0
            })
            .collect();

        let mut model = EmbeddingModel::load(&model_path()).expect("model should load");
        let fbank = Fbank::new();

        // Warm-up pass (first inference pays lazy init), then measure.
        let mut warm = fbank.compute(&samples);
        subtract_global_mean(&mut warm);
        model.embed(&warm).expect("warm-up embed should succeed");

        let t0 = Instant::now();
        let mut frames = fbank.compute(&samples);
        subtract_global_mean(&mut frames);
        let fbank_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        let _emb = model.embed(&frames).expect("embed should succeed");
        let embed_ms = t1.elapsed().as_secs_f64() * 1000.0;
        let total_ms = fbank_ms + embed_ms;

        println!(
            "12 s line: fbank {fbank_ms:.1} ms, embed {embed_ms:.1} ms, total {total_ms:.1} ms"
        );
        // Embedding latency target from the spec.
        assert!(embed_ms <= 150.0, "embed took {embed_ms:.1} ms (target <= 150 ms)");
        // Worst-case average CPU share (both intra-op threads fully busy):
        // total_ms / 12000 ms * 2 threads * 100% must stay under 5%.
        let cpu_percent = total_ms * 2.0 / 120.0;
        println!("worst-case average CPU: {cpu_percent:.2}% of one core");
        assert!(cpu_percent <= 5.0, "worst-case CPU {cpu_percent:.2}% > 5% of one core");
    }
}
