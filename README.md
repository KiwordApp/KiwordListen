# Kiword Listen

<div align="center">

<img src="https://www.kiword.app/assets/listen-logo.webp" alt="Kiword Listen — on-device AI meeting transcription with speaker recognition" width="96" />

**On-device AI meeting & lecture transcription with speaker recognition — private, no cloud storage.**

[Website](https://www.kiword.app/listen/) · [Download](https://github.com/KiwordApp/KiwordListen/releases/latest) · [Issue Tracker](https://github.com/KiwordApp/KiwordListen/issues) · [Upstream: Handy](https://github.com/cjpais/Handy)

![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11-0078D6?logo=windows11&logoColor=white)
![License](https://img.shields.io/badge/core%20license-MIT-green)
![Built on Handy](https://img.shields.io/badge/built%20on-Handy-8A2BE2)
![Claude MCP](https://img.shields.io/badge/Claude-MCP%20ready-00A4E4)

</div>

**Kiword Listen** is a privacy-first desktop app that turns meetings and lectures into structured, searchable transcripts — entirely on your PC. It captures audio at the **process level** (only Zoom, Teams, or your browser — never your email pings), recognizes **who is speaking** with an on-device voiceprint engine, and lets Claude act as your real-time meeting assistant through a **local MCP server**. No audio, transcript, or voiceprint ever leaves your machine.

> *"The on-device auditory intelligence for your AI agents. 100% private, zero-cloud."*

Kiword Listen is built on top of [Handy](https://github.com/cjpais/Handy), the open-source on-device speech-to-text project, and extends it with process-loopback capture, speaker recognition, AI-agent integration, and meeting/lecture workflows.

## Why Kiword Listen?

| | Kiword Listen | Cloud meeting bots |
| --- | --- | --- |
| Audio leaves your PC | **Never** | Always |
| Bot joins your call | **No** — pure local capture | Yes, visible to everyone |
| Virtual audio drivers | **Not required** (native WASAPI loopback) | Often required |
| Speaker recognition | **On-device** voiceprints | Uploaded to cloud |
| Works without an internet connection | **Yes** | No |
| AI assistant access | **Local MCP server** for Claude | Vendor-locked |

## Core Features

### Process-Level Audio Capture (Windows Native)

- Captures sound from a **specific application** — `Zoom.exe`, `Teams.exe`, `Chrome.exe`, `Spotify.exe` and more — using the native **WASAPI Process Loopback** API (Windows 10 Build 20348+ / Windows 11).
- No third-party virtual audio cables, no drivers to install. It works out of the box.
- System noise is automatically isolated: notifications and ringtones never leak into your transcript.

### Meeting & Lecture Modes

- **Meeting mode**: record your microphone and the meeting app simultaneously; speakers are separated automatically.
- **Lecture mode**: record a browser or system audio for hours of single-speaker talks, with automatic Markdown chaptering by silence and semantics.

### On-Device Speaker Recognition (Voice ID)

- A lightweight local embedding engine distinguishes `Speaker 1`, `Speaker 2`, … in real time.
- Rename a speaker once (e.g. "Alex") and the voiceprint is stored in a local SQLite database — every future meeting, Alex is labeled automatically via cosine-similarity matching.

### Structured Transcripts & One-Click Export

- Speaker-labeled, timestamped transcript paragraphs.
- Three always-visible copy formats:
  - **Clean Text** — pure prose, no timestamps or symbols.
  - **Markdown** — `**Alex**: text`, ready for Notion / Obsidian.
  - **HTML** — lightly styled rich text for Gmail / Outlook / Word.

### Local History with Instant Search

- Every session is stored locally and listed by date, duration, type, and participants.
- Full-text keyword search with highlighting, powered by **SQLite FTS5**.
- Delete single sessions or batch-clean cached audio to reclaim disk space.

### Agent Chat and Local MCP Integration

Kiword Listen ships a built-in Agent Chat that runs Claude Code, Codex, Gemini CLI, OpenCode, or Qwen Code using the CLI you are already signed in to. For external agents, one-click local MCP setup targets Claude Desktop, Claude Code, Codex, and WorkBuddy; any other MCP client can connect manually. The local MCP server (`kiword-listen-mcp-server.exe`, stdio protocol) exposes 14 local tools and can write summaries and action items back.

Tools exposed to Claude and other AI agents:

| Tool | Description |
| --- | --- |
| `get_app_status` | Report whether Kiword Listen and `listen.db` are installed and ready, plus the winget command and download links. |
| `install_listen` | Start installing the desktop app: detached `winget install --id Kiword.Listen -e` on Windows when available, otherwise open the download page. |
| `get_live_transcript` | Pull the last N minutes of cleaned transcript during a live meeting for real-time advice. |
| `get_active_participants` | List the people heard in the meeting in progress, each with its resolved person ID. |
| `list_meetings` | List meetings newest first, filtered by date range, status, mode, folder or participant. |
| `list_action_items` | List action items across meetings, filtered by assignee, requester or status. |
| `get_person` | Describe one person by ID, name or email: identifiers, companies, recent meetings, open items and frequent co-attendees. |
| `search_people` | Search people by name or email; each candidate carries its local person ID plus company/email context so same-name people can be told apart. |
| `get_company` | Describe one company by email domain or name: its people, meetings and open action items. |
| `search_meetings` | Full-text search across transcripts, user scratchpads and AI summaries. |
| `get_meeting_overview` | Read one meeting by ID: title, attendees, scratchpad, summary and action items. |
| `get_transcript_segment` | Read a meeting's transcript segments by ID, optionally filtered by speaker, time window or keyword. |
| `write_meeting_summary` | Write (whole-replace) the AI-enhanced summary of a meeting as titled sections. |
| `write_meeting_action_items` | Write a meeting's action items, identifying each assignee or requester by person ID, name or speaker. |

**Install from npm / Official MCP Registry:** run `npx -y @kiwordapp/listen-mcp@latest`, or add the server to any MCP client; it connects and helps install the desktop app when it is missing (`get_app_status` and `install_listen`):

```json
{
  "mcpServers": {
    "kiword-listen": {
      "command": "npx",
      "args": ["-y", "@kiwordapp/listen-mcp@latest"]
    }
  }
}
```

`@latest` resolves the newest published version the next time the MCP process starts. The server is listed in the Official MCP Registry as `io.github.KiwordApp/kiword-listen`.

**Connect from the app:** open **Settings → MCP** in the app and use the one-click setup for Claude Desktop, Claude Code, Codex, or WorkBuddy. For any other stdio MCP client, point it at the MCP server binary shipped next to the app executable (default install folder `%LOCALAPPDATA%\Listen\`):

```json
{
  "mcpServers": {
    "kiword-listen": {
      "command": "C:\\Users\\<you>\\AppData\\Local\\Listen\\kiword-listen-mcp-server.exe",
      "args": ["--db", "C:\\Users\\<you>\\AppData\\Roaming\\app.kiword.listen\\listen.db"]
    }
  }
}
```

No API key, no account, no network: the server reads the local `listen.db` directly.

### Google Workspace Sync

- **Contacts**: type a few letters while renaming a speaker and pick from your Google Contacts; the voiceprint is bound to that person's email.
- **Tasks**: send extracted action items to Google Tasks in one click.
- **Calendar**: running sessions pick up the current Google Calendar event as the transcript title.

### Skill Management

Extend Kiword Listen with 20 scenario Skills for meetings, learning, and interviews from the [KiwordListen Skills catalog](https://github.com/KiwordApp/KiwordListen-skills). In the sidebar, open **Skill → Browse** to search by scenario — the catalog is fetched online once, then available without an internet connection. Install a skill in one click to Codex, Claude Code, or WorkBuddy, fork it as your own, restore the official version, or export a ZIP for other apps. **My Skills** lists what Codex has installed and the ZIP archives exported for Claude; Codex verifies files before updating or uninstalling and flags any conflicts at the shown path.

From a session's detail view, pick **Use Skill**: Codex installs the Skill and continues; Claude first needs the exported ZIP uploaded and enabled, then the handoff confirmed. Copy the starter prompt and paste it into your agent. If only the Codex CLI is installed, launch `codex` yourself. On first MCP use, verify the tools are available inside your agent.

### Live Bilingual Subtitles (Coming Soon)

- Always-on-top, borderless HUD at the bottom of your screen (`Ctrl + Shift + L` to toggle).
- Foreign-language original on top, your language highlighted below. End-to-end latency under 1 second.
- Adjustable opacity and font size.

## Privacy by Design

- 100% on-device processing: speech recognition runs locally with **Vulkan GPU acceleration**, and speaker separation uses on-device CAM++ voiceprints.
- Audio, transcripts, and voiceprint vectors stay in `%LOCALAPPDATA%\kiword\data\`.
- Designed for ≤ 20% CPU and ≤ 1.5 GB RAM on mainstream laptops.
- The app proudly states: *"100% On-Device Processing. No audio leaves this PC."*

## Roadmap

- [x] Monorepo based on the Handy upstream core
- [ ] **Phase 1** — WASAPI process-loopback capture, local Whisper transcription, Markdown/HTML export, history UI
- [ ] **Phase 2** — Voice ID with SQLite voiceprint persistence, Local MCP Server for Claude Desktop, Google Contacts sync
- [ ] **Phase 3** — Claude-driven email & task automation, live bilingual subtitle overlay, Founders Club beta

## Availability

Kiword Listen is free and open source under the MIT license:

- **Free, MIT licensed, no account required.** Install with one command on Windows 10/11:

  ```powershell
  winget install --id Kiword.Listen -e
  ```

  Or download the latest build from [GitHub Releases](https://github.com/KiwordApp/KiwordListen/releases/latest), or visit [kiword.app/listen](https://www.kiword.app/listen). Source: [github.com/KiwordApp/KiwordListen](https://github.com/KiwordApp/KiwordListen).
- **Platform:** Windows 10/11 today; macOS coming soon. See the [Kiword Listen page](https://www.kiword.app/listen/) for features, [setup and MCP guide](https://www.kiword.app/support/kiword-listen), and comparisons.
- **Optional commercial app:** the Kiword desktop app (AI dictation & translation for school, work, and home) is a separate paid product at [kiword.app](https://www.kiword.app/).

## Development

This repository is a monorepo:

```
.
├── handy_core/     # Upstream Handy core — Rust + Tauri transcription engine (kept close to upstream)
└── src/listen/     # Kiword Listen product UI and business logic
```

Prerequisites: [Rust](https://rustup.rs/) (latest stable) and [Bun](https://bun.sh/).

```bash
cd handy_core
bun install
bun run tauri dev
```

For platform-specific build instructions, see [handy_core/BUILD.md](handy_core/BUILD.md).

## Credits & Attribution

Kiword Listen is built on [Handy](https://github.com/cjpais/Handy) by [cjpais](https://github.com/cjpais) and its contributors — an excellent open-source, on-device speech-to-text foundation. The upstream engine in `handy_core/` retains Handy's MIT license (see [handy_core/LICENSE](handy_core/LICENSE)). Per Handy's licensing terms, the Handy name and brand assets are not open source; Kiword Listen is independently branded and is not endorsed by the Handy project.

Standing on the shoulders of:

- [Whisper](https://github.com/openai/whisper) (OpenAI) and [whisper.cpp](https://github.com/ggml-org/whisper.cpp) / ggml — local speech recognition
- [Silero VAD](https://github.com/snakers4/silero-vad) — voice activity detection
- [Tauri](https://tauri.app/) — the Rust-based app framework

## License

Kiword Listen is released under the MIT License — see [LICENSE](LICENSE). The upstream core in `handy_core/` retains Handy's MIT license — see [handy_core/LICENSE](handy_core/LICENSE).
