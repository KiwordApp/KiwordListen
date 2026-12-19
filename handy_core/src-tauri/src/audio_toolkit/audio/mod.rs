// Re-export all audio components
mod decode;
mod device;
mod external_session;
mod resampler;
mod sink;
mod utils;
mod visualizer;

pub use decode::decode_audio_file;
pub use device::{list_output_devices, output_device_name, OutputDeviceInfo};
pub use external_session::{
    next_session_id, ExternalAudioFrame, ExternalAudioSession, FailedSegment, PostProcessor,
    ReadySegment, SegmentTranscriber, SessionEvent, SessionId, SessionOptions, TrackId,
    TrackSegmenter, TranscribeError, TranscriptSegment, VadFactory,
};
pub use resampler::FrameResampler;
pub use sink::{
    AudioFrameCallback, CaptureSink, CaptureVad, CapturedAudio, LevelCallback, VadPolicy,
};
pub use utils::{read_wav_samples, save_wav_file, verify_wav_file};
pub use visualizer::AudioVisualiser;
