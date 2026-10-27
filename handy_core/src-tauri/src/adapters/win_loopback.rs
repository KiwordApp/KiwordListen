// Windows-only capture implementations of `AudioCaptureEngine`.
//
// Process loopback remote track: opens a virtual audio device bound to a
// target process tree via `ActivateAudioInterfaceAsync` +
// `AUDIOCLIENT_ACTIVATION_PARAMS`, and drains event-driven packets on a
// worker thread. Microphone local track: opens the default input device with
// cpal and drains an SPSC sample ring on a worker thread. Both paths emit
// channel layout, stamped on the shared session timeline (device-local
// counters stay private and are calibrated at each epoch's first frame).
// Resampling, VAD, and transcription live downstream in the audio session.
//
// Process loopback cannot hear Communications-category render streams (new
// Teams call audio), so a monitor thread compares the loopback output with
// the target tree's session meters and reports a meeting app it cannot
// hear (`listen::loopback_silence`); the capture scope never widens.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use async_trait::async_trait;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SizedSample};
use rtrb::{Consumer, RingBuffer};
use tokio::sync::{mpsc, Mutex};
use windows::core::{implement, Interface, PCWSTR, Ref};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eRender, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IAgileObject, IAgileObject_Impl, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    CreateEventExW, SetEvent, WaitForSingleObject, CREATE_EVENT, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::System::Variant::VT_BLOB;

use super::win_audio_probe::descendant_pids;
use super::{AudioCaptureEngine, AudioChunk};
use crate::listen::loopback_silence::{
    ListenLoopbackSilentEvent, LoopbackSilenceDetector, LoopbackWindow,
};

/// Capture format requested from the virtual loopback device. The process
/// loopback API requires an explicit format; 48 kHz stereo f32 is the safest
/// shared-mode pair and matches what desktop apps typically mix internally.
const CAPTURE_SAMPLE_RATE: u32 = 48000;
const CAPTURE_CHANNELS: u16 = 2;
/// `WAVE_FORMAT_IEEE_FLOAT`.
const WAVE_FORMAT_FLOAT: u16 = 3;
/// Poll interval when no packet event fires; bounds stop() latency.
const STOP_POLL_MS: u32 = 200;
/// Upper bound for the async interface activation handshake.
const ACTIVATION_TIMEOUT_MS: u32 = 10_000;
/// Mic ring capacity in seconds; absorbs consumer stalls without latency.
const MIC_RING_SECONDS: usize = 2;
/// Mic consumer poll interval when the ring is empty; bounds stop() latency.
const MIC_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Max mic samples drained per consumer iteration (~50 ms worth).
const MIC_DRAIN_MS: u32 = 50;
/// Access mask for the event handles: `SetEvent` requires
/// `EVENT_MODIFY_STATE`, `WaitForSingleObject` requires `SYNCHRONIZE`.
/// Passing 0 (no access) makes every wait fail with WAIT_FAILED.
const EVENT_ACCESS: u32 = EVENT_MODIFY_STATE.0 | SYNCHRONIZATION_SYNCHRONIZE.0;
/// Silence monitor meter sampling period and observation window.
const MONITOR_SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
const MONITOR_WINDOW: Duration = Duration::from_secs(1);

/// Receives the "meeting app audio is invisible" notice (the app
/// broadcasts it to the UI).
pub type SilenceSink = Arc<dyn Fn(ListenLoopbackSilentEvent) + Send + Sync>;

/// Signalled by COM when `ActivateAudioInterfaceAsync` completes. The handle
/// is stored as `isize` so the COM wrapper stays `Send + Sync`.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ActivationHandler {
    done_event: isize,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _activateoperation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        unsafe {
            let _ = SetEvent(HANDLE(self.done_event as *mut _));
        }
        Ok(())
    }
}

// Marker interface: no methods to implement, but the macro still requires the
// (empty) `_Impl` impl to build the vtable.
impl IAgileObject_Impl for ActivationHandler_Impl {}

/// Session-relative clock shared by every capture track of one engine.
///
/// Capture workers keep their device-local sample counters private and map
/// them onto this one monotonic clock at emission. `begin_epoch` returns the
/// offset for a freshly started device counter: the first live frame of the
/// first track anchors the origin at zero; later starts (the second track,
/// or a restart after pause/resume) read the current session timestamp so
/// restarted counters continue on the session timeline. Between calibration
/// points device time derives from the sample counter itself, so no
/// monotonic-clock read error accumulates within an epoch (drift stays
/// bounded; the mixer re-anchors gradually if a track ever strays).
#[derive(Default)]
struct SessionClock {
    origin: StdMutex<Option<Instant>>,
}

impl SessionClock {
    /// Session-relative timestamp for the first live frame of a (re)started
    /// track. The first call after `begin_session` anchors the clock at zero.
    fn begin_epoch(&self) -> u64 {
        let mut origin = self.origin.lock().expect("session clock poisoned");
        match *origin {
            Some(start) => start.elapsed().as_millis() as u64,
            None => {
                *origin = Some(Instant::now());
                0
            }
        }
    }

    /// Starts a new session timeline: the next epoch anchors at zero again.
    fn begin_session(&self) {
        *self.origin.lock().expect("session clock poisoned") = None;
    }
}

/// One live loopback capture. Handles are kept as `isize` because raw
/// `HANDLE` is not `Send`.
struct ActiveSession {
    stop: Arc<AtomicBool>,
    /// Packet event handed to WASAPI; also used to wake the wait loop on stop.
    packet_event: isize,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Silence monitor; `None` if its thread could not be spawned.
    monitor: Option<std::thread::JoinHandle<()>>,
}

/// What a loopback worker delivered since its monitor's last window.
#[derive(Default)]
struct LoopbackActivity {
    frames: AtomicU64,
    /// Whether any of those frames carried a non-zero sample.
    heard: AtomicBool,
}

/// One live microphone capture.
struct MicSession {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

pub struct WinCaptureEngine {
    /// One session-relative timeline shared by the loopback and mic tracks.
    clock: Arc<SessionClock>,
    loopback: Mutex<Option<ActiveSession>>,
    mic: Mutex<Option<MicSession>>,
    /// Receives silent-loopback notices; `None` when nobody listens.
    silence_sink: Option<SilenceSink>,
}

impl WinCaptureEngine {
    pub fn new() -> Self {
        Self {
            clock: Arc::new(SessionClock::default()),
            loopback: Mutex::new(None),
            mic: Mutex::new(None),
            silence_sink: None,
        }
    }

    /// Report a meeting app whose audio process loopback cannot hear.
    pub fn with_silence_sink(mut self, sink: SilenceSink) -> Self {
        self.silence_sink = Some(sink);
        self
    }
}

#[async_trait]
impl AudioCaptureEngine for WinCaptureEngine {
    fn begin_session(&self) {
        self.clock.begin_session();
    }

    async fn start_process_capture(
        &self,
        process_id: u32,
        tx: mpsc::Sender<AudioChunk>,
    ) -> anyhow::Result<()> {
        // tokio::sync::Mutex: the guard is intentionally held across the
        // activation await below, so the async-aware mutex is required.
        let mut slot = self.loopback.lock().await;
        if slot.is_some() {
            bail!("a loopback capture session is already running");
        }

        let stop = Arc::new(AtomicBool::new(false));
        // Worker reports either the packet-event handle or the setup failure.
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<anyhow::Result<isize>>();

        let activity = Arc::new(LoopbackActivity::default());
        let stop_for_worker = stop.clone();
        let clock_for_worker = Arc::clone(&self.clock);
        let activity_for_worker = Arc::clone(&activity);
        let worker = std::thread::Builder::new()
            .name("listen-loopback-capture".into())
            .spawn(move || unsafe {
                capture_worker(
                    process_id,
                    stop_for_worker,
                    tx,
                    ready_tx,
                    clock_for_worker,
                    activity_for_worker,
                );
            })
            .map_err(|e| anyhow!("failed to spawn loopback worker: {e}"))?;

        // The worker sends as soon as activation settles (success or failure).
        let packet_event = ready_rx
            .await
            .map_err(|_| anyhow!("loopback worker died before activation finished"))??;

        // Best effort: without the monitor a silent capture just goes unreported.
        let stop_for_monitor = stop.clone();
        let sink = self.silence_sink.clone();
        let monitor = std::thread::Builder::new()
            .name("listen-loopback-monitor".into())
            .spawn(move || silence_monitor(process_id, activity, stop_for_monitor, sink))
            .map_err(|e| log::warn!("loopback silence monitor unavailable: {e}"))
            .ok();

        *slot = Some(ActiveSession {
            stop,
            packet_event,
            worker: Some(worker),
            monitor,
        });
        Ok(())
    }

    async fn start_mic_capture(&self, tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()> {
        let mut slot = self.mic.lock().await;
        if slot.is_some() {
            bail!("a microphone capture session is already running");
        }

        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<anyhow::Result<()>>();

        let stop_for_worker = stop.clone();
        let clock_for_worker = Arc::clone(&self.clock);
        let worker = std::thread::Builder::new()
            .name("listen-mic-capture".into())
            .spawn(move || mic_worker(stop_for_worker, tx, ready_tx, clock_for_worker))
            .map_err(|e| anyhow!("failed to spawn mic worker: {e}"))?;

        // The worker replies as soon as the input stream is playing.
        ready_rx
            .await
            .map_err(|_| anyhow!("mic worker died before the stream started"))??;

        *slot = Some(MicSession {
            stop,
            worker: Some(worker),
        });
        Ok(())
    }

    async fn stop(&self) -> anyhow::Result<()> {
        // Loopback session: signal and wake the event-driven wait loop.
        if let Some(session) = self.loopback.lock().await.take() {
            session.stop.store(true, Ordering::Relaxed);
            // Wake the wait loop so it observes the stop flag promptly.
            unsafe {
                let _ = SetEvent(HANDLE(session.packet_event as *mut _));
            }
            if let Some(worker) = session.worker {
                // Joining can take up to one poll interval; stay off the
                // async runtime threads while blocking.
                let _ = tokio::task::spawn_blocking(move || worker.join()).await;
            }
            if let Some(monitor) = session.monitor {
                let _ = tokio::task::spawn_blocking(move || monitor.join()).await;
            }
        }
        // Mic session: signal; the worker polls the flag every MIC_POLL_INTERVAL.
        if let Some(session) = self.mic.lock().await.take() {
            session.stop.store(true, Ordering::Relaxed);
            if let Some(worker) = session.worker {
                let _ = tokio::task::spawn_blocking(move || worker.join()).await;
            }
        }
        Ok(())
    }
}

/// Runs on a dedicated OS thread: COM setup, interface activation, then the
/// event-driven capture loop until `stop` is set or the channel closes.
/// Sends exactly one message on `ready_tx`: `Ok(packet_event)` once capture
/// is running, or `Err` on any setup failure.
unsafe fn capture_worker(
    process_id: u32,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<AudioChunk>,
    ready_tx: tokio::sync::oneshot::Sender<anyhow::Result<isize>>,
    clock: Arc<SessionClock>,
    activity: Arc<LoopbackActivity>,
) {
    match capture_activate(process_id) {
        Ok((client, capture, packet_event)) => {
            // Capture is live: hand the packet event back so stop() can wake
            // us, then drain packets until stop.
            let _ = ready_tx.send(Ok(packet_event.0 as isize));
            run_capture_loop(&capture, &packet_event, &stop, &clock, &tx, &activity);
            let _ = client.Stop();
            let _ = CloseHandle(packet_event);
        }
        Err(e) => {
            let _ = ready_tx.send(Err(e));
        }
    }
}

/// COM setup, virtual-device activation, and WASAPI configuration up to and
/// including `IAudioClient::Start`. On success the loopback session is live.
unsafe fn capture_activate(
    process_id: u32,
) -> anyhow::Result<(IAudioClient, IAudioCaptureClient, HANDLE)> {
    // MTA is required for the loopback activation path; other results
    // (S_FALSE, RPC_E_CHANGED_MODE) mean COM is already usable on this thread.
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            // NOTE: bindgen lists TargetProcessId before the mode field.
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process_id,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    // Wrap the params in a VT_BLOB PROPVARIANT as the activation payload.
    // NOTE: PROPVARIANT implements Drop (PropVariantClear), which would
    // CoTaskMemFree the stack pointer we store in blob.pBlobData and corrupt
    // the heap. The blob is a plain POD view over `params`, so the wrapper is
    // deliberately leaked via ManuallyDrop, matching the official C++ sample
    // where the PROPVARIANT is a plain stack struct.
    let mut prop = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    let anon = &mut prop.Anonymous.Anonymous;
    anon.vt = VT_BLOB;
    anon.Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
    anon.Anonymous.blob.pBlobData = &params as *const AUDIOCLIENT_ACTIVATION_PARAMS as *mut u8;

    // One-shot signal that the async activation has settled.
    let activation_done = CreateEventExW(None, PCWSTR::null(), CREATE_EVENT(0), EVENT_ACCESS)
        .map_err(|e| anyhow!("CreateEventExW (activation) failed: {e}"))?;
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        done_event: activation_done.0 as isize,
    }
    .into();

    let operation = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&*prop),
        &handler,
    )
    .map_err(|e| anyhow!("ActivateAudioInterfaceAsync failed: {e}"))?;

    let wait = WaitForSingleObject(activation_done, ACTIVATION_TIMEOUT_MS);
    if wait != WAIT_OBJECT_0 {
        bail!(
            "loopback activation did not complete within {ACTIVATION_TIMEOUT_MS} ms (wait={wait:?})"
        );
    }

    let mut hr = windows::core::HRESULT(0);
    let mut unk: Option<windows::core::IUnknown> = None;
    operation
        .GetActivateResult(&mut hr, &mut unk)
        .map_err(|e| anyhow!("GetActivateResult failed: {e}"))?;
    hr.ok().map_err(|e| anyhow!("activation failed: {e}"))?;
    let client: IAudioClient = unk
        .ok_or_else(|| anyhow!("activation returned no interface"))?
        .cast()
        .map_err(|e| anyhow!("activated interface is not IAudioClient: {e}"))?;

    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_FLOAT,
        nChannels: CAPTURE_CHANNELS,
        nSamplesPerSec: CAPTURE_SAMPLE_RATE,
        nAvgBytesPerSec: CAPTURE_SAMPLE_RATE * CAPTURE_CHANNELS as u32 * 4,
        nBlockAlign: CAPTURE_CHANNELS * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };

    client
        .Initialize(
            windows::Win32::Media::Audio::AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            &format,
            None,
        )
        .map_err(|e| anyhow!("IAudioClient::Initialize failed: {e}"))?;

    let packet_event = CreateEventExW(None, PCWSTR::null(), CREATE_EVENT(0), EVENT_ACCESS)
        .map_err(|e| anyhow!("CreateEventExW (packets) failed: {e}"))?;
    client
        .SetEventHandle(packet_event)
        .map_err(|e| anyhow!("SetEventHandle failed: {e}"))?;

    let capture: IAudioCaptureClient = client
        .GetService()
        .map_err(|e| anyhow!("GetService(IAudioCaptureClient) failed: {e}"))?;

    client
        .Start()
        .map_err(|e| anyhow!("IAudioClient::Start failed: {e}"))?;

    Ok((client, capture, packet_event))
}

/// Session-relative start time of the frame at `captured_frames` within its
/// capture epoch. Pure mapping so tests can exercise the contract without a
/// device: device time derives from the private sample counter, the offset
/// comes from the session-clock calibration at the epoch's first frame.
fn frame_start_ms(epoch_offset_ms: u64, captured_frames: u64, sample_rate: u32) -> u64 {
    epoch_offset_ms + captured_frames * 1000 / sample_rate as u64
}

/// Send one raw capture frame downstream, stamped on the session timeline.
/// Returns false when the consumer is gone (session torn down).
fn emit_frame(
    epoch_offset_ms: u64,
    captured_frames: &mut u64,
    pcm: &[f32],
    sample_rate: u32,
    channels: u16,
    tx: &mpsc::Sender<AudioChunk>,
) -> bool {
    let capture_start_ms = frame_start_ms(epoch_offset_ms, *captured_frames, sample_rate);
    *captured_frames += (pcm.len() / channels as usize) as u64;
    let chunk = AudioChunk {
        capture_start_ms,
        pcm_data: pcm.to_vec(),
        sample_rate,
        channels,
    };
    tx.blocking_send(chunk).is_ok()
}

/// Drains WASAPI packets until `stop` is set or the consumer channel closes.
/// Emits raw packets untouched (native rate and channel layout).
unsafe fn run_capture_loop(
    capture: &IAudioCaptureClient,
    packet_event: &HANDLE,
    stop: &Arc<AtomicBool>,
    clock: &SessionClock,
    tx: &mpsc::Sender<AudioChunk>,
    activity: &LoopbackActivity,
) {
    // Capture epoch: the device-local frame counter stays private to this
    // worker and is calibrated against the session clock when the first live
    // frame arrives (design: per-track startup calibration).
    let mut epoch_offset_ms: Option<u64> = None;
    let mut captured_frames: u64 = 0;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let wait = WaitForSingleObject(*packet_event, STOP_POLL_MS);
        if wait != WAIT_OBJECT_0 {
            continue; // timeout or abandoned; re-check the stop flag
        }

        loop {
            let Ok(packet_frames) = capture.GetNextPacketSize() else {
                return; // capture client broke; stop silently
            };
            if packet_frames == 0 {
                break;
            }

            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            if capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                return;
            }

            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let samples: Vec<f32> = if silent {
                vec![0.0; frames as usize * CAPTURE_CHANNELS as usize]
            } else {
                std::slice::from_raw_parts(
                    data as *const f32,
                    frames as usize * CAPTURE_CHANNELS as usize,
                )
                .to_vec()
            };
            let _ = capture.ReleaseBuffer(frames);

            // Silence monitor input.
            activity.frames.fetch_add(frames as u64, Ordering::Relaxed);
            if samples.iter().any(|s| *s != 0.0) {
                activity.heard.store(true, Ordering::Relaxed);
            }

            // Raw contract: forward the packet untouched; the session owns
            // resampling and endpointing.
            let offset = *epoch_offset_ms.get_or_insert_with(|| clock.begin_epoch());
            if !emit_frame(
                offset,
                &mut captured_frames,
                &samples,
                CAPTURE_SAMPLE_RATE,
                CAPTURE_CHANNELS,
                tx,
            ) {
                return; // Consumer gone; session is shutting down.
            }
        }
    }
}

/// Peak meters of the target tree's active render sessions on every active
/// render endpoint. Any failure just yields fewer meters.
unsafe fn target_session_meters(root_pid: u32) -> Vec<IAudioMeterInformation> {
    let tree = descendant_pids(root_pid);
    let mut meters = Vec::new();
    let Ok(enumerator) =
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    else {
        return meters;
    };
    let Ok(devices) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
        return meters;
    };
    for i in 0..devices.GetCount().unwrap_or(0) {
        let Ok(device) = devices.Item(i) else {
            continue;
        };
        let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
            continue;
        };
        let Ok(sessions) = manager.GetSessionEnumerator() else {
            continue;
        };
        for k in 0..sessions.GetCount().unwrap_or(0) {
            let Ok(control) = sessions.GetSession(k) else {
                continue;
            };
            if control
                .GetState()
                .map_or(true, |state| state != AudioSessionStateActive)
            {
                continue;
            }
            let Ok(pid) = control
                .cast::<IAudioSessionControl2>()
                .and_then(|control2| control2.GetProcessId())
            else {
                continue;
            };
            if tree.contains(&pid) {
                if let Ok(meter) = control.cast::<IAudioMeterInformation>() {
                    meters.push(meter);
                }
            }
        }
    }
    meters
}

/// Silence monitor thread: once per window, compares what the loopback
/// track delivered with how loud the target tree's render sessions were,
/// and reports (once) a meeting app whose audio the capture cannot hear.
/// Meter failures only mean "nothing audible", which never reports.
fn silence_monitor(
    process_id: u32,
    activity: Arc<LoopbackActivity>,
    stop: Arc<AtomicBool>,
    sink: Option<SilenceSink>,
) {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut detector = LoopbackSilenceDetector::default();
    let mut windows_seen: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        // Re-enumerated every window: the call's media process and its
        // sessions may only appear after capture started.
        let meters = unsafe { target_session_meters(process_id) };
        let mut target_peak = 0.0f32;
        let window_end = Instant::now() + MONITOR_WINDOW;
        while Instant::now() < window_end {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            for meter in &meters {
                if let Ok(value) = unsafe { meter.GetPeakValue() } {
                    target_peak = target_peak.max(value);
                }
            }
            std::thread::sleep(MONITOR_SAMPLE_INTERVAL);
        }
        let window = LoopbackWindow {
            captured_frames: activity.frames.swap(0, Ordering::Relaxed),
            heard_audio: activity.heard.swap(false, Ordering::Relaxed),
            target_peak,
        };
        windows_seen += 1;
        if windows_seen % 5 == 0 {
            log::debug!("listen loopback monitor: pid={process_id} {window:?}");
        }
        if detector.observe(&window) {
            log::warn!(
                "listen loopback: pid {process_id} is playing audio (session peak {:.2}) but \
                 process loopback delivers only digital zero; Communications-category streams \
                 such as Teams calls are invisible to process loopback, so the far end is not \
                 transcribed",
                window.target_peak
            );
            if let Some(sink) = &sink {
                sink(ListenLoopbackSilentEvent { process_id });
            }
            return; // one notice per capture
        }
    }
}

/// Runs on a dedicated OS thread: opens the default input device, then drains
/// the sample ring into raw capture frames until `stop` is set or the channel
/// closes. Sends exactly one message on `ready_tx`.
fn mic_worker(
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<AudioChunk>,
    ready_tx: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
    clock: Arc<SessionClock>,
) {
    match mic_activate() {
        Ok((stream, mut consumer, in_rate, channels)) => {
            let _ = ready_tx.send(Ok(()));
            run_mic_loop(&mut consumer, in_rate, channels, &stop, &clock, &tx);
            // `stream` is still alive here; dropping it releases the input device.
            drop(stream);
        }
        Err(e) => {
            let _ = ready_tx.send(Err(e));
        }
    }
}

/// Opens the default input device at its native rate and starts the stream.
/// Returns the live stream (kept alive by the caller), the sample consumer,
/// and the device's actual sample rate and channel count.
fn mic_activate() -> anyhow::Result<(cpal::Stream, Consumer<f32>, u32, u16)> {
    // The MMDevice/Endpoint APIs used by cpal's WASAPI backend live in COM;
    // unlike the loopback worker (which explicitly initializes MTA before
    // `ActivateAudioInterfaceAsync`), the mic worker thread is brand-new and
    // COM is uninitialized. A missing `CoInitializeEx` makes cpal's internal
    // `IMMDeviceEnumerator` activation fail with CO_E_NOTINITIALIZED, which
    // surfaces to the user as the baffling "no default input device found"
    // even when a perfectly good mic is plugged in. MTA here matches what
    // cpal uses internally and is idempotent (double-init returns S_FALSE).
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };

    let host = crate::audio_toolkit::get_cpal_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| anyhow!("no default input device found"))?;
    let config = device
        .default_input_config()
        .map_err(|e| anyhow!("failed to query the input device config: {e}"))?;
    let in_rate = config.sample_rate().0;
    let channels = config.channels();

    let (stream, consumer) = match config.sample_format() {
        cpal::SampleFormat::U8 => build_mic_stream::<u8>(&device, &config),
        cpal::SampleFormat::I8 => build_mic_stream::<i8>(&device, &config),
        cpal::SampleFormat::I16 => build_mic_stream::<i16>(&device, &config),
        cpal::SampleFormat::I32 => build_mic_stream::<i32>(&device, &config),
        cpal::SampleFormat::F32 => build_mic_stream::<f32>(&device, &config),
        fmt => return Err(anyhow!("unsupported mic sample format: {fmt:?}")),
    }
    .map_err(|e| anyhow!("failed to build the mic input stream: {e}"))?;

    stream
        .play()
        .map_err(|e| anyhow!("failed to start the mic input stream: {e}"))?;

    Ok((stream, consumer, in_rate, channels))
}

/// Builds the input stream feeding an SPSC ring with interleaved f32 samples.
/// The callback stays allocation- and lock-free; ring overruns drop samples.
fn build_mic_stream<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
) -> Result<(cpal::Stream, Consumer<f32>), cpal::BuildStreamError>
where
    T: Sample + SizedSample + Copy + Send + 'static,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels() as usize;
    let ring_capacity = config.sample_rate().0 as usize * channels * MIC_RING_SECONDS;
    let (mut producer, consumer) = RingBuffer::new(ring_capacity);

    let stream = device.build_input_stream(
        &config.clone().into(),
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let writable = producer.slots().min(data.len());
            if writable == 0 {
                return; // ring full; drop this block
            }
            if let Ok(chunk) = producer.write_chunk_uninit(writable) {
                // Raw contract: keep the interleaved channel layout untouched.
                chunk.fill_from_iter(data.iter().map(|&s| s.to_sample::<f32>()));
            }
        },
        move |err| {
            // The stream is already broken when this fires, so logging here
            // does not risk the realtime path.
            log::error!("microphone stream error: {err}");
        },
        None,
    )?;
    Ok((stream, consumer))
}

/// Drains the mic ring until `stop` is set or the consumer channel closes,
/// emitting raw capture frames (native rate and channel layout).
fn run_mic_loop(
    consumer: &mut Consumer<f32>,
    in_rate: u32,
    channels: u16,
    stop: &Arc<AtomicBool>,
    clock: &SessionClock,
    tx: &mpsc::Sender<AudioChunk>,
) {
    // Capture epoch: the device-local frame counter stays private to this
    // worker and is calibrated against the session clock when the first live
    // frame arrives (design: per-track startup calibration).
    let mut epoch_offset_ms: Option<u64> = None;
    let mut captured_frames: u64 = 0;
    // Bounded drain keeps a ring backlog from starving the stop flag.
    let max_drain =
        (in_rate as usize * channels as usize * MIC_DRAIN_MS as usize / 1000).max(1);

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let available = consumer.slots().min(max_drain);
        if available == 0 {
            std::thread::sleep(MIC_POLL_INTERVAL);
            continue;
        }
        let Ok(chunk) = consumer.read_chunk(available) else {
            continue;
        };
        let (first, second) = chunk.as_slices();
        // Calibrate lazily at the first live sample, even if the first read
        // splits into two slices.
        let offset = *epoch_offset_ms.get_or_insert_with(|| clock.begin_epoch());
        if !first.is_empty() && !emit_frame(offset, &mut captured_frames, first, in_rate, channels, tx) {
            return; // Consumer gone; session is shutting down.
        }
        if !second.is_empty() && !emit_frame(offset, &mut captured_frames, second, in_rate, channels, tx) {
            return;
        }
        chunk.commit_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Manual spike (task 2.2, design §6.4): start any process playing audio
    /// (e.g. a browser tab), then run
    ///   LISTEN_SPIKE_PID=<pid> cargo test process_loopback_spike -- --ignored --nocapture
    /// Expected: a steady stream of raw 48 kHz stereo frames whose RMS rises
    /// while the target process plays sound and falls to ~0 when it stops.
    /// A target whose audio process loopback cannot hear (a Teams call) is
    /// reported after a few seconds; give it time with LISTEN_SPIKE_SECS
    /// (default 5).
    #[tokio::test]
    #[ignore = "manual spike: needs LISTEN_SPIKE_PID pointing at a process that is playing audio"]
    async fn process_loopback_spike() {
        let pid: u32 = std::env::var("LISTEN_SPIKE_PID")
            .expect("set LISTEN_SPIKE_PID to the target process id")
            .parse()
            .expect("LISTEN_SPIKE_PID must be a u32");

        let secs: u64 = std::env::var("LISTEN_SPIKE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);

        let engine = WinCaptureEngine::new().with_silence_sink(Arc::new(|event| {
            println!("spike: silent loopback {event:?}")
        }));
        let (tx, mut rx) = mpsc::channel::<AudioChunk>(1024);
        engine
            .start_process_capture(pid, tx)
            .await
            .expect("start_process_capture failed");

        let duration = Duration::from_secs(secs);
        let deadline = tokio::time::Instant::now() + duration;
        let mut chunks = 0usize;
        let mut peak_rms: f32 = 0.0;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, rx.recv()).await {
                Ok(Some(chunk)) => {
                    chunks += 1;
                    let sum = chunk.pcm_data.iter().map(|s| s * s).sum::<f32>();
                    let rms = (sum / chunk.pcm_data.len().max(1) as f32).sqrt();
                    peak_rms = peak_rms.max(rms);
                }
                Ok(None) => break, // channel closed
                Err(_) => break,   // deadline hit
            }
        }
        engine.stop().await.expect("stop failed");

        println!("spike: chunks={chunks} peak_rms={peak_rms}");
        assert!(chunks > 0, "no audio chunks captured from process {pid}");
        assert!(peak_rms > 0.001, "captured audio was silent (peak_rms={peak_rms})");
    }

    #[test]
    fn frame_timestamps_map_device_counter_onto_epoch_offset() {
        // Within an epoch the timestamp derives exactly from the private
        // sample counter plus the calibrated offset — deterministic, with no
        // monotonic-clock read error accumulating over a long session.
        assert_eq!(frame_start_ms(0, 0, 48_000), 0);
        assert_eq!(frame_start_ms(0, 960, 48_000), 20);
        assert_eq!(frame_start_ms(0, 960_000, 48_000), 20_000);
        // 44.1 kHz input truncates the sub-millisecond remainder.
        assert_eq!(frame_start_ms(0, 441, 44_100), 10);
        // A resumed epoch's offset shifts the whole device timeline.
        assert_eq!(frame_start_ms(65_000, 960, 48_000), 65_020);
    }

    #[test]
    fn session_clock_calibrates_independent_track_starts() {
        let clock = SessionClock::default();
        // The first track's first frame anchors the session clock at zero.
        assert_eq!(clock.begin_epoch(), 0);
        std::thread::sleep(Duration::from_millis(5));
        // The second track starts later; its first frame is calibrated
        // against the same session clock, so the offsets differ.
        let offset = clock.begin_epoch();
        assert!(offset >= 5, "second track offset {offset} should exceed 5 ms");
        assert_eq!(clock.begin_epoch(), offset);
    }

    #[test]
    fn resume_epoch_starts_after_the_last_pre_pause_frame() {
        let clock = SessionClock::default();
        // Epoch 1: a track emits ~20 ms worth of frames (48 kHz device clock).
        let epoch1 = clock.begin_epoch();
        assert_eq!(epoch1, 0);
        let last_emitted = frame_start_ms(epoch1, 960, 48_000);
        // Pause: real time keeps flowing (device clocks drift well under
        // 100 ppm, so a 30 ms sleep is safely past the last emitted frame).
        std::thread::sleep(Duration::from_millis(30));
        // Resume without begin_session(): the new epoch rebases onto the
        // current session timestamp — strictly after the last pre-pause
        // output — preserving the pause gap instead of restarting at zero.
        let epoch2 = clock.begin_epoch();
        assert!(
            epoch2 > last_emitted,
            "resume offset {epoch2} must exceed pre-pause timestamp {last_emitted}"
        );
        // A new session re-anchors the clock at zero again.
        clock.begin_session();
        assert_eq!(clock.begin_epoch(), 0);
    }
}
