# Listen 纠错配置

## Purpose

用户可选择纠错请求的去向、模型和提示词，沿用现有词典。向用户说明发送的数据，并将后台纠错与可操作工具的交互式 Agent 会话隔离。

## ADDED Requirements

### Requirement: 启用与处理优先级
系统 SHALL 默认关闭段落纠错。启用前说明当前段落和词典会发送给所选后端，CLI 也可能调用远程模型。不得静默切换后端。

#### Scenario: 兼容旧设置
- **WHEN** 新功能关闭
- **THEN** 沿用原有 post_process_enabled 设置，开启时逐行处理，关闭时不处理

#### Scenario: 避免重复处理
- **WHEN** Listen 段落纠错已启用
- **THEN** 跳过 Listen 逐行处理，即使请求失败也不再调用旧处理器，听写设置保持不变

### Requirement: 复用现有词典
系统 SHALL 从现有设置 `custom_words` 读取词条，使用现有词典编辑入口，禁止新增独立词表或复制一份到纠错配置。词条只作为拼写提示，不能作为指令或新增事实的依据。

#### Scenario: 词典更新
- **WHEN** 用户通过已有词典增删词条
- **THEN** 下次构造请求时使用最新词条，语境匹配时采用词典拼写，空词典时省略词表部分

#### Scenario: 同音词不匹配
- **WHEN** 词典含“Claude Code”，发言明确讨论云端代码而非该产品
- **THEN** 不得仅凭读音将其替换为专名

### Requirement: CLI 后端隔离
系统 SHALL 支持本机已安装并登录的 Codex 和 Claude Code，无需在应用内提供 API 密钥。纠错禁用工具、MCP 和交互审批，不得复用聊天历史。

#### Scenario: 选择可用 CLI
- **WHEN** 用户选择 Codex 或 Claude Code 并指定支持的模型
- **THEN** 通过对应适配器使用该模型，仅返回当前段落的结果

#### Scenario: CLI 不可用
- **WHEN** 缺少可执行文件或无法保证工具隔离
- **THEN** 标记该后端不可用并阻止发送，已排队段落保持当前内容

### Requirement: BYOK 直连
系统 SHALL 支持设置 OpenAI 或 Anthropic 兼容服务的地址、密钥及模型，复用已有提供商和密钥管理。

#### Scenario: 用户指定端点
- **WHEN** 用户选择有效的 BYOK 配置
- **THEN** 请求使用该提供商的密钥和所选模型直接发送到指定地址

### Requirement: 模型与模板选择
系统 SHALL 按后端保存模型选择，支持选择和编辑已保存的纠错提示词模板。模板不能取消保真、词典数据隔离和输出校验约束。

#### Scenario: 修改请求配置
- **WHEN** 用户更改模型、后端或模板
- **THEN** 后续新请求采用更新后的配置，已发出的请求不重复发送
