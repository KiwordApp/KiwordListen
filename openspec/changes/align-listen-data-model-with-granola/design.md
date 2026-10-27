# 技术设计

## 架构

改动集中在三个 crate/层，遵守 Listen → handy_core 依赖方向；MCP server 保持独立 crate（零共享代码，直连 SQLite）：

| 层 | 位置 | 改动 |
|---|---|---|
| Rust 存储 | `handy_core/src-tauri/src/listen/storage.rs` | init_schema 改造为版本化迁移；新表/新列、`MeetingDetail` 读扩展、scratchpad 写方法 |
| Rust 命令 | `handy_core/src-tauri/src/listen/commands.rs`（+ 注册处） | 1 个新命令（scratchpad） |
| MCP server | `server/src/main.rs` | 新增 6 个工具（4 读 + 2 写）；连接改读写打开 |
| 前端 UI | `src/listen/features/meeting/`、`src/listen/features/history/` | 会中便签区；历史详情手记编辑 + 纪要/行动项只读渲染 |

写路径分工（关键决策）：**应用只写 scratchpad；`enhanced_summary` / `action_items` 仅由 AI agent 经 MCP 写工具写入**，应用侧只读展示——单一写方，避免双端写冲突。

## 概念映射：Granola → Listen 本地化裁剪

| Granola 设计 | Listen 落地 | 裁剪理由 |
|---|---|---|
| `workspace_id UUID`（多租户） | 省略 | 本地单用户应用 |
| `UUID` 主键 | `INTEGER PRIMARY KEY AUTOINCREMENT` | 与现有三表约定一致 |
| `JSONB` | `TEXT` + `serde_json` | SQLite 无原生 JSONB；读取侧不需要 JSON1 函数 |
| `meetings.status live/completed` | 沿用 `ended_at IS NULL` 语义 | 既有活跃行判定不变；MCP 工具参数中的 `status` 翻译为该谓词 |
| `meetings.folder_id → entities` | 同名落地 | entities 表本期只建 `folder` 可用 |
| `transcript_chunks + VECTOR(1536)` | 沿用 `segments + FTS5`（不改名不重建） | 段落已是分块+毫秒时间戳+全文索引；向量后置 |
| `get_prior_context` | 后置 | 依赖 workspace_context，整体移出本期 |
| `get_live_meeting_stream` | 既有 `get_live_transcript` 不改名 | 兼容已发布技能，语义等同 |
| `user_scratchpad` | 同名落地 + 会中便签 UI | Granola "双轨输入"核心场景 |
| `enhanced_summary` / `action_items` | 同名落地；写路径 = MCP 写工具 | AI agent 后处理回写，应用只读展示 |

## Schema 变更

M1（v0→v1）：将现有 `init_schema()` 的建表 SQL 原样转为首个迁移（保持幂等 `IF NOT EXISTS`），使旧库（表已存在、`user_version=0`）与新库走同一路径。

M2（v1→v2）：Granola 对齐迁移，语句顺序即执行顺序：

```sql
CREATE TABLE IF NOT EXISTS entities (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type TEXT NOT NULL CHECK (entity_type IN ('folder', 'person', 'company')),
    name TEXT NOT NULL,
    metadata TEXT,
    UNIQUE (entity_type, name)
);

ALTER TABLE meetings ADD COLUMN user_scratchpad TEXT;
ALTER TABLE meetings ADD COLUMN enhanced_summary TEXT;   -- JSON: [{"title": "...", "content": "..."}]
ALTER TABLE meetings ADD COLUMN action_items TEXT;       -- JSON: [{"task": "...", "assignee": null, "status": "open"}]
ALTER TABLE meetings ADD COLUMN calendar_event_id TEXT;
ALTER TABLE meetings ADD COLUMN folder_id INTEGER REFERENCES entities(id) ON DELETE SET NULL;
```

`ALTER TABLE ... ADD COLUMN` 带 `REFERENCES` 要求默认值为 NULL——本设计满足，既有行自动取 NULL。`entities` 先建后引用。workspace_context 不在本期（后置变更将以 M3 增量加入）。

## 迁移机制

复用依赖 `rusqlite_migration = "2.3"`（上游 [history.rs](../../../handy_core/src-tauri/src/managers/history.rs) 已有同 crate 用法可参照）：

```rust
use rusqlite_migration::{Migration, Migrations};

fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        // v0 -> v1: legacy baseline, idempotent for pre-migration DBs
        Migration::from_sql(BASELINE_SCHEMA_SQL),
        // v1 -> v2: Granola alignment (see "Schema changes")
        Migration::from_sql(GRANOLA_ALIGNMENT_SQL),
    ])
}
```

- `open_at()` 中顺序保持：打开连接 → `journal_mode=WAL` → `busy_timeout` → `foreign_keys=ON` → `migrations().to_latest(&mut conn)` → `ensure_unknown_speaker`。
- 旧库（三表已存在、`user_version=0`）：M1 的 `IF NOT EXISTS` 全部空转，随后版本号推进；新库：M1 建表、M2 加列，两条路径收敛到同一 schema。
- 迁移错误经 `anyhow::Context` 上抛，`StorageManager::new` 失败即启动失败，绝不重建文件。

## 数据类型（serde + specta，进入 bindings.ts）

```rust
/// One structured section of the AI-generated enhanced summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct SummarySection { pub title: String, pub content: String }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ActionItemStatus { Open, Done }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ActionItem {
    pub task: String,
    pub assignee: Option<String>,
    pub status: ActionItemStatus,
}
```

`MeetingDetail` 追加：`user_scratchpad: Option<String>`、`enhanced_summary: Option<Vec<SummarySection>>`、`action_items: Option<Vec<ActionItem>>`、`calendar_event_id: Option<String>`、`folder_id: Option<i64>`。列表/详情查询改为显式列清单后同步扩展行映射。

## 应用侧存储与命令

```rust
impl StorageManager {
    // User scratchpad: highest-weight semantic anchor (Granola "dual-track input").
    // Summary/action-items writes belong to the MCP server this phase.
    pub fn set_meeting_scratchpad(&self, meeting_id: i64, scratchpad: Option<String>) -> Result<()>;
}
```

```rust
#[specta::specta]
async fn update_listen_meeting_scratchpad(meeting_id: i64, scratchpad: Option<String>) -> Result<(), String>;
```

受影响行数为 0 即会议不存在，返回显式错误。命令签名变更后在 `handy_core/` 内执行 `bun run bindings:generate`。

## MCP 工具面（本期 8 个：6 读 + 2 写）

渐进式检索管道（Granola 模式）：全局元数据 → 结构化摘要 → 按需深读/实时流，外加受控回写。

```
【1. 检索定位】        【2. 轻量概览】           【3. 深读/实时】        【4. 回写】
 list_meetings    →    get_meeting_overview  →   get_transcript_segment   write_meeting_summary
 search_meetings        (scratchpad+summary,      get_live_transcript      write_meeting_action_items
                        不含逐字稿正文)            get_active_participants
```

工具输入/输出（server 内手写 SQL，JSON 文本响应）：

| 工具 | 输入要点 | 输出要点 |
|---|---|---|
| `list_meetings` | `start_date?`/`end_date?`（ISO 8601，解析为 epoch ms 区间）、`status?=completed|live|all`、`mode?`（默认排除 `dictation`）、`folder_id?`、`limit?=10`（上限 100）、`offset?=0` | 元数据行：id、title、mode、started_at/ended_at、segment_count、`has_summary`（布尔，供 Claude 判断是否已整理） |
| `search_meetings` | `query`、`scope?=transcripts|scratchpad|summary`、`limit?=5` | 命中会议元数据 + 片段 + 相对时间戳；transcripts 走 `segments_fts`（FTS5 `snippet()`），scratchpad/summary 走 LIKE |
| `get_meeting_overview` | `meeting_id` | title、mode、started_at/ended_at、attendees（`SELECT DISTINCT` 段落说话人，沿用 `COALESCE(speaker.name, speaker_label, 'Unknown Speaker')`）、`user_scratchpad`、`enhanced_summary`（JSON 解析后的章节）、`action_items`、segment_count；不存在 → 显式错误 |
| `get_transcript_segment` | `meeting_id`、`speaker_name?`、`time_range?{start_ms,end_ms}`（相对会议开始）、`keyword?` | 段落流：speaker_name、`relative_start_ms`/`relative_end_ms`（= 存储值 − 会议 `started_at`）、text、chapter_title；段数上限 500 |
| `write_meeting_summary` | `meeting_id`、`sections:[{title,content}]` | 整体替换 `enhanced_summary`（serde_json 紧凑序列化），单事务；行数 0 → 显式错误 |
| `write_meeting_action_items` | `meeting_id`、`items:[{task,assignee?,status:open|done}]` | 整体替换 `action_items`，单事务；校验 status 枚举 |
| `get_live_transcript`（不变） | `minutes?` | 现行为原样 |
| `get_active_participants`（不变） | — | 现行为原样 |

连接与安全：

- server 打开 `listen.db` 去掉 `SQLITE_OPEN_READ_ONLY` 标志，改为读写打开；WAL 与 5s busy_timeout 保留，与主进程并发写由 SQLite 锁保障，写冲突报可重试错误。
- 写入仅限两个白名单工具的参数化 SQL，无任意 SQL 通道。
- ISO 8601 解析引入轻量实现（优先复用 `chrono`，或手写 `YYYY-MM-DD` 解析），避免重依赖。

## 前端：会中便签（双轨输入）与历史详情闭环

- `MeetingModule` 进行中且模式为 meeting 时渲染便签区：`KiwordCard` 容器 + 自适应高度 `textarea`，标题与占位文案走 i18next。
- 去抖保存：输入停顿 1.5s（上限 2s）调用 `update_listen_meeting_scratchpad`；组件卸载、会话停止/取消成功回调时 flush 一次。
- `HistoryModule` 详情视图：
  - 手记区：展示 `user_scratchpad`，支持编辑保存（同一命令）；
  - 纪要区：只读渲染 `enhanced_summary`（章节标题 + 正文）与 `action_items`（任务、负责人、open/done 状态标识）；无数据时渲染引导文案（"可让 Claude 整理此会议"），不渲染空区块。
- 讲座/听写进行中视图不渲染便签区；样式全部使用 `kw-*` 令牌与规范组件。

## 与 add-listen-skill-library 的协调

- 该变更的 Non-Goal"不加结构化 todos/decisions 表"与"MCP 只读语义"由本变更按用户方向覆盖。
- 其规划的 `get_recent_meetings` / `get_meeting_transcript` 被 `list_meetings` / `get_transcript_segment` 取代；技能模板落地时改引新工具名，并优先使用 `get_meeting_overview`（Token 友好）。
- workspace_context 后置变更落地时，再补 `get_prior_context` 作为管道第一环。

## 测试策略

- storage 单元测试：迁移收敛（fresh / v0 旧库 fixture / 重复打开幂等）、scratchpad set/clear 与不存在 id 报错、`MeetingDetail` 新字段解析、JSON 损坏降级。
- server stdio 工具测试：8 工具全量覆盖——读工具对迁移后库断言；写工具"写入 → overview 读回"往返一致；不存在 id 显式错误；status 非法值拒绝。
- 前端按项目分级验证：`bunx tsc --noEmit` + `bun run lint`；便签去抖落盘与端到端写回以手动验证兜底。
