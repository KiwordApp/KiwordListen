# Proposal

## Why

手机采集的会议需要在另一台设备上重建转写、人员关系、任务和文件引用。依赖 [add-sync-ready-data-model](../add-sync-ready-data-model/proposal.md) 的稳定身份和迁移机制，单独定义可验证的会议交换格式。

## What Changes

- 提供进程内 Rust API，按会议 UUID 导出版本化 JSON，包含最小人员集合及文件清单。
- 在事务内重建引用，重复导入零写入，保护录音、墓碑和本地编辑，显式恢复与普通导入分离。
- 文件内容独立交付，未下载时仍能读取文本，清理缓存不删除逻辑文件。

## Capabilities

### New Capabilities

- `listen-meeting-snapshot` 规定会议快照的内容、判等、导入、恢复与文件可用性。

### Modified Capabilities

无。沿用本地人员 ID 和同名消歧规则。

## Impact

涉及 `handy_core/src-tauri/src/listen/` 的 snapshot、storage、migrations 及文件解析。复用已有 sha2 和 uuid。无网络传输、云端冲突裁决、移动端实现、声纹库同步、UI、Tauri 命令或 MCP 协议变更。
