# 提案：对齐 Granola 的 Listen 数据模型与 MCP 工具面

## 背景

kiword Listen 的产品目标与 Granola 一致：构建一个**以用户主观意图为锚点、实体关系为骨架的层级化会议上下文系统**（参考 `docs/tech/granola/context_db_mcp_tools.md`）。对照该设计，当前 `listen.db`（[storage.rs](../../../handy_core/src-tauri/src/listen/storage.rs)）只存转写流水（meetings/speakers/segments 三表 + FTS5），缺失 Granola 数据模型的核心资产：

- **user_scratchpad（用户手记）**：会中用户随手敲下的几个字是给 LLM 划分章节的最强语义引导，是双轨输入中权重最高的注意力信号；
- **enhanced_summary / action_items**：结构化纪要章节与行动项，是 90% 跨会场景（邮件草拟、待办汇总）的轻量消费层；
- **entities（实体关系）**：person/company/folder 实体，支撑 People View / Company View 与会议组织。

同时，MCP 工具面（现仅 `get_live_transcript`、`get_active_participants` 两个工具）无法回答跨会议问题、无法按需深读转写、更无法把 AI agent 的后处理结果（纪要、行动项）写回指定会议——**数据链路没有打通**。

另外一个工程事实使本次变更必须先行处理 schema 演进机制：`listen.db` 目前用裸 `CREATE TABLE IF NOT EXISTS` 建表，**没有任何版本化迁移机制**，加列即断代。

## 目标

- 为 `listen.db` 引入基于 `PRAGMA user_version` + `rusqlite_migration` 的版本化迁移（上游 `history.db` 已使用同 crate，复用既有依赖）。
- `meetings` 表对齐 Granola 会议实体：新增 `user_scratchpad`、`enhanced_summary`、`action_items`、`calendar_event_id`、`folder_id`。
- 新增 `entities` 实体表（`folder` 立即可用，`person`/`company` 预留）。
- 落地 Granola 渐进式检索的 MCP 工具面（本期 8 个工具），打通端到端数据链路：
  - 读：`list_meetings`、`search_meetings`、`get_meeting_overview`、`get_transcript_segment`（既有 `get_live_transcript`、`get_active_participants` 保持不变，即 Granola 的 `get_live_meeting_stream` 语义）；
  - 写：`write_meeting_summary`、`write_meeting_action_items`——**AI agent（Claude）做后处理，经此两接口为指定会议写入结构化纪要与行动项**；
- 会议视图提供会中随手记便签 UI（Granola "双轨输入" 核心场景），输入去抖自动保存。
- 历史详情视图渲染已写入的结构化纪要与行动项，让"AI 写回"在应用内可见，形成闭环。
- 对既有用户无损升级：旧库迁移后历史记录、转写、说话人完整保留。

## 非目标

- 不做 workspace_context（先验上下文表及其设置 UI），按当前决策整体后置到后续变更（届时以增量迁移加入）。
- 不实现 `get_prior_context` 工具（依赖 workspace_context，随其后置）。
- 不引入向量嵌入（Granola 的 `VECTOR(1536)`）；本地检索继续由 FTS5 承担。
- 保留 `segments` 表结构与命名不变，不重建为 Granola 的 `transcript_chunks`（概念映射对齐即可）。
- 不实现应用内的纪要/行动项生成与编辑（生成由 AI agent 经 MCP 写工具完成；应用内只读展示）。
- 不实现 People View / Company View 与文件夹管理 UI（`person`/`company` 实体与 `folder` 仅落表预留）。
- MCP 写能力仅限上述两个白名单工具，不提供任意 SQL 写入。

## 方向变更说明（对既有决策的覆盖）

- `add-listen-skill-library/proposal.md` 的 Non-Goal"不给 `listen.db` 增加结构化 todos/decisions 表；由 Claude 基于转写派生"，以及"不改变 MCP 只读语义"，由本变更按用户明确方向**覆盖**：结构化纪要成为一等数据资产，MCP 增加两个受控写工具。
- 该变更规划的 `get_recent_meetings` / `get_meeting_transcript` 两工具被本变更的 `list_meetings` / `get_transcript_segment`（Granola 命名、功能超集）**取代**；其技能模板落地时须改引新工具名与 `get_meeting_overview`。
- 既有已发布技能若引用 `get_live_transcript` / `get_active_participants`，本变更保持两工具原样，兼容不断裂。
