# 需求

## 功能需求

### FR-1：内置技能目录

- [ ] 应用内置且仅内置 7 个默认技能，slug 固定：`kiword-suggest-topics`（会议前）、`kiword-what-does-that-mean`、`kiword-suggest-questions`、`kiword-what-did-i-miss`、`kiword-make-me-sound-smart`（会议中）、`kiword-recent-todos`、`kiword-key-decisions`（跨会议）。
- [ ] 每个技能属于且仅属于一个分类；分类集合为：会议前、会议中、跨会议、会议后；本期"会议后"不含任何技能。
- [ ] 每个技能的 `SKILL.md` 模板使用 YAML frontmatter（`name` 与 `description`），正文指示 Claude 调用哪些 kiword MCP 工具以及如何呈现结果。
- [ ] 技能模板只允许引用本变更完成后 MCP server 实际暴露的工具（`get_live_transcript`、`get_active_participants`、`get_recent_meetings`、`get_meeting_transcript`）。
- [ ] 技能模板文件用英文编写；设置 UI 中的技能名称与描述通过 i18n 本地化。

### FR-2：一键安装到本地 Agent Skills 目录

- [ ] 后端提供三个命令：列出目录（含安装状态）、安装技能、卸载技能。
- [ ] 安装技能即把 `SKILL.md` 写入 `<home>\.claude\skills\<slug>\SKILL.md`，按需创建父目录，且幂等（重复安装覆盖受管内容）。
- [ ] 每个安装的 `SKILL.md` 必须包含 kiword 受管标记，供卸载时校验归属。
- [ ] 卸载技能仅在该技能的 `SKILL.md` 存在且带有 kiword 受管标记时删除技能文件夹；被用户修改过的或外来的文件不得删除，并返回带说明的错误。
- [ ] UI 展示的安装状态必须每次刷新目录时从真实文件系统推导，不得使用上一次操作的缓存。
- [ ] UI 需展示"Claude 下次启动才会加载新技能"的指引；当 MCP 尚未配置时指引用户先到 MCP 连接模块，安装动作不得默认 MCP 已配置。
- [ ] 安装与卸载失败须展示本地化的恢复指引。

### FR-3：只读 MCP 会议历史工具

- [ ] `get_recent_meetings` 接受可选 `limit`（默认 10，有上限），返回 `mode` 为 `meeting` 或 `lecture` 的会议、按开始时间倒序，字段含 id、标题、mode、起止时间戳、段落数。
- [ ] `get_meeting_transcript` 接受 `meeting_id` 和可选段落数上限（默认 500），返回会议元数据加按开始时间排序的段落；id 不存在时返回显式工具错误。
- [ ] 两个新工具都以只读方式打开 `listen.db`，保留既有 SQLite busy timeout，数据库缺失或不兼容时返回显式工具错误。
- [ ] 本变更完成后 MCP server 恰好暴露这四个只读工具，无任何写工具。

### FR-4：设置中的技能库体验

- [ ] 技能库以 Listen 设置模块呈现，按四个分类固定顺序分组，"会议后"渲染为空占位分组。
- [ ] 每个技能行展示本地化名称、一行本地化描述，以及单个操作按钮，按安装状态显示"安装"或"移除"。
- [ ] 所有面向用户的文案必须来自全部受支持语言的 i18n 资源；组件中不得硬编码字符串。

## 用户场景

1. 会议前，用户问 Claude"我该讨论哪些议题？"。Claude 自动触发已安装的 `kiword-suggest-topics` 技能，调用 `get_recent_meetings` 和 `get_meeting_transcript`，基于近期会议提出议题。
2. 会议中，用户问"我错过了什么？"。Claude 使用 `kiword-what-did-i-miss` 与 `get_live_transcript` 总结最近的对话要点。
3. 用户一键安装 `kiword-recent-todos`，之后让 Claude 列出未完成待办；Claude 读取近期会议转写并提炼可执行项。
4. 用户卸载某技能；文件夹被删除，Claude 重启后不再提供该能力。用户手改过的 `SKILL.md` 会被拒绝删除并说明原因。
5. 未配置 MCP 的用户安装技能后，看到"先把 kiword Listen 连接到 Claude Desktop"的指引。

## 验收标准

- [ ] 7 个技能全部可幂等安装/卸载到 `%USERPROFILE%\.claude\skills\`，UI 反映真实磁盘状态。
- [ ] 目录 slug 文件夹中被外来或用户修改的 `SKILL.md` 不会被卸载删除。
- [ ] `get_recent_meetings` 与 `get_meeting_transcript` 对真实 `listen.db` 返回正确数据，对缺失数据库返回显式错误。
- [ ] MCP server 保持独立只读 crate，恰好 4 个工具，无重量级应用依赖。
- [ ] 定向 Rust 测试、MCP stdio 工具测试、`bunx tsc --noEmit` 与 `bun run lint` 全部通过。
