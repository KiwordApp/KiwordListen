# Listen 语义段落纠错

## Why

语音识别常把一句话拆成多条字幕，逐行处理难以恢复完整语义，也容易误判专名和同音词。用户需要可以直接阅读的会议记录，必要时可回听对应音频，无需逐条核对。

`.poc/agent-correction/` 的 CLI 实验中，分批处理使每行平均耗时从约 12.9 秒降到 2.7～2.9 秒。该数据衡量吞吐量，不能证明重组后的内容更准确。上线前还需用音频核验语义保真度。

## What Changes

- Listen 开启段落纠错后，流式和分段式转写都先展示识别结果，再按说话人、停顿和句末边界异步纠错。允许合并断句和重新分句。
- 每段只有一份正文。通过校验后直接替换，保留说话人和音频时间范围。失败或无法确定改写是否忠实时保持已有内容，不要求用户确认。
- 直接使用现有词典 `custom_words`，沿用同一编辑入口。支持 Codex、Claude Code 和自带密钥的兼容 HTTP 服务，可选模型及提示词模板。
- 默认关闭新功能，沿用现有处理设置。听写、录音开关和历史会议不变。

## Capabilities

### New Capabilities

- `listen-transcript-correction`：语义分段、忠实纠错、单份正文更新、音频回听和后台收尾。
- `listen-correction-providers`：后端与模型选择、模板、共享词典和工具隔离。

### Modified Capabilities

无。

## Impact

- Rust 涉及 `listen/session.rs`、`listen/storage.rs`、新增 `listen/correction/`、Agent 适配器及 `settings.rs`。复用 `llm_client.rs`，按需更新事件和绑定。
- 前端涉及 Listen 设置、实时转写、会议详情、音频定位与检索刷新。复用 Kiword 组件、kw-* 和 i18next。
- 无新增外部依赖计划。启用前说明正文和词典的发送范围，提供本地 HTTP 配置选项。
