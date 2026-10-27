# Implementation Tasks: Settings 页 kiword 化 + 应用更名 Listen

依据：[design.md](../design.md) §2 模块设计 + [specs/requirements.md](./specs/requirements.md)。所有 bun/cargo 命令在 `handy_core/` 内执行。

- [x] 1. 颜色统一与暗色同步（FR-1/2，design §2.3）
    - [x] 1.1 `src/listen/ui/theme/variables.css`：为 kw 语义令牌暗色块（L131-148）与 `.kiword-legacy-override` 暗色块（L204-212）补 `[data-theme="dark"]` 等价选择器；为 `.light` 强制浅色块补 `[data-theme="light"]` 形式（特异性压过 `prefers-color-scheme` media query）；不改既有 `.dark`/`.light` 规则，不加 `!important`
    - [x] 1.2 验证（依赖 2.x 完成后一起做）：ThemeSelector 三档切换下设置页颜色正确（AC 见 FR-2）
- [x] 2. 设置壳接管（FR-3/4，design §2.1）
    - [x] 2.1 `src/listen/ui/ListenApp.tsx`：新增 `renderSettingsContent?: (section: SidebarSection) => ReactNode` prop 与 `settingsSection` 状态（`@/components/Sidebar` 仅 import 类型与 `SECTIONS_CONFIG`）；Settings 模块内联自绘子导航（标题复用 `listen.app.nav.settings`，过滤 `history` 项 + 原样执行 `enabled(settings)`，`settings` 来自 `@/hooks/useSettings`；项渲染照抄顶层 nav 的 KiwordButton ghost 模式）
    - [x] 2.2 同文件：设置内容区外层挂 `kiword-legacy-override`（作用域 = 内容 + Footer，不盖自绘导航）；`McpSettingsModule` 位置不动
    - [x] 2.3 `handy_core/src/App.tsx`：kiword 壳挂载块（L351-380）改为传 `renderSettingsContent` 回调（内部保留 `WhatsNewGate`/`AccessibilityPermissions`/`SecureInputWarning`/`Footer` 与原 `renderSettingsContent(section, setOnboardingPreview)`）；原函数（L40-51）加 `about` 分支返回 `<KiwordAboutSettings />`；移除 `Sidebar` 渲染（保留 `SECTIONS_CONFIG`/`SidebarSection` import）
- [x] 3. About 页 kiword 化（FR-5/6/7，design §2.2）
    - [x] 3.1 新建 `src/listen/ui/features/settings/KiwordAboutSettings.tsx`：组合 `AppLanguageSelector`/`ThemeSelector`/`getVersion()`/`ShowWhatsNewOnUpdate`/`AppDataDirectory`/`LogDirectory` + 上游 `SettingsGroup`/`SettingContainer`；Donate → `https://www.creem.io/payment/prod_6A7egNKQORl6kA6X4kdUu7`；Source Code → `https://github.com/KiwordApp/KiwordListen`；ACKNOWLEDGMENTS 两条目（Handy：描述 + 可点击 `https://github.com/cjpais/Handy`；ggml：口吻改 Listen），组标题复用 `settings.about.acknowledgments.title`
    - [x] 3.2 i18n：`handy_core/src/i18n/locales/en/translation.json` 与 `zh/translation.json` 追加 `listen.settings.about.*` 键树（纯追加，键内容见 design §2.4）
- [x] 4. 应用更名 Listen（FR-9/10/11，design §2.5；全部为值替换，零结构改动）
    - [x] 4.1 `handy_core/src-tauri/tauri.conf.json`：productName → "Listen"、identifier → "top.kiword.listen"、deb/rpm 资源目录 `/usr/lib/Handy` → `/usr/lib/Listen`、updater endpoint → `https://github.com/KiwordApp/KiwordListen/releases/latest/download/latest.json`（signCommand 与 pubkey 不动）
    - [x] 4.2 `handy_core/src-tauri/build.rs`：rpath `lib/Handy` → `lib/Listen`（必须与 4.1 的资源目录同步）
    - [x] 4.3 Rust 用户可见面：`lib.rs:961` 窗口标题 → "Listen"；`tray.rs:448,450` 托盘标签 → "Listen v{}"（含 Dev 变体）；`cli.rs:5` → `name = "listen", about = "Listen - Speech to Text"`；`llm_client.rs:146,150,152` 请求头 → Listen / `https://github.com/KiwordApp/KiwordListen`；`Cargo.toml:4-5` description/authors → "Listen"/"Kiword"。内部标识符（`HandyPasteTxWindow`/`handy_keys`/portable marker）不动
    - [x] 4.4 `handy_core/src/components/update-checker/portableInstaller.ts:12`：releases 基址 → `https://github.com/KiwordApp/KiwordListen/releases/latest`
    - [x] 4.5 i18n 批量更名：脚本替换 26 个 `translation.json` 值文本中的独立词 "Handy" → "Listen"（不碰键名与小写 `handy_keys`）；人工抽查 en/zh 全部命中行
    - [x] 4.6 验证：`cargo check`（无需 bindings:generate，更名不触碰 `#[specta::specta]` 签名）
- [ ] 5. 验证（FR-8、NFR-1~3，design §6）
    - [x] 5.1 `bunx tsc --noEmit` + `bun run lint`（i18next 规则覆盖新组件）
    - [ ] 5.2 手动清单：各 section 配色为 kw 且圆角不变；三档主题切换两套令牌同步；子导航无 History 且条件项显隐正确；三个外链（donate/kiword 仓库/handy 仓库）打开正确；zh 文案生效；窗口标题/托盘 tooltip/CLI `--help` 显示 Listen；界面无应用自称 "Handy"；`git status` 确认上游改动仅 design §4 清单所列文件
