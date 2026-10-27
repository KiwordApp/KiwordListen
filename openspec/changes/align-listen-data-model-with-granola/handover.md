# Handover: align-listen-data-model-with-granola 实施

> 交接文档。变更四件套已获用户批准，位于本目录（proposal.md / specs\requirements.md / design.md / tasks.md）。
> 实施按 tasks.md 8 阶段推进，**任务 1-3 已完成并验证；任务 5+6 调研已全部收尾（两个 session 的调研均已固化在本文），新 session 直接动笔写代码，无需再调研**。

## 用户已批准的关键决策（勿再改方向）

1. 落地 MCP 工具面（8 工具：6 读 + 2 写），数据连接打通
2. `enhanced_summary` / `action_items` 仅由 AI agent 经 MCP 写工具写入；应用只写 `user_scratchpad`
3. segments 表保留不修改（FTS5 检索复用）
4. 向量嵌入本期不做
5. workspace_context 本期不做（后续变更走 M3 增量）

## 已完成（t1-t3 + t4 命令部分，均已验证）

### `handy_core/src-tauri/src/listen/storage.rs`
- 迁移框架：`init_schema()` 已删除，改为 `BASELINE_SCHEMA_SQL`（M1，幂等 IF NOT EXISTS）+ `GRANOLA_ALIGNMENT_SQL`（M2）→ `migrations(): Migrations<'static>`，`open_at()` 中 `let mut conn` + `migrations().to_latest(&mut conn)`，顺序 WAL → busy_timeout(5s) → foreign_keys=ON → 迁移 → ensure_unknown_speaker
- M2 内容：`entities` 表（CHECK('folder'|'person'|'company') + UNIQUE(entity_type,name)）+ meetings 5 列：`user_scratchpad` / `enhanced_summary`(JSON sections) / `action_items`(JSON items) / `calendar_event_id` / `folder_id`(FK entities ON DELETE SET NULL)
- 类型：`SummarySection{title,content}`、`ActionItemStatus`（serde lowercase: open/done）、`ActionItem{task,assignee,status}`，均 derive Serialize+Deserialize+Type；`MeetingDetail` 追加 5 个 Option 字段
- 方法：`set_meeting_scratchpad(id, Option<String>)`（affected==1 ensure）、自由函数 `parse_json_column<T>`（空串/None→None；损坏→warn+None）
- get_meeting SELECT 已扩展 5 列并经 parse_json_column 解析
- **验证：`cargo test --lib listen::storage` → 15 passed**

### `handy_core/src-tauri/src/listen/commands.rs` + `lib.rs`
- `update_listen_meeting_scratchpad(storage, meeting_id, scratchpad)`（`#[specta::specta]`）已写并在 invoke_handler 的 `delete_listen_meeting` 之后注册
- **t4 剩余：尚未执行 `bun run bindings:generate`（在 `handy_core/` 内执行）——计划全部命令就绪后统一跑**

## 下一步：t5+t6 重写 `server/src/main.rs`（唯一核心工作对象，尚未动笔）

现有文件 585 行：2 个既有工具（`get_live_transcript` / `get_active_participants`）+ 辅助函数 + 测试模块全部保留复用，在其上扩为 8 工具。Write 全量替换即可。

### 调研结论（两轮 session 已确认，直接用，不要再查）

**A. rmcp 实际版本 3.4.0**（Cargo.toml 写 3.3.0，Cargo.lock 解析 3.4.0；registry 路径 `rmcp-3.4.0` / `rmcp-macros-3.4.0`）

**B. 宏与 trait 关键事实**（源自 rmcp-macros-3.4.0/src/tool_handler.rs、rmcp-3.4.0/src/handler/server.rs）：
- `#[tool_router]` 作用于 `impl ListenServer` 块，扫描所有 `#[tool]` fn，生成**同步**关联函数 `fn tool_router() -> rmcp::handler::server::router::tool::ToolRouter<Self>`
- `#[tool_handler]` 默认 router 为 `Self::tool_router()`；若未定义则自动生成 `call_tool` / `list_tools` / `get_info`
- **修正（勿用旧方案）**：trait `list_tools` / `call_tool` 签名是 `(request, context: RequestContext<RoleServer>)`（server.rs:532/539），返回 `impl Future + MaybeSendFuture`——**测试无法构造 RequestContext，不可直调**。"恰好 8 工具"测试改用：
  ```rust
  assert_eq!(ListenServer::tool_router().list_all().len(), 8);
  ```
  `ToolRouter::list_all() -> Vec<Tool>` 是同步方法（router/tool.rs:581，含 disabled 过滤），无 context 依赖。
- 现有模式照旧：`Parameters(req)` wrapper、`CallToolResult::success(vec![ContentBlock::text(...)])`、`McpError::internal_error / invalid_params`

**C. 参数反序列化错误路径**（handler/server/tool.rs:28/242）：工具入参经 `serde_json::from_value::<P>(serde_json::Value::Object(input))`，失败 → `ErrorData::invalid_params`（如 "unknown variant"）。因此非法 status 校验由 rmcp 层自动完成。测试方案二选一，推荐后者（更简单可靠）：
- 直接调 `server.write_meeting_action_items(...)` 传非法 status，断言返回 invalid_params
- **推荐**：`assert!(serde_json::from_value::<server::ActionItemStatus>(serde_json::json!("invalid")).is_err())`——直接断言枚举反序列化失败

**D. FTS5 结构与检索**（storage.rs 基线 L27-86，测试镜像必须逐字一致）：
- `segments_fts USING fts5(text, content='segments', content_rowid='id')` —— 单列 text，**snippet 列索引 0**
- 3 个触发器 `segments_fts_insert` / `segments_fts_delete` / `segments_fts_update` 维护索引（测试插数据走 INSERT 触发器即可）
- 参照实现 storage.rs L432-456；match_expr 构造方案（已定）：每词 phrase 化防 FTS 语法错误，空查询提前返回空数组：
  ```rust
  let match_expr = query
      .split_whitespace()
      .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
      .collect::<Vec<_>>()
      .join(" ");
  if match_expr.is_empty() { return Ok(json!([])); }
  ```
- 检索 SQL 骨架：`FROM segments_fts f JOIN segments seg ON seg.id = f.rowid JOIN meetings m ON m.id = seg.meeting_id WHERE segments_fts MATCH ?1 GROUP BY m.id ORDER BY m.started_at DESC LIMIT ?2`

**E. chrono 日期解析**（server/Cargo.toml 无 chrono，需新增）：`chrono = { version = "0.4", default-features = false, features = ["std"] }`
```rust
// start_date: NaiveDate::parse_from_str(s, "%Y-%m-%d")? -> .and_hms_opt(0,0,0) -> .and_utc().timestamp_millis()
// end_date 当天含入: started_at < end_ms + 86_400_000
```

**F. 测试镜像 SCHEMA_SQL 升级 v2**：现有测试模块的 SCHEMA_SQL 只有三表，必须与 storage.rs L27-86 逐字一致升级（entities 表 + meetings 5 新列 + segments_fts + 3 触发器），否则 search/overview/写读回测试跑不了。既有 6 测试保持通过；`queries_leave_the_database_untouched` 仅调 2 个读工具（live transcript / participants），写工具不参与，仍适用。

### 重写要点清单（对照 design.md "MCP 工具面" 表 + tasks.md 5.x/6.x）

1. **连接**：`open_db()` 去掉 `SQLITE_OPEN_READ_ONLY`（保留 exists 检查防误建库、URI+NO_MUTEX、busy_timeout 5s）；写冲突（`rusqlite::ErrorCode::DatabaseBusy` / `DatabaseLocked`，用 `e.sqlite_error_code()` 匹配）→ 返回"可重试"显式错误
2. **新增 4 读工具**：
   - `list_meetings`：start_date?/end_date?/status?(completed|live|all，非法→invalid_params)/mode?(默认排除 dictation)/folder_id?/limit?(默认10，clamp 1-100)/offset?；输出 id/title/mode/startedAt/endedAt/segmentCount(子查询)/hasSummary（`enhanced_summary IS NOT NULL AND NOT IN ('','[]')`）；ORDER BY started_at DESC
   - `search_meetings`：query(必填)/scope?(transcripts 默认|scratchpad|summary)/limit?(默认5)；transcripts 走 FTS5 `snippet(segments_fts, 0, '[', ']', '…', N)`；scratchpad/summary 走 LIKE + 手写 ±60 字符摘录；输出会议元数据+片段+相对时间戳(start_ms−started_at)；建议排除 dictation
   - `get_meeting_overview`：meeting_id 不存在→显式错误；输出 title/mode/startedAt/endedAt/attendees(DISTINCT COALESCE(sp.name,seg.speaker_label,'Unknown Speaker'))/userScratchpad/enhancedSummary(解析后 sections)/actionItems/segmentCount；JSON 损坏降级 null+stderr warn；**不含逐字稿正文**
   - `get_transcript_segment`：meeting_id/speaker_name?/time_range?{start_ms,end_ms}(相对值，过滤 `s.start_ms - m.started_at` 区间)/keyword?(LIKE)；输出 speakerName/relativeStartMs/relativeEndMs/text/chapterTitle；段上限 500（复用现有 MAX_SEGMENTS）
3. **新增 2 写工具**：
   - `write_meeting_summary`(meeting_id, sections:[{title,content}]) 与 `write_meeting_action_items`(meeting_id, items:[{task,assignee?,status:open|done}])
   - 整体替换单列：`UPDATE meetings SET enhanced_summary|action_items = ?1 WHERE id = ?2`（单条 UPDATE 天然原子）；affected==0→"meeting {id} not found"
   - 空数组 = 清空 → 写 NULL
   - 枚举 `#[derive(Serialize,Deserialize,JsonSchema)] #[serde(rename_all="lowercase")] enum ActionItemStatus{Open,Done}`；紧凑序列化 `serde_json::to_string`；输入结构体需 `schemars::JsonSchema`（rmcp 根 re-export `schemars`）
4. **get_info() instructions 更新**：不再自称 Read-only；描述渐进管道（list/search → overview → transcript/live → write back）
5. **新增测试**（tasks 5.5/6.3）：4 读工具对镜像库断言；写→overview 读回往返一致；非法 status 拒绝（方案见上文 C）；不存在 id 显式错误；恰好 8 工具（`ListenServer::tool_router().list_all().len()`）
6. 更新文件头注释与 Cargo.toml description（去 "read-only"），Cargo.toml 加 chrono（见上文 E）

### 建议实施顺序（一次 Write 全量替换 main.rs，然后并行小改）

1. Write 全量替换 `server/src/main.rs`（8 工具 + v2 测试镜像 + 新测试一次到位）
2. Edit `server/Cargo.toml`（加 chrono、去 read-only description）
3. `cargo test` 验证（命令见文末）

## 后续待办（t5+t6 之后）

- **t4 收尾**：`cd handy_core; bun run bindings:generate`（MCP server 不产生绑定，随时可跑）
- **t7 前端**（`src/listen/ui`，遵循 ui_components.md 规则）：
  - MeetingModule：meeting 模式进行中渲染便签区（KiwordCard + textarea，kw-* 令牌），1.5s 去抖调 `update_listen_meeting_scratchpad`，停止/取消/卸载 flush
  - HistoryModule 详情：手记展示+编辑（同一命令）；enhanced_summary 章节与 action_items（open/done 标识）只读渲染；空数据渲染引导文案不渲染空区块
  - 文案全走 i18next，补齐所有支持语言
- **t8 验证**：`cargo check` / `cargo test --lib listen::storage`（handy_core 内）+ server 侧 `cargo test` + `bunx tsc --noEmit` + `bun run lint`

## 已知坑（前两个 session 踩过）

1. `rusqlite::Connection` **不实现 Clone**——`migrations().to_latest(&mut conn)` 需可变绑定
2. PowerShell 下 `cargo check --quiet 2>&1 | Select-Object` 会把编译警告 stderr 误报为 NativeCommandError/-1；用：
   `cargo check 2>&1 | Out-String -Stream | Select-String -Pattern '^error'; Write-Output "EXIT:$LASTEXITCODE"`
3. 所有 `bun` / `cargo`（handy_core 相关）命令默认在 `handy_core/` 目录内执行；server crate 是独立目录（无 workspace），在 `server/` 内执行
4. rmcp trait 方法 `list_tools`/`call_tool` 带 `RequestContext` 参数，测试不可直调（详见上文 B 修正项）
5. 用户要求：回复用中文，代码注释/文档用英文

## 快速验证命令

```powershell
# handy_core storage（在 handy_core/ 内）
cargo test --lib listen::storage
# MCP server（在 server/ 内）
cargo test
# bindings（在 handy_core/ 内，t4 收尾）
bun run bindings:generate
```
