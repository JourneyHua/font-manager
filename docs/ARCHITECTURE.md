# 字集 3.0 架构

Windows x64 原生桌面程序。`fm-app` 使用 iced 0.14 和 DirectWrite。`fm-core` 负责内容、项目和证据。`fm-platform` 是 Windows 临时字体资源的唯一写入点。

## 数据如何流动

| 模块 | 入口 | 保证 |
| --- | --- | --- |
| Library | [library.rs](../crates/fm-core/src/library.rs)、[scan.rs](../crates/fm-core/src/scan.rs) | 位置与内容分离。文件按 SHA-256 去重，字面以摘要和集合序号标识。一个内容可有多个路径和来源 |
| Specimen | [preview.rs](../crates/fm-app/src/preview.rs)、[dwrite.rs](../crates/fm-app/src/dwrite.rs) | 全文整形不依赖页面加载。DirectWrite 只加入指定的字面引用。搭配模式按字素簇分配文本段，UTF-16 范围用于排版 |
| Evidence | [evidence.rs](../crates/fm-core/src/evidence.rs)、[catalog.rs](../crates/fm-core/src/catalog.rs) | 来源匹配与登记并存。输入包括本次内容复核状态、项目、客户和用途。外部目录只提供参考 |
| Project | [project.rs](../crates/fm-core/src/project.rs)、[store.rs](../crates/fm-core/src/store.rs)、[migrate.rs](../crates/fm-core/src/migrate.rs) | 用户草稿与命名版本持久化。归档和附件按内容寻址。只读旧库，导入记录和新工作区在同一事务内提交 |
| Activation | [lib.rs](../crates/fm-platform/src/lib.rs)、[windows.rs](../crates/fm-platform/src/windows.rs) | 手动与项目共享临时引用，按需释放。永久操作另由 [install.rs](../crates/fm-platform/src/install.rs) 和 [permanent.rs](../crates/fm-platform/src/permanent.rs) 执行 |

UI 在 [main.rs](../crates/fm-app/src/main.rs) 分发消息。[workspace.rs](../crates/fm-app/src/workspace.rs) 按家族挑选代表字面、计算虚拟列表范围和可见预览请求。[ops.rs](../crates/fm-app/src/ops.rs) 协调后台任务。[tray.rs](../crates/fm-app/src/tray.rs) 处理关闭后的会话与退出。

## 一致性与性能

- 读取标准目录、外部位置、归档及下载。跟踪文件大小和最后写入时间，约每 15 秒轮询。完整重建会重算所有指纹。取消不提交半轮扫描。断开的路径保留离线记录。
- SQLite 启用 WAL。`files` 按位置保存可重建的文件记录。`workspace` 在一次写入内保存关联的草稿、版本、界面状态及登记。`imports` 按旧库规范路径记录已完成的迁移。`receipts` 保存固定来源下载对应的收据摘要。自动保存间隔约 650 毫秒，显式退出前再次保存。
- 字形检查采用短期只读映射，Windows 读取句柄排除并发写入。映射不可用时退回有上限的读取。所有本地字面独立进入检查队列。新文案或轴值使旧结果失效。渲染只处理可见范围、少量相邻项和检查器，最多 4 个并行任务，RGBA 缓存预算 96 MiB。
- 授权与项目依据内容寻址。启动时索引可先展示，文件证据待重新散列。激活、冻结、外部安装和登记前复核内容。用户选择的激活意图单独保存，启动后按偏好恢复，界面展示实际加载结果。
- `AddFontResourceW` 临时加载，`RemoveFontResourceW` 释放本次引用，批次变化后广播 `WM_FONTCHANGE`。永久操作先确定用户或全局范围，在应用资料目录保存操作记录和原始备份。全局辅助进程校验请求摘要并从系统已知文件夹确定目标。每份文件单独校验与回滚。隔离模式禁用永久装卸，测试使用临时文件和模拟注册、加载后端。

## 目录维护

[sources.json.gz](../assets/sources.json.gz) 保存五个固定仓库的修订、路径、许可和指纹。[精选参考](../assets/curated-sources.json) 和 [公开证据](../assets/provenance.json) 一起生成 `assets/catalog-v3.json.gz`。旧版路径保留 schema 2。`--check` 对比解压后的规范字节。来源包有独立修订号，更新后写入 SQLite `source_pack`。详见[来源库](SOURCES.md)。

## 验证

测试使用临时数据库、临时目录和只读字体样本。覆盖迁移失败与重试、同内容多位置、移动和覆盖、项目版本与归档、冲突证据、过期记录、搭配、非首字面、旧任务晚到、共享激活与失败重试。运行说明见[构建文档](BUILDING.md)。
