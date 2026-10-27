# Requirements: kiword Listen 模块（P0 + Local MCP Server）

依据：[proposal.md](../proposal.md) 与 [design.md](../design.md) 的 14 条已确认决策。本文件把 design.md 此前留白的 **6 项待固化参数**（见 §0）**全部拍板**，自此以本文件为唯一口径。

## 0. 本文件拍板的参数（design.md 此前留白）

| # | 参数 | 决定 |
| --- | --- | --- |
| P1 | 时间戳打点规则 | `segments.start_ms/end_ms` 以**采集时刻**为准；时钟源为"会话启动起的单调时钟"（相对会话起点的毫秒数，Rust `Instant` 差值）。转写异步完成后回填 `text`，排序/展示/MCP 查询一律按采集时间轴 |
| P2 | Duration Winner 阈值 | 音频分片窗口内聚合 UIA `SpeakerEvent` 的发声持续时长，**最长者获得署名**；最长两人时长差 ≤ **1000ms** 视为"接近"，输出联合标签。窗口口径：以分片的 `[start_ms, end_ms]` 与 `SpeakerEvent` 活跃区间的交集时长计算 |
| P3 | 联合标签落库语义 | `segments.speaker_id` **恒指向裁决主讲人**（时长最长者）；联合署名落 `segments.speaker_label`（如 `Alex & David`），单人时段 `speaker_label` 为 NULL。**不建联合 speakers 实体**，避免污染本地发言人名录 |
| P4 | Unknown Speaker 落库约定 | storage 初始化时 ensure 一条固定 `speakers` 行（`name='Unknown Speaker'`，`source='local'`，进程内缓存其 id）；UIA 未命中的 `segments.speaker_id` 指向它。删除 speaker 时其名下 `segments.speaker_id` 全部改指 Unknown Speaker（防悬挂外键） |
| P5 | WAL/只读并发参数 | 主进程连接：`PRAGMA journal_mode=WAL` + `busy_timeout=5000`；MCP 侧：`SQLITE_OPEN_READ_ONLY` 打开 + `busy_timeout=5000`；`listen.db` 或表不存在时返回**明确的工具错误**（不挂起、不自动建库） |
| P6 | "禁用原生听写快捷键"实现位置 | **不改上游文件**：`listen::session` 进入 `Recording` 时由 listen 自己的代码调用现有全局快捷键插件的运行时注销 API（绑定清单读现有 `AppSettings`），会话结束重新注册。若实现阶段发现插件 API 不支持注销，再回来补充设计，不悄悄改上游 |
| P7 | 音频管线归属 | Listen 只提交带 `session_id`、`track_id`、采集时间、采样率、声道数和 PCM 的原始音频帧；Handy 的通用外部音频会话负责重采样、VAD、端点分段、单引擎 FIFO 调度、转写和文本后处理，并返回带时间范围的最终分段。Listen 不实现固定时长/RMS 分段。 |

## 1. 功能需求

### 1.1 会议模式（Meeting，P0）

- [ ] **FR-1 双轨采集**：会话期间同时采集系统麦克风（我）与目标进程 loopback（对方），两路互不混音；采集层为每个原始帧附带会话相对采集时间、采样率和声道数后提交给 Handy。
  - AC：目标进程退出/切换时 loopback 轨停止并在 UI 提示；麦克风轨不受影响。
- [ ] **FR-2 Handy 托管音频处理与最终分段**：Handy 通用外部音频会话对每条轨道完成重采样、现有 VAD、端点分段和转写；最终文本继续走 Handy 原生纠错、简繁转换和可选 LLM 润色。Listen 不得自行按固定时长、RMS 或其他音频规则切分。
  - AC：同一句话在 Handy 原生听写与 Listen 会话中的后处理行为一致；用户在 Handy 侧配置的 LLM provider/prompt 无需二次配置即生效；端点切分使用 Handy VAD 的 prefill/onset/hangover 语义。
- [ ] **FR-3 带时间范围的最终结果**：Handy 对每个完成分段返回 `session_id`、`track_id`、`start_ms`、`end_ms`、`text` 和 `is_final=true`；时间范围按采集时刻打点（P1 规则），而非按异步推理完成时刻打点。
  - AC：静音被 VAD 过滤后，最终时间范围仍位于原始会话时间轴；Listen 可直接按 `start_ms` 排序和关联 UIA 说话人事件。
- [ ] **FR-3a 单引擎可靠调度**：在只有一个已加载转写引擎时，Handy 必须将来自多个轨道的最终分段推理排入 FIFO 队列；不得因引擎正忙而丢弃任一分段。
  - AC：双轨同时提交分段时，全部任务最终得到文本、明确错误或可重试状态；不得出现“引擎不存在”导致的静默丢段。
- [ ] **FR-3b 实时 partial 是可选增强**：模型声明支持流式时，Handy 可返回带 `session_id`、`track_id` 和时间范围的 partial 文本；不支持流式的模型仍必须通过 FR-2 的最终分段提供完整结果。
  - AC：P0 不要求两个轨道同时运行实时流；系统不会把不支持流式的 Handy 模型错误地当作实时模型。
- [ ] **FR-4 说话人识别（纯 UIA）**：`SpeakerEvent` 提供的名字直接采信；UIA 未命中标 Unknown Speaker（P4 规则）。**不做任何猜名字**。
  - AC：不加载任何声纹/命名模型；UIA 失效时转写文本仍完整落库，仅署名为 Unknown Speaker。
- [ ] **FR-5 抢话裁决**：
  - 我与对方同时说话：两轨各自独立成文落库（硬件隔离，无需裁决）。
  - 远端两人同时说话：按 P2/P3 规则裁决署名；联合署名段与所有远端重叠段 `is_overlapping=true`。
  - AC（单测覆盖）：① 远端单人说话 → 直接署名；② 远端两人重叠且时长差 > 1000ms → 归时长最长者，`speaker_label` NULL；③ 时长差 ≤ 1000ms → 主讲人署名 + `speaker_label` 联合标签 + `is_overlapping=true`；④ UIA 全程无信号 → Unknown Speaker。
- [ ] **FR-6 会中禁用 Handy 原生听写**：`Recording` 期间原生听写快捷键不触发转写，UI 提示"听写不可用"；会话结束自动恢复（P6 机制）。
  - AC：会话中按快捷键无任何转写行为且无报错；会话结束后快捷键恢复，无需重启。
- [ ] **FR-7 悬浮状态窗**：`Recording` 时显示（时长 + 模式），`Idle/Paused/Done` 时隐藏；独立 window label（`listen_status_overlay`），不复用 Handy 的 `recording_overlay`。
  - AC：两窗永不同时出现（§6.2 已确认语义互斥），状态切换延迟 < 500ms。

### 1.2 讲座模式（Lecture，P0）

- [ ] **FR-8 单路采集 + 静音分章**：只采一路音频（目标进程 loopback 或系统扬声器）；Handy 的 VAD-aware endpoint 分段器在连续无语音 ≥ **2000ms** 时产生章边界，Listen 将其写入 `chapter_title`（如“第 3 章”）；不做说话人区分（PRD：弱化说话人标签）。
  - AC：讲座录音产出的 Markdown 导出按章分段；无 UIA 信号依赖。

### 1.3 听写模式（Dictation，P0）

- [ ] **FR-9 长录音自由听写**：复用 Handy 通用外部音频会话，仅开麦克风轨，UI 不展示说话人概念；不新建 Listen 分段链路。
  - AC：不限时时长录音，结束后生成一条 meeting 记录（`mode='dictation'`）。

### 1.4 存储与历史

- [ ] **FR-10 listen.db**：落地 `%LOCALAPPDATA%\kiword\data\listen.db`；表 `meetings` / `speakers` / `segments`（含 `speaker_label`）/ `segments_fts`（FTS5，external content）；WAL 模式（P5 参数）。
  - AC：实现阶段先以最小 demo 验证 bundled rusqlite 是否默认带 FTS5（design.md §6.5 待验证项），不通过则换 feature/方案并回写 design.md。
- [ ] **FR-11 历史管理**：主窗口 History 模块提供会话列表、详情（按时间轴交错展示双轨文本，联合标签渲染）、删除（级联清 `segments` + FTS）、全文搜索。
  - AC：删除后 FTS 查询不到残留；双轨交错展示按采集时间轴排序，与实际说话顺序一致。

### 1.5 本地发言人名录（Speakers）

- [ ] **FR-12 本地 CRUD**：支持新增、重命名、删除；`source` 恒为 `'local'`，`google_contact_id` 恒为 NULL；通过 `ContactProvider` trait 访问（当前唯一实现 `LocalContactProvider`）。**不实现任何 Google/OAuth 代码**。
  - AC：删除 speaker 后其历史 segment 署名回落到 Unknown Speaker（P4），不出现悬挂引用；名录 UI 不感知 provider 差异（为未来 GoogleContactProvider 预留）。

### 1.6 Local MCP Server

- [ ] **FR-13 `get_live_transcript`**：只读查询最近 N 分钟 segments（默认 10 分钟，参数可传），按采集时间轴返回，含说话人标签（联合标签用 `speaker_label`）与 `is_overlapping` 标记。
- [ ] **FR-14 `get_active_participants`**：返回当前进行中 meeting 关联的 speakers 名单（含 Unknown Speaker）。
- [ ] **FR-15 进程与协议**：`server/` 为独立 Cargo 包（零 handy_core 依赖），官方 rust-sdk 正式版本（钉版本号），仅由 Claude Desktop 拉起；只读打开 `listen.db`（P5 参数）；除这两个工具外**不暴露任何其他工具**。
- [ ] **FR-16 一键连接**：UI 按钮唯一职责是写 `claude_desktop_config.json`；kiword.exe 不预启动 MCP 进程。
  - AC：库不存在时两工具返回明确错误文案；重复写配置幂等（已存在相同条目时不重复追加）。

### 1.7 前端壳与规范

- [ ] **FR-17 ListenApp 顶层壳**：导航含 Meeting / Lecture / Dictation / History / Speakers / Settings 六模块；Settings 页原样嵌 `handy_core/src/components/settings/*` 现有组件（不修改它们）。
- [ ] **FR-18 UI 规范**：全部文案走 i18next；组件用 `KiwordButton`/`KiwordCard`/`Modal` 等规范组件；颜色圆角用 `kw-*` 令牌，禁止 Tailwind 原生值。
- [ ] **FR-19 前置澄清落地**：`src/listen/ui/components` 缺失依赖（`@/kiword/*` 等约 13 处）逐个补齐或裁剪；根 `src/` 遗留 `components/`/`styles/`/`utils/`/`App.css` 处置决定并回写 design.md。
  - AC：`bunx tsc --noEmit` 通过。

## 2. 非功能需求

- [ ] **NFR-1 零新模型**：不引入声纹 embedding、语音分离、命名 LLM 等任何新模型推理；ASR 保持 CPU-only（DirectML NFR 无落点）。
- [ ] **NFR-2 集中且可回迁的上游改造**：允许在 Handy 音频/转写核心新增通用外部音频会话、VAD endpoint 分段器、单引擎调度和带元数据的结果事件；不得把 Listen 业务、SQLite、UIA 或产品状态写入这些通用组件。所有上游修改必须独立可测、以通用 API 形态存在，并纳入上游合并人工核对清单。
- [ ] **NFR-3 崩溃隔离**：MCP server 不链接 `transcribe-cpp`/`ort`/`cpal`/`tauri`（独立 Cargo.lock）。
- [ ] **NFR-4 数据安全**：删除会议必须级联清理全部从属数据；写库失败不得静默丢转写文本（失败段重试或显式标记，不允许凭空消失）。

## 3. 用户场景

1. **会中抢话**：Teams 会议里我与 Alex 同时开口——我的发言落在麦克风轨、Alex 的落在 loopback 轨，两段文本各自署名交错展示；随后 David 和 Alex 在远端抢话且时长接近，该段显示 `Alex & David: ...` 并带"抢话段，准确性可能下降"的标注。
2. **会后问 Claude**：会议结束后用户在 Claude Desktop 问"刚才最后 10 分钟谁在说话、说了什么"——`get_live_transcript` 返回带署名的时间轴文本，`get_active_participants` 返回参会名单；全程 kiword.exe 无感知（MCP 进程由 Claude 独立拉起，只读 listen.db）。
3. **讲座分章**：用户对一段 1 小时的线上讲座开 Lecture 模式，结束后导出 Markdown，按静音间隔自动分章，无说话人标签。
4. **会中误触**：会议进行中用户习惯性按下 Handy 听写快捷键，UI 提示"会议期间听写不可用"；会议结束后按键恢复正常。
5. **名录管理**：用户在 Speakers 页把"Alex Chen"改名"老陈"，历史记录中该说话人的后续展示同步更新；删除某联系人后其历史发言署名回落为 Unknown Speaker。
