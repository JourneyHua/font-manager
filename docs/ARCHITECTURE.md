# 架构说明（FontManager 2.0）

FontManager 2.0 是基于第一性原理重构的纯 Rust 原生 Windows 10/11 x64 桌面应用（`edition = "2024"`），采用 `iced 0.14`（MIT）+ DirectWrite，零 WebView、无账号服务。v0.1.1 旧版（GPUI）归档于 `v1-legacy` 分支。

## 模块边界

| 模块 | 职责 | 关键实现 |
| --- | --- | --- |
| [crates/fm-core](../crates/fm-core/) | 领域模型、只读扫描、关系型 SQLite（v3）、4 层核验与压缩静态快照 | `scan.rs` 防符号链接/reparse point 扫描并提取 OpenType 法律元数据；`catalog.rs` 透明解压 `assets/catalog-v2.json.gz`（~120 KB，2,154 家族），支持预计算 `InstalledLookup` O(1) 安装态、按需单文件流式 SHA-256 核验与 HTTPS 快照同步 |
| [crates/fm-platform](../crates/fm-platform/) | 封装全部 Windows OS 字体副作用 | `AddFontResourceW`/`RemoveFontResourceW` 零污染动态激活；统一 `PlatformOp`（`Install` / `Uninstall` / 原子 `Replace` / `Restore`），全局操作通过 `--elevated-op` UAC helper 并受 TrustedInstaller 保护 |
| [crates/fm-app](../crates/fm-app/) | `iced 0.14` 原生界面、异步任务编排、DirectWrite 渲染与 CLI | `main.rs`（入口/状态/消息分发）、`ops.rs`（后台扫描/缩略图/装卸/修复/恢复）、`views.rs`（6 个视图与内联二次确认/撤销提示）、`theme.rs`（浅色/深色 Studio 样式）、`dwrite.rs`（单文件隔离字体集 ClearType/COLR/可变轴渲染）、`preview.rs`（零回退缺字检测与软件回退） |

## 4 层核验优先级

`用户 SHA-256 绑定人工确权` → `离线快照 / 本地缓存官方 SHA-256 精确匹配` → `官方目录家族参考（支持按需联网核验或官方原版覆盖修复）` → `内嵌 OpenType 开源线索 / 系统商业厂商分流` → `待确认（外链核查）`。

## 数据存储与安全红线

- 默认数据目录：`%LOCALAPPDATA%\FontManager`（可通过 `FONTMANAGER_DATA_DIR` 隔离），核心库为 `fontmanager2.sqlite3`（列式关系表 + 索引）。
- 自动化测试与冒烟运行绝不修改真实 `C:\Windows\Fonts` 或系统注册表。
- 公开文件白名单由 `.gitignore`、`.public-files` 与 `.githooks/pre-commit` / `pre-push` 联合门禁保护。
