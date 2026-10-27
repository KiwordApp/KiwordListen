# Requirements: Settings 页 kiword 化（颜色统一 + 品牌化小修改）+ 应用更名 Listen

依据：[proposal.md](../proposal.md) 的 8 条已确认决策与 [design.md](../design.md) 的实现口径。FR/NFR 编号为本 change 内独立编号（与 add-kiword-listen-module 的 FR-1~19 无对应关系）。

## 1. 功能需求

### 1.1 颜色统一（仅颜色）

- [ ] **FR-1 变量重定向挂载**：Settings 模块的内容区（上游设置组件 + `Footer`）在 `.kiword-legacy-override` 作用域内渲染，上游 `--color-*` 变量重定向到 kw 令牌；不修改任何上游组件文件，不写任何圆角/阴影/间距覆盖。
  - AC：设置页所有 section 的背景/文字/边框呈现 kw 语义色；带透明度的类（如 `border-mid-gray/20`）同样被重定向；上游组件圆角阴影与改动前一致。

- [ ] **FR-2 主题三档同步**：上游 `ThemeSelector` 的 light/dark/system 三档同时驱动上游 `--color-*`（经重定向后的 kw 值）与 kw `--kw-*` 令牌；kw 侧补 `[data-theme="dark"]`/`[data-theme="light"]` 选择器（不改既有 `.dark`/`.light` 规则）。
  - AC：强制 dark 时设置页为 kw 暗色；强制 light 时（即使 OS 深色）设置页保持 kw 浅色；system 档跟随 OS；顶层 Listen 模块行为不受影响。

### 1.2 设置壳（Listen 接管）

- [ ] **FR-3 logo 换标题**：设置模块不再渲染 Handy `Sidebar`（`HandyTextLogo` 不可见于设置页），由 Listen 自绘设置子导航，顶部标题显示 "Settings"（复用 `listen.app.nav.settings` 键，走 i18next）。
  - AC：设置页任何位置无 Handy logo；标题随界面语言正确显示。

- [ ] **FR-4 隐藏 History 子导航**：设置子导航不渲染 `SECTIONS_CONFIG` 的 `history` 项；其余项（general/models/advanced/postprocessing/debug 的条件显隐逻辑 `enabled(settings)`）原样保留；`Sidebar.tsx` 及 `HistorySettings` 组件零改动，仅导航不可达。
  - AC：设置子导航无 History 项；postprocessing 仅在 `post_process_enabled` 时出现、debug 仅在 `debug_mode` 时出现。

### 1.3 About 页 kiword 化

- [ ] **FR-5 About 页组装与 Donate**：新建 `KiwordAboutSettings` 组合上游子组件（语言/主题/版本/`ShowWhatsNewOnUpdate`/`AppDataDirectory`/`LogDirectory`），页面级文案走新的 `listen.settings.about.*` 键且不含 "Handy" 字样；"Support Development" 的 Donate 按钮打开 `https://www.creem.io/payment/prod_6A7egNKQORl6kA6X4kdUu7`。
  - AC：点击 Donate 打开 creem 链接；About 页页面级文案无 Handy 字样；语言/主题/版本/数据目录/日志目录功能与原 About 页一致。

- [ ] **FR-6 Source Code**：Source Code 按钮打开 `https://github.com/KiwordApp/KiwordListen`。
  - AC：点击打开 kiword 仓库。

- [ ] **FR-7 ACKNOWLEDGMENTS**：致谢组含两个条目——① **Handy**：标题 "Handy"，描述为 "A free, open source, and extensible speech-to-text application that works completely offline."，并附可点击的仓库链接 `https://github.com/cjpais/Handy`；② **ggml**：details 口吻改为 "Listen's local speech-to-text is built on ..."（原 "Handy's ..."）。
  - AC：Handy 条目链接可打开；ggml 条目文案以 Listen 开头；组标题与条目均走 i18next。

### 1.4 规范

- [ ] **FR-8 i18n**：新增文案以 `listen.settings.*` 键追加到 `handy_core` 的 en 与 zh `translation.json`（纯追加，不改既有键值）；其余语言回退 en；全部新文案走 i18next，无 JSX 硬编码。
  - AC：`bun run lint` 的 i18next 规则通过；切 zh 后新文案生效。

### 1.5 应用更名（Handy → Listen）

- [ ] **FR-9 产品身份更名**：应用以 "Listen" 身份呈现，且**仅改用户可见面**——productName "Listen"、identifier `top.kiword.listen`、主窗口标题 "Listen"、托盘标签 "Listen vX"，CLI（`name = "listen"`、about "Listen - Speech to Text"）、LLM 请求身份头（Referer/User-Agent/X-Title 指向 `KiwordApp/KiwordListen` 与 "Listen"）、Linux deb/rpm 资源目录 `/usr/lib/Listen`（与 `build.rs` rpath 同步）、`Cargo.toml` description/authors。Rust 内部标识符（粘贴窗口类名、`handy_keys`、portable marker、测试用词）保持原样。
  - AC：`cargo check` 通过；运行后窗口标题栏与托盘 tooltip 显示 Listen；CLI `--help` 显示 listen/Listen；LLM 请求头与构建配置无 Handy 字样（`git grep -w Handy -- src-tauri/src` 命中仅为内部标识符与注释）。

- [ ] **FR-10 i18n 文案更名**：26 个语言文件中应用自称的 "Handy" 全部替换为 "Listen"（约 442 处；键名与小写内部标识符如 `handy_keys` 不动），替换后人工抽查 en/zh 全部命中行。
  - AC：`bunx tsc --noEmit` 通过（i18n 值替换不影响类型）；切任意语言后界面不再出现应用自称 "Handy"（致谢条目 "Handy" 标题除外，见 FR-7——其由新键接管，不受批量替换影响）。

- [ ] **FR-11 更新源重定向**：updater endpoint 改为 `https://github.com/KiwordApp/KiwordListen/releases/latest/download/latest.json`；portable 安装器 releases 基址改为 `https://github.com/KiwordApp/KiwordListen/releases/latest`。改名后应用不得再从上游 `cjpais/Handy` releases 拉取任何更新/安装包。
  - AC：`tauri.conf.json` 与 `portableInstaller.ts` 中无 `cjpais/Handy` 的 releases URL；updater pubkey 与 signCommand 保持原样（发布工程依赖，见 design §5 风险）。

## 2. 非功能需求

- [ ] **NFR-1 上游侵入面最小且显式**：kiword 化部分不新增上游改动——`App.tsx` 仅动 kiword 壳挂载块与 `renderSettingsContent` 的 about 分支（已是人工融合文件）；`Sidebar.tsx`/`AboutSettings.tsx` 零改动。更名部分的上游改动**仅限 design §2.5 清单所列文件的字符串/配置值替换**（tauri.conf.json、build.rs、lib.rs、tray.rs、cli.rs、llm_client.rs、Cargo.toml、26 个 translation.json、portableInstaller.ts），零结构改动。
- [ ] **NFR-2 UI 规范**：新组件使用 `KiwordButton`/`KiwordCard` 等规范组件与 `kw-*` 设计令牌，禁止 Tailwind 原生色值；不新增 `!important` 覆盖。
- [ ] **NFR-3 Rust 改动无签名面**：更名的 Rust 改动全部是字符串常量与配置值，不触碰任何 `#[specta::specta]` 命令/事件/类型，**无需执行 `bun run bindings:generate`**；不加新依赖、不加 Tauri 命令。

## 3. 用户场景

1. **统一观感**：用户打开 Settings，看到 kiword 配色的设置页与 "Settings" 标题，General/Models/Advanced 各页与顶层 Listen 界面颜色一致，圆角维持上游原样。
2. **夜间使用**：用户在 ThemeSelector 强制切 Dark，设置页与 Listen 模块一起变为 kw 暗色；切回 Light 后即使系统是深色，设置页仍是 kw 浅色。
3. **支持项目**：用户在 About 页点 Donate，浏览器打开 kiword 的 creem 支付页；点 Source Code 打开 `KiwordApp/KiwordListen` 仓库。
4. **溯源致谢**：用户在 ACKNOWLEDGMENTS 看到 Listen 基于 Handy 构建的致谢条目并可跳转 Handy 仓库，ggml 条目以 "Listen's local speech-to-text..." 开头。
5. **不迷路**：用户在设置子导航里不再看到 History 项，不会再把它和顶层 History（会议历史）混淆。
6. **全新身份**：用户安装后看到的应用名、窗口标题、系统托盘、关于页全部是 "Listen"；安装不覆盖已有的 Handy（如装过），数据目录独立为 `top.kiword.listen`。
7. **更新安全**：用户运行 Listen 时更新检查指向 KiwordApp/KiwordListen 的 releases（发布前 404 安全失败），绝不会被更成 Handy 的新版本。
