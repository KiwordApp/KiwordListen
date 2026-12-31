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
// the target tree's session meters; when the meters show speech the capture
// cannot hear, the worker switches to the render endpoint carrying the call
// and follows it if the call moves to another endpoint. The same
// meters record when the far end talks, for speaker attribution.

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
    eConsole, eRender, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IAgileObject,
    IAgileObject_Impl, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    CreateEventExW, SetEvent, WaitForSingleObject, CREATE_EVENT, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::System::Variant::VT_BLOB;

use super::win_audio_probe::descendant_pids;
use super::{AudioCaptureEngine, AudioChunk};
use crate::listen::loopback_silence::{
    choose_endpoint, decide_retarget, EndpointPeak, ListenLoopbackSilentEvent,
    LoopbackSilenceDetector, LoopbackWindow, RetargetState, TARGET_ACTIVE_PEAK,
};
use crate::listen::speaker::FarEndActivity;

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
/// An empty ring this long means the mic stream died (e.g. the device was
/// invalidated): a live WASAPI capture callback fires every ~10 ms even for
/// pure silence, so real capture never leaves the ring dry for this long.
const MIC_STALL_TIMEOUT: Duration = Duration::from_secs(3);
const MIC_REOPEN_BUDGET: Duration = Duration::from_secs(300);
const MIC_REOPEN_POLL: Duration = Duration::from_millis(200);
/// Access mask for the event handles: `SetEvent` requires
/// `EVENT_MODIFY_STATE`, `WaitForSingleObject` requires `SYNCHRONIZE`.
/// Passing 0 (no access) makes every wait fail with WAIT_FAILED.
const EVENT_ACCESS: u32 = EVENT_MODIFY_STATE.0 | SYNCHRONIZATION_SYNCHRONIZE.0;
/// Silence monitor meter sampling period and observation window.
const MONITOR_SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
const MONITOR_WINDOW: Duration = Duration::from_secs(1);
const ENDPOINT_LOG_INTERVAL: Duration = Duration::from_secs(10);
/// Device-mode monitor poll: how often the generic path re-resolves the
/// default render endpoint to follow default-device changes mid-session.
const DEVICE_MONITOR_POLL: Duration = Duration::from_millis(500);

/// Receives the "every capture path failed" notice (the app broadcasts it
/// to the UI). Fired only when the device-loopback fallback fails too.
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

    /// Current session timestamp; `None` until the first frame anchored it.
    fn now_ms(&self) -> Option<u64> {
        let origin = self.origin.lock().expect("session clock poisoned");
        origin.map(|start| start.elapsed().as_millis() as u64)
    }
}

/// One live loopback capture. Handles are kept as `isize` because raw
/// `HANDLE` is not `Send`.
struct ActiveSession {
    stop: Arc<AtomicBool>,
    /// Current packet-event handle, shared with the worker: the
    /// device-loopback fallback swaps it for a fresh event, and stop() must
    /// always wake whichever wait loop is live.
    packet_event: Arc<PacketEventSlot>,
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

type PacketEventSlot = StdMutex<Option<isize>>;

fn lock_unpoisoned<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Unpublish before closing. stop() holds the same lock through SetEvent.
unsafe fn retire_packet_event(slot: &PacketEventSlot, event: HANDLE) {
    *lock_unpoisoned(slot) = None;
    let _ = CloseHandle(event);
}

#[derive(Default)]
struct DeviceRouting {
    current: Option<String>,
    requested: Option<String>,
    retarget: RetargetState,
    last_diagnostic: Option<Instant>,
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
    /// When the target app audibly played, recorded by the monitor.
    far_end: Arc<FarEndActivity>,
    /// Retarget count and cooldown cover the session, including pause/resume.
    routing: Arc<StdMutex<DeviceRouting>>,
}

impl WinCaptureEngine {
    pub fn new() -> Self {
        Self {
            clock: Arc::new(SessionClock::default()),
            loopback: Mutex::new(None),
            mic: Mutex::new(None),
            silence_sink: None,
            far_end: Arc::new(FarEndActivity::default()),
            routing: Arc::default(),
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
        self.far_end.clear();
        *lock_unpoisoned(&self.routing) = DeviceRouting::default();
    }

    fn far_end_activity(&self) -> Option<Arc<FarEndActivity>> {
        Some(Arc::clone(&self.far_end))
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
        // Worker reports either "capture is running" or the setup failure.
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<anyhow::Result<()>>();
        // Live packet-event handle: the worker publishes each event it hands
        // to WASAPI so stop() can wake the active wait loop.
        let packet_event_slot = Arc::new(PacketEventSlot::default());
        // Set after the monitor publishes the next endpoint selection.
        let switch_requested = Arc::new(AtomicBool::new(false));

        let activity = Arc::new(LoopbackActivity::default());
        let stop_for_worker = stop.clone();
        let clock_for_worker = Arc::clone(&self.clock);
        let activity_for_worker = Arc::clone(&activity);
        let slot_for_worker = Arc::clone(&packet_event_slot);
        let switch_for_worker = Arc::clone(&switch_requested);
        let routing_for_worker = Arc::clone(&self.routing);
        let sink_for_worker = self.silence_sink.clone();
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
                    switch_for_worker,
                    routing_for_worker,
                    slot_for_worker,
                    sink_for_worker,
                );
            })
            .map_err(|e| anyhow!("failed to spawn loopback worker: {e}"))?;

        // The worker sends as soon as activation settles (success or failure).
        ready_rx
            .await
            .map_err(|_| anyhow!("loopback worker died before activation finished"))??;

        // Best effort: without the monitor a deaf capture never falls back
        // and attribution falls back to mic state alone.
        let stop_for_monitor = stop.clone();
        let switch_for_monitor = Arc::clone(&switch_requested);
        let routing_for_monitor = Arc::clone(&self.routing);
        let clock_for_monitor = Arc::clone(&self.clock);
        let far_end = Arc::clone(&self.far_end);
        let monitor = std::thread::Builder::new()
            .name("listen-loopback-monitor".into())
            .spawn(move || {
                silence_monitor(
                    process_id,
                    activity,
                    stop_for_monitor,
                    switch_for_monitor,
                    routing_for_monitor,
                    clock_for_monitor,
                    far_end,
                )
            })
            .map_err(|e| log::warn!("loopback silence monitor unavailable: {e}"))
            .ok();

        *slot = Some(ActiveSession {
            stop,
            packet_event: packet_event_slot,
            worker: Some(worker),
            monitor,
        });
        Ok(())
    }

    async fn start_device_capture(&self, tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()> {
        // Same slot discipline as the process path: one loopback track per
        // engine, guard held across activation.
        let mut slot = self.loopback.lock().await;
        if slot.is_some() {
            bail!("a loopback capture session is already running");
        }

        let stop = Arc::new(AtomicBool::new(false));
        // Worker reports either "capture is running" or the setup failure.
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<anyhow::Result<()>>();
        let packet_event_slot = Arc::new(PacketEventSlot::default());
        // Set by the default-device monitor on an endpoint change.
        let switch_requested = Arc::new(AtomicBool::new(false));

        let stop_for_worker = stop.clone();
        let clock_for_worker = Arc::clone(&self.clock);
        let switch_for_worker = Arc::clone(&switch_requested);
        let routing_for_worker = Arc::clone(&self.routing);
        let slot_for_worker = Arc::clone(&packet_event_slot);
        let worker = std::thread::Builder::new()
            .name("listen-device-loopback-capture".into())
            .spawn(move || unsafe {
                device_capture_worker(
                    stop_for_worker,
                    tx,
                    ready_tx,
                    clock_for_worker,
                    routing_for_worker,
                    switch_for_worker,
                    slot_for_worker,
                );
            })
            .map_err(|e| anyhow!("failed to spawn device loopback worker: {e}"))?;

        // The worker sends as soon as the default endpoint is live.
        ready_rx
            .await
            .map_err(|_| anyhow!("device loopback worker died before activation finished"))??;

        // Best effort: without the monitor a device capture still records,
        // but it no longer follows default-device changes mid-session.
        let stop_for_monitor = stop.clone();
        let switch_for_monitor = Arc::clone(&switch_requested);
        let routing_for_monitor = Arc::clone(&self.routing);
        let monitor = std::thread::Builder::new()
            .name("listen-device-loopback-monitor".into())
            .spawn(move || {
                default_device_monitor(stop_for_monitor, switch_for_monitor, routing_for_monitor)
            })
            .map_err(|e| log::warn!("device loopback monitor unavailable: {e}"))
            .ok();

        *slot = Some(ActiveSession {
            stop,
            packet_event: packet_event_slot,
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
            .spawn(move || {
                // Initialize the capture thread once across all cpal stream reopens.
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                mic_worker(stop_for_worker, tx, ready_tx, clock_for_worker);
                if initialized {
                    unsafe { CoUninitialize() };
                }
            })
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
            // Wake whichever wait loop is live (the fallback switch may have
            // swapped the event); a miss is benign because the loop also
            // polls the stop flag every poll interval.
            {
                let slot = lock_unpoisoned(&session.packet_event);
                if let Some(handle) = *slot {
                    let _ = unsafe { SetEvent(HANDLE(handle as *mut _)) };
                }
            }
            if let Some(worker) = session.worker {
                // Joining can take up to one poll interval; stay off the
                // async runtime threads while blocking.
                let _ = tokio::task::spawn_blocking(move || worker.join()).await;
            }
            if let Some(monitor) = session.monitor {
                let _ = tokio::task::spawn_blocking(move || monitor.join()).await;
            }
            let mut route = lock_unpoisoned(&self.routing);
            route.current = None;
            route.requested = None;
        }
        // Mic session: both live capture and retry waits poll the stop flag.
        if let Some(session) = self.mic.lock().await.take() {
            session.stop.store(true, Ordering::Relaxed);
            if let Some(worker) = session.worker {
                let _ = tokio::task::spawn_blocking(move || worker.join()).await;
            }
        }
        Ok(())
    }
}

/// Runs on a dedicated OS thread, in two phases. Phase one drains the
/// process loopback until `stop`, the consumer goes away, or the silence
/// monitor proves the capture deaf (Teams Communications audio). In the
/// deaf case phase two re-opens the capture on the meeting render endpoint's
/// loopback, which does carry those streams. Sends exactly one message on
/// `ready_tx`: `Ok(())` once phase one is running, or `Err` on setup failure.
unsafe fn capture_worker(
    process_id: u32,
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<AudioChunk>,
    ready_tx: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
    clock: Arc<SessionClock>,
    activity: Arc<LoopbackActivity>,
    switch_requested: Arc<AtomicBool>,
    routing: Arc<StdMutex<DeviceRouting>>,
    packet_event_slot: Arc<PacketEventSlot>,
    sink: Option<SilenceSink>,
) {
    match capture_activate(process_id) {
        Ok((client, capture, packet_event)) => {
            // Publish the wake handle before signaling readiness: stop() may
            // run any time after the ready reply and must SetEvent a live
            // event, never a stale one.
            *lock_unpoisoned(&packet_event_slot) = Some(packet_event.0 as isize);
            let _ = ready_tx.send(Ok(()));
            let mut end_ms = 0;
            let exit = run_capture_loop(
                &capture,
                &packet_event,
                &stop,
                &clock,
                &tx,
                &activity,
                Some(&switch_requested),
                &mut end_ms,
            );
            let _ = client.Stop();
            retire_packet_event(&packet_event_slot, packet_event);
            drop(capture);
            drop(client);
            if exit == LoopbackExit::Switch && !stop.load(Ordering::Relaxed) {
                fall_back_to_device_loopback(
                    process_id,
                    stop,
                    &clock,
                    &tx,
                    &activity,
                    &routing,
                    &switch_requested,
                    &packet_event_slot,
                    &mut end_ms,
                    sink,
                );
            }
        }
        Err(e) => {
            let _ = ready_tx.send(Err(e));
        }
    }
}

/// Runs on a dedicated OS thread: captures the default render endpoint's
/// device loopback and follows default-device changes and endpoint
/// invalidation until `stop` or the consumer goes away. Generic Meeting
/// sessions start here; there is no target process, so no silence
/// detection and no far-end metering. Sends exactly one message on
/// `ready_tx`: `Ok(())` once the first endpoint is live, or `Err` when the
/// initial activation fails.
unsafe fn device_capture_worker(
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<AudioChunk>,
    ready_tx: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
    clock: Arc<SessionClock>,
    routing: Arc<StdMutex<DeviceRouting>>,
    switch_requested: Arc<AtomicBool>,
    packet_event_slot: Arc<PacketEventSlot>,
) {
    // The silence monitor would consume this; without one the counters are
    // simply never read.
    let activity = Arc::new(LoopbackActivity::default());
    let mut end_ms = 0;
    // `send` consumes the sender; kept as an option until the first live
    // endpoint or the initial activation failure spends it.
    let mut ready_tx = Some(ready_tx);
    while !stop.load(Ordering::Relaxed) && !tx.is_closed() {
        let requested = lock_unpoisoned(&routing).requested.take();
        switch_requested.store(false, Ordering::Relaxed);
        match device_capture_activate(requested.as_deref()) {
            Ok((client, capture, packet_event, actual_id)) => {
                log::info!("listen loopback: capturing render endpoint {actual_id}");
                // Publish the wake handle before signaling readiness: stop()
                // may run any time after the ready reply and must SetEvent a
                // live event, never a stale one.
                *lock_unpoisoned(&packet_event_slot) = Some(packet_event.0 as isize);
                lock_unpoisoned(&routing).current = Some(actual_id);
                if let Some(ready_tx) = ready_tx.take() {
                    // The first live endpoint resolves the start call.
                    let _ = ready_tx.send(Ok(()));
                }
                let exit = run_capture_loop(
                    &capture,
                    &packet_event,
                    &stop,
                    &clock,
                    &tx,
                    &activity,
                    Some(&switch_requested),
                    &mut end_ms,
                );
                let _ = client.Stop();
                retire_packet_event(&packet_event_slot, packet_event);
                drop(capture);
                drop(client);
                let switched = match exit {
                    LoopbackExit::Finished => false,
                    LoopbackExit::Switch => true,
                    LoopbackExit::Invalidated => {
                        // Keep the stale endpoint ID published during the
                        // wait so the monitor can see it differ from the
                        // fresh default and request the switch.
                        while !stop.load(Ordering::Relaxed)
                            && !tx.is_closed()
                            && !switch_requested.load(Ordering::Relaxed)
                            && lock_unpoisoned(&routing).retarget.has_budget()
                        {
                            std::thread::sleep(Duration::from_millis(u64::from(STOP_POLL_MS)));
                        }
                        switch_requested.load(Ordering::Relaxed)
                    }
                };
                lock_unpoisoned(&routing).current = None;
                if !switched {
                    return;
                }
            }
            Err(e) => {
                if let Some(ready_tx) = ready_tx.take() {
                    // The initial activation failure fails the start call.
                    let _ = ready_tx.send(Err(e));
                } else {
                    log::error!("listen loopback: device loopback reopen failed: {e}");
                }
                return;
            }
        }
    }
}

/// Phase two follows the hosting render endpoint on the same session timeline.
/// On failure the track ends and the user is told via `sink`.
unsafe fn fall_back_to_device_loopback(
    process_id: u32,
    stop: Arc<AtomicBool>,
    clock: &SessionClock,
    tx: &mpsc::Sender<AudioChunk>,
    activity: &LoopbackActivity,
    routing: &StdMutex<DeviceRouting>,
    switch_requested: &AtomicBool,
    packet_event_slot: &PacketEventSlot,
    end_ms: &mut u64,
    sink: Option<SilenceSink>,
) {
    while !stop.load(Ordering::Relaxed) && !tx.is_closed() {
        let requested = lock_unpoisoned(routing).requested.take();
        switch_requested.store(false, Ordering::Relaxed);
        let opened = device_capture_activate(requested.as_deref());
        let (client, capture, packet_event, actual_id) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                if !stop.load(Ordering::Relaxed) {
                    log::error!("listen loopback: device loopback fallback failed for pid {process_id}: {e}");
                    if let Some(sink) = &sink {
                        sink(ListenLoopbackSilentEvent { process_id });
                    }
                }
                return;
            }
        };
        log::info!("listen loopback: pid {process_id} capturing render endpoint {actual_id}");
        *lock_unpoisoned(packet_event_slot) = Some(packet_event.0 as isize);
        lock_unpoisoned(routing).current = Some(actual_id);
        let exit = run_capture_loop(
            &capture,
            &packet_event,
            &stop,
            clock,
            tx,
            activity,
            Some(switch_requested),
            end_ms,
        );
        let _ = client.Stop();
        retire_packet_event(packet_event_slot, packet_event);
        drop(capture);
        drop(client);
        let switched = match exit {
            LoopbackExit::Switch => true,
            LoopbackExit::Finished => false,
            LoopbackExit::Invalidated => {
                // A removed device may report an error before three silent
                // windows elapse. Keep its ID for the monitor after closing
                // its handles so the monitor can still request a new endpoint.
                while !stop.load(Ordering::Relaxed)
                    && !tx.is_closed()
                    && !switch_requested.load(Ordering::Relaxed)
                    && lock_unpoisoned(routing).retarget.has_budget()
                {
                    std::thread::sleep(Duration::from_millis(u64::from(STOP_POLL_MS)));
                }
                switch_requested.load(Ordering::Relaxed)
            }
        };
        lock_unpoisoned(routing).current = None;
        if !switched {
            return;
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

    let format = capture_format();

    client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            &format,
            None,
        )
        .map_err(|e| anyhow!("IAudioClient::Initialize failed: {e}"))?;

    let (capture, packet_event) = start_capture_client(&client)?;

    Ok((client, capture, packet_event))
}

/// Read the opaque endpoint ID and release the COM allocation even on a
/// UTF-16 conversion error.
unsafe fn device_id(device: &IMMDevice) -> anyhow::Result<String> {
    let id = device.GetId()?;
    if id.0.is_null() {
        bail!("IMMDevice::GetId returned a null ID");
    }
    let result = id.to_string();
    CoTaskMemFree(Some(id.0.cast()));
    Ok(result?)
}

/// Opens the selected render endpoint in device-loopback mode and starts the
/// stream. The fallback capture for Communications-category call audio
/// (Teams), which process loopback cannot deliver. The requested format
/// matches the process-loopback track; the engine converts when the endpoint
/// mix format differs (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`).
unsafe fn device_capture_activate(
    endpoint_id: Option<&str>,
) -> anyhow::Result<(IAudioClient, IAudioCaptureClient, HANDLE, String)> {
    // MTA is required for the activation path; other results (S_FALSE,
    // RPC_E_CHANGED_MODE) mean COM is already usable on this thread.
    // Self-initializing serves both callers: the in-session fallback (phase
    // one initialized COM already) and the standalone device-capture worker
    // thread (fresh, never initialized).
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| anyhow!("CoCreateInstance(MMDeviceEnumerator) failed: {e}"))?;
    let selected = endpoint_id.and_then(|id| {
        let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
        match enumerator.GetDevice(PCWSTR::from_raw(wide.as_ptr())) {
            Ok(device) => Some(device),
            Err(error) => {
                // The endpoint can disappear between the meter sample and GetDevice.
                log::warn!("listen loopback: could not resolve endpoint {id}: {error}");
                None
            }
        }
    });
    let device = match selected {
        Some(device) => device,
        None => enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| anyhow!("GetDefaultAudioEndpoint(render) failed: {e}"))?,
    };
    let actual_id = device_id(&device)?;
    let client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| anyhow!("IMMDevice::Activate(IAudioClient) failed: {e}"))?;

    client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &capture_format(),
            None,
        )
        .map_err(|e| anyhow!("IAudioClient::Initialize (device loopback) failed: {e}"))?;

    let (capture, packet_event) = start_capture_client(&client)?;

    Ok((client, capture, packet_event, actual_id))
}

/// The fixed capture format of both loopback tracks: 48 kHz stereo f32, the
/// safest shared-mode pair.
fn capture_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_FLOAT,
        nChannels: CAPTURE_CHANNELS,
        nSamplesPerSec: CAPTURE_SAMPLE_RATE,
        nAvgBytesPerSec: CAPTURE_SAMPLE_RATE * CAPTURE_CHANNELS as u32 * 4,
        nBlockAlign: CAPTURE_CHANNELS * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// Wires the packet event, grabs the capture client, and starts the stream.
unsafe fn start_capture_client(client: &IAudioClient) -> anyhow::Result<(IAudioCaptureClient, HANDLE)> {
    let packet_event = CreateEventExW(None, PCWSTR::null(), CREATE_EVENT(0), EVENT_ACCESS)
        .map_err(|e| anyhow!("CreateEventExW (packets) failed: {e}"))?;
    let start = || -> anyhow::Result<IAudioCaptureClient> {
        client
            .SetEventHandle(packet_event)
            .map_err(|e| anyhow!("SetEventHandle failed: {e}"))?;
        let capture = client
            .GetService()
            .map_err(|e| anyhow!("GetService(IAudioCaptureClient) failed: {e}"))?;
        client
            .Start()
            .map_err(|e| anyhow!("IAudioClient::Start failed: {e}"))?;
        Ok(capture)
    };
    match start() {
        Ok(capture) => Ok((capture, packet_event)),
        Err(error) => {
            let _ = CloseHandle(packet_event);
            Err(error)
        }
    }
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
    end_ms: &mut u64,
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
    if tx.blocking_send(chunk).is_err() {
        return false;
    }
    *end_ms = frame_start_ms(epoch_offset_ms, *captured_frames, sample_rate);
    true
}

#[derive(Debug, PartialEq, Eq)]
enum LoopbackExit {
    Finished,
    Switch,
    Invalidated,
}

impl LoopbackExit {
    fn read_error(method: &str, error: windows::core::Error) -> Self {
        log::error!("listen loopback capture client broke ({method}): {error}");
        if matches!(
            error.code(),
            AUDCLNT_E_DEVICE_INVALIDATED | AUDCLNT_E_RESOURCES_INVALIDATED
        ) {
            Self::Invalidated
        } else {
            Self::Finished
        }
    }
}

/// Drains raw WASAPI packets and distinguishes a requested switch from a
/// device invalidation or a terminal exit. Phase one only follows a switch.
unsafe fn run_capture_loop(
    capture: &IAudioCaptureClient,
    packet_event: &HANDLE,
    stop: &Arc<AtomicBool>,
    clock: &SessionClock,
    tx: &mpsc::Sender<AudioChunk>,
    activity: &LoopbackActivity,
    switch: Option<&AtomicBool>,
    end_ms: &mut u64,
) -> LoopbackExit {
    // Capture epoch: the device-local frame counter stays private to this
    // worker and is calibrated against the session clock when the first live
    // frame arrives (design: per-track startup calibration).
    let mut epoch_offset_ms: Option<u64> = None;
    let mut captured_frames: u64 = 0;

    loop {
        if stop.load(Ordering::Relaxed) {
            return LoopbackExit::Finished;
        }
        if switch.map_or(false, |flag| flag.load(Ordering::Relaxed)) {
            return LoopbackExit::Switch;
        }
        let wait = WaitForSingleObject(*packet_event, STOP_POLL_MS);
        if wait != WAIT_OBJECT_0 {
            continue; // timeout or abandoned; re-check the stop flag
        }

        loop {
            let packet_frames = match capture.GetNextPacketSize() {
                Ok(frames) => frames,
                Err(error) => return LoopbackExit::read_error("GetNextPacketSize", error),
            };
            if packet_frames == 0 {
                break;
            }

            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            if let Err(error) = capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) {
                return LoopbackExit::read_error("GetBuffer", error);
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
            let offset = *epoch_offset_ms.get_or_insert_with(|| clock.begin_epoch().max(*end_ms));
            if !emit_frame(
                offset,
                &mut captured_frames,
                end_ms,
                &samples,
                CAPTURE_SAMPLE_RATE,
                CAPTURE_CHANNELS,
                tx,
            ) {
                return LoopbackExit::Finished;
            }
        }
    }
}

struct EndpointMeters {
    id: Option<String>,
    sessions: Vec<IAudioMeterInformation>,
    window_peak: f32,
}

/// Keep unidentified meters in the aggregate used by process loopback and
/// speaker attribution even if an endpoint ID could not be read.
unsafe fn target_session_meters(root_pid: u32) -> Vec<EndpointMeters> {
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
        let mut endpoint = EndpointMeters {
            id: device_id(&device).ok(),
            sessions: Vec::new(),
            window_peak: 0.0,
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
                    endpoint.sessions.push(meter);
                }
            }
        }
        meters.push(endpoint);
    }
    meters
}

/// Silence monitor thread: once per window, compares what the loopback
/// track delivered with how loud the target tree's render sessions were,
/// and requests device fallback or retargeting when the capture cannot
/// hear an audible meeting app. Every meter sample
/// also lands in `far_end` on the session clock, for the whole capture.
/// Meter failures only mean "nothing audible", which never triggers.
fn silence_monitor(
    process_id: u32,
    activity: Arc<LoopbackActivity>,
    stop: Arc<AtomicBool>,
    switch_requested: Arc<AtomicBool>,
    routing: Arc<StdMutex<DeviceRouting>>,
    clock: Arc<SessionClock>,
    far_end: Arc<FarEndActivity>,
) {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let mut detector = LoopbackSilenceDetector::default();
    let mut windows_seen: u64 = 0;
    let mut last_sample_ms: Option<u64> = None;
    while !stop.load(Ordering::Relaxed) {
        // Re-enumerated every window: the call's media process and its
        // sessions may only appear after capture started.
        let current = lock_unpoisoned(&routing).current.clone();
        let mut meters = unsafe { target_session_meters(process_id) };
        let mut target_peak = 0.0f32;
        let window_end = Instant::now() + MONITOR_WINDOW;
        while Instant::now() < window_end {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut sample_peak = 0.0f32;
            for endpoint in &mut meters {
                for meter in &endpoint.sessions {
                    if let Ok(value) = unsafe { meter.GetPeakValue() } {
                        endpoint.window_peak = endpoint.window_peak.max(value);
                        sample_peak = sample_peak.max(value);
                    }
                }
            }
            target_peak = target_peak.max(sample_peak);
            // Consecutive samples share their boundary, so the recorded
            // stretches stay gapless while the monitor runs.
            if let Some(now) = clock.now_ms() {
                let start = last_sample_ms.unwrap_or_else(|| {
                    now.saturating_sub(MONITOR_SAMPLE_INTERVAL.as_millis() as u64)
                });
                far_end.record(start, now, sample_peak >= TARGET_ACTIVE_PEAK);
                last_sample_ms = Some(now);
            }
            std::thread::sleep(MONITOR_SAMPLE_INTERVAL);
        }
        if stop.load(Ordering::Relaxed) {
            return;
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
        let candidates: Vec<_> = meters
            .into_iter()
            .filter_map(|endpoint| {
                Some(EndpointPeak {
                    id: endpoint.id?,
                    peak: endpoint.window_peak,
                })
            })
            .collect();
        let hosting = choose_endpoint(&candidates, current.as_deref());
        let mut route = lock_unpoisoned(&routing);
        if detector.observe(&window) {
            log::warn!(
                "listen loopback: pid {process_id} is playing audio (session peak {:.2}) but \
                 process loopback delivers only digital zero; Communications-category streams \
                 such as Teams calls are invisible to process loopback, requesting the \
                 device loopback fallback",
                window.target_peak
            );
            route.requested = hosting;
            switch_requested.store(true, Ordering::Relaxed);
            continue;
        }
        // Count only windows spent on one live endpoint. Opening a stream or
        // resuming capture breaks the streak, but preserves the session budget.
        let current = current
            .as_deref()
            .filter(|id| Some(*id) == route.current.as_deref());
        let now = Instant::now();
        if let Some(id) = current {
            if window.silent_while_target_active()
                && route
                    .last_diagnostic
                    .is_none_or(|last| now.duration_since(last) >= ENDPOINT_LOG_INTERVAL)
            {
                log::warn!(
                    "listen loopback: silent device capture current={id} hosting={}",
                    hosting.as_deref().unwrap_or("<unknown>")
                );
                route.last_diagnostic = Some(now);
            }
        }
        let next = decide_retarget(
            &mut route.retarget,
            &window,
            hosting.as_deref(),
            current,
            now,
        );
        if let (Some(old), Some(next)) = (current, next) {
            log::info!("listen loopback: retargeting from {old} to {next}");
            route.current = None;
            route.requested = Some(next);
            switch_requested.store(true, Ordering::Relaxed);
        }
    }
}

/// Default-endpoint watcher for generic (no target process) device capture.
/// Polls the system default render endpoint and requests a switch whenever
/// the user changes their default output device, so a Meeting recording
/// follows the device mid-session. Resolution failures are transient (for
/// example during a device swap) and are retried on the next poll.
fn default_device_monitor(
    stop: Arc<AtomicBool>,
    switch_requested: Arc<AtomicBool>,
    routing: Arc<StdMutex<DeviceRouting>>,
) {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(DEVICE_MONITOR_POLL);
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Re-resolve every poll: the default can change between iterations.
        let default = (|| -> anyhow::Result<String> {
            let enumerator: IMMDeviceEnumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
            let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }?;
            unsafe { device_id(&device) }
        })();
        let Ok(default) = default else {
            continue;
        };
        let mut route = lock_unpoisoned(&routing);
        if !needs_default_switch(&route, &default) {
            continue;
        }
        log::info!(
            "listen loopback: default render endpoint changed to {default}, \
             requesting device capture switch"
        );
        route.requested = Some(default);
        switch_requested.store(true, Ordering::Relaxed);
    }
}

/// Whether a freshly observed default endpoint requires a capture switch:
/// only when a stream is pinned to a different endpoint and no identical
/// request is already pending handoff. `current` stays published through
/// the Invalidated wait and is briefly `None` between streams where the
/// next activation already honors `requested`.
fn needs_default_switch(route: &DeviceRouting, default: &str) -> bool {
    let pending = route.requested.as_deref() == Some(default);
    let pinned = matches!(route.current.as_deref(), Some(current) if current != default);
    !pending && pinned
}

/// Zero-based retry delays. The first four waits total 15 seconds, leaving
/// nineteen 15-second waits in the five-minute budget.
fn mic_reopen_delay(attempt: u32) -> Option<Duration> {
    let seconds = match attempt {
        0..=3 => 1 << attempt,
        4..=22 => 15,
        _ => return None,
    };
    Some(Duration::from_secs(seconds))
}

type MicInput = (cpal::Stream, Consumer<f32>, u32, u16);

struct MicRecovery {
    deadline: Instant,
    attempt: u32,
}

impl MicRecovery {
    fn reopen(&mut self, stop: &AtomicBool, tx: &mpsc::Sender<AudioChunk>) -> Option<MicInput> {
        while let Some(delay) = mic_reopen_delay(self.attempt) {
            let retry_at = (Instant::now() + delay).min(self.deadline);
            loop {
                if stop.load(Ordering::Relaxed) || tx.is_closed() {
                    return None;
                }
                let remaining = retry_at.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(remaining.min(MIC_REOPEN_POLL));
            }
            if Instant::now() >= self.deadline {
                break;
            }
            self.attempt += 1;
            match mic_activate() {
                Ok(input) => return Some(input),
                Err(error) => {
                    log::warn!(
                        "listen mic: reopen attempt {} failed: {error}",
                        self.attempt
                    );
                }
            }
        }
        log::error!("listen mic: five-minute recovery budget exhausted; stopping the mic track");
        None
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
    let mut input = match mic_activate() {
        Ok(input) => input,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };
    let _ = ready_tx.send(Ok(()));
    let mut end_ms = 0;
    let mut recovery = None;
    loop {
        let (stream, mut consumer, in_rate, channels) = input;
        let exit = run_mic_loop(
            &mut consumer,
            in_rate,
            channels,
            &stop,
            &clock,
            &tx,
            MIC_STALL_TIMEOUT,
            &mut end_ms,
            &mut recovery,
        );
        drop(stream);
        drop(consumer);
        if exit != MicExit::Stalled {
            return;
        }
        let budget = recovery.get_or_insert_with(|| {
            log::warn!(
                "listen mic capture stalled for {MIC_STALL_TIMEOUT:?}; reopening default input"
            );
            MicRecovery {
                deadline: Instant::now() + MIC_REOPEN_BUDGET,
                attempt: 0,
            }
        });
        let Some(reopened) = budget.reopen(&stop, &tx) else {
            return;
        };
        input = reopened;
    }
}

/// Opens the default input device at its native rate and starts the stream.
/// Returns the live stream (kept alive by the caller), the sample consumer,
/// and the device's actual sample rate and channel count.
fn mic_activate() -> anyhow::Result<MicInput> {
    let host = crate::audio_toolkit::get_cpal_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| anyhow!("no default input device found"))?;
    let config = device
        .default_input_config()
        .map_err(|e| anyhow!("failed to query the input device config: {e}"))?;
    let in_rate = config.sample_rate();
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
) -> Result<(cpal::Stream, Consumer<f32>), cpal::Error>
where
    T: Sample + SizedSample + Copy + Send + 'static,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels() as usize;
    let ring_capacity = config.sample_rate() as usize * channels * MIC_RING_SECONDS;
    let (mut producer, consumer) = RingBuffer::new(ring_capacity);

    let stream = device.build_input_stream(
        config.clone().into(),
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

#[derive(Debug, PartialEq, Eq)]
enum MicExit {
    Stopped,
    Stalled,
    ConsumerGone,
}

/// Drains the mic ring until `stop` is set, the consumer channel closes, or
/// the ring stays empty for `stall_timeout` (stream dead), emitting raw
/// capture frames (native rate and channel layout).
fn run_mic_loop(
    consumer: &mut Consumer<f32>,
    in_rate: u32,
    channels: u16,
    stop: &Arc<AtomicBool>,
    clock: &SessionClock,
    tx: &mpsc::Sender<AudioChunk>,
    stall_timeout: Duration,
    end_ms: &mut u64,
    recovery: &mut Option<MicRecovery>,
) -> MicExit {
    // Capture epoch: the device-local frame counter stays private to this
    // worker and is calibrated against the session clock when the first live
    // frame arrives (design: per-track startup calibration).
    let mut epoch_offset_ms: Option<u64> = None;
    let mut captured_frames: u64 = 0;
    // Bounded drain keeps a ring backlog from starving the stop flag.
    let max_drain =
        (in_rate as usize * channels as usize * MIC_DRAIN_MS as usize / 1000).max(1);
    let mut last_sample_at = Instant::now();

    loop {
        if stop.load(Ordering::Relaxed) {
            return MicExit::Stopped;
        }
        if tx.is_closed() {
            return MicExit::ConsumerGone;
        }
        let available = consumer.slots().min(max_drain);
        if available == 0 {
            // A reopened stream can report successful activation and still
            // never deliver a frame. It shares the original outage deadline.
            if last_sample_at.elapsed() >= stall_timeout
                || recovery
                    .as_ref()
                    .is_some_and(|budget| Instant::now() >= budget.deadline)
            {
                return MicExit::Stalled;
            }
            std::thread::sleep(MIC_POLL_INTERVAL);
            continue;
        }
        last_sample_at = Instant::now();
        let Ok(chunk) = consumer.read_chunk(available) else {
            continue;
        };
        let (first, second) = chunk.as_slices();
        // Calibrate lazily at the first live sample, even if the first read
        // splits into two slices.
        let offset = *epoch_offset_ms.get_or_insert_with(|| clock.begin_epoch().max(*end_ms));
        for samples in [first, second] {
            if !samples.is_empty()
                && !emit_frame(
                    offset,
                    &mut captured_frames,
                    end_ms,
                    samples,
                    in_rate,
                    channels,
                    tx,
                )
            {
                return MicExit::ConsumerGone;
            }
        }
        if recovery.take().is_some() {
            log::info!("listen mic: default input is delivering audio again");
        }
        chunk.commit_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_reopen_backoff_ends_at_five_minutes() {
        let mut total = Duration::ZERO;
        for attempt in 0..23 {
            let seconds = [1, 2, 4, 8].get(attempt as usize).copied().unwrap_or(15);
            let delay = Duration::from_secs(seconds);
            assert_eq!(mic_reopen_delay(attempt), Some(delay));
            total += delay;
        }
        assert_eq!(total, MIC_REOPEN_BUDGET);
        assert_eq!(mic_reopen_delay(23), None);
        assert_eq!(mic_reopen_delay(u32::MAX), None);
    }

    #[test]
    fn mic_backoff_exits_before_activation_on_stop_or_receiver_close() {
        let (tx, rx) = mpsc::channel(1);
        let stop = AtomicBool::new(true);
        let mut recovery = MicRecovery {
            deadline: Instant::now() + MIC_REOPEN_BUDGET,
            attempt: 0,
        };
        assert!(recovery.reopen(&stop, &tx).is_none());
        drop(rx);
        stop.store(false, Ordering::Relaxed);
        assert!(recovery.reopen(&stop, &tx).is_none());
        assert_eq!(recovery.attempt, 0);
    }

    #[test]
    fn reopened_mic_keeps_the_budget_until_data_and_respects_the_previous_end() {
        let (mut producer, mut consumer) = RingBuffer::<f32>::new(64);
        let stop = Arc::new(AtomicBool::new(false));
        let clock = SessionClock::default();
        let (tx, mut rx) = mpsc::channel(4);
        let mut end_ms = 500;
        let mut recovery = Some(MicRecovery {
            deadline: Instant::now() + MIC_REOPEN_BUDGET,
            attempt: 2,
        });
        // A successful activation without samples must preserve both values.
        let drain =
            |consumer: &mut Consumer<f32>, end_ms: &mut u64, recovery: &mut Option<MicRecovery>| {
                run_mic_loop(
                    consumer,
                    16_000,
                    1,
                    &stop,
                    &clock,
                    &tx,
                    Duration::ZERO,
                    end_ms,
                    recovery,
                )
            };
        assert_eq!(
            drain(&mut consumer, &mut end_ms, &mut recovery),
            MicExit::Stalled
        );
        assert_eq!(recovery.as_ref().map(|budget| budget.attempt), Some(2));
        assert_eq!(end_ms, 500);

        // Sixteen mono samples last 1 ms. The device clock starts afresh.
        assert!(producer.push_entire_slice(&[0.5; 16]).is_ok());
        assert_eq!(
            drain(&mut consumer, &mut end_ms, &mut recovery),
            MicExit::Stalled
        );
        assert_eq!(
            rx.try_recv().map(|chunk| chunk.capture_start_ms).ok(),
            Some(500)
        );
        assert_eq!(end_ms, 501);
        assert!(recovery.is_none());
    }

    /// Manual spike (task 2.2, design §6.4): start any process playing audio
    /// (e.g. a browser tab), then run
    ///   LISTEN_SPIKE_PID=<pid> cargo test process_loopback_spike -- --ignored --nocapture
    /// Expected: a steady stream of raw 48 kHz stereo frames whose RMS rises
    /// while the target process plays sound and falls to ~0 when it stops.
    /// A target whose audio process loopback cannot hear (a Teams call)
    /// switches to the meeting's render endpoint after a few seconds
    /// and keeps delivering audio; give it time with LISTEN_SPIKE_SECS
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

    /// The default-device watcher only fires for a stream pinned to a
    /// different endpoint, and never duplicates a pending switch request.
    #[test]
    fn default_switch_requests_require_a_pinned_mismatch() {
        let route = |current: Option<&str>, requested: Option<&str>| DeviceRouting {
            current: current.map(str::to_string),
            requested: requested.map(str::to_string),
            ..DeviceRouting::default()
        };
        // The user swapped the default output device mid-session.
        assert!(needs_default_switch(&route(Some("endpoint-a"), None), "endpoint-b"));
        // Already capturing the default: nothing to do.
        assert!(!needs_default_switch(&route(Some("endpoint-b"), None), "endpoint-b"));
        // A request is pending handoff to the worker: do not duplicate it.
        assert!(!needs_default_switch(
            &route(Some("endpoint-a"), Some("endpoint-b")),
            "endpoint-b"
        ));
        // Between streams the next activation already honors `requested`.
        assert!(!needs_default_switch(&route(None, None), "endpoint-b"));
    }

    /// Manual spike (task 2.2): the generic Meeting path binds the current
    /// default render endpoint. Run with any audio playing on the system:
    ///   cargo test device_loopback_spike -- --ignored --nocapture
    /// Expected: a steady stream of raw 48 kHz stereo frames whose RMS rises
    /// while any app plays sound; switching the default output device
    /// mid-run keeps audio flowing from the new endpoint.
    #[tokio::test]
    #[ignore = "manual spike: needs a default render endpoint that is playing audio"]
    async fn device_loopback_spike() {
        let secs: u64 = std::env::var("LISTEN_SPIKE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);

        let engine = WinCaptureEngine::new();
        let (tx, mut rx) = mpsc::channel::<AudioChunk>(1024);
        engine
            .start_device_capture(tx)
            .await
            .expect("start_device_capture failed");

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
        assert!(
            chunks > 0,
            "no audio chunks captured from the default endpoint"
        );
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

    #[tokio::test]
    async fn mic_loop_exits_when_ring_stays_empty() {
        // A dead stream (invalidated device) never feeds the ring: the loop
        // must break out after `stall_timeout` instead of spinning forever.
        let (_producer, mut consumer) = RingBuffer::<f32>::new(1024);
        let stop = Arc::new(AtomicBool::new(false));
        let clock = SessionClock::default();
        let (tx, mut rx) = mpsc::channel::<AudioChunk>(16);

        let done = Arc::new(AtomicBool::new(false));
        let worker = {
            let done = done.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                let exit = run_mic_loop(
                    &mut consumer,
                    48_000,
                    2,
                    &stop,
                    &clock,
                    &tx,
                    Duration::from_millis(60),
                    &mut 0,
                    &mut None,
                );
                assert_eq!(exit, MicExit::Stalled);
                done.store(true, Ordering::Relaxed);
            })
        };

        // 60 ms stall budget plus poll slack; a broken detection would spin.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done.load(Ordering::Relaxed) {
            assert!(Instant::now() < deadline, "mic loop did not exit on stall");
            std::thread::sleep(Duration::from_millis(10));
        }
        worker.join().expect("mic worker panicked");
        // Dropping the worker ends the sender: downstream sees the track end.
        assert!(
            rx.recv().await.is_none(),
            "no chunks should be emitted on a stalled track"
        );
    }

    #[tokio::test]
    async fn mic_loop_drains_ring_then_stops_on_flag() {
        // Live data resets the stall timer, so a healthy track keeps draining
        // and only the stop flag (never the stall detection) ends the loop.
        let (mut producer, mut consumer) = RingBuffer::<f32>::new(48_000);
        let stop = Arc::new(AtomicBool::new(false));
        let clock = SessionClock::default();
        let (tx, mut rx) = mpsc::channel::<AudioChunk>(16);

        let frames = vec![0.5f32; 960]; // 10 ms worth of 48 kHz stereo
        let _ = producer.push_entire_slice(&frames); // ring has ample room

        let worker_stop = stop.clone();
        let worker = std::thread::spawn(move || {
            run_mic_loop(
                &mut consumer,
                48_000,
                2,
                &worker_stop,
                &clock,
                &tx,
                Duration::from_millis(60),
                &mut 0,
                &mut None,
            )
        });

        let chunk = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("ring data should be emitted well within the stall budget")
            .expect("sender should still be live");
        assert_eq!(chunk.capture_start_ms, 0);
        assert_eq!(chunk.sample_rate, 48_000);
        assert_eq!(chunk.channels, 2);
        assert_eq!(chunk.pcm_data, frames);

        stop.store(true, Ordering::Relaxed);
        let join = tokio::task::spawn_blocking(move || worker.join());
        let exit = tokio::time::timeout(Duration::from_secs(2), join)
            .await
            .expect("mic loop should stop promptly via the stop flag")
            .expect("join handle aborted")
            .expect("mic worker panicked");
        assert_eq!(exit, MicExit::Stopped);
    }
}
