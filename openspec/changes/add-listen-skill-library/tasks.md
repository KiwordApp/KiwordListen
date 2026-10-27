# 实施任务

- [ ] 1. 扩展 MCP server：会议历史工具
  - [ ] 1.1 新增 `get_recent_meetings`（limit 默认 10，上限 50），返回
    `meeting`/`lecture` 模式的 id/标题/mode/时间戳/段落数，按最新排序，
    `NULL` 标题映射为 "Untitled meeting"。
  - [ ] 1.2 新增 `get_meeting_transcript`（meeting_id，可选段落数上限
    默认 500），返回会议元数据加按开始时间排序的段落，未知 id 返回
    显式错误。
  - [ ] 1.3 复用既有只读连接辅助逻辑，通告的工具列表恰好四个。
  - [ ] 1.4 新增临时数据库 stdio 测试：有数据、空数据、未知 id、缺
    数据库、limit 截断。

- [ ] 2. 技能库后端
  - [ ] 2.1 创建 `skill_library.rs` 与内嵌目录：7 个英文 `SKILL.md`
    模板（include_str!），frontmatter 正确并含
    `<!-- kiword-listen managed skill -->` 标记。
  - [ ] 2.2 编写模板内容，指示 Claude 使用 `get_live_transcript`、
    `get_active_participants`、`get_recent_meetings`、
    `get_meeting_transcript` 实现 7 个默认技能。
  - [ ] 2.3 实现安装（创建目录、幂等覆盖）与卸载（校验标记后删除；
    拒绝外来文件），目标为 `<home>\.claude\skills\<slug>\`。
  - [ ] 2.4 实现 `list_listen_skills`（安装状态从文件系统推导）与设计
    中的 specta 类型/错误；在 `lib.rs` 注册三个命令；执行
    `bun run bindings:generate`。
  - [ ] 2.5 以临时主目录新增单元测试：全新安装、重复安装、卸载受管
    文件、卸载外来文件拒绝。

- [ ] 3. 技能库前端
  - [ ] 3.1 创建
    `src/listen/features/skill-library/SkillLibraryModule.tsx`：KiwordCard、
    四个分类分组（After 空占位）、每行 Install/Remove 的 KiwordButton
    与执行中状态。
  - [ ] 3.2 按 `McpSettingsModule` 模式将 `SkillLibraryError` 的 kind
    映射为本地化恢复指引。
  - [ ] 3.3 将模块加入设置页 MCP 模块附近。

- [ ] 4. i18n 资源
  - [ ] 4.1 在英文 locale 新增 `listen.skills.*` 键（模块文案、四个
    分类标签、7 x name/description、install/remove、错误文案）。
  - [ ] 4.2 将相同键以本地化翻译同步到其余 25 个 locale。

- [ ] 5. 验证
  - [ ] 5.1 在 `server/` 与 `handy_core/src-tauri/` 运行 server 测试与
    `cargo check`。
  - [ ] 5.2 在 `handy_core/` 运行 `bunx tsc --noEmit` 与 `bun run lint`。
  - [ ] 5.3 手动安装全部 7 个技能，重启 Claude Desktop，确认技能出现，
    且每个默认技能都能基于真实 `listen.db` 给出有依据的回答。
  - [ ] 5.4 手动验证卸载能删除受管文件夹，且拒绝删除手改的
    `SKILL.md`。
