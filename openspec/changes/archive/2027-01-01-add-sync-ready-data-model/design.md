# Design

## Context

listen.db 当前用 BASELINE_SCHEMA_SQL 初始化。旧库和空库都可能为 user_version=0。部分表已有时间戳或复合主键。桌面端使用 storage、clusters、voice_rows 等多条写入路径，server/src/main.rs 另有独立 SQL，应用进程的互斥锁无法覆盖 MCP。

## Goals / Non-Goals

保留本地 ID、外键和对外接口，支持旧库升级失败后重试。本阶段提供独立的本地数据模型，快照序列化、远端确认协议与冲突合并由后续变更负责。

## Decisions

### 初始化和迁移

打开时先检查 sqlite_schema 与 user_version，保留对不受支持历史结构的拒绝逻辑。仅空库在一个事务中创建最新基线及版本号。已有库按版本运行 migrations.rs，禁止先套用最新基线。每版在写锁内复查版本，DDL、数据回填、完整性校验和版本号一起提交。MCP 只接受受支持的已完成版本，不执行升级。桌面端迁移期间阻止其他写入者，失败停止初始化。

v1 增加 devices、会议元数据、逻辑文件清单、待清理记录和身份字段。覆盖 meetings、segments、people、companies、tasks、segment_highlights、meeting_participants、meeting_speakers、meeting_mic_spans、listen_audio、voice_profile_prototypes。质心用所属 meeting_speakers.uuid 唯一定位，单独检查孤立引用。附件由清单持有 UUID，录音清单复用 listen_audio.uuid。

使用 UUID v4。按旧表实际结构补列，复用 companies 和 voice_profile_prototypes 已有 updated_at。需要收紧约束时用目标表复制并保留原键，重建索引、视图、触发器和 FTS，提交前检查外键及行数。仅加可空列和唯一索引不能保证非空。兼容旧基线中缺少的可选表，避免重复建列。

### 设备、状态和版本

安装私有配置独立于可复制的会议数据目录，首次原子生成 device_id。启动注册 devices(device_id, name, last_seen)，同一安装重启复用，复制数据库不复制当前身份。历史未知归属保留 NULL。新录音写入 origin_device_id 和 recording_device_id，开始转写写入 transcription_device_id，CHECK 限制枚举和 transcribing 所需设备。

本机启动录音时设 recording，正常结束设 ended，预定会议用 scheduled。pipeline_state 默认 none。已有可用音频待处理为 audio_ready，开始为 transcribing，确认完成且有转写才设 transcribed，agent_done 预留给明确成功事件。导入音频走同样的状态转换。重启时仅回收本机已失去活动会话的录音或转写，保留部分结果，按可用音频回退。历史记录按结束证据、转写和文件实际情况回填，不能仅凭空 ended_at 推定正在录音。

会议 created_at、updated_at 用毫秒，历史初值取 started_at，其他行复用已有时间或取所属会议时间、迁移时间。新建及历史会议 sync_version=1、dirty=true、remote_version=NULL。sync_version 仅用于本地并发控制，remote_version 是未来服务端返回的不透明值。未来同步确认仅能清除所确认修订的 dirty。

桌面端和 MCP 写事务收集实际变更的会议 ID，提交前去重更新一次。先在事务内检查目标可见性，再写入 UUID 和行时间戳。覆盖直接 SQL、后台写入、跨会议人员合并及影响会议投影的人员资料变动。无变化不写。缓存状态、仅本地文件夹变动不触发会议修订。采用显式事务辅助函数，避免逐行触发器对批量任务反复计数。

### v2 文件迁移

1. 使用已提交的 v1 身份构建确定性目标路径。清点旧录音、附件及引用，检查目录边界和可用空间。对迁移前已缺失的文件记录诊断，保留引用且标为不可用，不伪造摘要。
2. 在目标目录暂存副本，核对大小和 SHA-256 后发布。已存在且相同则复用，不同则停止并保留原件。回收临时文件时只处理本次迁移拥有的文件。
3. 在同一事务提交 listen_audio.path、清单、笔记引用、旧路径清理记录及 user_version=2。仅替换笔记解析器识别的本会议附件目标，保留普通文本、外链和已迁移引用。提交前失败仍可读取源文件。
4. 提交后按清理记录移除旧副本，失败重试。启动即使达到最新版也处理遗留清理。读取优先已验证路径，兼容旧 meeting-{id}.flac，禁止绕过墓碑或缓存状态回退。

### 删除与缓存

逻辑清单以文件 UUID 记录会议、类型、相对引用、大小、SHA-256 和音频元数据。listen_audio 是可播放的本地缓存记录，缓存驱逐可移除该行，重新挂接复用清单 UUID。新录音完成和附件保存时生成清单。远端可用性未知时不承诺能重新下载，历史缺失且无摘要的文件不得冒充完整清单导出。

用户删除事务保留子行、FTS 和清单，写墓碑并登记按会议 UUID、删除修订限定的文件清理。提交后立即移除录音、附件目录和遗留副本，失败重试。访问文件前校验所属会议仍可见。清理与恢复互斥，执行前复核修订。仅删音频和保留策略只驱逐缓存，绝不清除逻辑文件。

所有业务查询在分页、计数和 LIMIT 前排除墓碑，直接读取子表、FTS、resolved_tasks、人员公司聚合、日历、空间、附件与后台匹配也要检查父会议。MCP 附件枚举按 UUID 定位。内部同步、恢复和清理使用独立入口。

## Risks / Trade-offs

- 复制期间额外占用磁盘。空间不足停止升级，保留源文件，释放空间后重试。
- 墓碑保留转写、笔记和搜索索引。本阶段没有同步确认来源，因此无限期保留，不按时间自动清除。未来只有确认删除已传播且恢复保留期结束后才可物理清除，届时另定期限。
- 旧 MCP 进程仍能直接访问 SQLite。发布时须先停止并替换旧进程，升级后验证实际运行版本。数据库本身不能阻止任意旧客户端读取。

## Migration Plan

先停止旧写入者，备份一致的数据库与文件目录，部署配套桌面端和 MCP，桌面端完成 v1、v2 后再开放 MCP。失败优先修正并续跑，必须降级时停写并成套恢复升级前备份，禁止旧程序直接打开新库。
