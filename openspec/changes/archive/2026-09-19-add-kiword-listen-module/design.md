# Technical Design: kiword Listen 模块架构

## 0. 结论先行

- **进程模型**：kiword 仍然是*一个* Tauri 进程（`kiword.exe`，即今天的 `handy_core` 编译产物改名）。`adapters/` 和 `listen/` 不是独立进程，而是同一个 `src-tauri` crate 里新增的兄弟模块，物理上放在 `handy_core/src-tauri/src/` 下面（Tauri 应用天然只能有一个可执行文件，没有"两个 src-tauri"这回事）。
- **窗口模型（已确认）**：Listen 所有界面都在这一个进程里，**不会**因为界面拆分而多开进程，也**绝不**和 `server/`（MCP 进程）产生任何耦合。原则是"常规内容面板合并成一个主窗口，只有真正需要独立窗口形态（悬浮、置顶、无边框）的界面才拆成独立 webview"——具体划分见 §3.4。
- **唯一独立进程**是 `server/`（Local MCP Server，`kiword-mcp-server.exe`）——一个不依赖 `handy_core` 任何 Rust 代码、自己的 Cargo 包，跟主进程之间没有直接通信，只读同一个本地 SQLite 文件（`listen.db`）。
- **复用边界**（细节见 §3）：

  | 能力 | 复用 handy_core？ | 原因 |
  | --- | --- | --- |
  | 音频采集 | ❌ 新写 | WASAPI process loopback 是 Handy 没有的能力；Listen 只负责采集原始帧及其采集时间，不负责重采样、VAD 或分段 |
  | 录音前处理、VAD、分段、转写与后处理 | ✅ 统一复用并补齐通用入口 | Handy 新增通用外部音频会话，复用 `FrameResampler`、`SmoothedVad`、转写和文本后处理；端点分段与单引擎调度进入 Handy，不在 Listen 重复实现 |
  | 流式转写（实时字幕/会中问答） | ✅ 条件复用 | 现有 `StreamRouter` 只有一路且无会话/轨道/时间语义；P0 以 Handy 输出最终分段为保证，实时 partial 仅在模型支持且单轨可用时增强，双轨实时留作后续多会话能力 |
  | 历史存储 | ❌ 新写独立 SQLite | 现有 `transcription_history` 表结构（`file_name/timestamp/title/transcription_text`）没有发言人/章节字段，硬套不如另建 |
  | 设置持久化 | ❌ 新写独立 store 文件 | `AppSettings` 是单一大 struct，塞订阅状态/MCP 开关这类字段进去等于直接改 upstream 文件 |
  | rusqlite / tokio / reqwest 依赖 | ✅ 复用已有 crate | Cargo.toml 已经有，Listen 直接用，不引入新依赖 |
  | 悬浮窗口模式 | ✅ 复用模式，新写实例 | Listen 需要一个独立的"听写/会议状态"悬浮窗（见 §3.4），照抄 `overlay.rs` 的 `WebviewWindowBuilder` 配置（transparent/always_on_top/decorations(false)），但开新文件、新 window label，不改 `overlay.rs` 本身 |
  | 说话人识别 | ❌ 纯 UIA，零模型推理 | 完全交给 `adapters::win_uia_observer` 的 UIA 说话人信号，放弃全库声纹匹配和 LLM 命名兜底，见 §3.2 |
  | 听写识别+后处理全链路（语气词/自定义词纠错、简繁转换、LLM 口误润色） | ✅ 100% 复用，零可见性改动 | `transcribe()`/`finalize_stream()` 内部已经跑过纠错（`managers/transcription.rs:1139,1496`），再喂给已经是 `pub(crate)` 的 `actions::process_transcription_output`（`actions.rs:422`，内部含简繁转换 + 可选 LLM 清洗）即可拿到和 Handy 原生听写完全一致的成品文本——用户在 Handy 侧配置的 provider/prompt 原样生效，不新建 Listen 自己的一套。这是你明确要的方向：**强依赖 Handy 现有管线，不重复造轮子，随 Handy 升级一起变好**，见 §3.1 |

- 已确认的决策：Listen 作为顶层壳、会议期间临时禁用 Handy 原生听写、MCP server 只由 Claude Desktop 拉起且做成独立二进制（不是 `.exe --mcp-server` 同体模式，理由见 §3.3）、协议层用官方 [modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) 正式发布版本、说话人识别**完全交给 UIA**（放弃全库声纹兜底和 LLM 命名兜底，因此 DirectML 冲突不复存在）、声学与语言学解耦（本地 LLM 只做口误润色，抢话裁决走零模型的**抢话裁决器**）、Listen 仅负责采集与消费结果，音频处理全链路由 Handy 通用外部音频会话负责。这些不再是开放问题，下文按此推进。
- **本次范围收窄（已确认）：Google 集成完全不在本仓库范围内**——不是"P1 延后"，是"不做"，这部分能力已经在独立的商用版本里现成实现。`listen/google/`、`listen/ipc_host.rs`（原本只为 Google 相关的两个动作类 MCP 工具存在）在本仓库都不需要建，MCP server 收窄为 `get_live_transcript`/`get_active_participants` 两个纯读工具。唯一例外：本地发言人名录（"联系人列表"）的数据模型要**预留 Google Contacts 扩展点**（`source`/`google_contact_id` 可空字段 + `ContactProvider` trait），方便后续接入 Google 联系人同步而无需重构，但本次不实现任何 OAuth/Google API 代码。细节见 §3.2、§3.3。
- **本次范围再收窄（已确认）：实时翻译/字幕悬浮窗（P2）后面再做，不是本轮交付**——和 Google 不同，这不是"另一个产品已经做了"，是"这次先不排"。本轮范围就是 P0（会议监听 + 听写管理 + 与会人员检测）+ Local MCP Server。

---

## 1. 现状盘点（As-Is，带依据）

| 事实 | 依据 |
| --- | --- |
| `handy_core/` 是完整的、可独立编译的上游项目，非 git submodule（`git status` 直接显示 `handy_core/AGENTS.md` 这种文件级路径） | 仓库根 `.gitmodules` 不存在；`git status` 快照 |
| 根目录 `src/listen/ui/*`、`src/types/subscription.ts` 已存在，但 `handy_core` 的 `vite.config.ts`/`tsconfig.json`/`package.json` 里没有任何一处引用它们 | 全仓 grep 无匹配 |
| `handy_core/src/listen` 目录不存在，两棵树目前零耦合 | 目录探测 |
| 当前基线版本是 `v0.9.6`（不是 `.trae` 文档里记的 `v0.8.1`） | `handy_core/src-tauri/tauri.conf.json:4` |
| app identifier 仍是上游原值 `com.pais.handy`，还没有改成 PRD 要求的品牌值 | `tauri.conf.json:5` |
| 没有任何 deep-link 插件/OAuth 代码 | `Cargo.toml`/`lib.rs` 全文搜索无 `deep_link`（NSIS 模板里的 `deep_link_protocols` 是未使用的 Handlebars 循环残留） |
| Windows 上 ONNX Runtime 是**故意**做成 CPU-only，DirectML 已被移除 | `Cargo.toml:108-115` 注释：pyke 预编译的 DirectML 版 ONNX Runtime 在 pre-Haswell CPU 上因全局 `/arch:AVX2` 静态初始化崩溃 |
| 历史记录用 `rusqlite`（非 `tauri-plugin-sql`），表结构无发言人字段，无全文搜索 | `managers/history.rs:20-34,55-66`，全文 grep 无 `MATCH`/FTS |
| 设置是单一 `AppSettings` struct，整体序列化后存进 `tauri-plugin-store` 的一个 key | `settings.rs:362-364,1014-1060` |
| 转写引擎入口 `TranscriptionManager::transcribe(&self, audio: Vec<f32>) -> Result<String>` 与录音管理器解耦，CLI 的 `--transcribe-file` 就是绕开录音管理器直接调它 | `managers/transcription.rs:1176`；`lib.rs:906-938` |
| 流式转写只有一路：`StreamRouter`/`start_stream`/`feed`/`finalize_stream`，且仅 transcribe-cpp（Whisper 系）模型支持 | `managers/transcription.rs:121-177,794,814,1115,888-890` |
| 悬浮窗（录音提示条）用独立 Vite entry + Rust 端 `WebviewWindowBuilder`/macOS `NSPanel`，label `recording_overlay` | `overlay.rs:404-475`；`vite.config.ts:20-28` |
| 前端无路由，`App.tsx` 是状态机 + `Sidebar` 的 `SECTIONS_CONFIG` 表驱动 | `App.tsx`；`components/Sidebar.tsx:34-77` |
| 已有一份说话人解析的技术方案（四级级联：UIA 优先 → 日历候选池缩小 → 窄范围声纹 → 本地 LLM 语义纠偏），本设计**不采纳其声纹/LLM 两层**，只保留"UIA 优先"这一层作为唯一数据源 | `docs/tech/speacker_resolver_pipeline.md` |
| 已有通用 LLM 调用封装（OpenAI 兼容 chat completion，支持 JSON schema 结构化输出），是现有"post-process 清洗语气词"功能的底层实现，可直接复用 | `llm_client.rs:297-334` |
| `bindings.ts` 由 tauri-specta 生成，命令注册集中在 `lib.rs` 一处 `collect_commands![...]` 宏 | `lib.rs:650-772`；`bindings.ts:1-2` |

**结论**：`.trae/rules/project_rules.md` 描述的三层架构是**方向性共识**，不是已实现的现状——adapters 层、`src-tauri` 侧的 `listen/`、`server/` 都要从零搭。本设计文档就是把这个方向落成可以直接开工的目录结构。

---

## 2. 目标架构

### 2.1 进程视图

```
┌───────────────────────────────────────────────────────────────────┐
│ kiword.exe（唯一常驻进程，= 今天的 handy_core 可执行文件改名）        │
│                                                                     │
│  ┌────────────┐   直接函数调用    ┌───────────┐   直接函数调用  ┌────┐ │
│  │ handy_core │ ◄──────────────  │ adapters  │ ◄────────────  │lis-│ │
│  │ (原样未改) │  TranscriptionMgr │ (桥接层)  │  session/speaker │ten│ │
│  └────────────┘  ::transcribe()  └───────────┘                └────┘ │
│                                                                     │
│  listen::storage 维护 listen.db（SQLite，WAL 模式，支持外部只读并发）        │
└───────────────────────────────────────────┬───────────────────────┘
                                              │ 只读打开 listen.db（get_live_transcript / get_active_participants）
                                              ▼
                        ┌─────────────────────────────────────┐
                        │ kiword-mcp-server.exe                │  独立 Cargo 包，零 handy_core 依赖，无 IPC，纯 SQLite 只读客户端
                        │ 职责：MCP stdio ⇄ SQLite 直读          │  由 Claude Desktop 按需拉起（非 kiword.exe 拉起）
                        └────────────────────┬──────────────────┘
                                     │ stdio（MCP JSON-RPC）
                                     ▼
                        ┌─────────────────────────┐
                        │      Claude Desktop      │
                        └─────────────────────────┘
```

关键决定：**`server/` 不由 `kiword.exe` 启动**，只由 Claude Desktop 按 MCP stdio 传输协议的约定拉起。理由和 PRD 原文的冲突见 §6.3。本仓库不做 Google 集成后，`send_meeting_email`/`sync_tasks_and_events` 这两个需要写操作和 OAuth token 的工具不在范围内，原本为它们设计的 Named Pipe（`listen::ipc_host`）也一并不需要——`server/` 因此简化成一个纯粹的 SQLite 只读客户端，没有任何 IPC。

### 2.2 目录结构（标注每一处是新增/原样/纯新增式修改）

```
Handy/                                          仓库根
├── openspec/changes/add-kiword-listen-module/  本次交付
├── src/                                        业务前端根，保持在仓库根，不搬进 handy_core
│   ├── listen/
│   │   ├── ui/                                 [既有] 组件库 + kw-* 主题，不动
│   │   ├── features/                           [新增] meeting/ lecture/ dictation/ history/ speakers/（本地发言人名录，即"联系人列表"，数据模型预留 Google Contacts 扩展点）/ mcp-settings/ ——都是主窗口内的模块，不是独立 webview
│   │   ├── state/                              [新增] zustand store：会话状态、发言人名录
│   │   ├── status-overlay/                     [新增] 悬浮听写/会议状态窗口的前端入口（独立 vite entry + 独立 webview，见 §3.4）
│   │   └── overlay/                            [暂不做] 实时翻译字幕悬浮窗（P2），后面再排，见 §3.4
│   ├── types/                                  [既有] subscription.ts 等
│   ├── listen/ui/hooks/                        [新增] 订阅 stub hooks（useSubscriptionAccess/useWordQuota，本仓库无计费系统，全量放行，保住 FeatureGate 接口）
│   └── listen/ui/utils/cn.ts                   [新增] clsx + tailwind-merge 的 cn 工具（规范组件依赖）
│   （根 src/ 遗留 components/、utils/、styles/、App.css 已删除，见 §7 前置澄清项结论）
├── server/                                     [新增] 独立 crate：kiword-mcp-server
│   ├── Cargo.toml                              零依赖 handy_core / adapters / listen
│   └── src/main.rs
└── handy_core/                                 上游 Handy，目录整体原样保留
    ├── src-tauri/src/
    │   ├── lib.rs                              [纯新增式修改] 见 §5 清单
    │   ├── managers/ commands/ audio_toolkit/… [新增通用外部音频会话，不含 Listen 业务]
    │   ├── overlay.rs                           [原样不动] Handy 自己的听写悬浮窗，Listen 不改它、也不复用它的 window 实例，只照抄配置模式
    │   ├── adapters/                           [新增]
    │   │   ├── mod.rs                          定义 AudioCaptureEngine / MeetingObserver trait
    │   │   ├── win_loopback.rs                 AudioCaptureEngine 的 Windows 实现：WASAPI Process Loopback（Windows-only）
    │   │   ├── win_uia_observer.rs             MeetingObserver 的 Windows 实现：UI Automation 会议上下文感知（Windows-only）
    │   │   └── mod.rs                          仅保留采集/观察抽象，不包含转写分段桥
    │   ├── audio_toolkit/audio/
    │   │   └── external_session.rs             [新增] 通用外部 PCM 输入、重采样、VAD endpoint、分段与结果事件
    │   └── listen/                             [新增]
    │       ├── mod.rs
    │       ├── session.rs                      会议/讲座会话状态机
    │       ├── speaker.rs                      SpeakerResolver（纯 UIA 说话人识别）+ 抢话裁决器（规则引擎）
    │       ├── storage.rs                      独立 SQLite + FTS5
    │       ├── status_overlay.rs               [新增] Listen 自己的悬浮状态窗口构建（独立 window label，仿 overlay.rs 但不改它）
    │       └── settings.rs                     独立 tauri-plugin-store 文件（不进 AppSettings）
    ├── src/
    │   ├── App.tsx / main.tsx                  [纯新增式修改] 挂载 Listen 壳层（单一主窗口），见 §3.4
    │   ├── components/ hooks/ i18n/ overlay/…  [原样不动]
    │   └── tsconfig.json                       [纯新增式修改] 加一条 path alias
    ├── vite.config.ts                          [纯新增式修改] 加 resolve.alias + Listen 悬浮状态窗口的 rollup input（字幕窗口的 rollup input 属于 P2，本次不加）
    ├── tauri.conf.json                         [修改] 品牌字段 + deep-link 插件配置（见 §5，这个文件冲突面本来就大，不可能"纯新增"）
    └── src-tauri/Cargo.toml                    [纯新增式修改] 加 windows crate 的新 feature、deep-link 插件、listen 需要的新依赖
```

---

## 3. 模块设计

### 3.1 `adapters/`：桥接层

职责：**把 Handy 没有的能力（进程级音频、第三方会议 App 的 UI 感知）接进来**。适配器只产生带采集时间和格式元数据的原始音频帧；帧交给 Handy 通用外部音频会话后，适配器不再参与重采样、VAD、分段、转写或文本后处理。trait 形状采用 [docs/tech/speacker_resolver_pipeline.md](../../../docs/tech/speacker_resolver_pipeline.md) §四已经定义好的两个抽象，直接沿用（不重新发明）：

```rust
// adapters/mod.rs —— 跨平台抽象，Windows 现在实现，macOS 后续按同一个 trait 补实现
#[async_trait]
pub trait AudioCaptureEngine: Send + Sync {
    async fn start_process_capture(&self, process_id: u32, tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()>;
    async fn start_mic_capture(&self, tx: mpsc::Sender<AudioChunk>) -> anyhow::Result<()>;
    async fn stop(&self) -> anyhow::Result<()>;
}

#[async_trait]
pub trait MeetingObserver: Send + Sync {
    async fn observe(&self, process_id: u32, event_tx: mpsc::Sender<SpeakerEvent>) -> anyhow::Result<()>;
    async fn query_visible_participants(&self, process_id: u32) -> anyhow::Result<Vec<String>>;
}
```

- `win_loopback.rs`（实现 `AudioCaptureEngine`）：用 `windows` crate 直接调 WASAPI 的 `ActivateAudioInterfaceAsync` + `AUDIOCLIENT_ACTIVATION_PARAMS{ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK}`，按 PID 抓目标进程（Zoom/Teams/Chrome…）的输出音频。`cpal` 不支持这个 API，只能手写 COM 绑定——这是本项目里技术风险最高的一块新代码之一（见 §6.4）。
  - 现有 `Cargo.toml` 的 `windows` 依赖已经启用了部分 feature（`Win32_Media_Audio_Endpoints` 等），但缺 `Win32_Media_Audio`（`IAudioClient`/`IAudioCaptureClient`）和完整的 `Win32_System_Com`，需要新增（纯新增 feature 项，不影响现有编译目标）。
  - 不在 `win_loopback.rs` 做业务性分段；原始帧与其原始格式和捕获时间一并提交给 Handy 的外部音频会话，由该会话统一重采样。
- `win_uia_observer.rs`（实现 `MeetingObserver`）：用 `windows::Win32::UI::Accessibility::IUIAutomation` 挂载 `IUIAutomationPropertyChangedEventHandler`，监听 `UIA_LiveRegionChangedEventId`，抓 Teams 之类会议 App 暴露给屏幕阅读器的"`[Name] is speaking`"文本节点/浮动通话条。这是说话人识别的**唯一**数据来源，细节见 §3.2。**风险**：依赖目标 App 未公开承诺的无障碍树结构，版本升级可能静默失效，见 §6.4。
  - 同时承担**抢话/重叠检测**的信号来源：如果同一时间窗口内出现多个 `SpeakerEvent`（比如 Alice 和 Bob 的 speaking 状态同时为真），说明发生了重叠——VAD 只能测"有没有声音"，测不出"几个人在说"，只有 UIA 这种带身份的信号能判断重叠且知道是谁。这个信号交给 `listen::speaker` 的抢话裁决器用，见 §3.2。
- `audio_toolkit::audio::external_session`（新增通用能力，不含 Listen 业务）：接收 `ExternalAudioFrame { session_id, track_id, capture_start_ms, sample_rate, channels, pcm }`，在 Handy 内部完成以下链路：
  1. 用现有 `FrameResampler` 统一转成 16kHz mono；
  2. 用现有 `SmoothedVad` 做 speech/noise 判定，保留 Handy 的 prefill、onset 和 hangover 语义；
  3. 新增通用 VAD endpoint 分段器：在自然端点切段并设最大时长兜底；Lecture 模式的连续无语音 ≥2000ms 作为章节边界；
  4. 将最终分段放入单引擎 FIFO 队列，防止双轨竞争 `TranscriptionManager` 时丢段；
  5. 调用 `transcribe()`，再调用 `actions::process_transcription_output()`，输出 `TranscriptSegment { session_id, track_id, start_ms, end_ms, text, is_final }`。
  - 现有 `StreamRouter` 不直接作为双轨接口：它只有一路活跃通道，且 `StreamTextEvent` 没有会话、轨道或采集时间。模型支持流式时，通用会话可以在单轨场景向 Listen 附加 partial 结果；所有模型都必须产出最终分段。
  - `adapters/transcription_bridge.rs` 的固定 10 秒/RMS 分段实现应删除，不迁移到 Listen 的任何其他模块。

### 3.2 `listen/`：业务层（后端）

- `session.rs`：会议/讲座的会话状态机（`Idle → Recording → Paused → Finalizing → Done`），持有当前 session 的发言人列表、分段缓冲区，是 `adapters` 和 `storage` 之间的枢纽。
- `speaker.rs`：`SpeakerResolver` 只做**纯 UIA 说话人识别**——直接采信 `adapters::win_uia_observer` 上报的 `SpeakerEvent`（会议 App 自己暴露的说话人名字），零推理开销。**不再做全库声纹兜底、也不再新写 LLM 命名兜底**（[docs/tech/speacker_resolver_pipeline.md](../../../docs/tech/speacker_resolver_pipeline.md) 里的 Tier 2/3/4 全都不采纳，只保留 Tier 1 UIA）。UIA 未命中时标记为 `Unknown Speaker`，不做任何猜名字。
- **口误润色不算 `SpeakerResolver` 的职责**：ASR 输出 → `transcribe()`/`finalize_stream()`（已含纠错）→ `actions::process_transcription_output`（已含简繁转换 + 可选 LLM 清洗）→ 存进 `listen::storage` 的就是成品文本，全程复用 Handy 现成管线，见 §3.1，这里不重复。
- **实时翻译（P2 字幕）不在本次范围内，后面再做**（已确认）：这个功能依赖翻译，暂不设计，见 §3.4。
- **抢话裁决器（`speaker.rs` 内的规则引擎）**：不加载声分离模型，用零模型的规则裁决重叠时段该署名给谁：
  1. **我与对方抢话**：我的麦克风和对方 loopback 是硬件上天然隔离的两路采集，分别送入不同转写线程、各自独立成文，100% 不互相污染——重叠时两路文本各自带着自己的说话人标签交错展示即可，不需要裁决器介入。
  2. **远端两人同时抢话**（对方 loopback 内部多个远端参会人混音成一路）：执行**时长优胜规则（Duration Winner）**——当前音频分片归属于持续发声最长的主讲人（时长信号来自 `win_uia_observer` 上报的 `SpeakerEvent` 持续窗口）；若两人时长接近（差值低于阈值），前端直接输出联合标签（如 `Alex & David: ...`）。
  - 需要说清楚：远端重叠时段的转写质量本身仍会打折（混音无法分离），裁决器解决的是"这段文字署名给谁"，不是"把混音分离成两路干净文本"，这是不做声源分离的固有代价，需在产品预期里讲明，不是 bug。
- `storage.rs`：**独立 SQLite 文件**（`%LOCALAPPDATA%\kiword\data\listen.db`，满足 PRD NFR 的数据落地路径），表结构大致（本地发言人名录即"联系人列表"，**只做本地管理，不做 Google Contacts 同步**，但预留扩展字段方便后续接入）：

  ```sql
  CREATE TABLE meetings (id, mode, title, started_at, ended_at);
  -- speakers 是"本地发言人名录"（联系人列表）。source 标识来源（local），
  -- google_contact_id 预留给未来 Google Contacts 同步，当前恒为 NULL。
  CREATE TABLE speakers (id, name, source TEXT DEFAULT 'local', google_contact_id TEXT NULL);
  -- speaker_label 存最终展示标签：远端时长接近的联合署名（如 'Alex & David'）落这里，
  -- 单人时段为 NULL（展示时经 speaker_id join speakers 得名）；不建联合 speakers 实体，避免污染本地发言人名录。
  CREATE TABLE segments (id, meeting_id, speaker_id, speaker_label TEXT NULL, start_ms, end_ms, text, chapter_title, is_overlapping BOOLEAN);
  CREATE VIRTUAL TABLE segments_fts USING fts5(text, content='segments', content_rowid='id');
  ```

  - **Google Contacts 扩展点**：`speakers.source` + `speakers.google_contact_id` 两列就是为"未来接入 Google 联系人同步"预留的——届时只需给 `source` 增加 `'google'` 枚举、写入 `google_contact_id` 并新增一个 Google 数据源 provider，无需改表结构。同步入口通过 `ContactProvider` trait 抽象：当前只有 `LocalContactProvider`（读写本地 `speakers` 表），未来加 `GoogleContactProvider` 实现同一 trait 即可，前端"联系人列表"UI 不感知来源差异。本次**不实现**任何 OAuth/Google API 代码。
  - `rusqlite` 已经是依赖（`bundled` feature），**FTS5 已实测确认可用**（3.2 验证：bundled rusqlite 0.37 默认带 FTS5，`storage.rs` 建库测试中 `segments_fts` 虚表创建与 MATCH 查询均通过）。`is_overlapping` 供前端标注"这段是抢话裁决出来的，可能不完全准确"，不刻意隐藏这个局限。
- `settings.rs`：**不进 `AppSettings`**。用同一个 `tauri-plugin-store` 插件实例、另开一个 store 文件（如 `listen-settings.json`）存订阅状态、MCP 开关——插件本身支持多 store 文件，不需要碰 `settings.rs`。

**本仓库不建的模块（明确排除，不是遗漏）**：`google/`（OAuth + Contacts/Tasks/Calendar 的实际同步逻辑）、`ipc_host.rs`（Named Pipe server）。两者都是为 PRD 里 `send_meeting_email`/`sync_tasks_and_events` 这两个需要 Google 的动作类 MCP 工具准备的——这部分能力已经在独立的商用版本里实现，本仓库的 MCP server 收窄为纯读，见 §3.3。注意：这不等于"联系人列表"放弃 Google 扩展——`speakers` 表的 `source`/`google_contact_id` 字段和 `ContactProvider` trait 已经预留了接入 Google Contacts 同步的位置，只是同步实现本身不在本次范围。

### 3.3 `server/`：Local MCP Server（独立可执行文件）

- 独立 Cargo 包，**不依赖** `handy_core`/`adapters`/`listen` 的任何代码，也不链接 `transcribe-cpp`/`cpal`/`ort`——它只是一个"MCP stdio ⇄ SQLite 只读查询"的瘦转发层，因此启动快、体积小，符合 Claude Desktop 每次按需拉起一个新进程的使用模式。
- **协议层直接用官方 SDK，不自己写 JSON-RPC/stdio 框架**：[modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk)（你确认的现成方案）。这个仓库需要我们写的代码就只剩两个工具的业务逻辑（查 `listen.db` 拼返回值），protocol/transport/schema 全部交给 SDK，符合"减少开发量"的要求。
- **依赖方式：引正式发布版本，不 vendor 源码**（已确认）——`server/Cargo.toml` 里按正常 Cargo 依赖引入，优先用 crates.io 发布的版本号（如果这个 SDK 已发布到 crates.io）；如果暂时只有 git 仓库，也要钉在一个正式 release 的 tag/commit 上，不整段拷贝源码进本仓库、也不用未发布的开发分支。具体版本号等实现阶段查一下 crates.io/该仓库的 Releases 页面再定，本文档不替你填一个可能过期的版本号。
- 只暴露 **2 个纯读工具**：`get_live_transcript`（读 `segments` 表最近 N 分钟）、`get_active_participants`（读当前 `meeting` 关联的 `speakers`）。PRD 里 `send_meeting_email`/`sync_tasks_and_events` 这两个动作类工具因为需要 Google 集成，不在本仓库范围内（见 §3.2 末尾）。
- 逻辑：收到 MCP `tools/call` → 只读打开 `listen.db` → SQL 查询 → 用 SDK 的类型包装成 MCP 结果写回 stdio。`listen.db` 不存在（kiword.exe 没跑过或数据被清空）时返回明确的工具错误而不是挂起。
- **不需要 Cargo workspace**：`server/Cargo.toml` 完全独立于 `handy_core/src-tauri/Cargo.toml`，两者的 `Cargo.lock` 互不影响，upstream 升级时这个目录不会因为依赖图变化而产生无关 diff。
- **独立二进制 vs. 同体 `--mcp-server` 模式（已确认：独立二进制）**：[docs/tech/speacker_resolver_pipeline.md](../../../docs/tech/speacker_resolver_pipeline.md) §五建议"同一个 `.exe`，通过 `--mcp-server` 参数复用主二进制"，本设计不采纳，选独立的 `kiword-mcp-server.exe`。理由：
  - **崩溃隔离这一点，两种方案其实一样**：不管是独立二进制还是"同一个 exe 加参数"，Claude Desktop 拉起来的都是一个独立的 OS 进程，各自的内存空间和崩溃域本来就是隔离的——这一步不是独立二进制独有的优势，先说清楚，不能拿这个当唯一理由。
  - **真正的区别在"共享了多少无关代码"**：同体模式下 `--mcp-server` 这条路径仍然链接 `transcribe-cpp`/`cpal`/`tauri`/`ort` 等一整套重依赖和它们的全局初始化逻辑（哪怕这条路径不用它们）——本仓库自己就有一个现成的反面案例：§6.1 提到的 DirectML 版 ONNX Runtime 在特定 CPU 上会在**静态初始化阶段**崩溃，这类问题只要链接了对应代码就有暴露面，跟这条代码路径"用不用得到"无关。独立二进制不链接这些东西，从物理上不共享这类初始化风险。
  - **成本对比现在更不对称**：独立二进制的额外成本原本是"多一个 Cargo 项目"，但既然 MCP server 已经收窄成 2 个纯读工具 + 官方 SDK（§3.3 上面几条），这个额外成本很小；而同体模式仍然要背负更大的编译产物、更慢的冷启动、以及 PRD 示例配置（`command: kiword-mcp-server.exe`）和 `.trae/skills/handy-upstream-merge` 的 `server/**` 目录约定这两处现成约定的重写成本。
  - 综合下来独立二进制的成本更低、风险面更小，采纳。

### 3.4 前端 `src/listen`：窗口模型（已确认）

**总原则（你明确给的方向）**：Listen 所有界面共用 kiword.exe 这一个进程，绝不和 `server/`（MCP 进程）耦合；常规内容面板合并进一个主窗口作为独立模块，只有真正需要"悬浮/置顶/无边框"这种独立窗口形态的界面，才拆成独立的 webview 对象——这正是 Handy 自己已有的 `overlay.rs`/`recording_overlay` 窗口 vs. 主设置窗口的分法，Listen 照着同一个原则扩展，不是发明新模式。本次落地两个窗口：

**① 主窗口（一个 webview，内部按模块划分，不是分开的 OS 窗口）**：
- **构建接入**：在 `handy_core/vite.config.ts` 加 `resolve.alias`（如 `@listen` → `../src/listen`）和 `tsconfig.json` 的 `paths`，让 `handy_core` 的 Vite/TS 工具链能解析仓库根的 `src/listen`。命令仍然"在 `handy_core/` 目录内跑"（符合 `project_rules.md` 现有约定），只是多解析一个在仓库树外层的目录。
- **壳层决策（已确认）**：`handy_core/src/App.tsx` 从"Handy 自己的 onboarding + Sidebar"改为挂载 `<ListenApp />`（来自 `src/listen`）作为顶层壳；`ListenApp` 自带导航（Meeting / Lecture / Dictation / History / **Speakers**（本地发言人名录，即"联系人列表"，只做本地管理、数据模型预留 Google Contacts 扩展）/ Settings），**Settings 页直接原样引入 `handy_core/src/components/settings/*` 的现有组件**（不修改这些文件，只是被 Listen 的壳"套"起来），对应 PRD 里"kiword 基础版=现有听写能力"的定位。History、Speakers 这些都是 `ListenApp` 内部的导航项/模块（各自一个独立的功能模块，各自维护自己的状态和组件树），**不是**各开一个 OS 窗口——原因是它们都是常规可调整大小的内容面板，没有"悬浮/置顶"这类特殊窗口需求，拆成多个 OS 窗口只会增加窗口间状态同步的复杂度，没有实际收益。
  - 理由：PRD 的商业模型把"系统级听写"定义为基础版、"会议/讲座"定义为专业版——即整个产品对外是"kiword"，Handy 原有 UI 变成 kiword 里的一个能力面板，而不是反过来在 Handy 的 Sidebar 里加一个"Listen"标签页。`src/listen/ui` 里已经有 `KiwordSettingContainer`/`KiwordSettingsGroup`，看起来就是为"重新包一层壳，但不重写表单逻辑"准备的。

**② 悬浮听写/会议状态窗口（新增，独立模块 + 独立 webview，本次要做）**：
- 对应"浮动的听写状态显示"：Meeting/Lecture/Dictation 录制过程中，展示一个小型常驻提示（录制中/时长/当前模式），照抄 `overlay.rs` 的窗口构建配置（`transparent`/`always_on_top`/`decorations(false)`/`skip_taskbar(true)`），但是**全新的文件和 window label**（`handy_core/src-tauri/src/listen/status_overlay.rs`，label 如 `listen_status_overlay`），不修改、不复用 `overlay.rs` 本身或它的 `recording_overlay` 实例——两者语义不同（一个是 Handy push-to-talk 的听写提示，一个是 Listen 会议/讲座会话的状态提示，§6.2 已经确认两者不会同时激活，但仍然是两个独立的窗口对象，不共享）。
- 前端走独立 Vite entry：`src/listen/status-overlay/`（自己的 `index.html`/`main.tsx`，独立 React root，跟主窗口和 Handy 的 `src/overlay` 都不共享组件树），对应 `vite.config.ts` 新增一个 rollup input。
- 显示/隐藏由 `listen::session` 的状态机驱动（`Recording` 时显示，`Idle`/`Done` 时隐藏），通过 Tauri 事件推送状态（时长、模式），仿 Handy 现有的 `StreamPhaseEvent` 模式，但是 Listen 自己的新事件类型（走 §5.2 提到的 `collect_events!` 追加）。

**③ 字幕悬浮窗（P2，不在本次范围内，后面再做，已确认）**：这个功能的核心是实时翻译，你已确认暂不做，本轮不设计。等排期时会是**第三个**独立窗口（新 label，比如 `subtitle_overlay`），同样照抄 `overlay.rs` 的配置模式、新文件、独立 Vite entry，不复用①②——只是先记一笔，不是本文档的交付范围。

---

## 4. 数据流

### 4.1 Meeting 模式

```
WASAPI process loopback (对方，可能是多个远端参会人混音) ─┐
                                                            ├─► Handy ExternalAudioSession ─► Handy 转写+后处理
系统麦克风 (我) ───────────────────────────────────────────┘    (重采样/VAD/endpoint/FIFO)     (返回带时间的最终分段)
                                                                            │
win_uia_observer ──► SpeakerEvent（说话人名字 + 重叠窗口） ──────────────────┼──► listen::speaker::SpeakerResolver
                                                                            │      （纯 UIA 识别；
                                                                            │       远端重叠窗口另走抢话裁决器，见 §3.2）
                                                                            ▼
                                                          listen::storage（SQLite + FTS5，即 listen.db）
                                                                            │
                                                          ┌─────────────────┴─────────────────┐
                                                          ▼                                     ▼
                                          listen 前端（历史/详情/导出）        kiword-mcp-server.exe 只读查询 ──► Claude Desktop
```

要点：麦克风这一路**不复用** `AudioRecordingManager`（那是给 push-to-talk 用的整段缓冲会话），Listen 只负责开一路采集流并提交原始帧；重采样、VAD、分段和转写均由 Handy 的外部音频会话负责。会议/讲座模式期间仍临时禁用 Handy 原生听写快捷键，避免争用同一转写引擎（决策见 §6.2）。

### 4.2 Lecture 模式

和 Meeting 基本一致，只是只采一路音频源（浏览器/播放器或系统扬声器），且 `listen::session` 按静音间隔做 Markdown 分章（Chaptering），不做多说话人区分（PRD 原文：弱化说话人标签）。

### 4.3 Dictation（P0 第 3 点，"专业听写助手"）

PRD 里这个场景是"不限时自由语音长录音"，和 Handy 现有的 push-to-talk 短语音听写是两种使用模式（长时间 vs. 瞬时）。建议直接复用 §4.1 的 Meeting 数据流（单人、只开麦克风这一路），只是 UI 上不展示"发言人"概念——不需要为它单独设计一条新链路。

---

## 5. 与 upstream 合并的兼容性设计

### 5.1 对 `.trae/skills/handy-upstream-merge/SKILL.md` 现有清单的核对

| 现有条目 | 是否仍成立 | 备注 |
| --- | --- | --- |
| 保护目录 `src/listen/**`、`src-tauri/src/listen/**`、`src-tauri/src/adapters/**`、`server/**` | ✅ 成立 | 本设计的目录结构和它完全对齐；唯一要澄清的是这些路径里的 `src-tauri/...` 实际上是相对 `handy_core/` 的（即 `handy_core/src-tauri/src/listen/**`），文档字面上没写 `handy_core/` 前缀，容易误读，建议后续更新该 skill 文档措辞（本次不顺手改） |
| 优先吸收上游目录 `src-tauri/src/handy_core/**` | ⚠️ 路径本身有歧义 | 当前 `handy_core/src-tauri/src/` 下并没有再嵌套一层 `handy_core/` 子目录（managers/commands 等直接挂在 `src-tauri/src/` 下）。按本设计，"优先吸收上游"的范围就是 `handy_core/` 整个目录减去 `adapters/`、`listen/` 这两个新增子目录 |
| 必须人工融合：`App.tsx`、`main.tsx`、`lib.rs`、`Cargo.toml`、`Cargo.lock`、`tauri.conf.json`、`package.json`、`bun.lock`、`bindings.ts` | ✅ 成立，且要**新增两项** | 见下 |
| Deep Link 协议名 `listen`、app id `top.listen.desktop`、`handoff_token` 一次性登录 | 📋 尚未实现 | 本设计里 `tauri.conf.json` 的品牌化改动、`listen/` 里的登录模块要落这几个约定，目前代码里一个都没有，不是"保留"而是"从零实现后必须满足" |

**需要补进"必须人工融合"清单的文件**（现有清单遗漏）：

- `vite.config.ts`——Listen 要加 `resolve.alias`，以及悬浮听写/会议状态窗口的 rollup 多入口（字幕悬浮窗那个入口本次不做，后面做实时翻译时再加），upstream 如果也改了这个文件，需要人工合并。
- `tsconfig.json`——同理，加了 path alias。

### 5.2 `lib.rs` 的具体新增点（不是修改点）

- `.plugin(tauri_plugin_deep_link::init())` 加入插件链（新增一行）。
- `initialize_core_logic` 里新增 `listen::init(app_handle, transcription_manager.clone())` 调用，构造 `listen` 自己的 manager 并 `.manage(...)`——插在现有 manager 初始化之后，不改前面几行的顺序/参数。
- `collect_commands![...]` 宏里追加 `listen::commands::*` 系列命令；`collect_events![...]` 追加 Listen 自己的事件类型（比如会议转写更新事件）。这是**唯一一处每次 upstream 升级都必须手动核对的宏调用**，但因为只是"追加条目"，冲突通常是 git 层面的相邻行冲突，不是逻辑冲突，人工合并成本可控。
- **`actions.rs` 不需要碰**：核实过 `actions::process_transcription_output`（听写识别+后处理管线的编排入口）本来就是 `pub(crate)`，`ProcessedTranscription` 的字段也都是 `pub`，Listen 直接 `crate::actions::process_transcription_output(...)` 调用即可，不需要任何可见性修改（之前一版设计以为需要改，核实后发现不需要，已更正）。

### 5.3 品牌化改动（`tauri.conf.json`、`Cargo.toml`、图标资源）

`productName`/`identifier`/`version` 前缀、更新器 endpoint、二进制名（`handy` → `kiword` 或类似）这些字段**本来就是每次升级都要人工核对**的内容，不属于本设计能"设计掉"的冲突面，如实标注即可，不假装能做到自动合并。

---

## 6. 风险与权衡

### 6.1 DirectML NFR 与现有稳定性修复冲突（已彻底解除）

- 现状：`transcribe-rs`/`ort` 在 Windows 上被**特意**限制为 CPU-only，因为 DirectML 版 ONNX Runtime 在 pre-Haswell CPU 上有静态初始化崩溃（`Cargo.toml:108-115` 的详细注释，不是疏忽，是踩过坑之后的决定）。
- PRD NFR 原文要求"本地推理必须优先采用 ONNX Runtime (DirectML)"，字面上和上面这条冲突。
- **结论（已确认）**：说话人识别改为**纯 UIA** 后，本仓库**根本不引入声纹 embedding 推理**——既没有全库声纹匹配，也没有任何需要 GPU 加速的新 ONNX 模型。Listen 的 ASR 完全复用 Handy 现有管线（本来就是 CPU-only 的 `transcribe-rs`/`ort`），因此 DirectML 这条 NFR 在本设计里**没有落点**，冲突彻底消失，无需再为声纹模块单独评估 GPU 方案。

### 6.2 转写资源争用（已确认）

- `StreamRouter`/`start_stream`/`finalize_stream` 当前仍是一条活跃流的实现，服务于 Handy 自己的 push-to-talk 实时字幕；它不能作为 Listen 双轨公共接口。
- **P0 解决方案**：`ExternalAudioSession` 在 Handy 内部维护多轨 VAD/endpoint 状态，但把最终转写任务提交给一个 FIFO 队列。采集和端点判定可以并发，单一引擎的推理则可靠串行；任何失败必须以可重试或显式错误形式上报，绝不丢弃分段。
- 实时 partial 只在模型声明支持流式且当前会话只有一条实时轨时启用。双轨同时实时需要多路带元数据的 stream router，属于后续能力，不能伪装成现有 `StreamRouter` 的轻量扩展。
- 用户在 Listen 会议模式进行中按 Handy 原生听写快捷键时，仍临时禁用原生听写。该限制保护的是单一转写引擎，不是 Listen 自己维护的分段器。

### 6.3 Local MCP Server 的进程模型（已确认，对 PRD 原文做了修正）

- PRD 原文："kiword.exe 启动后，在后台静默启动 kiword-mcp-server.exe"。
- 但 MCP 的 stdio 传输协议要求：**由 MCP 客户端（Claude Desktop）读取配置里的 `command` 字段，自己 spawn 这个进程并独占它的 stdin/stdout**。如果 kiword.exe 也在后台自己启动一份，这一份的 stdio 没有任何人读取，是一个纯粹的孤儿进程，不会被 Claude 用到。[docs/tech/speacker_resolver_pipeline.md](../../../docs/tech/speacker_resolver_pipeline.md) §五的描述（"当 Claude Desktop 启动时，由 Claude 通过配置文件直接作为子进程唤起该命令"）也印证了这一点。
- **结论（已确认）**：`kiword.exe` 只负责维护 `listen.db`，`kiword-mcp-server.exe` 完全由 Claude Desktop 按需拉起，职责收窄为"MCP stdio ⇄ SQLite 只读查询"的瘦桥接（本仓库不做 Google 集成后，连 Named Pipe 都不需要了，见 §3.2/§3.3）。"一键连接 Claude Desktop"按钮的唯一职责是**写 `claude_desktop_config.json`**，kiword.exe 不预先启动 MCP 进程。
- "独立二进制 vs. `--mcp-server` 同体二进制"已确认选独立二进制，理由见 §3.3 最后一条。

### 6.4 两块新写的 Windows 系统级代码，风险等级不同

- **WASAPI Process Loopback**（`win_loopback.rs`）：`cpal` 不支持按进程 PID 抓 loopback 音频，只能用 `windows` crate 手写 `ActivateAudioInterfaceAsync` + `AUDIOCLIENT_ACTIVATION_PARAMS` 的 COM 调用，这在整个仓库里没有先例可抄（`webview2-com` 的用法是接近的先例，但领域不同）。这是 Windows 官方公开 API，行为稳定，风险主要在"没人写过、需要花时间调通"。
  - 建议在正式排期前先做一个独立的最小验证（不占用本次架构设计的范围）：单进程、单目标 exe，能稳定抓到 16kHz mono 音频帧，再进入正式开发。
- **UI Automation 会议感知**（`win_uia_observer.rs`）：风险性质不同、更高——它依赖的是 Teams/Zoom 等第三方 App **未公开承诺**的无障碍树结构（"`[Name] is speaking`" 文本节点、`LiveRegion` 事件），这些 App 的版本升级随时可能悄悄改掉这个结构而不通知任何人，导致说话人识别静默失效。**改为纯 UIA 后，这不再有"声纹/LLM 兜底"来托底**——UIA 失效的后果直接是"发言人识别变成 `Unknown Speaker`"，所以 UIA 的健壮性和长期维护是说话人识别能否工作的**唯一**决定因素。这意味着**每接入一个新的会议 App，都需要单独逆向它当前版本的 UIA 结构，且需要长期维护**（不是一次性写完就不用管的代码）。建议 P0 阶段先只做一个目标 App（如 Teams）验证整条链路，不要一开始就铺开 Zoom/Chrome/Spotify 全部目标。

### 6.5 待验证的小事实（不确定的事不写成结论）

- ~~`rusqlite`（`bundled` feature）是否已经默认编译进 FTS5，需要在实现阶段起一个最小 demo 验证，不能假设。~~ **已验证（3.2）**：bundled rusqlite 0.37 默认带 FTS5，`listen/storage.rs` 测试中虚表创建 + 触发器同步 + MATCH 查询均实际通过。
- [modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) 具体的 crate 名、当前版本、stdio transport 的 API 形状，需要在实现阶段拉一份看一下，本文档不假装已经读过它的代码。

---

## 7. 里程碑映射（对应 PRD 第五节）

本仓库不做 Google 集成（§0），所以 PRD 里所有依赖 Google 的条目（Contacts 绑定、Calendar 联动、发邮件、同步 Tasks、Founders Club 里跟商业化相关的部分）都不在下表范围内——这些能力已经在独立的商用版本中实现。唯一例外是"联系人列表"的数据模型预留了 Google Contacts 扩展字段（§3.2），但同步实现本身不在范围。实时翻译/字幕悬浮窗（P2）性质不同——不是"另一个产品已经做了"，是"这次先不做，后面再排"，同样不在下表范围内。

| PRD Phase | 涉及模块 | 本设计覆盖深度 |
| --- | --- | --- |
| Phase 1（WASAPI 录音 + Whisper 转写跑通 + 历史管理） | `adapters/win_loopback.rs`、`audio_toolkit/audio/external_session.rs`、`listen/storage.rs`、`listen/status_overlay.rs`、前端 History + 悬浮状态窗口 | 实现级（§3.1、§3.2、§3.4、§4） |
| Phase 2（说话人识别 + SQLite 持久化 + Local MCP Server） | `adapters/win_uia_observer.rs`、`listen/speaker.rs`（纯 UIA 识别 + 抢话裁决器）、`server/`（2 个纯读 MCP 工具） | 接口级，说话人识别纯 UIA（§3.2、§6.4），MCP 用官方 [rust-sdk](https://github.com/modelcontextprotocol/rust-sdk)（§3.3） |
| Phase 3（实时字幕悬浮窗） | — | **不在本次范围内，后面再做**（已确认，依赖实时翻译）。PRD 里 Phase 3 的发邮件/同步 Tasks/Founders Club 灰度也不在本仓库范围 |

**Phase 1 前置澄清项（评审新增，接入构建前必须处理）**：

1. `src/listen/ui/components/` 里部分组件（如 `FeatureGate.tsx`）引用了约 13 处本仓库不存在的 `@/kiword/*` 等模块——接入构建系统时需逐个决定补齐或裁剪，否则 `tsc` 无法通过。
2. 根 `src/` 下还遗留 `components/`、`styles/`、`utils/`、`App.css`（疑似 `handy_core/src` 前端的历史拷贝）——与 Vite alias 接入时需澄清是保留、合并还是删除。

---

## 8. 决策清单

**已确认**（第一轮已拍板，不再是开放问题）：

1. ~~Listen 是否作为整个 App 的顶层壳~~ → 是，Handy 原 UI 降级为其中的"基础听写"面板（§3.4）。
2. ~~说话人识别方案~~ → 纯 UIA，放弃全库声纹兜底和 LLM 命名兜底，不引入声纹 embedding 推理，DirectML 冲突不复存在（§3.2、§6.1、§6.4）。
3. ~~会议模式期间能否并发 Handy 原生听写~~ → 不支持并发，会议/讲座期间临时禁用（§6.2）。
4. ~~MCP server 启动方式~~ → 只由 Claude Desktop 按 MCP stdio 协议拉起，kiword.exe 不预启动（§6.3）。
5. ~~Google 集成是否要做~~ → 完全不做，商用版本已有；`listen/google/`、`listen/ipc_host.rs` 都不建，MCP server 收窄为 2 个纯读工具；**唯一例外**是联系人列表数据模型预留 Google Contacts 扩展点（§0、§3.2、§3.3）。
6. ~~声学/语言学解耦、抢话裁决方案~~ → 本地 LLM 只做口误润色，不碰命名兜底也不碰重叠语境；重叠靠零模型的**抢话裁决器**（我与对方=双轨天然隔离各自成文；远端两人=时长优胜规则 Duration Winner，时长接近输出联合标签）+ UIA 重叠信号裁决，不加载声分离模型（§3.2）。
7. ~~MCP server 协议实现~~ → 用官方 [modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) 的正式发布版本（不 vendor 源码），不自己写 JSON-RPC/stdio 框架（§3.3）。
8. ~~独立二进制 vs. 同体 `--mcp-server`~~ → 独立二进制，理由见 §3.3 最后一条（崩溃隔离两种方案其实一样，真正的差异在"是否共享 transcribe-cpp/ort 等重依赖的全局初始化风险面"）。
9. ~~ASR 识别+后处理全链路的复用点~~ → 完整复用 Handy 现有管线（`transcribe`/`finalize_stream` 内含纠错 → `actions::process_transcription_output` 内含简繁转换+可选 LLM 清洗），全部已是 `pub(crate)`，**零可见性改动、零重复实现**；Listen **不再新写任何 Handy 没有的 LLM 用法**（§3.1、§3.2）。
10. ~~实时翻译/字幕悬浮窗（P2）是否本次做~~ → 不做，后面再排；本轮范围收窄为 P0（会议监听、听写管理、与会人员检测）+ MCP server（§3.2、§3.4、§7）。
11. ~~窗口模型~~ → 所有 Listen 界面共用 kiword.exe 一个进程，绝不和 MCP 进程耦合；常规内容面板（History/Speakers/Settings）合并进一个主窗口的内部模块，只有悬浮听写/会议状态这类需要独立窗口形态的界面才拆成独立 webview（新增一个，仿 `overlay.rs` 但不改它）（§3.4）。
12. ~~`.trae/rules/project_rules.md` "家长任务管理业务"描述~~ → 确认为历史遗留、不是本项目的任务，本次一并更新该文件，把定位修正为 kiword Listen 的会议/讲座/听写场景。
13. ~~"联系人列表"的含义~~ → 确认为"本地发言人名录"（一个正式功能）：当前只支持本地管理、不支持 Google Contacts 同步，但数据模型预留 `source`/`google_contact_id` 扩展字段 + `ContactProvider` trait，方便后续接入 Google 联系人同步（§3.2、§3.4）。
14. ~~P0 双轨转写策略~~ → Listen 仅提交带采集时间的双轨原始帧；Handy 通用外部音频会话统一负责重采样、VAD、端点分段、FIFO 转写调度与最终文本。Listen 不维护固定时长或 RMS 分段；实时 partial 仅为单轨、支持流式模型的增强能力（§3.1、§6.2）。

以上已全部确认。`specs/requirements.md` 已产出，并把本设计此前留白的 **6 项待固化参数**（时间戳打点规则、Duration Winner 阈值、联合标签落库语义、Unknown Speaker 落库约定、WAL/只读并发参数、"禁用原生听写快捷键"的实现位置）**全部拍板**（见其 §0 参数表，自此以该文件为唯一口径）；`tasks.md` 已按 §7 里程碑拆分（含前置澄清项）。
