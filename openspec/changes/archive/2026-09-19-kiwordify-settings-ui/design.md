# Technical Design: Settings 页 kiword 化 + 应用更名 Listen

## 0. 结论先行

- **颜色统一只走 CSS 变量重定向**：上游设置组件的颜色类（`bg-background`、`text-mid-gray`、`border-mid-gray/20` 等）全部经 `handy_core/src/App.css:8-18` 的 `@theme inline` 指向 `:root` 级 CSS 变量（`handy_core/src/styles/theme.css:3-38`），CSS 自定义属性沿子树继承——在设置内容区外层挂一个 `.kiword-legacy-override` 类（选择器已存在于 `src/listen/ui/theme/variables.css:186-192`，含暗色变体 L204-212），整个子树的 `--color-*` 即重定向到 kw 令牌。**不改任何上游组件文件**，带透明度的 Tailwind 类（color-mix 引用同一变量）同样生效。
- **设置壳由 Listen 接管**：`ListenApp` 的 Settings 模块不再渲染 Handy 的 `Sidebar`，改为自绘子导航（标题 "Settings" + 过滤后的 `SECTIONS_CONFIG` 项）；section 状态从 `App.tsx` 上移到 `ListenApp`，`App.tsx` 改传渲染函数。`Sidebar.tsx` 零改动。
- **About 页由 Listen 组装**：新建 `src/listen/ui/features/settings/KiwordAboutSettings.tsx`，组合上游现成子组件，页面级文案用新的 `listen.settings.about.*` i18n 键；donate/source 链接与致谢条目都在这里。`AboutSettings.tsx` 零改动。
- **暗色同步修复**：kw 令牌与 legacy-override 的每个 `.dark` / `.light` 选择器补上 `[data-theme="dark"]` / `[data-theme="light"]` 等价形式，使上游 `ThemeSelector`（`applyTheme` 只设 `documentElement` 的 `data-theme`，`handy_core/src/lib/utils/theme.ts:27-40`）同时驱动两套令牌系统。
- **应用更名 = 字符串级改动，零结构改动**：用户可见的 "Handy" 全部换 "Listen"——`tauri.conf.json`（productName/identifier/Linux 路径/更新源）、`build.rs` rpath（与 Linux 路径成对）、`lib.rs` 窗口标题、`tray.rs` 托盘标签、`cli.rs`、`llm_client.rs` 请求头、`portableInstaller.ts` 下载源、26 个语言文件的 i18n 自称。Rust 内部标识符（paste_tx 类名、`handy_keys`、portable marker）不动；不触碰任何 `#[specta::specta]` 签名，无需重新生成 bindings。
- **上游合并影响**：kiword 化部分仍是零新增 diverge 文件（`App.tsx` + `translation.json` 追加）；更名部分引入**成块的字符串 diff**（见 §4 清单），全部是人工融合清单文件或纯值替换，无结构冲突面。

## 1. 现状（As-Is，带依据）

| 事实 | 依据 |
| --- | --- |
| 设置模块 = Handy 完整布局（`Sidebar` + 内容 + `Footer`）嵌在 `ListenApp` children 里 | `handy_core/src/App.tsx:351-380` |
| `ListenApp` 根节点已挂 `kiword-theme` 类，但 Settings 内容区没有 `kiword-legacy-override`，上游组件仍是 Handy 原色 | `src/listen/ui/ListenApp.tsx:54,79-85` |
| `.kiword-legacy-override` 重定向层已定义未使用：把 `--color-background/text/mid-gray/background-ui/logo-primary` 指向 kw 令牌 | `src/listen/ui/theme/variables.css:186-192`，暗色变体 `:204-212`；`KiwordSettingContainer.tsx:12` 有使用先例 |
| 上游颜色类 → `@theme inline` → `:root` 级 `--color-*` 变量；无 tailwind.config，Tailwind v4 CSS-first | `handy_core/src/App.css:8-18`；`handy_core/src/styles/theme.css:3-38` |
| 上游主题切换 = `applyTheme` 在 `documentElement` 上设/删 `data-theme`；kw 暗色只认 `.dark` 类 + `prefers-color-scheme`，两套不同步 | `handy_core/src/lib/utils/theme.ts:27-40`；`variables.css:131-166` |
| 设置页 logo = `Sidebar.tsx:97` `<HandyTextLogo width={120}>`；History 子导航 = `SECTIONS_CONFIG.history`（`Sidebar.tsx:41-46`） | `handy_core/src/components/Sidebar.tsx` |
| section 状态 `currentSection` 在 `App.tsx`，内容映射 `renderSettingsContent`（debug 特判 onboarding preview，其余查 `SECTIONS_CONFIG[section].component`） | `handy_core/src/App.tsx:40-51,63-64` |
| About 页：donate=`handy.computer/donate`（L34）、source=`github.com/cjpais/Handy`（L74）、ACKNOWLEDGMENTS 仅 ggml 条目（L84-95），文案全部走 i18n 键 `settings.about.*` | `handy_core/src/components/settings/about/AboutSettings.tsx` |
| `listen.*` i18n 键直接追加在上游 translation.json（`listen.app.nav.settings` 已存在，可直接复用做标题） | `handy_core/src/i18n/locales/en/translation.json:717-737` |
| `openUrl` 来自 `@tauri-apps/plugin-opener`，已是依赖 | `AboutSettings.tsx:4` |
| 产品身份：productName "Handy"、identifier "com.pais.handy" | `handy_core/src-tauri/tauri.conf.json:3,5` |
| 窗口标题硬编码 `.title("Handy")`；托盘标签 `Handy v{version}`（含 Dev 变体） | `src-tauri/src/lib.rs:961`；`src-tauri/src/tray.rs:446-452` |
| CLI `#[command(name = "handy", about = "Handy - Speech to Text")]` | `src-tauri/src/cli.rs:5` |
| LLM 请求身份头：REFERER/USER_AGENT/X-Title 均为 Handy 身份（发给服务商） | `src-tauri/src/llm_client.rs:144-152` |
| Linux deb/rpm 资源目录 `/usr/lib/Handy` 与 `build.rs` 的 rpath `$ORIGIN/../lib/Handy` 成对，必须同步改 | `tauri.conf.json:50,62`；`src-tauri/build.rs:19` |
| 更新链路指向上游：updater endpoints = `github.com/cjpais/Handy/.../latest.json`；portable 安装器 releases URL 同源 | `tauri.conf.json:83`；`src/components/update-checker/portableInstaller.ts:12` |
| i18n 自称：26 个语言文件共约 442 处 "Handy"（窗口提示/托盘菜单/onboarding/设置文案等） | `handy_core/src/i18n/locales/*/translation.json` |

## 2. 模块设计

### 2.1 ListenApp：Settings 壳接管

```tsx
// src/listen/ui/ListenApp.tsx (shape)
interface ListenAppProps {
  /** Renders one settings section's content; owned by App.tsx because the
   *  debug section needs its onboarding-preview state. */
  renderSettingsContent?: (section: SidebarSection) => ReactNode;
}
```

- 新增 `settingsSection` 状态（`useState<SidebarSection>("general")`，类型与 `SECTIONS_CONFIG` 从 `@/components/Sidebar` import——仅 import，不改文件）。
- Settings 模块内部结构（替换原 L82-85 的"原样嵌入"实现）：

```
┌ ListenApp nav（顶层六模块，不动）──────────────────────────┐
│ main                                                        │
│  ├ McpSettingsModule（不动，仍在设置内容上方）               │
│  └ settings 区（flex-1 min-h-0 flex flex-col）              │
│     ├ KiwordSettingsNav（内联小组件，见下）                  │
│     └ div.kiword-legacy-override.flex-1.flex.flex-col.min-h-0│
│        ├ 滚动区：renderSettingsContent(settingsSection)      │
│        └ Footer（来自 App.tsx 渲染函数，保持在底部）          │
└─────────────────────────────────────────────────────────────┘
```

- **KiwordSettingsNav**（内联在 `ListenApp.tsx` 里的小组件，不新建文件）：
  - 顶部标题：`t("listen.app.nav.settings")`（键已存在），`font-kw-display` + kw 令牌配色。
  - 导航项：`Object.entries(SECTIONS_CONFIG).filter(([id, cfg]) => id !== "history" && cfg.enabled(settings))`——`history` 硬编码过滤（写注释说明是 kiword 壳的产品决策，防止未来误"修复"），`enabled()` 逻辑原样复用（postprocessing/debug 的条件显隐不丢）。`settings` 来自 `@/hooks/useSettings`。
  - 项渲染照抄 ListenApp 顶层 nav 的 `KiwordButton variant="ghost"` 模式（图标 + label + active 态），颜色全走 `kw-*` 令牌。
- **`App.tsx` 配合改造**（只动 kiword 壳挂载块 L351-380，这是本 change 唯一的上游文件改动）：
  - `<ListenApp>` 的 children 从"完整设置布局"改为传 `renderSettingsContent={(section) => (...)}`，渲染函数内部保留：`WhatsNewGate`、`AccessibilityPermissions`、`SecureInputWarning`、原 `renderSettingsContent(section, setOnboardingPreview)`（L40-51 的函数保留，内部加一个 `about` 特判返回 `<KiwordAboutSettings />`）、`Footer`。debug 依赖的 `onboardingPreview` 状态因此留在 `App.tsx`，无需上移。
  - `Sidebar` 组件从 App.tsx 移除渲染（import 保留 `SECTIONS_CONFIG`/`SidebarSection`）。

### 2.2 KiwordAboutSettings（新建）

`src/listen/ui/features/settings/KiwordAboutSettings.tsx`，结构对照上游 `AboutSettings.tsx` 逐条复刻，差异只在品牌内容：

| 区块 | 实现 | 与上游差异 |
| --- | --- | --- |
| 语言 / 主题 / 版本 / ShowWhatsNew | 原样使用 `AppLanguageSelector`、`ThemeSelector`、`getVersion()`、`ShowWhatsNewOnUpdate`，外层用上游 `SettingsGroup`/`SettingContainer`（配色交给 legacy-override） | 无 |
| Support Development | `SettingContainer` + `KiwordButton`，`openUrl("https://www.creem.io/payment/prod_6A7egNKQORl6kA6X4kdUu7")` | URL 换 kiword；文案用 `listen.settings.about.supportDevelopment.*` |
| Source Code | `SettingContainer` + `KiwordButton`，`openUrl("https://github.com/KiwordApp/KiwordListen")` | URL 换 kiword；文案用 `listen.settings.about.sourceCode.*` |
| App Data Directory / Log Directory | 原样使用 `AppDataDirectory`、`LogDirectory` | 无 |
| ACKNOWLEDGMENTS | `SettingsGroup` 内两个条目（`layout="stacked"`）：① **Handy**：title "Handy"，description 用户新文案，details 区放可点击仓库链接（`openUrl("https://github.com/cjpais/Handy")`，用 `KiwordButton variant="secondary"` 或行内链接按钮）；② **ggml**：文案口吻改 Listen | 新增 Handy 条目；ggml details 换 `listen.settings.about.acknowledgments.ggml.details` 新键 |

- 页面级 Handy 字样清理：版本描述（上游键为 "Current version of Handy"）等 About 页所有页面级文案一律走新的 `listen.settings.about.*` 键，不含 "Handy"。子组件内部自己的描述（语言/主题等）不在本 change 范围。

### 2.3 颜色统一与暗色同步（只改 `src/listen/ui/theme/variables.css`）

1. **挂载**：`ListenApp` 设置内容区外层挂 `kiword-legacy-override`（§2.1 的结构图）。作用域只盖设置内容 + Footer，不盖 Listen 自绘导航（它本就用 kw 令牌，无需覆盖）。
2. **暗色同步**（新增选择器，不动既有 `.dark`/`.light` 规则）：
   - kw 语义令牌与 legacy-override 的每个 `.dark` 暗色块（`variables.css:131-148,204-212`）补等价的 `[data-theme="dark"]` 形式：`[data-theme="dark"] .kiword-theme`、`[data-theme="dark"] .kiword-legacy-override`（`data-theme` 在 `documentElement` 上，是祖先，后代选择器天然命中）。
   - 每个 `.light` 强制浅色块补 `[data-theme="light"]` 形式，且选择器特异性须压过 `@media (prefers-color-scheme: dark)` 的自动暗色块（与上游 `theme.css:61-68` 对 media query 的压制方式一致：具体性更高的属性选择器即可）。
   - "system" 档 = `applyTheme` 删除 `data-theme` 属性 → 落回既有的 `prefers-color-scheme` 块（`variables.css:151-166`），无需新代码。
3. **边界**：不写任何 `border-radius`/`box-shadow` 覆盖（用户拍板仅颜色）；不新增 `!important`（变量重定向天然生效，现有 ToggleSwitch 的 `!important` 先例不扩散）。

### 2.4 i18n 键清单（`translation.json` 仅追加）

```jsonc
// en + zh 各追加一段（挂到既有 "listen" 键树下），其余语言回退 en
"listen": {
  "settings": {
    "about": {
      "version": { "title": "Version", "description": "Current version of Listen" },
      "supportDevelopment": {
        "title": "Support Development",
        "description": "Help us continue building Listen",
        "button": "Donate"
      },
      "sourceCode": {
        "title": "Source Code",
        "description": "View source code and contribute",
        "button": "View on GitHub"
      },
      "acknowledgments": {
        "handy": {
          "title": "Handy",
          "description": "A free, open source, and extensible speech-to-text application that works completely offline.",
          "detailsButton": "View on GitHub"
        },
        "ggml": {
          "title": "ggml",
          "description": "High-performance tensor library for on-device machine learning inference",
          "details": "Listen's local speech-to-text is built on transcribe.cpp and ggml. Thanks to the amazing work by Georgi Gerganov and contributors."
        }
      }
    }
  }
}
```

- 致谢组的组标题复用上游键 `settings.about.acknowledgments.title`（"Acknowledgments"，无 Handy 字样，直接 `t()` 即可）；ggml 的 description 同理复用上游键，仅 details 换新键（口吻变化）。若实现时发现复用上游键有耦合风险，再整体换新键（不修改上游键值）。

### 2.5 应用更名 Listen（Handy → Listen）

原则：**只改用户可见的产品身份字符串，零结构改动**。所有 Rust 改动都是字符串常量/配置值，不触碰任何 `#[specta::specta]` 命令或类型签名，**无需执行 `bun run bindings:generate`**。

改动清单（全部为值替换）：

| 位置 | 现值 | 新值 |
| --- | --- | --- |
| `tauri.conf.json:3` productName | `"Handy"` | `"Listen"` |
| `tauri.conf.json:5` identifier | `"com.pais.handy"` | `"top.kiword.listen"` |
| `tauri.conf.json:50,62` Linux 资源目录 | `"/usr/lib/Handy"` | `"/usr/lib/Listen"` |
| `build.rs:19` rpath | `$ORIGIN/../lib/Handy:...` | `$ORIGIN/../lib/Listen:...`（与上表行**必须同步**，否则 Linux 构建运行时找不到 transcribe-libs） |
| `tauri.conf.json:83` updater endpoint | `github.com/cjpais/Handy/releases/latest/download/latest.json` | `github.com/KiwordApp/KiwordListen/releases/latest/download/latest.json` |
| `portableInstaller.ts:12` releases 基址 | `github.com/cjpais/Handy/releases/latest` | `github.com/KiwordApp/KiwordListen/releases/latest` |
| `lib.rs:961` 窗口标题 | `.title("Handy")` | `.title("Listen")` |
| `tray.rs:448,450` 托盘标签 | `format!("Handy v{}...")` | `format!("Listen v{}...")`（Dev 变体同改） |
| `cli.rs:5` CLI | `name = "handy", about = "Handy - Speech to Text"` | `name = "listen", about = "Listen - Speech to Text"` |
| `llm_client.rs:146,150,152` 请求头 | `Referer: .../cjpais/Handy`、`User-Agent: Handy/1.0 (...)`、`X-Title: Handy` | 全部换 Listen 身份：`Referer: https://github.com/KiwordApp/KiwordListen`、`User-Agent: Listen/1.0 (+https://github.com/KiwordApp/KiwordListen)`、`X-Title: Listen` |
| `Cargo.toml:4-5` 包元数据 | `description = "Handy"`、`authors = ["cjpais"]` | `description = "Listen"`、`authors = ["Kiword"]`（不影响构建产物名，Cargo 包名 `handy` 不改） |
| 26 个 `translation.json` | 应用自称 "Handy"（约 442 处） | "Listen"（脚本批量替换 + 人工抽查，见下） |

i18n 批量替换策略：

- 用脚本对 `handy_core/src/i18n/locales/*/translation.json` 做字面替换 `"Handy"` → `"Listen"`（仅替换值文本中的独立词 "Handy"，不触碰键名与 `handy_keys` 等小写内部标识符）。
- 替换后人工抽查 en/zh 两个文件的全部命中行，确认没有误伤；其余语言按同规则抽查样例。
- 已知会被一并替换的旧键：`settings.about.acknowledgments.ggml.details`（"Handy's local speech-to-text..." → "Listen's local speech-to-text..."）——该旧键在 About 页重写后不再被渲染（由 `listen.settings.about.*` 新键接管），替换无害且口径一致。
- 这是"translation.json 仅追加"约束的唯一例外，且属于更名需求本体。

明确不改（内部标识符 / 发布工程 / 依赖源）：

- `paste_tx/windows.rs` 的窗口类名 `HandyPasteTxWindow`、`shortcut/handy_keys.rs` 状态名、`portable.rs` 的 `Handy Portable Mode` marker（与 `nsis/installer.nsi:600,771` 成对，改一侧即破坏 portable 升级识别）、`audio_toolkit/text.rs:816` 测试用词、全部代码注释。
- `tauri.conf.json:73` signCommand（上游 Azure 签名账号，Listen 发布前需替换为自己的签名方式，本 change 不动）与 `tauri.conf.json:81` updater `pubkey`（见风险）。
- git 依赖 fork 源（`tao`/`rodio`/`hf-hub`/`vad-rs`）、`bindings.ts`（自动生成且本次无签名变化）、`KeyboardImplementationSelector.tsx:11` 的 "Handy Keys" label。

identifier 更名的连带效果（用户已确认接受）：安装包与 `com.pais.handy` 互不覆盖；数据/配置目录变为 `%APPDATA%\top.kiword.listen`（Tauri `app_data_dir` 由 identifier 决定），与 Handy 完全隔离。

## 3. 数据流 / 状态

- 设置 section 状态：`App.tsx`（原 `currentSection`）→ 移入 `ListenApp`（`settingsSection`）；内容渲染权仍在 `App.tsx`（经 `renderSettingsContent` 回调），debug 的 `onboardingPreview` 状态不动。
- 无后端改动、无新 Tauri 命令、无 `bindings.ts` 变化；`openUrl` 为既有依赖。

## 4. 与 upstream 合并的兼容性

| 文件 | 改动类型 | 合并影响 |
| --- | --- | --- |
| `handy_core/src/App.tsx` | 修改（仅 kiword 壳挂载块 L351-380 + `renderSettingsContent` 加一个 about 分支） | 已在人工融合清单，无新增负担 |
| `handy_core/src/i18n/locales/*/translation.json` | 纯追加 `listen.settings.*` 键（en + zh）+ 更名替换既有键值中的 "Handy" | 追加已有先例；更名 diff 与上游后续改动冲突概率低（行级值替换，冲突时重放替换即可） |
| `handy_core/src-tauri/tauri.conf.json` | 值替换（productName/identifier/Linux 路径/updater endpoint） | 已在人工融合清单 |
| `handy_core/src-tauri/src/lib.rs` / `tray.rs` / `cli.rs` / `llm_client.rs`、`build.rs`、`Cargo.toml` | 字符串常量值替换 | 单行 diff，上游如改动同区域按行重放；`lib.rs`/`lib` 相关文件本就在融合清单 |
| `handy_core/src/components/update-checker/portableInstaller.ts` | URL 值替换 | 单行 diff |
| `handy_core/src/components/Sidebar.tsx` / `settings/about/AboutSettings.tsx` | **零改动**（被绕过，不再被渲染） | 无 |
| `src/listen/ui/ListenApp.tsx`、`src/listen/ui/theme/variables.css`、`src/listen/ui/features/settings/KiwordAboutSettings.tsx`（新） | Listen 保护区，自由改 | 无 |

## 5. 风险与权衡

- **KiwordAboutSettings 与上游子组件 API 耦合**：`AppDataDirectory`/`ShowWhatsNewOnUpdate` 等的 props 变化会破坏组装。可接受——这些子组件本身也嵌在 general/debug 页里随上游演进，编译期即暴露；比改 `AboutSettings.tsx` 的合并成本低（后者上游每次动页面我们都要人工合 URL/致谢块）。
- **"仅颜色"的观感边界**：上游组件圆角/阴影不变，与 kiword 卡片并存会有细微风格差——用户已拍板接受；后续若要全覆盖，在 variables.css 追加覆盖即可（本设计预留了同一作用域，不返工结构）。
- **`renderSettingsContent` 回调签名**：debug 特判依赖 `App.tsx` 闭包，若未来上游给其它 section 加状态依赖，同样在回调里处理，模式已立好。
- **updater pubkey 是发布工程依赖**：`tauri.conf.json:81` 的 pubkey 是上游签名密钥对的公钥。endpoint 重定向后、Listen 发布自己的 `latest.json` 前，更新检查会 404 安全失败（不会拉到 Handy 的包）；Listen 首次发布前必须生成自己的 Tauri 签名密钥对并替换 pubkey（本 change 不动，发布 checklist 项）。`signCommand` 同理。
- **i18n 批量替换误伤风险**：已知的合法 "Handy"（如 ACKNOWLEDGMENTS 中指上游项目的条目——但该部分由新键接管、旧键替换无害）之外，替换后必须人工抽查 en/zh 全部命中行。若发现个别应保留处（目前未发现），手工回改该处即可。
- **identifier 更名的不可逆性**：一旦发布，Listen 用户的 identifier 不应再改（再改又是全新应用）。`top.kiword.listen` 已由用户确认。
- **遗留（明确不做，见 proposal Non-Goals）**：onboarding 的 `HandyTextLogo`、WhatsNew 弹层品牌、Rust 内部标识符、signCommand/pubkey。

## 6. 验证口径

- 前端逻辑改动：`bunx tsc --noEmit`；新增/修改业务组件：加 `bun run lint`（均在 `handy_core/` 内执行）。
- Rust 改动：`cargo check`（更名只动字符串常量，无需 bindings:generate；`build.rs` 变更由 cargo 自动重跑构建脚本验证）。
- 手动清单：设置各 section 可达且配色为 kw（含 `border-mid-gray/20` 这类透明度类）；ThemeSelector 三档切换两套令牌同步；settings 导航无 History 项；Donate/Source/Handy 仓库三个链接正确打开；i18n 切 zh 后新文案生效；应用窗口标题/托盘标签/CLI `--help` 显示 Listen；portable/updater 链路的 URL 指向 KiwordListen 仓库（dev 下不触发真实下载）。
