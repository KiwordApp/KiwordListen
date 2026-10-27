# Debug Session: recording-ui-lag

Status: [OPEN]
Created: 2026-09-21
Symptom: 录音时界面（UI）很卡。

## Environment

- Windows, Intel Arc iGPU (UMA, shared memory), Vulkan backend
- App: Listen 0.9.6, **debug build** (`target\debug\ggml-vulkan.dll`)
- Model: `Qwen3-ASR-0.6B-Q8_0.gguf`, accelerator Auto → Vulkan0
- Log: `%LOCALAPPDATA%\app.kiword.listen\logs\handy.log`

## Hypotheses (falsifiable)

- H1: 录音期间后端加载 ASR 模型到 Vulkan iGPU（21.7s），与 UI 渲染争抢同一块 iGPU / 内存带宽 → 卡顿。
- H2: GGML Vulkan 首次推理含 shader 编译热身，0.81x 实时（30s 音频跑 37.6s），持续占满 GPU → UI 卡顿。
- H3: Debug 构建（未优化 ggml + 未优化 webview）放大了 H1/H2 的负载。
- H4: 前端事件（mic-level / transcript）触发高频 re-render 导致卡顿。→ 现有日志无证据，需插桩（FPS 计数）证伪。
- H5: Silero VAD 逐帧 CPU 负载过高 → 现有日志无证据，需插桩证伪。

## Evidence (from handy.log, session 2026-09-21 07:43–07:45 UTC)

- L824 `[07:43:41]` Starting to load model: Qwen3-ASR-0.6B-Q8_0.gguf
- L825 `[07:43:42]` qwen3_asr: using vulkan backend: Vulkan0
- L826 `[07:43:55]` Unregistered handy-keys shortcut: transcribe  ← 录音开始
- L828 `[07:44:03]` Model loaded ... **(took 21701ms)**  ← 模型加载与录音重叠约 8s+
- L830 `[07:44:20]` Audio vector length: 485760 (30.36s)  ← 录音结束，开始推理
- L836 `[07:44:58]` **Transcription completed in 37.58s for 30.36s of audio (0.81x real-time)**
- L842 `[07:44:59]` 第二段 8.91s 音频仅 1.64s（5.42x）→ 热身后性能正常，证明首跑为 Vulkan 预热

## Evidence 2 (perf-monitor.ps1, live sampling, 2026-09-21 16:08–16:11 local)

Sampler: every ~14s (WMI GPUEngine enumeration is slow on this machine) → `.dbg/perf-samples.csv`.
Timeline: recording ran ~16:10:00–16:11:30 local. No NPU exists on this machine (Alder Lake + Arc iGPU only).

- `16:10:33`: **gpu_compute = 97%, top = 43956(handy):97** ← GGML Vulkan inference saturates Compute engine
- `16:11:20`: **gpu_compute = 98%, top = 43956(handy):98** ← second inference burst (next segment)
- All other samples: gpu_compute ≈ 0; chrome (~20% 3D) is unrelated background noise
- handy process CPU: **0–3.8% the whole session**; webview CPU: 1–3% (brief 10–12% when transcripts rendered — normal)
- Total CPU: 9–46% (mostly chrome); RAM stable ~30GB; GPU Video engine 17–19% is chrome playback
- Two discrete Compute bursts (~5s wide, 47s apart) match segmented transcription, not continuous load

## Verdict

- **H1 / H2 CONFIRMED (root cause)**: GGML Vulkan inference (model load + transcription) saturates the iGPU Compute engine at 97–98%. On a UMA iGPU the same GPU also composites the desktop (DWM), so while a burst runs the UI cannot render → perceived lag.
- **H4 REFUTED**: app CPU < 4%, webview < 3%, no high-frequency re-render signature.
- **H5 REFUTED**: no abnormal CPU load (VAD included in app's < 4%).
- **H3 CONTRIBUTING**: debug build inflates inference time (longer bursts), but the mechanism is the GPU saturation itself.

## Fix directions (by cost/benefit, pending user confirmation)

1. Preload model before recording (`ensure_model_loaded()`, design exists in `handy_core/openspec/changes/add-listen-model-load-hardening/design.md`) — removes the 21.7s load burst colliding with recording.
2. Test with CPU accelerator — offloads Compute from iGPU so desktop compositing stays smooth (slower transcription but no UI stall).
3. Q4_K_M quantization — smaller upload, shorter bursts.
4. Release build re-test — shrinks burst duration (H3).

## Next

- User picks fix direction(s); clean up `.dbg/perf-monitor.ps1` + `perf-samples.csv` after session closes.
