# Requirements

## Functional Requirements

- [ ] **FR-1 实时临时字幕**：会话录制中，某轨开始语音后 ≤2s 内显示该轨的
  临时字幕（tentative），并在说话持续期间以 ≤2s 间隔原地重写（同 `line_id`）。
- [ ] **FR-2 最终字幕替换**：VAD 段转写完成后，以 `is_final=true` 的字幕行
  替换临时字幕；final 文本必须与该段持久化到 DB 的文本一致（同一来源）。
- [ ] **FR-3 双轨覆盖**：mic 轨与 loopback 轨各自独立产出字幕；无 loopback
  轨的会话（纯听写）只有 mic 轨字幕。
- [ ] **FR-4 持久化不变**：字幕旁路不得影响现有持久化路径；DB 段、回填
  （rehydration）、stop-time retry 语义与现状完全一致。
- [ ] **FR-5 生命周期清理**：pause 停止字幕产出并清空窗口；resume 后窗口
  从零开始；stop 释放所有窗口任务与 VAD 实例，无泄漏、无残留事件。
- [ ] **FR-6 优雅退化**：窗口转写失败、引擎忙（上一窗口未完成）或模型未
  加载时跳过本轮 tentative，不影响 final 字幕与持久化；不得产生错误弹窗
  或重复文本。
- [ ] **FR-7 无重复显示**：同一语音内容不得同时以 tentative 与 final 重复
  显示；段边界处允许极小范围的文本重叠（窗口与上游 VAD 段边界偏差所致）。
- [ ] **FR-8 时间轴一致**：字幕 `start_ms` 为会话相对毫秒，与
  `ListenTranscriptEvent` 及 UI `formatTimestamp` 的时间轴一致。

## User Scenarios

1. **会议边说边看**：用户在会议模式下开会，自己说话（mic 轨）过程中字幕
   持续滚动出现；对方通过进程 loopback 说话时同样实时出字。说完一句后该句
   被最终文本锁定。
2. **听写模式**：用户不选目标进程开始听写，只有 mic 轨；说话中实时出字，
   停顿后该句锁定。
3. **模型慢/冷启动**：模型尚在加载或引擎被段转写占用时，临时字幕缺席但
   最终字幕照常出现——体验退化为现状，无报错。
4. **切换页面**：录制中切到 History 再切回，回填逻辑照常加载已持久化的
   段落；live 字幕流随后继续（现有 captions/transcripts 合并渲染不变）。

## Acceptance Criteria

- 快模型（parakeet/transcribe-cpp）下，从开始说话到首条 tentative 字幕
  的延迟 ≤ 2s。
- 会话结束后 DB 段落与 final 字幕行文本逐一对应，无字幕专有的额外段落。
- `cargo test`（listen 模块）通过；前端 `bunx tsc --noEmit` 通过（前端应
  零改动）。
