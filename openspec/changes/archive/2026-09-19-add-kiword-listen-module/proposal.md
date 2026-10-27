# Proposal: kiword Listen 模块（解耦架构接入）

## Context

- 需求来源：[docs/prd/Kiword_Listen_prd.md](../../../docs/prd/Kiword_Listen_prd.md) —— kiword Listen，面向会议/讲座/听写场景的本地 AI 听觉智能模块（进程级录音、声纹识别、本地历史、Google 生态联动、Local MCP Server、实时双语字幕）。
- 现状：仓库由两部分拼接而成——`handy_core/` 是上游 [Handy](https://github.com/cjpais/Handy) 的完整拷贝（保持原样，独立可编译），仓库根目录已有 `src/listen/ui/*`（Kiword 品牌 UI 组件与 `kw-*` 设计令牌）和 `src/types/subscription.ts`，但尚未接入任何构建系统，与 `handy_core` 完全没有打通（且部分组件如 `FeatureGate.tsx` 引用了尚未落地的 `@/kiword/*` 等模块，接入构建时需补齐或裁剪，见 design.md §7 前置澄清项）。`.trae/rules/project_rules.md` 与 `.trae/skills/handy-upstream-merge/` 已确立「handy_core（上游）/ adapters（桥接，规划中）/ listen（业务）」三层方向和目录保护清单，但 adapters 层、`src-tauri` 侧 listen 代码、Local MCP Server（`server/`）均未落地。
- 目的：把 kiword Listen 叠加到 Handy 上，同时将可复用的音频处理能力收敛为 Handy 的通用外部音频会话接口。Listen 只负责采集进程 loopback/麦克风音频和消费成品分段；VAD、端点分段、转写调度、实时文本和后处理均由 Handy 负责，以便这些能力随上游持续演进。

## Goals

- 明确 Listen 与 handy_core 之间"哪些直接复用、哪些必须新写"的边界，给出可落地的目录结构与模块划分。
- 覆盖本仓库范围内的 PRD 能力（P0 核心通道 + Local MCP Server），P0 做到实现级深度，MCP server 做到可直接开工的程度。
- 把设计中发现的、与现状冲突或有风险的技术点显式列出来，不悄悄替用户做决定。
- 让 Listen 不再维护固定时长分段、RMS 静音检测或转写引擎并发控制；这些通用音频语义必须由 Handy 统一实现。

## Non-Goals（本次不做）

- **Google 生态集成完全不在本仓库范围内**（OAuth、Contacts/Tasks/Calendar、`send_meeting_email`/`sync_tasks_and_events` 两个 MCP 工具）——这部分能力已经在独立的商用版本里现成实现，不是"延后"，是这个仓库根本不建。
- **实时翻译与字幕悬浮窗（PRD P2）本次不做，后面再排**——和 Google 不同，这不是"别的产品已经有了"，是这次先不设计。本次范围收窄为 P0（会议监听/听写管理/与会人员检测）+ Local MCP Server。
- 不做 macOS 适配设计（PRD 明确 Windows 首发，macOS 后续跟进）。
- 不产出视觉稿——`src/listen/ui` 组件库与 `kw-*` 令牌已存在，遵循现状即可。
- 不涉及计费/订阅系统实现（Founders Club、支付网关等），本次只预留 feature-gate 接口（`src/listen/ui/components/FeatureGate.tsx` 已存在，但其依赖的 `@/kiword/*` 等模块尚未落地，接入构建时需补齐或裁剪，见 design.md §7 前置澄清项）。

## 已确认的决策（前两轮反馈后）

- Listen 作为整个 App 的顶层壳，Handy 原 UI 降级为其中的"基础听写"面板。
- 说话人识别**完全交给 UIA**，放弃"全库声纹兜底"和"LLM 命名兜底"——不再做全库声纹余弦匹配，也不再新写"猜发言人名字"的 LLM 用法；相应地 DirectML 与现有稳定性修复的冲突**彻底不复存在**（本仓库根本不引入声纹 embedding 推理）。
- 声学与语言学解耦：本地 LLM 只做口误润色（实时翻译不在本次范围内），不再承担命名兜底；抢话/重叠由零模型的**抢话裁决器**（规则引擎）裁决，不加载语音分离模型。仲裁规则（极简高可用）：**我与对方抢话**——硬件双轨天然隔离，麦克风与进程 loopback 分别送入不同转写线程，100% 独立成文；**远端两人同时抢话**——执行时长优胜规则（Duration Winner），当前音频分片归属于持续发声最长的主讲人，时长接近时前端直接输出联合标签（如 `Alex & David: ...`）。
- 会议/讲座模式进行中临时禁用 Handy 原生听写快捷键，不做流式转写资源的并发仲裁。
- Local MCP Server 只由 Claude Desktop 按 MCP stdio 协议拉起，kiword.exe 不预先启动它（修正了 PRD 原文"后台静默启动"的表述）；协议层用官方 [modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) 的正式发布版本（不 vendor 源码），不自己实现 JSON-RPC/stdio；工具集收窄为 `get_live_transcript`/`get_active_participants` 两个纯读工具，无需 Named Pipe，`kiword-mcp-server.exe` 直接只读 `listen.db`；做成独立二进制而不是 `.exe --mcp-server` 同体模式（避免和主进程共享 `transcribe-cpp`/`ort` 等重依赖的全局初始化风险面）。
- 听写识别+后处理全链路（语气词/自定义词纠错、简繁转换、LLM 口误润色）**完整复用** Handy 现成管线。新增一个 Handy 内部的通用外部音频会话接口，将外部音频帧（轨道、采集时间、格式、PCM）交给 Handy；Handy 负责 VAD、语义分段、单引擎调度、实时文本和最终文本，再返回带轨道和采集时间范围的分段结果。Listen **不再新写任何 Handy 没有的音频分段或 LLM 用法**。
- 窗口模型：所有 Listen 界面共用 kiword.exe 一个进程，绝不和 MCP 进程耦合；常规内容面板（History/本地发言人名录/Settings）合并进一个主窗口的内部模块，只有悬浮听写/会议状态这类需要独立窗口形态的界面才拆成独立 webview（新增一个，照抄 `overlay.rs` 的配置但不改它本身）。

## 本轮反馈新增确认的决策

1. `.trae/rules/project_rules.md` 里"扩展家长任务管理业务"的描述确认为历史遗留、**不是本项目的任务**——本次一并更新该文件，把定位修正为 kiword Listen 的会议/讲座/听写场景。
2. "联系人列表"确认为**本地发言人名录**（一个正式功能）：当前只支持本地自己管理、**不支持 Google Contacts 同步**，但数据模型要预留扩展点（`source`/`google_contact_id` 可空字段 + `ContactProvider` trait），方便后续接入 Google 联系人同步而不需要重构。
3. **音频管线归属（评审后确认）**：Listen 只采集并提交带轨道和采集时间的音频帧；Handy 新增通用外部音频会话，统一复用重采样、VAD、端点分段、单引擎调度、转写及文本后处理。Listen 不再以固定时长/RMS 自行分段。双轨最终文本由 Handy 单引擎 FIFO 队列可靠调度；实时 partial 仅在所选模型支持流式时提供，双轨实时属于后续多会话能力，不作为 P0 前提。

## Dependencies

- 依赖 `.trae/rules/project_rules.md`、`.trae/skills/handy-upstream-merge/SKILL.md` 中已确立的目录保护约定（本设计沿用并补全）。
- 依赖 handy_core 当前基线 `v0.9.6`（`handy_core/src-tauri/tauri.conf.json`），而非 `.trae/skills/handy-upstream-merge/SKILL.md` 里记录的历史基线 `v0.8.1`/`e3cf046`——该文档的基线记录已过期，建议后续更新（本次不顺手改）。
