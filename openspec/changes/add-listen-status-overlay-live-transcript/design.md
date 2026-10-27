# Technical Design

## 0. 结论先行

- **零新增后端事件**：`ListenTranscriptEvent` 已在 collector 中 `.emit(app)` 广播到所有 webview（[session.rs:950-961](../../../handy_core/src-tauri/src/listen/session.rs)），悬浮窗直接订阅 `listen-transcript-event` 即可。`collect_events!` 不动。
- **唯一新增后端命令**：`set_listen_status_overlay_expanded(expanded: bool)`——set_size + bottom-center 重定位（`#[tauri::command]` + `#[specta::specta]`，改完跑 `bun run bindings:generate`）。
- **前端只改悬浮窗入口三件套**：`main.tsx`（订阅 + 展开 UI）、`index.html`（面板 CSS）、i18n 资源。不引入 `bindings.ts`（继续手写镜像类型，控制 overlay bundle 体积，沿用现有注释模式）。
- **明确不做**：partial 逐字流（后端无此事件）、悬浮窗错误条、位置策略变更、偏好持久化。

## 1. 现状依据（关键文件）

| 事实 | 位置 |
|---|---|
| 窗口创建：240x48、transparent/always_on_top/decorations(false)/skip_taskbar/**focusable(false)**/**accept_first_mouse(true)**/visible(false) | [status_overlay.rs:42-72](../../../handy_core/src-tauri/src/listen/status_overlay.rs) |
| 显示/隐藏由状态机驱动 + `ListenSessionStateEvent.emit` 广播 | [status_overlay.rs:76-87](../../../handy_core/src-tauri/src/listen/status_overlay.rs) |
| bottom-center 定位（primary monitor，逻辑坐标） | [status_overlay.rs:89-101](../../../handy_core/src-tauri/src/listen/status_overlay.rs) |
| 分段事件 payload：`{ meeting_id, start_ms, end_ms, text, speaker? }`，入库成功后才 emit | session.rs collector（`ListenTranscriptEvent`，[session.rs:101-111](../../../handy_core/src-tauri/src/listen/session.rs)） |
| 事件注册：`listen-transcript-event` / `listen-transcript-failed` / `listen-session-state-event` 已在 `collect_events!` | [lib.rs:790-797](../../../handy_core/src-tauri/src/lib.rs) |
| 悬浮窗前端：React + `@/i18n` + `@listen/ui/theme/variables.css`，监听 `listen-session-state-event`，本地秒表 | [main.tsx](../../../handy_core/src/listen/status-overlay/main.tsx) |
| pill 样式：内联 CSS，全 `kw-*` 令牌 | [index.html](../../../handy_core/src/listen/status-overlay/index.html) |
| 上游双形态先例：`OverlayStyle::Live` 下 pill 展开为转写面板 + pinned 滚动逻辑 | [RecordingOverlay.tsx](../../../handy_core/src/overlay/RecordingOverlay.tsx) L146-167, L231-280 |
| 焦点策略先例：上游 overlay 同为 `focusable(false)` 且取消按钮可点击 | [overlay.rs](../../../handy_core/src-tauri/src/overlay.rs) L390-448 |

## 2. 后端设计（`src-tauri/src/listen/status_overlay.rs`）

**D1 尺寸感知与会话复位**：`STATUS_WIDTH/HEIGHT` 常量保留为 pill 形态尺寸；新增展开形态常量（初值 `EXPANDED_WIDTH=420.0`、`EXPANDED_HEIGHT=260.0`，前端卡片几何与它同步）。用 `AtomicBool EXPANDED` 记录当前形态，`fn dimensions(expanded: bool) -> (f64, f64)` 统一取值——`set_session_state` 的 `reposition_bottom_center` 改读当前形态尺寸，避免显示/隐藏时把已展开的窗口按 pill 尺寸摆位。

`set_session_state` 收到 `Idle` 或 `Done` 时必须在隐藏窗口前执行 Rust 端复位：`EXPANDED.store(false, Ordering::Relaxed)`，并将窗口恢复为 Pill 尺寸、按 Pill 尺寸重定位。这样前端和原生窗口在下一会话开始前一致，新的 `Recording` 会话始终以 240x48 的 Pill 显示。

**D2 新命令**：

```rust
#[tauri::command]
#[specta::specta]
pub fn set_listen_status_overlay_expanded(app_handle: AppHandle, expanded: bool) {
    // Store the flag first so the reposition below uses the new dimensions.
    EXPANDED.store(expanded, Ordering::Relaxed);
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let (w, h) = dimensions(expanded);
        let _ = window.set_size(tauri::LogicalSize::new(w, h));
        reposition_bottom_center(&window);
    }
}
```

- 底边锚定（FR-8）天然成立：`reposition_bottom_center` 用"当前高度"计算 y，高度变大时窗口整体上移生长，底边不动。
- 注册进 `lib.rs` 的 commands 列表 + `generate_handler`；执行 `bun run bindings:generate` 同步 `bindings.ts`。
- 不需要事件通知前端"尺寸已变"：前端是发起方（点击后先调命令再本地切 UI），无需回环确认。

## 3. 前端设计（`handy_core/src/listen/status-overlay/`）

**D3 形态状态机**：`expanded: boolean`（本地 state，不持久化）。点击 pill 容器 → `setExpanded(v => !v)` 并调用 `commands.setListenStatusOverlayExpanded(next)`。收到 `Idle`/`Done` 时复位 `expanded=false`（对应 FR-6）；原生窗口尺寸与 Rust 标志由 `set_session_state` 的终态复位负责，前端不重复调用命令。

**D4 转写缓冲**：`useState<ListenTranscriptEventMirror[]>`，最多 50 条（`slice(-50)`）。以 `meeting_id` 为会话键：事件到达时若与上一条 `meeting_id` 不同则先清空（FR-6 的会话切换路径）；`listen-session-state-event` 的 `Idle/Done` 路径同样清空。

**D5 镜像类型**（沿用现有手写模式，加注释说明与 bindings 的对应关系）：

```ts
// Mirrors listen::session::ListenTranscriptEvent (bindings.ts). Hand-written
// to keep this overlay bundle free of the full bindings module.
interface ListenTranscriptEventMirror {
  meeting_id: number;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker?: string | null;
}
```

**D6 自动滚动 + pinned**（仿上游 [RecordingOverlay.tsx L146-167](../../../handy_core/src/overlay/RecordingOverlay.tsx) 简化版）：

- 滚动容器 ref；新分段到达后在 `useEffect` 中判断 `scrollTop + clientHeight >= scrollHeight - 24`（近似底部）→ `scrollTo({ top: scrollHeight })`。
- `onScroll` 里维护 `pinnedRef`（是否处于底部）；上滑离开底部置 false 停止跟随，滚回底部置 true 恢复（FR-4）。
- 不做"回到底部"浮动按钮（超出最小实现，列为后续可选）。

**D7 布局结构**：

```
<div class="overlay-root" data-expanded={expanded}>   // flex-direction: column
  <div class="transcript-panel">…</div>               // expanded 时渲染（max-height 滚动）
  <button class="status-pill" onClick={toggle}>…</button>  // 现有 pill，改为可点击
</div>
```

- `index.html` 新增 `.transcript-panel` 样式：`kw-*` 令牌（背景 `--kw-color-gray-900` 系、圆角 `--kw-radius-lg`、正文 `--kw-font-body`、阴影 `--kw-shadow-lg`）；说话人前缀用次要文字色；`overflow-y: auto`；固定高度 = `EXPANDED_HEIGHT - pill 高度 - 边距`（CSS 常量与 Rust 常量同步，文件头注释互相引用）。
- 可见性仍完全由后端 `set_session_state` 控制，前端不碰窗口 API。
- 空状态：已展开但无分段时显示一条 i18n 占位文案（FR-9）。

## 4. i18n

新增 key（命名空间 `listen.statusOverlay`，资源在 [handy_core/src/i18n/locales/](../../../handy_core/src/i18n/locales/)）：

| key | 用途 |
|---|---|
| `expandTranscript` / `collapseTranscript` | pill 的 `aria-label` / `title`（可访问性，不占视觉空间） |
| `transcriptEmpty` | 展开态无分段占位 |

`en` 为源 + `zh` 同步；其余语言依赖现有 `fallbackLng: en` 机制，不阻塞本变更。

## 5. 数据流

```
ExternalAudioSession 分段(最终文本)
  → collector 入库成功
  → ListenTranscriptEvent.emit(app)           [既有，广播]
      ├→ 主窗口 MeetingModule（既有）
      └→ status-overlay 前端（新增订阅）→ 面板列表 + pinned 滚动

用户点击 pill
  → commands.setListenStatusOverlayExpanded   [新增命令]
  → Rust: EXPANDED 标志 + set_size + reposition（底边锚定）
  → 前端本地切 expanded 渲染

listen-session-state-event                    [既有]
  → Rust Idle/Done: 复位 EXPANDED + Pill 尺寸/定位，再隐藏窗口
  → 前端 Idle/Done: 复位 expanded + 清缓冲
```

## 6. 验证策略

- Rust：为“展开 → Idle/Done → 新 Recording”的窗口形态复位增加聚焦测试；运行该测试和 `cargo check`。因新增 `#[specta::specta]` 命令，必须 `bun run bindings:generate` 并确认 `bindings.ts` 出现 `setListenStatusOverlayExpanded`。
- 前端：`bunx tsc --noEmit` + `bun run lint`（新增业务 UI）。
- 手动矩阵：Meeting/Lecture/Dictation 各起一次会话 → 点击展开 → 说话产生分段 → 验证追加/自动滚动/上滑 pinned；暂停/结束/重开会话验证 FR-6/FR-7；Windows 任务栏无新条目、点击 pill 不夺焦点（FR-2）。
