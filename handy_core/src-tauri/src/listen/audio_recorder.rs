//! Session audio recorder for kiword Listen.
//!
//! Owns one FLAC file per meeting and streams 16 kHz mono PCM into it from a
//! dedicated worker thread, so encoding never blocks the capture/mix path
//! (see design decision 2 of `add-listen-audio-replay`). Chunks are placed on
//! the session timeline by `capture_start_ms`; any gap between them is filled
//! with digital silence, so a byte offset in the file maps one-to-one onto the
//! transcript's session milliseconds and playback can seek to any segment.
//!
//! The worker owns the output file and encoder and stays alive across
//! pause/resume epochs, so one recording spans a whole session.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Context as _, Result};
use flacenc::bitsink::ByteSink;
use flacenc::component::{BitRepr, StreamInfo};
use flacenc::config;
use flacenc::constant::MIN_BLOCK_SIZE;
use flacenc::error::{Verified, Verify};
use flacenc::source::{Context as Md5Context, Fill, FrameBuf};

use crate::adapters::AudioChunk;
use crate::audio_toolkit::audio::FrameResampler;
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;

use super::mixer::{ms_to_sample, to_mono};

/// Recorder output sample rate: Whisper's working rate, so the file timeline
/// matches the one every segment timestamp is expressed on.
const RECORD_SAMPLE_RATE: u32 = WHISPER_SAMPLE_RATE;
const RECORD_CHANNELS: usize = 1;
const RECORD_BITS: usize = 16;

/// A capture gap wider than this (ms) is real (pause/resume, device hole) and
/// is padded with silence; smaller jitter is absorbed so a resampler's
/// constant latency never skews the timeline.
const GAP_RE_ANCHOR_MS: f64 = 250.0;

/// Resampler frame size for device-native input (only the single-track path
/// needs it; mixed sessions already arrive at 16 kHz mono).
const RESAMPLER_FRAME_DURATION: Duration = Duration::from_millis(30);

/// Zero-fill batch size while padding a gap, capping scratch memory.
const PAD_BATCH: usize = 4096;

const FLAC_MAGIC: &[u8; 4] = b"fLaC";
/// STREAMINFO is metadata block type 0 and, being the only metadata block, is
/// flagged last (`0x80`).
const STREAMINFO_BLOCK_HEADER: [u8; 4] = [0x80, 0x00, 0x00, 0x22];
/// Serialized STREAMINFO payload is a fixed 272 bits = 34 bytes.
const STREAMINFO_BYTES: usize = 34;
/// Payload offset in the file: 4 magic bytes + 4 block-header bytes.
const STREAMINFO_OFFSET: u64 = 8;

/// Outcome of a finished recording, measured on the session timeline.
pub(crate) struct RecordingSummary {
    /// Total samples written, gaps included (16 kHz mono).
    pub samples: u64,
    /// Size of the finished FLAC file in bytes.
    pub bytes: u64,
}

/// Codec parameters every recording this module writes has; the storage row
/// keeps them so the file stays self-describing next to its metadata.
pub(crate) fn codec_params() -> (u32, u32) {
    (RECORD_SAMPLE_RATE, RECORD_CHANNELS as u32)
}

impl RecordingSummary {
    /// Recording length on the session timeline.
    pub fn duration_ms(&self) -> u64 {
        self.samples * 1000 / RECORD_SAMPLE_RATE as u64
    }
}

/// Handle to a running recorder. The session keeps one per session and pushes
/// every mixed (16 kHz mono) chunk to it; pause/resume epochs share it. The
/// sender and the worker handle sit behind a mutex so the handle can be cloned
/// into each epoch's pump tasks while `finish`/`discard` stay a `&self` call
/// the session can make once the epochs are gone.
pub(crate) struct AudioRecorder {
    path: PathBuf,
    tx: Mutex<Option<Sender<AudioChunk>>>,
    worker: Mutex<Option<JoinHandle<Result<RecordingSummary>>>>,
}

impl AudioRecorder {
    /// Create the output file (writing a placeholder STREAMINFO) and start the
    /// encoder thread. The recorder is only created when the `save_recordings`
    /// setting is on.
    pub(crate) fn spawn(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create recording dir {}", parent.display()))?;
        }
        let mut file = File::create(path)
            .with_context(|| format!("create recording file {}", path.display()))?;
        let stream_info = new_stream_info()?;
        write_prefix(&mut file, &stream_info)?;

        let (tx, rx) = channel();
        let worker = std::thread::Builder::new()
            .name("listen-audio-recorder".into())
            .spawn(move || run(file, rx))
            .with_context(|| format!("spawn recorder for {}", path.display()))?;

        Ok(Self {
            path: path.to_path_buf(),
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(worker)),
        })
    }

    /// The file the recording is written to.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Offer one capture chunk to the recorder. Never blocks and never drops:
    /// audio is buffered until the encoder thread catches up, so a burst of
    /// chunks (e.g. a downstream backpressure stall draining at once) cannot
    /// punch holes in the recording. The encoder runs far faster than
    /// realtime, so the backlog stays near zero.
    pub(crate) fn push(&self, chunk: &AudioChunk) {
        let guard = self.tx.lock().expect("recorder sender poisoned");
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(chunk.clone());
        }
    }

    /// Stop the encoder thread and finalize the file. `Ok(None)` means no audio
    /// was ever captured (the empty file is removed). On failure the partial
    /// file is removed and the error is returned.
    pub(crate) fn finish(&self) -> Result<Option<RecordingSummary>> {
        drop(self.tx.lock().expect("recorder sender poisoned").take());
        let worker = self.worker.lock().expect("recorder worker poisoned").take();
        let Some(worker) = worker else {
            return Ok(None);
        };
        match worker
            .join()
            .map_err(|_| anyhow!("audio recorder thread panicked"))?
        {
            Ok(summary) if summary.samples > 0 => Ok(Some(summary)),
            Ok(_) => {
                let _ = std::fs::remove_file(&self.path);
                Ok(None)
            }
            Err(err) => {
                let _ = std::fs::remove_file(&self.path);
                Err(err)
            }
        }
    }

    /// Abandon the recording (session cancelled): stop the thread and remove
    /// the partial file.
    pub(crate) fn discard(&self) {
        drop(self.tx.lock().expect("recorder sender poisoned").take());
        let worker = self.worker.lock().expect("recorder worker poisoned").take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Worker entry point: drain the queue, then finalize.
fn run(file: File, rx: Receiver<AudioChunk>) -> Result<RecordingSummary> {
    let mut worker = RecorderWorker::new(file)?;
    while let Ok(chunk) = rx.recv() {
        worker.on_chunk(&chunk)?;
    }
    worker.finish()
}

/// Owns the output file, the FLAC encoder state, and the write cursor.
struct RecorderWorker {
    file: File,
    config: Verified<config::Encoder>,
    block_size: usize,
    stream_info: StreamInfo,
    md5: Md5Context,
    frame_number: usize,
    /// Samples accepted but not yet forming a whole frame.
    pending: Vec<i32>,
    /// Total samples appended (pending included); the file cursor.
    written: u64,
    anchored: bool,
    /// Capture stamp (ms) the next appended sample belongs to.
    next_ms: f64,
    resampler: Option<(u32, FrameResampler)>,
}

impl RecorderWorker {
    fn new(file: File) -> Result<Self> {
        let config = config::Encoder::default()
            .into_verified()
            .map_err(|(_, err)| anyhow!("invalid FLAC encoder config: {err}"))?;
        let block_size = config.block_size;
        Ok(Self {
            file,
            config,
            block_size,
            stream_info: new_stream_info()?,
            md5: Md5Context::new(RECORD_BITS, RECORD_CHANNELS),
            frame_number: 0,
            pending: Vec::new(),
            written: 0,
            anchored: false,
            next_ms: 0.0,
            resampler: None,
        })
    }

    fn on_chunk(&mut self, chunk: &AudioChunk) -> Result<()> {
        if chunk.pcm_data.is_empty() || chunk.sample_rate == 0 || chunk.channels == 0 {
            return Ok(());
        }
        let frames = chunk.pcm_data.len() / chunk.channels as usize;
        if frames == 0 {
            return Ok(());
        }
        let stamp = chunk.capture_start_ms as f64;
        let duration_ms = frames as f64 * 1000.0 / chunk.sample_rate as f64;

        // Anchor on the first chunk and re-anchor only on a real gap, so a
        // resampler's constant latency never skews the timeline.
        if !self.anchored || stamp > self.next_ms + GAP_RE_ANCHOR_MS {
            self.pad_to(ms_to_sample(chunk.capture_start_ms))?;
            self.next_ms = stamp;
            self.anchored = true;
        }

        let samples = self.normalize(chunk);
        if !samples.is_empty() {
            self.push_samples(&samples)?;
        }
        self.next_ms += duration_ms;
        Ok(())
    }

    /// Downmix to mono and, for device-native input, resample to 16 kHz. The
    /// mixed path already arrives at 16 kHz mono and passes through untouched.
    fn normalize(&mut self, chunk: &AudioChunk) -> Vec<f32> {
        let mono = to_mono(&chunk.pcm_data, chunk.channels);
        if chunk.sample_rate == RECORD_SAMPLE_RATE {
            return mono;
        }
        if self
            .resampler
            .as_ref()
            .map_or(true, |(rate, _)| *rate != chunk.sample_rate)
        {
            self.resampler = Some((
                chunk.sample_rate,
                FrameResampler::new(
                    chunk.sample_rate as usize,
                    RECORD_SAMPLE_RATE as usize,
                    RESAMPLER_FRAME_DURATION,
                ),
            ));
        }
        let mut out = Vec::new();
        if let Some((_, resampler)) = self.resampler.as_mut() {
            resampler.push(&mono, |samples| out.extend_from_slice(samples));
        }
        out
    }

    /// Pad with digital silence up to `target` samples (no-op when already
    /// past it).
    fn pad_to(&mut self, target: u64) -> Result<()> {
        let mut remaining = target.saturating_sub(self.written);
        let zeros = [0.0f32; PAD_BATCH];
        while remaining > 0 {
            let take = remaining.min(PAD_BATCH as u64) as usize;
            self.push_samples(&zeros[..take])?;
            remaining -= take as u64;
        }
        Ok(())
    }

    /// Append samples to the timeline, encoding every whole frame they close.
    fn push_samples(&mut self, samples: &[f32]) -> Result<()> {
        self.written += samples.len() as u64;
        self.pending
            .extend(samples.iter().map(|&sample| f32_to_i16(sample)));
        while self.pending.len() >= self.block_size {
            let block: Vec<i32> = self.pending.drain(..self.block_size).collect();
            self.encode_block(&block)?;
        }
        Ok(())
    }

    fn encode_block(&mut self, samples: &[i32]) -> Result<()> {
        let mut framebuf = FrameBuf::with_size(RECORD_CHANNELS, samples.len())
            .map_err(|err| anyhow!("init FLAC frame buffer: {err}"))?;
        framebuf
            .fill_interleaved(samples)
            .map_err(|err| anyhow!("fill FLAC frame buffer: {err}"))?;
        let frame = flacenc::encode_fixed_size_frame(
            &self.config,
            &framebuf,
            self.frame_number,
            &self.stream_info,
        )
        .map_err(|err| anyhow!("encode FLAC frame: {err}"))?;
        self.frame_number += 1;
        // Keep STREAMINFO's block/frame-size statistics and sample count current.
        self.stream_info.update_frame_info(&frame);
        self.md5
            .fill_interleaved(samples)
            .map_err(|err| anyhow!("hash FLAC samples: {err}"))?;

        let mut sink = ByteSink::new();
        frame
            .write(&mut sink)
            .map_err(|err| anyhow!("serialize FLAC frame: {err}"))?;
        self.file
            .write_all(sink.as_slice())
            .context("write FLAC frame")?;
        Ok(())
    }

    /// Encode the trailing partial frame and rewrite STREAMINFO with the final
    /// totals and MD5.
    fn finish(mut self) -> Result<RecordingSummary> {
        if !self.pending.is_empty() {
            let mut tail = std::mem::take(&mut self.pending);
            if tail.len() < MIN_BLOCK_SIZE {
                // A frame shorter than the format's minimum: pad with silence
                // (under 2 ms) so the final frame stays valid.
                self.written += (MIN_BLOCK_SIZE - tail.len()) as u64;
                tail.resize(MIN_BLOCK_SIZE, 0);
            }
            self.encode_block(&tail)?;
        }
        if self.frame_number == 0 {
            return Ok(RecordingSummary {
                samples: 0,
                bytes: 0,
            });
        }

        self.stream_info.set_md5_digest(&self.md5.md5_digest());
        let mut sink = ByteSink::new();
        self.stream_info
            .write(&mut sink)
            .map_err(|err| anyhow!("serialize STREAMINFO: {err}"))?;
        self.file
            .seek(SeekFrom::Start(STREAMINFO_OFFSET))
            .context("seek to STREAMINFO")?;
        self.file
            .write_all(sink.as_slice())
            .context("rewrite STREAMINFO")?;
        self.file.sync_all().context("sync recording file")?;

        let bytes = self.file.metadata().context("read recording size")?.len();
        Ok(RecordingSummary {
            samples: self.written,
            bytes,
        })
    }
}

/// A fresh 16 kHz mono / 16-bit STREAMINFO.
fn new_stream_info() -> Result<StreamInfo> {
    StreamInfo::new(RECORD_SAMPLE_RATE as usize, RECORD_CHANNELS, RECORD_BITS)
        .map_err(|err| anyhow!("invalid STREAMINFO: {err}"))
}

/// Write the "fLaC" marker, the STREAMINFO block header, and a placeholder
/// payload; frames are appended after this 42-byte prefix and the payload is
/// rewritten in place at `finish`.
fn write_prefix(file: &mut File, stream_info: &StreamInfo) -> Result<()> {
    let mut sink = ByteSink::new();
    stream_info
        .write(&mut sink)
        .map_err(|err| anyhow!("serialize STREAMINFO: {err}"))?;
    let payload = sink.as_slice();
    if payload.len() != STREAMINFO_BYTES {
        return Err(anyhow!(
            "unexpected STREAMINFO size {} (expected {STREAMINFO_BYTES})",
            payload.len()
        ));
    }
    file.write_all(FLAC_MAGIC).context("write FLAC magic")?;
    file.write_all(&STREAMINFO_BLOCK_HEADER)
        .context("write STREAMINFO header")?;
    file.write_all(payload).context("write STREAMINFO payload")?;
    Ok(())
}

/// Quantize one f32 sample to the 16-bit range FLAC verifies against.
fn f32_to_i16(sample: f32) -> i32 {
    (sample * 32767.0).round().clamp(-32768.0, 32767.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn chunk_at(start_ms: u64, samples: usize) -> AudioChunk {
        AudioChunk {
            capture_start_ms: start_ms,
            pcm_data: vec![0.25; samples],
            sample_rate: RECORD_SAMPLE_RATE,
            channels: 1,
        }
    }

    #[test]
    fn burst_of_chunks_is_never_dropped() {
        // A downstream stall (slow pipeline, side-tap backpressure) lets the
        // capture channels fill and drain as one burst. Every chunk must still
        // land in the file: dropping any would punch a silence hole that
        // playback hears as a stutter/skip.
        let dir = tempdir().unwrap();
        let path = dir.path().join("meeting-burst.flac");
        let recorder = AudioRecorder::spawn(&path).unwrap();

        let chunks = 2_000u64;
        for i in 0..chunks {
            recorder.push(&chunk_at(i * 100, 1600));
        }

        let summary = recorder.finish().unwrap().expect("audio written");
        assert_eq!(summary.samples, chunks * 1600);
    }

    #[test]
    fn gap_is_padded_on_the_session_timeline() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("meeting-1.flac");
        let recorder = AudioRecorder::spawn(&path).unwrap();
        recorder.push(&chunk_at(0, 480)); // 0..30 ms
        recorder.push(&chunk_at(1_000, 480)); // 1000..1030 ms

        let summary = recorder.finish().unwrap().expect("audio written");
        // 1000 ms of silence bridging the gap, then the second chunk.
        assert_eq!(summary.samples, ms_to_sample(1_000) + 480);
        assert_eq!(summary.duration_ms(), 1_030);
        assert!(summary.bytes > 0);

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], FLAC_MAGIC);
    }

    #[test]
    fn contiguous_chunks_append_without_padding() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("meeting-2.flac");
        let recorder = AudioRecorder::spawn(&path).unwrap();
        for i in 0..8u64 {
            recorder.push(&chunk_at(i * 30, 480));
        }

        let summary = recorder.finish().unwrap().expect("audio written");
        assert_eq!(summary.samples, 8 * 480);
    }

    #[test]
    fn no_audio_leaves_nothing_behind() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("meeting-3.flac");
        let recorder = AudioRecorder::spawn(&path).unwrap();

        assert!(recorder.finish().unwrap().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn discard_removes_the_partial_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("meeting-4.flac");
        let recorder = AudioRecorder::spawn(&path).unwrap();
        recorder.push(&chunk_at(0, 480));

        recorder.discard();
        assert!(!path.exists());
    }
}
