// Offline audio import driver (design D2/D4/D5).
//
// Turns a local audio or video file into a meeting record by streaming its
// decoded samples into the session's pipeline as the lone far-side (loopback)
// track. The file is decoded to 16 kHz mono with Handy's own file decoder
// (`decode_audio_file`), so every format the app can decode (WAV, MP3, M4A,
// FLAC, Opus, MP4, WebM, ...) imports the same way. From there the exact same
// path a live Meeting uses takes over: the mixer, the side tap, the far-side
// clusterer, the collector and storage, so the imported meeting is
// indistinguishable downstream from a captured one. Only the audio source
// differs, and there is no live capture to stop.

use std::path::Path;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::adapters::AudioChunk;
use crate::audio_toolkit::decode_audio_file;

/// The only sample rate an import feeds the pipeline: the app's own recording
/// rate, so decoded frames need no resampling.
pub(crate) const IMPORT_SAMPLE_RATE: u32 = 16_000;

/// Samples per emitted chunk (100 ms at 16 kHz), matching the mixer's own
/// block so the pipeline sees live-shaped frames.
const CHUNK_SAMPLES: usize = IMPORT_SAMPLE_RATE as usize / 10;

/// Decode the whole file to 16 kHz mono, the one format the pipeline accepts.
/// Reuses Handy's file decoder, so an unreadable or unsupported file fails
/// here with the shared message before the session starts and leaves no
/// meeting behind.
pub(crate) fn decode_import(path: &Path) -> Result<Vec<f32>> {
    let samples = decode_audio_file(path)?;
    if samples.is_empty() {
        anyhow::bail!("The file has no audio");
    }
    Ok(samples)
}

/// Stream the decoded samples into the session's loopback track in bounded
/// 100 ms chunks, so a long meeting never hands its whole PCM to the pipeline
/// at once. `capture_start_ms` advances with the samples, giving the pipeline
/// the same monotonic 16 kHz timeline live capture produces. `blocking_send` on
/// the bounded track channel paces the feed to the pipeline's consumption rate,
/// so ASR stays the bottleneck and the attribution queue never backs up.
/// Errors if the session ends (stop/cancel) before the file is drained.
pub(crate) fn feed_import(samples: Vec<f32>, tx: &mpsc::Sender<AudioChunk>) -> Result<()> {
    for (index, pcm) in samples.chunks(CHUNK_SAMPLES).enumerate() {
        let chunk = AudioChunk {
            capture_start_ms: (index * CHUNK_SAMPLES) as u64 * 1000 / IMPORT_SAMPLE_RATE as u64,
            pcm_data: pcm.to_vec(),
            sample_rate: IMPORT_SAMPLE_RATE,
            channels: 1,
        };
        if tx.blocking_send(chunk).is_err() {
            anyhow::bail!("import session ended before the file was fully fed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::{SampleFormat, WavSpec, WavWriter};

    /// 16 kHz mono 16-bit PCM, the app's own recording format.
    fn mono_spec() -> WavSpec {
        WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        }
    }

    fn write_wav(path: &Path, spec: WavSpec, samples: &[i16]) {
        let mut writer = WavWriter::create(path, spec).unwrap();
        for sample in samples {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();
    }

    #[test]
    fn decodes_a_wav_at_16k_mono() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mono.wav");
        let input: Vec<i16> = (0..4000).map(|i| (i as i16).wrapping_mul(7)).collect();
        write_wav(&path, mono_spec(), &input);

        let samples = decode_import(&path).unwrap();

        // Already 16 kHz mono: decoding only converts i16 to f32.
        assert_eq!(samples.len(), input.len());
        assert!(samples.iter().any(|s| s.abs() > 0.1), "the file was silent");
    }

    #[test]
    fn downmixes_and_resamples_a_stereo_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stereo.wav");
        let spec = WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut writer = WavWriter::create(&path, spec).unwrap();
        for i in 0..44_100 {
            let value =
                ((i as f32 / 44_100.0 * 440.0 * std::f32::consts::TAU).sin() * 0.5
                    * i16::MAX as f32) as i16;
            writer.write_sample(value).unwrap();
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();

        let samples = decode_import(&path).unwrap();

        // 1 s at 44.1 kHz becomes 1 s at 16 kHz mono.
        assert_eq!(samples.len(), 16_000);
    }

    #[test]
    fn streams_the_file_in_bounded_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.wav");
        // 4000 samples = two full 1600-sample chunks and one 800-sample tail.
        let input: Vec<i16> = (0..4000).map(|i| (i as i16).wrapping_mul(7)).collect();
        write_wav(&path, mono_spec(), &input);

        let samples = decode_import(&path).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        feed_import(samples, &tx).unwrap();
        drop(tx);

        let mut chunks = Vec::new();
        while let Ok(chunk) = rx.try_recv() {
            chunks.push(chunk);
        }
        assert_eq!(chunks.iter().map(|c| c.pcm_data.len()).collect::<Vec<_>>(), [1600, 1600, 800]);
        assert_eq!(chunks.iter().map(|c| c.capture_start_ms).collect::<Vec<_>>(), [0, 100, 200]);
        assert!(chunks.iter().all(|c| c.sample_rate == 16_000 && c.channels == 1));
        // Every sample survives the feed.
        let decoded: Vec<f32> = chunks.iter().flat_map(|c| c.pcm_data.iter().copied()).collect();
        assert_eq!(decoded.len(), input.len());
    }

    #[test]
    fn a_file_without_audio_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, "not audio at all").unwrap();

        assert!(decode_import(&path).is_err());
    }
}
