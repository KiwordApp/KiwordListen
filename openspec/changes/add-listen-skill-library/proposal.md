# 提案：Listen Skill 技能库

## 背景

kiword Listen 已具备只读 MCP server 和一键连接 Claude Desktop 的能力，但用户没有可发现的入口去知道"该问 Claude 什么"。Agent Skills 标准（`%USERPROFILE%\.claude\skills\` 下的 `SKILL.md` 文件夹）是 Claude Desktop 与 Claude Code 共同使用的本地文件级能力扩展机制。提供一个精选的会议场景技能库，可以把 MCP 集成从"两个原始工具"升级为"七个引导式工作流"；同时当前 MCP 工具面（`get_live_transcript`、`get_active_participants`）无法回答跨会议问题（如"列出我最近的待办"），因为没有任何工具能枚举历史会议。

## 目标

- 在 Listen 设置中提供技能库 UI，分四个分类：会议前（Before a meeting）、会议中（During a meeting）、跨会议（Across meetings）、会议后（After a meeting，本期为空占位）。
- 内置 7 个默认技能（Before 1 个、During 4 个、Across 2 个），其提示词模板教会 Claude 使用 kiword 的 MCP 工具。
- 每个技能支持一键安装/卸载到本地 Agent Skills 目录（Windows 上为 `%USERPROFILE%\.claude\skills\<slug>\SKILL.md`），安装状态检测可靠，且只删除 kiword 受管的文件。
- 扩展 MCP server，新增两个只读工具 `get_recent_meetings` 和 `get_meeting_transcript`，让跨会议技能能基于结构化会议数据归纳待办与关键决策。
- 为未来的目标选择器（安装到其他 agent）预留安装层接缝，本期不实现任何额外目标。

## 非目标

- 不实现账号级技能上传（Claude "Customize → Skills" 的 ZIP 流程）；本期唯一目标是本地 skills 目录。
- 不实现非 Claude 的 agent 目标（Codex、Cursor 等）；只预留抽象接缝。
- 不提供自定义技能编辑器；目录为纯内置。
- 安装技能后不自动重启 Claude Desktop；展示重新加载指引，重启入口保留在 MCP 模块。
- 不给 `listen.db` 增加结构化 todos/decisions 表；由 Claude 基于转写派生。
- 不改变 MCP 只读语义；server 保持只读与 stdio。
