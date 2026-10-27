# Proposal: Settings 页 kiword 化（颜色统一 + 品牌化小修改）+ 应用更名 Listen

## Context

- 前置事实：`add-kiword-listen-module` 已交付——`ListenApp` 是顶层壳，Handy 原设置布局被"原样"嵌为 Settings 模块（`handy_core/src/App.tsx:351-380`：Handy 自己的 `Sidebar` + 设置内容 + `Footer`，外面包着 `ListenApp`）。样式统一此前未做：`src/listen/ui/theme/variables.css:186-192` 的 `.kiword-legacy-override` 变量重定向层**已存在但从未挂载**，且 kw 暗色令牌只认 `.dark` 类、不认上游 `applyTheme` 设置的 `data-theme` 属性（`handy_core/src/lib/utils/theme.ts:27-40`），两套主题系统目前不同步。
- 用户诉求（本轮拍板）：
  1. Settings 页风格统一，**统一程度 = 仅颜色**（不动圆角/阴影/间距）。
  2. 设置页里的 Handy logo 去掉，标题改为 "Settings"。
  3. 设置子导航里的 History 项隐藏（避免与顶层 History 模块混淆）。
  4. About 页 "Support Development" 的 Donate 指向 kiword 自己的收款链接。
  5. About 页 Source Code 指向 kiword 自己的仓库。
  6. ACKNOWLEDGMENTS 口吻从 Handy 改为 Listen，并新增对 Handy 项目的致谢。
  7. **应用名称由 Handy 改为 Listen**（产品身份 + 用户可见文案 + 更新源）。
- 关键现状定位：
  - 设置页 logo = `handy_core/src/components/Sidebar.tsx:97` 的 `<HandyTextLogo>`（该组件仅被 Sidebar 和 onboarding 使用）。
  - History 子导航 = `Sidebar.tsx:41-46` 的 `SECTIONS_CONFIG.history`。
  - Donate 链接 = `handy_core/src/components/settings/about/AboutSettings.tsx:34`（`https://handy.computer/donate`）；Source Code = 同文件 L74（`https://github.com/cjpais/Handy`）；ACKNOWLEDGMENTS = 同文件 L84-95 + i18n 键 `settings.about.acknowledgments.*`（仅 ggml 条目，details 文案以 "Handy's local speech-to-text..." 开头）。
  - 应用名现状：`tauri.conf.json:3,5`（productName "Handy"、identifier "com.pais.handy"）；窗口标题 `lib.rs:961`；托盘标签 `tray.rs:446-452`；CLI `cli.rs:5`；LLM 请求身份头 `llm_client.rs:144-152`；Linux 安装路径 `tauri.conf.json:50,62`（`/usr/lib/Handy`，与 `build.rs:19` rpath 成对）；更新源 `tauri.conf.json:83`（updater endpoints 指向上游 releases）与 `portableInstaller.ts:12`；i18n 26 个语言文件共约 442 处 "Handy" 自称。
  - i18n 先例：`listen.*` 键树已经直接追加在上游 `handy_core/src/i18n/locales/en/translation.json:717+`，本 change 沿用（仅追加，不修改既有键——更名需求对既有键的 "Handy"→"Listen" 文案替换见决策 8）。

## Goals

- Settings 模块整体呈现 kiword 颜色（`kiword-legacy-override` 变量重定向真正挂上），上游 ThemeSelector 的 light/dark/system 同时驱动两套令牌。
- 设置页的品牌元素（logo→标题、Donate、Source Code、致谢）全部 kiword 化，**且不新增任何上游文件的修改**：Listen 接管设置壳（自绘子导航）与 About 页（组合上游子组件），`Sidebar.tsx`/`AboutSettings.tsx` 保持上游原样、只是不再被设置模块渲染。
- 应用以 "Listen" 身份呈现：productName/identifier、窗口标题、托盘标签、CLI、LLM 请求身份头、i18n 自称文案全部更名；更新源重定向到 KiwordApp/KiwordListen，避免改名后的用户被上游 releases 的更新链路拉走。

## Non-Goals（本次不做）

- **只统一颜色**：上游组件的圆角/阴影/间距保持原样（用户拍板"仅颜色"）。
- 不动 onboarding 界面的 Handy logo（`Onboarding.tsx:165`、`AccessibilityOnboarding.tsx:327`）——如需一并替换请另行提出。
- 不动 WhatsNew 弹层、Toaster、Footer 内部实现的品牌文案（Footer 只是被动获得新颜色作用域）。
- **不改 Rust 内部标识符**（用户拍板"仅用户可见面"）：粘贴窗口类名 `HandyPasteTxWindow`、快捷键实现 `handy_keys` 状态名与 `HandyKeys*` 组件/命令名、`Handy Portable Mode` marker（`portable.rs` 与 `nsis/installer.nsi` 成对，改一侧即破坏 portable 升级识别）、`audio_toolkit/text.rs` 测试用词、代码注释。
- 不改发布工程配置：`tauri.conf.json:73` 的 Windows signCommand（上游 Azure 签名账号，Listen 发布前需换自己的签名方式）与 updater `pubkey`（需 Listen 自己的签名密钥对，见 design §2.5 风险）。
- 不改 git 依赖源（`tao`/`rodio`/`hf-hub`/`vad-rs` 的 cjpais fork 是构建必需）。
- 不重新生成 `bindings.ts`（更名不触碰任何 `#[specta::specta]` 命令/类型签名）。
- 不清理 debug 页 `KeyboardImplementationSelector` 的 "Handy Keys" 选项 label（功能实现名，非应用自称；`value: "handy_keys"` 为内部标识符）。
- 不裁剪闲置的 `KiwordSettingContainer`/`KiwordSettingsGroup`（与本次无关）。

## 与 add-kiword-listen-module 的关系

- 修正其 **FR-17** 的口径：从"Settings 页原样嵌入、壳也不动"细化为——**上游设置内容组件原样嵌入，设置壳（子导航/标题）与 About 页由 kiword 组装**。原 change 已全部交付并勾完，不回改其文档；以本 change 为准。
- 其 **NFR-2**（上游最小侵入）继续成立且被本 change 收紧执行：本 change 对上游文件只做两类已被接受的追加——`App.tsx` 的 kiword 壳挂载块内改写、`translation.json` 追加新键。

## 已确认的决策

1. 统一程度 = **仅颜色**，机制用现成的 `.kiword-legacy-override` CSS 变量重定向（零组件改动），不在 CSS 里写圆角/阴影覆盖。
2. 设置壳（子导航 + "Settings" 标题）由 Listen 自绘，**替换**而非包裹 Handy 的 `Sidebar`；`SECTIONS_CONFIG` 仅被 import（含类型 `SidebarSection`），文件本身零改动。
3. About 页由 Listen 新建 `KiwordAboutSettings` 组装，**复用**上游子组件（`AppLanguageSelector`/`ThemeSelector`/版本显示/`ShowWhatsNewOnUpdate`/`AppDataDirectory`/`LogDirectory`/`SettingContainer`/`SettingsGroup`/`Button`），不重写任何表单逻辑。
4. Donate URL = `https://www.creem.io/payment/prod_6A7egNKQORl6kA6X4kdUu7`；Source Code URL = `https://github.com/KiwordApp/KiwordListen`。
5. ACKNOWLEDGMENTS：新增 **Handy 条目**（标题 "Handy"，描述 = "A free, open source, and extensible speech-to-text application that works completely offline."，附仓库链接 `https://github.com/cjpais/Handy` 可点击）；ggml 条目 details 口吻改为 "Listen's local speech-to-text is built on ..."。
6. **应用更名范围 = 用户可见面**：identifier 改为 `top.kiword.listen`、productName 改为 "Listen"（Listen 成为全新应用：安装包不覆盖升级 Handy、数据目录独立）；窗口标题/托盘标签/CLI 名/LLM 请求身份头/Linux 安装路径同步更名；**Rust 内部标识符一律不动**（用户拍板）。
7. **更新源重定向**：updater endpoints 与 portable 安装器 releases URL 改指 `KiwordApp/KiwordListen`——改名后如果仍指上游，更新检查会拉到 Handy 的安装包，与新 identifier 并存成双应用。
8. **i18n 文案更名**：26 个语言文件中应用自称的 "Handy" 全部替换为 "Listen"（脚本批量 + 人工抽查）；这是对既有键值的修改，是"translation.json 仅追加"约束在本 change 内的唯一例外。
