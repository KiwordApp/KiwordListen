# 技术设计

## 架构

沿用既有三层流向：技能库 UI（Listen 业务层）调用 `handy_core/src-tauri/src/listen/` 中新增的 Tauri 命令（与 `claude_connect.rs` 同一模式），命令负责管理用户主目录下的文件。MCP server crate（`server/`）新增两个只读工具；Claude Desktop 继续按需通过 stdio 拉起它。

```
SkillLibraryModule.tsx (src/listen/features/skill-library/)
  -> commands.list_listen_skills / install_listen_skill / uninstall_listen_skill
     -> skill_library.rs (handy_core/src-tauri/src/listen/)
        -> %USERPROFILE%\.claude\skills\<slug>\SKILL.md   (安装目标)
        -> include_str!("skill_templates/*.md")           (内嵌目录)

Claude Desktop -> kiword-mcp-server.exe (server/, stdio, 只读)
  -> get_recent_meetings / get_meeting_transcript  (新增)
  -> get_live_transcript / get_active_participants (既有)
```

### 安装目标与目标接缝

- 安装根目录：`dirs::home_dir()/.claude/skills/`（Windows：`%USERPROFILE%\.claude\skills\`）。该目录不受 MSIX 虚拟化影响，因此不需要 `claude_connect.rs` 中的 MSIX 包目录探测。
- 引入一个最小的内部 `SkillTarget` 概念（一个返回 "claude" 的 skills 根目录的函数），未来目标选择器只需为其他 agent 增加根目录，无需重塑命令结构。不持久化目标选择；本期 Claude 是唯一目标。

### SKILL.md 格式与受管标记

每个模板是带 frontmatter 的纯 Markdown 文件：

```markdown
---
name: kiword-what-did-i-miss
description: Summarizes the most recent conversation beats in the current
  kiword Listen meeting transcript. Use when the user asks what they missed
  in an ongoing or just-finished meeting.
---

# What did I miss?

<!-- kiword-listen managed skill -->

1. Call the `get_live_transcript` MCP tool with minutes = 15.
2. Summarize the returned segments as short beats in the user's language...
```

- 文件夹 slug 等于 frontmatter 的 `name`，同时就是斜杠命令名；`kiword-` 前缀避免冲突。
- HTML 注释 `<!-- kiword-listen managed skill -->` 是归属标记。安装时从内嵌模板原样写入（幂等覆盖）。卸载时要求既有文件包含该标记，否则返回错误而不删除被用户修改的内容。
- 模板中引用的工具名必须与 server 实际通告的名称一致。

## 数据模型

无数据库改动。`skill_library.rs` 中新增 specta 类型：

```rust
pub struct ListenSkill {
    pub slug: String,          // 例如 "kiword-recent-todos"
    pub category: SkillCategory,
    pub installed: bool,       // 每次列表调用时从磁盘推导
}
pub enum SkillCategory { Before, During, Across, After }
pub struct SkillListResult { pub skills: Vec<ListenSkill> }
```

错误沿用 `claude_connect.rs` 的 tagged enum 模式（`kind` + `detail`）：
`homeDirUnavailable`、`installWriteFailed`、`uninstallForeignFile`、`unknownSkill`。

## API 变更

新增 Tauri 命令（全部 `#[tauri::command] #[specta::specta]`，改后执行
`bun run bindings:generate`）：

- `list_listen_skills() -> Result<SkillListResult, SkillLibraryError>`
- `install_listen_skill(slug: String) -> Result<ListenSkill, SkillLibraryError>`
- `uninstall_listen_skill(slug: String) -> Result<ListenSkill, SkillLibraryError>`

MCP server 新增（`server/src/main.rs`，rmcp tool 宏，只读）：

- `get_recent_meetings(limit: Option<i64>)` — 默认 10，上限 50；返回
  `{ "meetings": [{ id, title, mode, startedAtMs, endedAtMs, segmentCount }] }`，
  仅含 `mode IN ('meeting','lecture')`，按最新排序；`NULL` 标题映射为
  `"Untitled meeting"`。
- `get_meeting_transcript(meeting_id: i64, max_segments: Option<i64>)` —
  默认上限 500；返回 `{ "meeting": {...}, "segments": [...] }`，按
  `start_ms` 排序；id 不存在返回工具错误。
- 共享的数据库打开辅助函数与行映射复用既有只读连接逻辑
  （`resolve_db_path`、busy timeout、`SQLITE_OPEN_READ_ONLY`）。

## UI

`src/listen/features/skill-library/SkillLibraryModule.tsx`，在设置页中与
`McpSettingsModule` 并列渲染：

- 一个 `KiwordCard`，i18n 标题、一行介绍、一条静态提示（新技能在 Claude
  下次启动时加载；需先连接 MCP）。
- 四个分组标题按固定顺序（Before / During / Across / After）；After 渲染
  空状态文案。
- 技能行：本地化名称（中字重）、本地化描述（次级色），以及一个
  `KiwordButton`（`outline` 变体），文案为"安装"或"移除"；执行中禁用该行
  按钮。使用内联操作，不需要确认弹窗——卸载对非受管文件无破坏性是契约
  保证的。

## i18n

- 在 `handy_core/src/i18n/locales/<lang>/translation.json` 的全部 26 个语言
  中新增 `listen.skills.*` 键：模块标题/描述/提示，分类标签
  （`categoryBefore/categoryDuring/categoryAcross/categoryAfter`），
  每个技能的 `name`/`description`（7 x 2），`install`、`remove`，以及
  安装/卸载失败的错误文案。
- SKILL.md 内容保持纯英文；Claude 会用用户的语言回答。

## 测试

- `server/`：两个新工具的临时数据库测试（有数据、空数据、未知 id、缺
  数据库、limit 截断），对齐既有工具测试风格。
- `handy_core/src-tauri`：以临时主目录对安装/卸载做单元测试：全新安装、
  重复安装覆盖、卸载受管文件、卸载外来文件拒绝、标记检测。
- 前端：`bunx tsc --noEmit` 与 `bun run lint`。
