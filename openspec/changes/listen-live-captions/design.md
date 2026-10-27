# Technical Design

## Architecture

```
mic_rx / loopback_rx (AudioChunk)
        │
        ▼
pump_track (listen/session.rs, 每轨一个 pump task)
        │
        ├──→ ExternalAudioFrame → ExternalAudioSession（上游管线，不动）
        │        └─ VAD 段 → batch 转写 → SessionEvent::Transcript(final)
        │              └─ listen 桥接 → PipelineEvent → collector
        │                    ├─ 持久化 DB（不动）
        │                    ├─ ListenTranscriptEvent（不动）
        │                    └─ ★ notify_caption_final(段文本, 时间戳, track)
        │
        └──★ chunk 旁路 → CaptionWorker（新模块 listen/caption.rs）
                 ├─ 每轨 VAD detector（create_vad_detector，vad_backend 设置）
                 ├─ 语音期窗口：Speech 开窗 → 每 WINDOW_INTERVAL_MS tick
                 │    └─ spawn_blocking 重转整窗 → tentative StreamCaptionEvent
                 ├─ 静音 hangover → 停止 tick，窗口 pending-final
                 └─ 收到 notify_caption_final → 发 final caption + 清窗 + line_id 递增
```

★ 标记为本变更的全部新代码；其余为现有数据流。

## New Module: `src-tauri/src/listen/caption.rs`

### CaptionWorker

- `Arc<CaptionWorker>`，由 `start_with` 构造，克隆进各 `pump_track` 与桥接处。
- 内部：每轨一个 `TrackWindow`（`Mutex`/原子字段），共享 `AppHandle`（emit
  事件）、`tm: Arc<TranscriptionManager>`、`started_at`（会话起点，用于
  `capture_start_ms → start_ms` 换算）、`line_id` 计数器（全局递增，
  `AtomicU64`）。
- `feed(track, chunk)`：pump_track 每个 chunk 调一次。chunk 内按帧送
  `TrackWindow` 的 VAD detector，累积 PCM（保留原始采样率，转写前重采样）。
- `finalize_segment(track, start_ms, end_ms, text)`：桥接处收到
  `SessionEvent::Transcript` 后调用。发 final caption（该段文本），清空该轨
  窗口并使 pending 的窗口转写结果失效（epoch 递增）。
- `reset()`：pause/stop 时调用，清窗、epoch 递增。

### TrackWindow 状态机

```
Silent ──Speech──▶ Open(line_id, pcm=[], vad hangover 计数)
Open ──每 WINDOW_INTERVAL_MS tick──▶ spawn 窗口转写（busy 则跳过）
Open ──静音 hangover 超限──▶ PendingFinal（停 tick，保留窗内 pending 结果）
Open|PendingFinal ──finalize_segment──▶ 发 final caption → 清窗 → Silent
Open|PendingFinal ──Speech──▶ 保持/继续 Open（不换行）
Silent 持续 ──finalize 前收到残留窗口结果──▶ 若文本非空且 epoch 有效
              ──▶ 发 final caption（自闭合）；否则丢弃
```

- **VAD 判定**：`create_vad_detector(get_settings(app).vad_backend, &app)`
  每轨一个实例；chunk 内逐帧 `push_frame`，与上游 recorder 同款用法
  （`VadFrame::Speech` / `VadFrame::Noise`）。静音 hangover 取 recorder 的
  offline 档语义（语音结束即准备收口），与上游段 VAD 无耦合。
- **窗口转写**：`spawn_blocking(move || transcriber(pcm16k))`——直接复用
  `start_with` 已构造的 `transcriber`（含 ensure_model_loaded 自愈）。
  busy 标志（`AtomicBool` per track）防止转写积压；失败仅 `log::debug`。
- **PCM 重采样**：复用 audio_toolkit 公开的重采样助手，将 chunk 累积到
  16kHz mono 后转写（与上游 pipeline 给 `transcriber` 的输入规格一致）。

### 事件发射

- 直接构造上游定义的 `StreamCaptionEvent` 并 `.emit(app)`（`tauri_specta`
  公开事件类型，不改上游代码）：
  - tentative：`{ line_id, speaker: "", text, start_ms, is_final: false }`
  - final：`{ line_id, speaker: "", text: 段文本, start_ms: 段 start_ms,
    is_final: true }`
- `start_ms` 换算：`capture_start_ms - started_at`（与 DB/回填的
  wall-clock→session-relative 换算一致）。
- speaker 传空串：MeetingModule 用 `ListenSpeakerActiveEvent` 给行盖名
  （现有逻辑，[MeetingModule.tsx:366-368]），status-overlay 同样自跟踪。

### 与 final 的对齐语义（防重复/防丢失）

- 每个上游 VAD 段 final 恰好产生一行 final caption，文本 = 段文本 =
  DB 文本（三处同源）。
- 窗口与上游 VAD 段边界存在 hangover 偏差：段 final 清窗后，残留尾音在
  下一窗口参与转写，边界处允许 1-2 词重叠（FR-7）。
- epoch（`AtomicU64` per track）：每次 finalize/reset 递增；窗口转写结果
  回来时 epoch 不匹配则丢弃，杜绝过期 tentative 覆盖 final。
- 窗口转写晚于静音收口且无 finalize 到来（VAD 分歧：窗口认为说完、上游
  段未切出）→ 残留结果自闭合为 final caption；上游段随后到达时按普通段
  再发一行（重复文本窗口极小，且 DB 仍唯一——可接受，log 记录）。

## Engine Scheduling

- 窗口转写与段转写共享引擎 mutex，均为短临界区串行（与现状双轨段转写
  相同模式）。
- 快模型：1.5s 窗口转写 ~50-100ms，引擎占用 <10%。
- 慢模型（ONNX CPU）：窗口转写耗时 ≥ tick 间隔 → busy 跳过生效，tentative
  自动消失，退化现状；无需模型能力门控。

## Frontend Impact

**零改动。** MeetingModule 现有渲染规则已完备：

- captions 存在时 live 显示只取 `[history, ...captions]`，transcripts 实时
  事件不再重复渲染（[MeetingModule.tsx:585]）——caption 旁路不会造成双源
  重复。
- 同 `line_id` 重写 tentative、`is_final` 锁定、空 final 文本丢弃均已实现。

## Failure & Lifecycle

- pause：`reset()`；resume 重建 pump 时窗口自然从零开始。
- stop：worker drop + epoch 失效；pending 转写结果被丢弃，不影响 stop-time
  retry 持久化。
- 模型未加载：transcriber 内自愈（现有逻辑），失败按 FR-6 静默跳过。

## Testing Strategy

- 单元测试（listen 模块内，`app: None` 风格不可行——worker 需要 emit；
  采用纯状态机单测）：TrackWindow 的开窗/tick 跳过/finalize/epoch 失效
  状态转换。
- 手动验证：会议模式双轨说话，观察 tentative 滚动与 final 替换；pause/
  resume/stop 后无残留字幕事件；DB 段落与 final 字幕对照。
