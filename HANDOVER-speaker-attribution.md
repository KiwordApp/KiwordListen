# Handover: Teams 说话人检测（UIA 瓦片方案）问题分析

> 目标读者：接手根因分析的 AI 专家。
> 症状：**2026-10-17 04:02 的 Teams 会议，说话人全程归属失败（全部 Unknown）**。
> 本文包含完整的方案描述、已修复问题、三场会议的日志证据、疑点假设清单和验证手段。
> **状态（2026-10-17 更新）：根因已查明，不是说话人归属的代码缺陷，见 §0。§4、§5、§6、§8 已按结论更正。**

---

## 0. 根因结论（2026-10-17 分析）

**会议 C 不是说话人归属的 bug：Kiword 开始录制时，这场 Teams 通话已经结束 63 秒。**
录制期间不存在会议窗口，也就没有参会者瓦片；UIA 只看到 Teams 主窗口（Chat）是正确的，
零事件 → 全部 Unknown Speaker 是设计内兜底（P4）。会议 B 在 10:10:31 的"断线"同理：那一刻正是 Teams 通话结束。

真值来源：新版 Teams 客户端日志
`%LOCALAPPDATA%\Packages\MSTeams_8wekyb3d8bbwe\LocalCache\Microsoft\MSTeams\Logs\MSTeams_*.log`，
关键词：`TeamsCallTracker`、`HfpVoipCallCoordinatorImpl`、`tags=CallMonitor`（悬浮画廊）、
`tags=Presenter`（共享控制条）、`WindowStateChanged`、`OnWebViewCloseRequested`。

### 会议 C 证据时间线（UTC；本机 UTC+8，用户所说"04:02"即本地 12:02）

| 时间 | 事件 | 来源 |
|---|---|---|
| 01:28:05 | 通话 `75909547` 开始 | Teams `requestStartCall` |
| 03:56:22–24 | 用户开始共享：共享控制条（`tags=Presenter`，hwnd `0x00050256`）创建；会议窗口（hwnd `0x00030b7e`）被 Minimize；悬浮画廊（`tags=CallMonitor`，hwnd `0x00040b5a`）创建 | Teams 日志 |
| 03:56:31 | 悬浮画廊也被最小化 | Teams 日志 |
| 03:56:40 | Kiword 启动（会中） | handy.log |
| 03:56:45 | 检测器报会议，提示卡标题为 `"Sharing control bar"`（共享条在 Z 序最前，抢先命中） | handy.log |
| 03:56:49 | 提示卡被隐藏：只可能是用户点了 Dismiss（`DEBOUNCE_OUT=2` × 3s 轮询，自动结束最早 03:56:51；当时也没有会话启动） | handy.log + `win_monitor.rs` |
| 04:00:43 | 停止共享：共享条、悬浮画廊销毁，会议窗口恢复 | Teams 日志 |
| 04:01:14 | `TeamsCallTracker: Call ended ... (remaining: 0)`；会议窗口经 `dom_window_close` 销毁 | Teams 日志 |
| 04:02:17–04:03:25 | Kiword 录制 64 秒；UIA 候选只有 Chat 主窗口，tiles=0 | handy.log |

listen.db 中该场（meeting 6）只有 1 段（04:02:19–04:03:24，Unknown Speaker）。录到的中文对话不可能来自已结束的 Teams 通话，
推测是麦克风收到的现场交谈。

### 会议 B 证据（UTC）

会话实际为 09:36:43–10:16:45（listen.db meeting 5；handy.log 因轮转只保留 09:50 之后）。

- 10:00:44 起名单只剩 `Kevin Cheng=muted, MyAI Unverified=open`（其余参会者离会）。
- 10:10:26.6 Teams `reportCallEnded`；10:10:26.8–26.9 悬浮画廊与会议窗口相继关闭销毁。
- Kiword 最后一次读到瓦片正是 10:10:26；10:10:31 重扫只剩 Chat → 换绑；10:10:32 检测器发出 `meeting ended hint`。
  换绑到 tiles=0 的窗口无害：tiles=0 时每 10s 继续重扫，任一窗口出现瓦片即换回。

### 分析中发现的真实问题（与 UIA 无关；1、2 已另开任务修复）

1. **录制中退出应用会丢转写**：`lib.rs` 的 `RunEvent::Exit` 只调 `unload_model()`，不 stop/finalize 活动会话。
   会议 B 于 10:16:45 就是这样退出的：40 分钟只落库首段 283 秒/80 字，`ended_at` 为空（6 场中 4 场 `ended_at` 为空）。
2. **提示卡/结束提示用的是 Teams 辅助窗口标题**（`"Sharing control bar"`、`"Meeting compact view"`），
   用户容易当误报关掉——会议 C 因此错过了会中录制。
3. **流式模式整场不切分**：meeting 4/5/6 均为单段（1002/283/64 秒），按段 Duration Winner 退化为"整段一个名字"。
   工作区中的 `caption_lines.rs`（按句/停顿/80 字切行）即针对此问题，晚于会议 C 所用的构建。
4. **开麦 ≠ 说话**：会议 B 中机器人 `MyAI Unverified` 与会议室设备 `CN XM F2 HZKJ B2-2 10S (I)` 全程开麦，
   段落与两者等长重叠，平局按名字排序 → 归给 `CN XM F2…`（DB 中 `is_overlapping=1`，与此推断一致）。
   这是瓦片静音方案的固有上限，见 §6 第 5 步。

## 1. 系统背景

项目 Listen（基于上游 Handy 的本地 AI 听觉应用）在会议录制时做**说话人归属**：
转写出的每段文字需要标注"是谁说的"。方案是**读 Teams 桌面客户端（新版，WebView2 架构，
企业环境）的 UI Automation（UIA）无障碍树**，轮询参会者画廊瓦片（gallery tiles）的
静音状态，生成"说话人时间线"，再按时间重叠把转写段落归属给说话人。

音频链路（loopback + 麦克风双轨采集 → 转写）工作正常，**问题只出在说话人归属**。

## 2. 当前方案（数据流）

```
录制启动(session start, 已知 loopback 目标进程 process_id)
  └─ observe_worker 线程 (win_uia_observer.rs)
       ├─ find_process_element(pid)          // 发现并选择"最佳窗口"
       ├─ 注册 LiveRegionChanged / AriaProperties 事件处理器
       └─ 每 2s (ROSTER_POLL_MS) 轮询:
            scan_tile_roster()               // FindAll(MenuItem|Image) → parse_tile_speaker
            roster_transitions()             // 与上次名单 diff → SpeakerEvent(open/close)
            若本轮 tiles=0 且距上次重扫 ≥10s (WINDOW_RESCAN_MS):
                 find_process_element() 重跑 → 换绑窗口 + 清空基线
  └─ SpeakerEvent → speaker.rs 时间线 (open span / close span)
  └─ 转写段落 commit 时: attribute_segment(start_ms, end_ms) → 重叠最长的说话人
```

### 关键代码索引

| 位置 | 内容 |
|---|---|
| `handy_core/src-tauri/src/adapters/win_uia_observer.rs` | 全部观察逻辑 |
| — `find_process_element` (L600) | 窗口发现与选择 |
| — `scan_tile_roster` (L253) | 瓦片扫描 |
| — `parse_tile_speaker` (L217) | 瓦片名解析 |
| — `roster_transitions` (~L348) | 状态 diff → 事件 |
| — `TILE_METADATA_TOKENS` (L192) | 瓦片 metadata 白名单 |
| `handy_core/src-tauri/src/listen/speaker.rs` | 时间线归属 |

### 窗口发现逻辑（find_process_element, L600）

```rust
// root = 桌面根元素; 只搜 process_id 匹配的元素
root.FindAll(TreeScope_Children, ProcessId == pid)   // 顶层窗口
if candidates.is_empty() {
    root.FindAll(TreeScope_Descendants, ProcessId == pid)  // 仅 Children 全空才退化为全树
}
// 逐候选统计 descendants 数与 tiles 数, 选 tiles 最高者; 平局取 descendants 最大
// 注意: 即使所有候选 tiles=0, 也会绑定 descendants 最大的那个 (无条件绑定)
```

### 瓦片扫描与解析

- `scan_tile_roster`: `FindAll(TreeScope_Descendants, ControlType ∈ {MenuItem, Image})`，
  每个元素取 `CurrentName` 交给 `parse_tile_speaker`；按名字去重（画廊/聚焦视图会重复瓦片）。
- `parse_tile_speaker`: 瓦片名是逗号分隔串，如
  `"Kevin Cheng, video is on, muted, Context menu is available"`。
  - 第一段 = 显示名（可带 `"Myself video"` 前缀 = 本地用户自己的瓦片）；
  - 后续段命中 `TILE_METADATA_TOKENS` 白名单（`"video is on/off"`, `"muted"`, `"unmuted"`,
    `"已静音"`, `"已取消静音"`, `"视频已打开/关闭"`, `"has control of production tools"`）
    才接受为瓦片（`saw_metadata` 门闸，防止普通菜单项混入）；
  - **新版 Teams 只给静音瓦片打标记**：无 mic token 的瓦片视为 `open`（开麦）。
- `roster_transitions`：首见 open 瓦片 → 发 backdated(2s) open 事件（否则全程无人切静音
  的会议会零事件）；muted→open → backdated open；open→muted 或瓦片消失 → close（当前时刻）。
- 归属 `speaker.rs`：段落与时间线各 span 求重叠，最长重叠者胜（平局按名字排序）。

## 3. 已修复的三个历史问题（全部有测试覆盖，17/17 过）

| # | 问题 | 修复 |
|---|---|---|
| 1 | 初始绑定挂到无瓦片窗口（Calendar/主窗口）后**永不重扫** | 轮询循环加窗口重发现（后续演化为 tiles=0 触发，10s 节流） |
| 2 | 首见瓦片只做基线不发事件 → 全程无人切静音则**零事件** | 首见 open 瓦片也发 backdated open 事件 |
| 3 | 见过瓦片后不再重扫 → Teams 把画廊挪进**新弹出窗口**（如共享时的紧凑浮窗）后绑定失效 | 改为"**本轮 tiles=0 即重扫**" |

## 4. 日志证据（三场会议对比）

日志文件：`%LOCALAPPDATA%\app.kiword.listen\logs\handy.log`

### 会议 A — 2026-10-12 08:24（窗口选择正常，但当时零事件）

```
[08:24:20] UIA window candidate 0: "Chat | ... | Microsoft Teams"           tiles=0
[08:24:20] UIA window candidate 1: "Sunia 技术交流 | Lenovo | ... | Microsoft Teams"  tiles=8
[08:24:20] UIA observing process ... window "Sunia 技术交流 | Lenovo | ..."
```

**关键事实**：当时会议窗口以独立顶层窗口的形式存在于**录制进程的 UIA 树**中，
标题模式 `"<会议名> | <组织> | ... | Microsoft Teams"`，tiles=8。
（该场零 tile event 是问题 #2，已修复。）

### 会议 B — 2026-10-15 10:06–10:16（前半正常，10:10:31 断线）

```
[10:06:01..10:10:26] UIA roster poll: Kevin Cheng=muted, MyAI Unverified=open   // 每2s, 正常
[10:10:31] UIA window candidate 0 for pid 18916: "Chat | Arcadia Zhu | ... | Microsoft Teams" descendants=593 tiles=0
[10:10:31] UIA observing process 18916 window "Chat | Arcadia Zhu | ..."        // 重绑!
[10:10:31] UIA re-bound observation to the meeting window
[10:10:42..10:16:36] 每~10s 重扫, 候选始终只有这一个 Chat 窗口 (tiles=0), 再未出现瓦片
```

**关键事实**：10:10:31 前后（用户报告在场景切换/共享前后），**含瓦片的窗口从录制 pid 的
UIA 顶层窗口集合中消失**；重扫只找到 Teams 主窗口（Chat 页），于是**降级绑定**到 tiles=0
的窗口，此后直到会议结束再未恢复。注：`MyAI Unverified` 是会中的 AI 参会者（机器人）。

> **更正（见 §0）**：瓦片窗口消失是因为 Teams 通话于 10:10:26 结束、会议窗口被销毁，不是窗口迁移；此后已无会议可观察。

### 会议 C — 2026-10-17 04:02（最新，**全程失败**）

```
[04:02:20] UIA window candidate 0 for pid 19048: "Chat | TDF/CSDF/DTI | ... | Microsoft Teams" descendants=44  tiles=0
[04:02:20] UIA observing process 19048 window "Chat | TDF/CSDF/DTI | ..."
[04:02:32..04:03:16] 每~10s 重扫, 候选始终只有这一个, descendants=2027, tiles=0
```

**关键事实**：
- 录制启动时的窗口发现就**从未看到会议窗口候选**（对比会议 A 的 tiles=8 候选）。
- 重扫机制正常运转（10s 一次），但候选列表里永远只有 Teams 主窗口。
- 转写正常产出（loopback 音频有会议内容），说明会议在进行。
- 全程零瓦片 → 零事件 → 全部段落 Unknown。

> **更正（见 §0）**："说明会议在进行"不成立：通话已于 04:01:14 结束，录制从 04:02:17 才开始；
> 候选里没有会议窗口，是因为它已被销毁。

## 5. 疑点与假设（供专家验证，按嫌疑排序）

> 2026-10-17 核对结果：H1 不成立，H2/H4 与症状无关，H3 未验证（唯一遗留场景），H5 成立（更强形式）。详见各条"核对结论"。

### H1（主嫌疑）：会议窗口不在录制 process_id 下
`find_process_element` 用 `ProcessId == pid` 过滤，pid 来自录制时选择的 loopback 目标进程。
新版 Teams 是多进程（`ms-teams.exe` 主进程 + `msedgewebview2.exe` 渲染进程等）。
会议 A 中会议窗口恰与录制目标同 pid；会议 B/C 中会议窗口可能挂在**另一个 pid**（独立会议
进程或 WebView2 host）。会议 B 10:10:31 的"瓦片窗口消失"与此吻合：Teams 可能把会议 UI
迁到了新进程/新窗口宿主。
**验证**：会议中用 Inspect.exe（UIA 模式）选中会议窗口看 ProcessId；或 PowerShell：
`Get-Process ms-teams,msedgewebview2 | Select Id,MainWindowTitle`。
**核对结论（2026-10-17）：不成立。** 第二个 `ms-teams.exe`（`--process_type=native_module --module_name=SlimCore`）
是媒体引擎，不承载窗口；会议窗口、悬浮画廊（CallMonitor）、共享控制条（Presenter）都由主进程创建
（Teams 窗口管理日志同一线程），检测器也是在主 pid 19048 下看到的 `"Sharing control bar"`。

### H2：`TreeScope_Children` 优先 + `is_empty` 门闸漏掉嵌套窗口
代码只在 Children **全空**时才退化为 Descendants 全树搜索。Children 非空（主窗口在）就
**永远不会**尝试 Descendants——若会议窗口是 root 下更深层级（WebView2 owned/popup 嵌套）
且 UIA 在其上报告的 ProcessId 与目标不符，或根本不出现在 Children 里，就会被永久漏掉。
**验证/低成本修复候选**：始终额外收集 Descendants 中 pid 匹配的元素并去重。
**核对结论（2026-10-17）：与症状无关。** 会议 C 录制期间会议窗口已被销毁，用什么搜索范围都找不到；
没有证据支持双通道收集。

### H3：共享/紧凑浮窗是特殊窗口样式
用户观察到"共享时 Teams 会弹出一个用户画廊浮窗"（此前日志见过标题
`"Meeting compact view | Microsoft Teams meeting"` 的窗口）。该浮窗可能是
`WS_EX_TOOLWINDOW`（无 ALT-TAB 位）或 owned popup；它是否出现在
`root.FindAll(TreeScope_Children)` 结果里、其 ProcessId 是否等于录制 pid，均未验证。
**核对结论（2026-10-17）：未证实也未证伪。** 悬浮画廊与共享条确由录制 pid 创建（见 H1）；会议 B 在悬浮画廊阶段
瓦片可读，直到通话结束。"共享 + 悬浮画廊也被最小化"（会议 C 的 03:56:31–04:00:43）期间能否读到瓦片，
没有对应录制数据——这是唯一遗留的待验证场景。

### H4：瓦片解析白名单不匹配（会议 C 特有）
`TILE_METADATA_TOKENS` 是英文 + 简体中文的固定措辞表。会议 C 从头就 tiles=0：
若该场会议布局不同（如"内容+人脉条"、参会者以非画廊形式呈现），或 Teams 措辞/语言变化
（如繁体、或新版本改词），瓦片名不含任何白名单 token → 全部被 `saw_metadata` 门闸拒绝。
**验证**：诊断性 dump——重绑时若所有候选 tiles=0，把每个候选里前 N 个
MenuItem/Image 的 `CurrentName` 打到 DEBUG 日志。当前缺这个手段，是诊断盲区。
**核对结论（2026-10-17）：与症状无关。** 会议 C 录制期间根本没有瓦片窗口可解析；会议 B 中白名单工作正常。

### H5：会议 C 用户实际未开桌面会议窗口
例如通过浏览器/手机/VDI 入会，桌面只有 Teams 主窗口。需用户确认当场形态（若属实则非 bug）。
**核对结论（2026-10-17）：成立，且是更强形式。** 用户确实在桌面 Teams 入会，但录制时根本没有任何 Teams 通话：
通话 04:01:14 结束，录制 04:02:17 才开始（Teams 日志，见 §0）。非 bug。

## 6. 建议的分析/修复路径（低成本 → 高成本）

1. **先定性**：让用户在会议中用 Inspect.exe 确认会议窗口的 ProcessId 与窗口层级（验证 H1/H3/H5）。
2. **补诊断日志**（一次构建，下一场会议出真相）：tiles=0 时 dump 候选窗口的 MenuItem/Image 名样本；同时把"所有 ms-teams 相关 pid 的顶层窗口标题"打出来（验证 H1/H4）。
3. ~~**小改窗口发现**：Children + Descendants 双通道收集并去重（验证 H2）；重绑只在候选 `tiles>0` 时替换当前绑定（避免会议 B 式降级绑定，当前是无条件绑）。~~
   **不再建议（2026-10-17）**：根因不在窗口发现（§0）。H2 与症状无关；会议 B 式降级绑定发生在通话结束之后，
   且 tiles=0 时每 10s 继续重扫、出现瓦片即换回，没有证据表明需要改。
4. ~~**结构性方案**：窗口发现不再限定录制 pid，改为全桌面搜索标题匹配会议模式（`| Microsoft Teams` 结尾 / "meeting"）的窗口（绕过 H1/H3，代价是需处理多 Teams 场景与误绑）。~~
   **不再建议（2026-10-17）**：H1 不成立（会议相关窗口都在录制 pid 下），绕开 pid 限定换不来任何收益，只会引入多 Teams 场景与误绑风险。
5. **长期备选**：新版 Teams 的 LiveRegion 公告几乎不发声（日志确认 `UIA event text did not match`），UI 读取方案对 Teams 版本脆弱；音频声纹/说话人分离（diarization）是不依赖 UI 的路线。

## 7. 复现与验证手段

- 构建：`handy_core/` 内 `cargo check` / `cargo test --lib adapters::win_uia_observer`（17 用例）。
- 日志：`%LOCALAPPDATA%\app.kiword.listen\logs\handy.log`，关键 grep 词：
  `UIA observing`、`UIA window candidate`、`UIA re-bound`、`UIA roster poll`、`UIA tile event`。
- 单元测试已覆盖：首见 open 发 backdated 事件、muted→open、open→muted/消失、平局、白名单拒绝等。

## 8. 时间语义（与本问题无关但避免误判）

所有事件/DB/前端/MCP 时间均已统一为**墙钟时间**（epoch ms，session `started_at` 为基准）。
~~日志时间戳为本地时间。分析时间线时不需要做增量换算。~~

**更正（2026-10-17）**：handy.log 的时间戳是 **UTC**，不是本地时间；Teams 客户端日志每行也是 UTC
（行尾 `+08:00` 是错标，文件名才是本地时间）。本机为 UTC+8，listen.db 里的会议标题（如 "2026-10-17 12:02"）
是本地时间。拿日志对照用户描述或会议标题时，要换算 8 小时。
