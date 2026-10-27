# Proposal: Listen 状态悬浮窗增加实时转写结果（双形态升级）

## Context

- 需求来源：用户反馈"听写并出听写结果的悬浮框"没有落地。经查证，这不是漏实现——[add-kiword-listen-module](../../archive/2026-09-19-add-kiword-listen-module/design.md) spec §3.4 把悬浮窗拆成了两层：②"悬浮听写/会议状态窗口"（本次范围，已实现，即 `listen_status_overlay` 状态药丸）和 ③"字幕悬浮窗"（P2，明确未排期）。
- 现状：Meeting/Lecture/Dictation 会话进行中只有一枚 240x48 的状态药丸（状态点 + 文案 + 时长 + 模式），**不显示任何转写结果**；用户要看内容必须打开主窗口的 Meeting 面板。
- 数据已就绪：后端在分段入库成功后通过 `ListenTranscriptEvent`（`listen-transcript-event`）**广播到所有 webview**（[session.rs](../../../handy_core/src-tauri/src/listen/session.rs) collector），状态悬浮窗作为独立 webview 可以直接订阅，零新增后端事件。
- 本变更采用用户确认的方案 A：**升级现有 status-overlay**，仿上游 `RecordingOverlay` 的 Minimal/Live 双形态思路——药丸可展开为实时转写面板，不新增窗口。

## Goals

- 会话进行中，状态药丸可一键展开为"实时转写面板"：显示最近分段（说话人前缀 + 文本），新分段到达自动滚动跟随；用户上滑阅读历史时暂停跟随。
- 窗口形态切换由 Rust 端驱动（新 specta command：`set_size` + bottom-center 重定位，锚定底边向上生长），沿用上游 overlay.rs 的窗口操作惯例。
- 前端零新增后端事件：直接订阅已广播的 `listen-transcript-event`；继续手写镜像类型，保持悬浮窗 bundle 最小。
- 会话重启（新 `meeting_id`）/ 结束（Idle/Done）时，前端面板状态和 Rust 端窗口尺寸均复位为 Pill。

## Non-Goals（本次不做）

- **不做逐字流式（partial）文本**：后端管线只有分段级最终文本（VAD 端点分段 + ASR 完成 + 后处理后入库才 emit）；新增 partial 是管线层能力（P2 字幕窗的前置），本次不设计。
- **不在悬浮窗显示转写失败**（`ListenTranscriptFailed`）：主窗口 Meeting 面板已有错误条，悬浮窗保持极简。
- **不做 P2 双语翻译字幕**：沿用原 spec ③ 的规划，后续单独排期（届时可能是独立 `subtitle_overlay` 窗口）。
- **不持久化展开/收起偏好**：会话内存态即可，每次会话默认收起。
- **不改会议进行中的位置策略**（光标屏跟随、Top/Bottom 设置项是上游 overlay 的能力）：status overlay 维持主显示器底部居中。
