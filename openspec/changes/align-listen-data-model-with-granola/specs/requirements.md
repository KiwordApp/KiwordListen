# 需求

## 功能需求

### FR-1：listen.db 版本化迁移机制

- [ ] `listen.db` 的建表与 schema 演进必须经 `rusqlite_migration` 管理，以 `PRAGMA user_version` 记录版本；迁移序列为 M1（现状基线，幂等 `IF NOT EXISTS`）与 M2（本次 Granola 对齐）。
- [ ] 全新安装与既有安装（已有三表但 `user_version=0` 的旧库）都必须收敛到同一最新 schema，且旧数据（历史会议、转写段落、说话人、FTS 索引）零丢失。
- [ ] 迁移失败必须向上返回显式错误，不得静默删除或重建数据库文件。
- [ ] WAL 日志、busy timeout、外键开启等连接期设置保持在迁移执行之前完成。

### FR-2：meetings 表扩展（对齐 Granola 会议实体）

- [ ] 新增列 `user_scratchpad TEXT NULL`：会中用户手记原文，语义权重高于转写。
- [ ] 新增列 `enhanced_summary TEXT NULL`：JSON 数组，元素为 `{"title": string, "content": string}` 的结构化纪要章节。
- [ ] 新增列 `action_items TEXT NULL`：JSON 数组，元素为 `{"task": string, "assignee": string | null, "status": "open" | "done"}`。
- [ ] 新增列 `calendar_event_id TEXT NULL`：日历/会议提供方的稳定事件 ID，本期预留（未来由 `MeetingProvider::enrich_metadata` 接入）。
- [ ] 新增列 `folder_id INTEGER NULL REFERENCES entities(id) ON DELETE SET NULL`。
- [ ] 既有行迁移后上述列均为 NULL；历史列表与详情的既有查询行为不变。

### FR-3：entities 实体表

- [ ] 新增 `entities` 表：`id INTEGER PRIMARY KEY AUTOINCREMENT`、`entity_type TEXT NOT NULL`（CHECK 限定 `folder | person | company`）、`name TEXT NOT NULL`、`metadata TEXT NULL`（JSON），且 `UNIQUE(entity_type, name)`。
- [ ] 删除实体时关联会议的 `folder_id` 置 NULL；会议本身及其段落不得被级联删除。
- [ ] 本期不提供任何实体的读写入口（仅表结构预留）。

### FR-4：数据访问层与类型

- [ ] `MeetingDetail` 扩展字段：`user_scratchpad`、`enhanced_summary`（解析为 `SummarySection[]`）、`action_items`（解析为 `ActionItem[]`）、`calendar_event_id`、`folder_id`；相关类型（`SummarySection`、`ActionItem`、`ActionItemStatus`）可 `serde` + `specta::Type` 并进入 `bindings.ts`。
- [ ] 存储层提供设置/清空 `user_scratchpad` 的方法（写入方为本变更的命令层）。
- [ ] JSON 列内容损坏时读取必须降级为 NULL 并记录日志，不得 panic 或导致详情打不开。
- [ ] `enhanced_summary` / `action_items` 的写路径本期由 MCP server 承担（见 FR-8），应用侧不重复提供写方法。

### FR-5：命令与绑定

- [ ] 新增命令 `update_listen_meeting_scratchpad(meeting_id, scratchpad: Option<String>)`：`None` 表示清空；目标会议不存在时返回显式错误。
- [ ] 命令经 `#[specta::specta]` 声明并注册；执行 `bun run bindings:generate` 后 `bindings.ts` 与后端同步。
- [ ] 前端 TypeScript 编译通过，既有功能不受影响。

### FR-6：会中便签 UI（双轨输入）与历史详情手记

- [ ] 会议模式进行中视图提供便签输入区：使用规范组件（KiwordCard 等）与 `kw-*` 设计令牌，文案全部走 i18next。
- [ ] 输入停顿不超过 2 秒即自动持久化到活动会议的 `user_scratchpad`；停止、取消会话或组件卸载前强制落盘，不丢最后一个输入片段。
- [ ] 历史详情视图展示 `user_scratchpad` 并支持编辑保存；转写/说话人区域行为不变。
- [ ] 讲座/听写的进行中视图不出现便签区（历史详情不受限）。

### FR-7：MCP 渐进式读取工具（新增 4 个，既有 2 个不变）

- [ ] `list_meetings`：接受可选 `start_date` / `end_date`（ISO 8601 字符串）、`status`（`live | completed | all`，默认 `completed`）、`mode`（默认排除 `dictation`）、`folder_id`、`limit`（默认 10，设上限）、`offset`；只返回元数据（id、标题、mode、起止时间、段落数、是否已有纪要），不返回正文以节省 Token。不提供参与人筛选（schema 无参会映射，明确不支持）。
- [ ] `search_meetings`：接受 `query` 与可选 `scope`（`transcripts`（默认，走 FTS5）| `scratchpad` | `summary`）、`limit`（默认 5）；返回命中会议元数据、高亮片段与相对时间戳。
- [ ] `get_meeting_overview`：接受 `meeting_id`，返回标题、mode、起止时间、参会人（segments 去重说话人，沿用既有 COALESCE 兜底）、`user_scratchpad`、`enhanced_summary`、`action_items`、段落数；**不返回逐字稿正文**；id 不存在返回显式工具错误。
- [ ] `get_transcript_segment`：接受 `meeting_id` 与可选 `speaker_name`、`time_range`（相对会议开始的毫秒区间 `{start_ms, end_ms}`）、`keyword`（命中定位）；返回带发言人名称与相对偏移的精确对话流；段落数设上限。
- [ ] 既有 `get_live_transcript`（即 Granola `get_live_meeting_stream`）与 `get_active_participants` 行为与输出保持不变。

### FR-8：MCP 受控写工具（AI agent 后处理回写）

- [ ] `write_meeting_summary(meeting_id, sections: [{title, content}])`：整体替换指定会议的 `enhanced_summary`，幂等覆盖；空数组等价于清空。
- [ ] `write_meeting_action_items(meeting_id, items: [{task, assignee?, status}])`：整体替换指定会议的 `action_items`；`status` 仅接受 `open | done`。
- [ ] 两个写工具目标会议不存在时返回显式工具错误；写入在单事务内完成；不做任何白名单之外的数据库写入。
- [ ] MCP server 由只读打开改为读写打开 `listen.db`，保留 WAL 与既有 busy timeout；与主进程并发写入由 SQLite 锁与超时保障，写失败返回可重试的显式错误。
- [ ] 本变更完成后 MCP server 恰好暴露 8 个工具：6 读 + 2 写。

### FR-9：历史详情结构化纪要展示（闭环）

- [ ] 历史详情视图只读渲染 `enhanced_summary`（按章节标题 + 正文）与 `action_items`（任务、负责人、状态标识）；无数据时显示引导文案（提示可让 Claude 生成），不渲染空区块。
- [ ] 应用内不提供纪要/行动项的编辑入口（由 AI agent 经 MCP 写工具管理）。
- [ ] 展示文案全部走 i18next，样式使用 `kw-*` 令牌与规范组件。

## 用户场景

1. 会中，用户在便签里敲下"定价 反对意见 先看成本"；停顿约 2 秒后已入库，会议结束次日打开历史详情，手记原文完整可见、可修改。
2. 既有用户升级应用后首次启动，`listen.db` 自动迁移到新 schema；历史会议、转写、说话人全部保留，既有 MCP 技能继续可用。
3. 会后，用户对 Claude 说"把这场会议整理成纪要写回去"：Claude 依次调用 `get_meeting_overview` / `get_transcript_segment` 深读，再经 `write_meeting_summary` 与 `write_meeting_action_items` 写回；打开应用历史详情，结构化纪要与行动项即刻可见。
4. 跨会场景，用户问"这周定了哪些事"：Claude 用 `list_meetings` 圈定范围，用 `search_meetings` 定位关键词，必要时才 `get_transcript_segment` 深读原文——渐进式检索全程不撑爆上下文。
5. 删除一个 folder 实体后，关联会议的 `folder_id` 变为 NULL，会议与其全部数据不受影响。

## 验收标准

- [ ] 迁移测试：构造含历史行的 v0 旧库 fixture，迁移后新列存在、旧数据完整、`user_version` 达到最新；全新库一次迁移到位。
- [ ] 便签去抖持久化与强制落盘有存储层测试覆盖；JSON 列损坏时读取降级为 NULL 且不崩溃。
- [ ] MCP stdio 工具测试覆盖 8 个工具：4 个读工具对迁移后数据库返回正确数据；写工具"写入 → `get_meeting_overview` 读回"往返一致；目标不存在返回显式错误。
- [ ] `cargo check`、定向 `cargo test`（listen storage 与 server 模块）、`bun run bindings:generate` 后的 `bunx tsc --noEmit`、`bun run lint` 全部通过。
- [ ] 手动端到端：Claude Desktop 写回纪要后，应用历史详情即时可见。
