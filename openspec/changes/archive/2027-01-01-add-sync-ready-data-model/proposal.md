# Proposal

## Why

手机采集、电脑转写需要跨设备识别同一场会议。当前 listen.db 以本地整数关联数据，录音和附件路径也依赖本地 ID，硬删除后无法传播删除事件。

## What Changes

- 引入版本化迁移，保留本地整数键和复合键，为同步实体增加稳定 UUID、变更时间和设备归属。
- 区分本地修订、远端版本和未同步修改，记录会议生命周期和实际转写进度。
- 可恢复地迁移录音、附件及笔记引用。分离文件清单与本地缓存。
- 用户删除产生墓碑，应用与 MCP 同步隐藏并拒绝写入。空间清理只影响缓存。
- 快照协议与导入恢复独立在 [add-meeting-snapshot](../add-meeting-snapshot/proposal.md) 实施，本阶段可单独发布。

## Capabilities

### New Capabilities

- `listen-sync-data-model` 涵盖数据库升级、身份与版本、文件迁移、生命周期、删除及所有读写入口的一致性。

### Modified Capabilities

无。现有查询、人员消歧和空间归属的对外语义保持不变。

## Impact

- 桌面端涉及 `handy_core/src-tauri/src/listen/` 下的存储、会话、音频导入、附件、保留策略及新增迁移模块。
- MCP 的 `server/src/main.rs` 独立查询并写入同一数据库，必须同步发布兼容实现，覆盖查询、摘要、任务和附件。
- 升级期间需要临时空间。旧客户端无法安全写入新库，不支持直接降级。
- 不增加 UI、Tauri 命令或 MCP 工具，不改变 bindings.ts。不实现网络同步、移动客户端、云端转写或合并策略。
