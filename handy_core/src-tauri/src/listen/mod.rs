// kiword Listen business layer (design §3.2).
//
// Session lifecycle, speaker resolution and storage live here; platform
// capture and transcription bridging live in `adapters`. Per the project
// rules, Listen never adds business code to upstream `handy_core` sources.

pub mod agent;
pub mod agent_bar;
pub mod attachments;
pub(crate) mod audio_recorder;
pub mod caption_lines;
pub mod claude_bar;
pub mod claude_connect;
pub mod commands;
pub mod contacts;
pub mod correction;
pub mod correction_queue;
pub mod import;
pub(crate) mod line_split;
pub mod loopback_silence;
pub(crate) mod migrations;
pub mod mixer;
pub mod processes;
// Offline replay harness for speaker attribution (task 5.1); test-only so it
// stays out of release builds.
#[cfg(test)]
mod replay;
pub mod session;
pub mod side_tap;
pub mod skills;
pub mod speaker;
pub mod status_overlay;
pub mod storage;
pub mod voice;

use std::sync::Arc;

use tauri::{AppHandle, Manager};

use crate::settings::get_settings;

/// Wire the listen module into the app: construct its own manager and
/// register it as Tauri managed state (design §5.2).
pub fn init(app_handle: &AppHandle) {
    // Hidden at boot; the session state machine shows/hides it (design §3.4 ②).
    status_overlay::create_status_overlay(app_handle);

    // Listen owns its own database; a failure here must not take the app
    // down, but it must be visible (NFR-4). The Arc is shared by the session
    // manager (writer) and the history commands (readers).
    let storage = match storage::StorageManager::new(app_handle) {
        Ok(mgr) => {
            let storage = Arc::new(mgr);
            app_handle.manage(Arc::clone(&storage));
            storage
        }
        Err(e) => {
            log::error!("Failed to initialize listen storage: {e:#}");
            return;
        }
    };

    // Retention sweep (design decision 7): at startup, drop recordings older
    // than the configured window. Only the audio is removed — meetings,
    // transcripts and highlights stay; an unset/zero window keeps everything.
    // Best-effort: a failure is logged, never fatal.
    if let Some(days) = get_settings(app_handle).retention_days.filter(|d| *d > 0) {
        let cutoff = chrono::Utc::now().timestamp_millis() - days as i64 * 86_400_000;
        match storage.prune_audio_before(cutoff) {
            Ok(0) => {}
            Ok(n) => log::info!("listen retention pruned {n} recording(s) older than {days} day(s)"),
            Err(e) => log::warn!("listen retention sweep failed: {e:#}"),
        }
    }

    // Agent chat runtime (add-listen-agent-chat, design D1/D8): one manager
    // owns every protocol child; turns keep running while the user is on
    // another page or conversation.
    let emit_app = app_handle.clone();
    let emit: agent::manager::EventEmitter =
        Arc::new(move |event: agent::event::ListenAgentChatEvent| {
            use tauri_specta::Event;
            let _ = event.emit(&emit_app);
        });
    let agent_chat = Arc::new(agent::manager::AgentChatManager::new(
        Arc::clone(&storage),
        Arc::new(agent::adapters::TransportAdapterFactory),
        emit,
        agent::manager::AgentChatConfig::default(),
    ));
    agent_chat.start_idle_eviction();
    app_handle.manage(Arc::clone(&agent_chat));

    #[cfg(windows)]
    {
        use tauri_specta::Event;

        let observer: Arc<dyn crate::adapters::MeetingObserver> =
            Arc::new(crate::adapters::AppMeetingObserver);
        // A meeting app whose audio process loopback cannot hear (Teams call
        // audio) is surfaced to the Meeting UI.
        let app = app_handle.clone();
        let engine = crate::adapters::WinCaptureEngine::new().with_silence_sink(Arc::new(
            move |event: loopback_silence::ListenLoopbackSilentEvent| {
                let _ = event.emit(&app);
            },
        ));
        app_handle.manage(session::SessionManager::new(
            Arc::new(engine),
            Some(observer),
            Arc::clone(&storage),
        ));
    }
    // Other platforms get a stub engine: the lifecycle commands stay
    // registered and report "capture is only available on Windows" instead
    // of failing state extraction.
    #[cfg(not(windows))]
    {
        app_handle.manage(session::SessionManager::new(
            Arc::new(crate::adapters::UnsupportedCaptureEngine),
            None,
            Arc::clone(&storage),
        ));
    }
    let provider: Arc<dyn contacts::ContactProvider> =
        Arc::new(contacts::LocalContactProvider::new(storage));
    app_handle.manage(provider);
}
