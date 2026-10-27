# Proposal: Listen 实时字幕（滚动窗口伪流式）

## Context

Listen 会议/听写会话的 live transcript 目前依赖上游 VAD 分段 batch 管线：
音频 → VAD 切段（hangover 尾部）→ 整段 batch 转写 → 持久化 → `ListenTranscriptEvent`。
用户必须**说完一整句**（段边界 + 转写完成）才能看到文本，无法"边说边看"。

会议场景需要字级实时感字幕。上游 Handy 的真流式路径（`StreamRouter` +
stream worker）不适用：单通道设计装不下 mic + loopback 双轨，且流式 worker
独占引擎会饿死段转写。

已确认运行环境为 transcribe-cpp 引擎 + parakeet 类快模型（batch 转写几十倍
实时），滚动窗口重转成本可控。

## Goals

- 说话过程中即显示临时字幕（tentative，原地重写），感知延迟 ≤ 窗口间隔（~1.5s）
- VAD 段转写完成后用最终文本替换临时字幕，**显示与 DB 同源**
- mic / loopback 双轨均产出字幕
- 上游 Handy 核心文件（managers/、audio_toolkit/、actions.rs）**零改动**，
  全部新代码落在 `listen/` 模块内
- 前端零改动：复用 `StreamCaptionEvent` 事件（MeetingModule 与 status-overlay
  已有订阅渲染，tentative 重写 / final 追加语义完全匹配）
- 持久化行为不变（VAD 段 final 照旧入 DB，回填逻辑不受影响）

## Non-Goals

- 不接上游真流式 worker（`start_stream` / `StreamRouter` / stream worker）
- 不修改 `ExternalAudioSession` 管线与 VAD 分段语义
- 不改 LLM 后处理（当前未接；未来接入后本方案不受影响——final 文本仍来自
  上游段事件）
- 不新增设置项（v1 默认开启，无开关）
- 不做说话人自动识别（speaker 归属仍走现有 `LiveSpeakerEvent` observer，
  caption 事件 speaker 传空串）

## Key Decisions

| 决策 | 选择 | 理由 |
|---|---|---|
| 流式实现方式 | listen 侧滚动窗口重转（伪流式） | 双轨可用、引擎模式与 batch 兼容、上游零改动 |
| 字幕事件 | 直接 emit `StreamCaptionEvent` | 前端已有完整渲染路径，零前端改动 |
| final 文本来源 | 上游 VAD 段 final（`SessionEvent::Transcript`） | 显示/持久化同源，避免文本分叉 |
| 语音期检测 | 每轨独立 `create_vad_detector` 实例 | 上游 `SessionEvent` 无 speech-start 事件，无法复用 |
| 慢模型兼容 | busy 跳过策略，无模型能力门控 | 窗口转写拿不到锁/太慢则跳过本轮，优雅退化为现状 |
