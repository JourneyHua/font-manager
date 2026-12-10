# 字集 FontManager 2.0

面向 Windows 10 / 11 x64 的纯 Rust 原生本地字体工作空间，基于 `iced 0.14` 与 Windows DirectWrite 构建，零 WebView、无账号、无广告。

> 注：0.1.1 旧版（GPUI `gpui-pre 0.3.16`）源码已完整归档于 `v1-legacy` 分支；`main` 分支现已全面切换为精简、高响应的 2.0 架构。

## 核心能力

| 能力 | 当前实现 |
| --- | --- |
| **DirectWrite 真实文件渲染** | 通过 `IDWriteFontSetBuilder1` 按精确文件路径隔离加载，原生支持 ClearType、彩色字体（COLR/SVG/Emoji）与可变字体轴实时滑块；缺字检测由 `rustybuzz` 零回退精确计算 |
| **4 层离线确权闭环** | 内置 ~120 KB 压缩官方目录（2,154 家族、4,382 条官方路径 + 预计算 SHA-256 指纹）：① 用户 SHA-256 绑定人工确权 ② 离线/本地缓存官方 SHA-256 精确命中 ③ 按需单文件流式联网核验 ④ 内嵌 OpenType 商业/开源元数据分流与外链核查 |
| **零污染动态激活与激活集** | 按项目创建「激活集」，通过 Windows GDI `AddFontResourceW` / `RemoveFontResourceW` 一键临时激活/停用外部字体，不复制文件、不写注册表 |
| **安全装卸与覆盖修复** | 支持当前用户 / 全局（UAC 提权）安装与卸载、发现页直连下载安装、异版官方原版原子覆盖修复；高危操作提供非阻塞内联二次确认、自动备份与顶部/历史一键恢复 |
| **本机单库与静态快照同步** | 单一关系型 SQLite（`%LOCALAPPDATA%\FontManager\fontmanager2.sqlite3`），默认配置本仓库 `assets/catalog-v2.json.gz` 在线一键同步最新目录 |

## 开始使用

[下载 Windows x64 正式版便携包](https://github.com/JourneyHua/font-manager/releases/latest) · [查看源码](https://github.com/JourneyHua/font-manager)

解压后直接双击运行 `FontManager.exe`（Release 版采用纯 Windows GUI 子系统，无黑框终端）。默认应用数据保存在 `%LOCALAPPDATA%\FontManager`；测试隔离运行可设置环境变量 `$env:FONTMANAGER_DATA_DIR = <dir>`。

## 构建与检查

需要 Windows 10/11 x64、Rust `1.100.1`（见 [rust-toolchain.toml](rust-toolchain.toml)）、MSVC C++ 构建工具与 Windows SDK。

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo run -p fm-app
```

离线补全压缩目录中的官方 SHA-256 指纹（支持断点续传）：

```powershell
python tools/build_v2_index.py --hash-mode cjk --workers 8
```

## 目录与模块

| 模块 | 职责 |
| --- | --- |
| [crates/fm-core](crates/fm-core/) | 领域模型、防符号链接扫描器、关系型 SQLite（v3）、4 层核验与压缩静态快照加载 |
| [crates/fm-platform](crates/fm-platform/) | Windows GDI 动态激活/停用、用户/全局安装、UAC 提权、原子替换与备份恢复 |
| [crates/fm-app](crates/fm-app/) | `iced 0.14` 界面（`main.rs`、`ops.rs`、`views.rs`、`theme.rs`）、DirectWrite (`dwrite.rs`) 与软件回退 (`preview.rs`) |
| [assets/](assets/) | `catalog-v2.json.gz`（压缩官方索引）与 `curated-sources.json`（精选中文免费商用源） |

详见 [架构说明](docs/ARCHITECTURE.md)、[授权与证据规则](docs/LICENSING.md) 与 [第三方声明](THIRD-PARTY-NOTICES.md)。

本项目原创代码及文档按 [MIT 许可](LICENSE) 提供。字体的版权及许可条款始终归各自权利人所有。
