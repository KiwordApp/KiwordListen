// Offline audio import driver (design D2/D4/D5).
//
// Turns a local 16 kHz mono 16-bit PCM WAV into a meeting record by streaming
// its samples into the session's pipeline as the lone far-side (loopback)
// track. From there the exact same path a live Meeting uses takes over: the
// mixer, the side tap, the far-side clusterer, the collector and storage, so
// the imported meeting is indistinguishable downstream from a captured one.
// Only the audio source differs, and there is no live capture to stop.

use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use crate::adapters::AudioChunk;

/// The only sample rate an import accepts: the app's own recording rate, so
/// decoded frames need no resampling.
pub(crate) const IMPORT_SAMPLE_RATE: u32 = 16_000;

/// Samples per emitted chunk (100 ms at 16 kHz), matching the mixer's own
/// block so the pipeline sees live-shaped frames.
const CHUNK_SAMPLES: usize = IMPORT_SAMPLE_RATE as usize / 10;

/// The single accepted on-disk format, shared with `--transcribe-file`:
/// 16 kHz / mono / 16-bit PCM Int. hound's `read_wav_samples` performs no
/// validation, so anything else must be rejected up front rather than
/// mis-decoded / mis-timed. The message mirrors `--transcribe-file` (minus
/// its CLI `error:` prefix) so users get the same guidance either way.
pub(crate) fn ensure_import_format(spec: &hound::WavSpec) -> Result<()> {
    if spec.sample_rate != IMPORT_SAMPLE_RATE
        || spec.channels != 1
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
    {
        anyhow::bail!(
            "expected 16 kHz mono 16-bit PCM WAV, got {} Hz / {} ch / {}-bit {:?}",
            spec.sample_rate,
            spec.channels,
            spec.bits_per_sample,
            spec.sample_format
        );
    }
    Ok(())
}

/// Open and validate the import source. A bad format fails here, before the
/// session is started, so a rejected file never leaves a meeting behind.
pub(crate) fn open_import_wav(path: &Path) -> Result<hound::WavReader<BufReader<std::fs::File>>> {
    let reader =
        hound::WavReader::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    ensure_import_format(&reader.spec())?;
    Ok(reader)
}

/// Stream the file's samples into the session's loopback track in bounded
/// 100 ms chunks, so a long meeting never loads its whole PCM into memory.
/// `capture_start_ms` advances with the samples, giving the pipeline the same
/// monotonic 16 kHz timeline live capture produces. `blocking_send` on the
/// bounded track channel paces decoding to the pipeline's consumption rate,
/// so ASR stays the bottleneck and the attribution queue never backs up.
/// Errors if the session ends (stop/cancel) before the file is drained.
pub(crate) fn feed_import(
    mut reader: hound::WavReader<BufReader<std::fs::File>>,
    tx: &mpsc::Sender<AudioChunk>,
) -> Result<()> {
    let mut samples = reader.samples::<i16>();
    let mut fed: u64 = 0;
    loop {
        let mut pcm = Vec::with_capacity(CHUNK_SAMPLES);
        for _ in 0..CHUNK_SAMPLES {
            match samples.next() {
                Some(Ok(sample)) => pcm.push(sample as f32 / i16::MAX as f32),
                Some(Err(e)) => return Err(anyhow::Error::from(e).context("read WAV samples")),
                None => break,
            }
        }
        if pcm.is_empty() {
            return Ok(());
        }
        let chunk = AudioChunk {
            capture_start_ms: fed * 1000 / IMPORT_SAMPLE_RATE as u64,
            pcm_data: pcm,
            sample_rate: IMPORT_SAMPLE_RATE,
            channels: 1,
        };
        fed += chunk.pcm_data.len() as u64;
        if tx.blocking_send(chunk).is_err() {
            anyhow::bail!("import session ended before the file was fully fed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(rate: u32, channels: u16, bits: u16, format: hound::SampleFormat) -> hound::WavSpec {
        hound::WavSpec { channels, sample_rate: rate, bits_per_sample: bits, sample_format: format }
    }

    #[test]
    fn accepts_the_app_recording_format() {
        assert!(ensure_import_format(&spec(16_000, 1, 16, hound::SampleFormat::Int)).is_ok());
    }

    #[test]
    fn rejects_a_wrong_sample_rate() {
        let err = ensure_import_format(&spec(44_100, 1, 16, hound::SampleFormat::Int)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "expected 16 kHz mono 16-bit PCM WAV, got 44100 Hz / 1 ch / 16-bit Int"
        );
    }

    #[test]
    fn rejects_a_multi_channel_file() {
        let err = ensure_import_format(&spec(16_000, 2, 16, hound::SampleFormat::Int)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "expected 16 kHz mono 16-bit PCM WAV, got 16000 Hz / 2 ch / 16-bit Int"
        );
    }

    #[test]
    fn rejects_a_non_16_bit_file() {
        let err = ensure_import_format(&spec(16_000, 1, 8, hound::SampleFormat::Int)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "expected 16 kHz mono 16-bit PCM WAV, got 16000 Hz / 1 ch / 8-bit Int"
        );
    }

    #[test]
    fn streams_the_file_in_bounded_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.wav");
        // 4000 samples = two full 1600-sample chunks and one 800-sample tail.
        let input: Vec<i16> = (0..4000).map(|i| (i as i16).wrapping_mul(7)).collect();
        let mut writer =
            hound::WavWriter::create(&path, spec(16_000, 1, 16, hound::SampleFormat::Int)).unwrap();
        for sample in &input {
            writer.write_sample(*sample).unwrap();
        }
        writer.finalize().unwrap();

        let reader = open_import_wav(&path).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        feed_import(reader, &tx).unwrap();
        drop(tx);

        let mut chunks = Vec::new();
        while let Ok(chunk) = rx.try_recv() {
            chunks.push(chunk);
        }
        assert_eq!(chunks.iter().map(|c| c.pcm_data.len()).collect::<Vec<_>>(), [1600, 1600, 800]);
        assert_eq!(chunks.iter().map(|c| c.capture_start_ms).collect::<Vec<_>>(), [0, 100, 200]);
        assert!(chunks.iter().all(|c| c.sample_rate == 16_000 && c.channels == 1));
        // The samples survive the round trip unchanged.
        let decoded: Vec<f32> = chunks.iter().flat_map(|c| c.pcm_data.iter().copied()).collect();
        assert_eq!(decoded.len(), input.len());
        for (got, want) in decoded.iter().zip(&input) {
            assert_eq!(*got, *want as f32 / i16::MAX as f32);
        }
    }

    #[test]
    fn a_bad_format_is_rejected_before_anything_is_fed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stereo.wav");
        let mut writer =
            hound::WavWriter::create(&path, spec(16_000, 2, 16, hound::SampleFormat::Int)).unwrap();
        for _ in 0..100 {
            writer.write_sample(0i16).unwrap();
        }
        writer.finalize().unwrap();

        let err = open_import_wav(&path).err().expect("a stereo file must be rejected");
        assert_eq!(
            err.to_string(),
            "expected 16 kHz mono 16-bit PCM WAV, got 16000 Hz / 2 ch / 16-bit Int"
        );
    }
}
