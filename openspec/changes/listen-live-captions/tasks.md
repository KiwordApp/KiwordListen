# Implementation Tasks

## 1. CaptionWorker 模块（`src-tauri/src/listen/caption.rs`，新文件）

- [x] 1.1 定义 `CaptionWorker` 结构：`Arc` 包装；字段含 `app: AppHandle`、
  `tm: Arc<TranscriptionManager>`、`started_at: u64`、全局 `line_id: AtomicU64`、
  每轨 `TrackWindow`（mic / loopback 两槽）。
  （实现偏差：改用注入式 `CaptionEmitter`（可测试），transcriber 由 start_with
  共享传入；`capture_start_ms` 本就是会话相对值，无需 `started_at` 字段。）
- [x] 1.2 实现 `TrackWindow` 状态机：Silent → Open（Speech 开窗，累积 PCM）→
  PendingFinal（静音 hangover 超限，停 tick）；含 `busy: AtomicBool`、
  `epoch: AtomicU64`、`line_id`、`pending_start_ms`、PCM 累积缓冲。
- [x] 1.3 实现 `feed(track, chunk)`：chunk 内逐帧送该轨 VAD detector
  （`create_vad_detector(get_settings().vad_backend, &app)`，实例化于
  worker 构造时）；Speech 开窗 / hangover 收口；每 `WINDOW_INTERVAL_MS`
  tick 触发一次窗口转写（busy 则跳过）。
- [x] 1.4 实现窗口转写任务：`spawn_blocking` 复用 `start_with` 构造的
  `transcriber`；PCM 重采样到 16kHz mono（复用 audio_toolkit 重采样助手）；
  结果回来先校验 epoch 与 busy 标志，匹配则发射 tentative
  `StreamCaptionEvent { line_id, speaker: "", text, start_ms, is_final: false }`，
  不匹配则丢弃。
- [x] 1.5 实现 `finalize_segment(track, start_ms, end_ms, text)`：发射 final
  caption（`is_final: true`，`start_ms` 为段值）；清空该轨窗口；epoch 递增
  使 pending 窗口结果失效；line_id 递增供下一行使用。
  （实现偏差：`StreamCaptionEvent` 无 end_ms 字段，签名为
  `finalize_segment(track, start_ms, text)`。）
- [x] 1.6 实现残留自闭合：PendingFinal/Silent 下收到无 finalize 的有效窗口
  结果且文本非空 → 发 final caption（自闭合）并清窗，`log::debug` 记录。
- [x] 1.7 实现 `reset()`：清两轨窗口、epoch 递增（pause/resume、stop 调用）。

## 2. session.rs 接线（上游文件内 listen 层，不动上游核心管线）

- [x] 2.1 `start_with` 构造 `Arc<CaptionWorker>`（传 app / transcriber /
  started_at），克隆进各 `pump_track` 与 collector 桥接闭包。
  （实现偏差：构造失败仅告警降级为 None，不阻断会话启动；测试路径
  `app: None` 自然得到 None。）
- [x] 2.2 `pump_track` 中在 chunk 送入 `ExternalAudioFrame` 之外旁路调用
  `worker.feed(track, chunk)`（不阻塞上游路径，feed 内部 O(1) 入队/直接处理）。
- [x] 2.3 collector 桥接处：收到 `SessionEvent::Transcript` 后调用
  `worker.finalize_segment(track, start_ms, end_ms, text)`（与现有
  ListenTranscriptEvent 发射并列，不改持久化逻辑）。
  （实现偏差：挂在 `sink.accept` 之后，以接受后的段落文本为准。）
- [x] 2.4 生命周期：pause 时调用 `worker.reset()`；stop 时随 session drop
  自然失效（epoch 防过期事件）；resume 由 `start_with` 重建 worker。
  （实现偏差：resume 复用原 worker（克隆 Arc 重挂 pumps），line_id 跨
  pause/resume 保持连续，优于重建。）

## 3. 单元测试（`caption.rs` 内 `#[cfg(test)]`）

- [x] 3.1 TrackWindow 开窗/tick：Speech 帧开窗、tick 间隔触发、busy 跳过。
- [x] 3.2 finalize 语义：final 发射、清窗、epoch 递增使旧窗口结果被丢弃。
- [x] 3.3 残留自闭合：无 finalize 的有效窗口结果产生 final caption。
- [x] 3.4 reset：清窗 + epoch 失效。

## 4. 验证

- [x] 4.1 `cargo check`（handy_core/ 内）通过。
- [x] 4.2 `cargo test listen::caption`（指定模块，不全量）通过（6/6）。
- [ ] 4.3 手动验证：会议双轨说话，tentative ≤2s 滚动出现并被 final 替换；
  切页返回回填正常、无重复；pause/resume/stop 无残留字幕；DB 段落与
  final 字幕一一对应。
- [x] 4.4 确认上游零改动：`git -C handy_core diff` 无核心管线变更
  （仅 listen 层新增/接线）。
