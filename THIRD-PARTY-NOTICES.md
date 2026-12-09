# 第三方声明

FontManager 原创代码与文档采用 [MIT 许可](LICENSE)：

> Copyright (c) 2026 FontManager contributors

本声明保留软件依赖、改编代码与字体的各自权利边界，不将第三方作品重新许可为 MIT。确切依赖版本以 [Cargo.lock](Cargo.lock) 为准；发行包还提供自动生成的依赖归属索引与上游许可文件。

## GPUI 与原生输入代码

应用使用 **gpui-pre 0.3.16**、**gpui-pre-platform 0.3.16** 及对应 Windows 后端。此版本是社区维护的 pre-release，不是官方 stable GPUI 0.3。相关代码源自 Zed / GPUI 及其贡献者，遵循各包自己的 Apache-2.0 声明。

[原生输入模块](crates/font-app/src/input.rs) 改编自 [gpui-pre 0.3.16 的 input 示例](https://docs.rs/crate/gpui-pre/0.3.16/source/examples/input.rs)，保留以下声明：

> Copyright 2026 the FontManager contributors and Zed Industries, Inc.  
> SPDX-License-Identifier: Apache-2.0

本项目为该示例增加和适配了面向字体管理界面的输入事件、中文 IME 组合与选区处理、光标 / 删除边界、原生文本绘制及应用侧状态联动。改编代码继续保留 Apache-2.0 许可，不以项目顶层 MIT 声明覆盖上游条件。完整条款见 [Apache License 2.0](docs/licenses/APACHE-2.0.txt)，各上游包随附的 license / NOTICE / copyright 仍须保留。

## 主要软件依赖

下表依据当前锁定版本与可取得的上游 Cargo 清单编写，便于定位主要组件；它不是全部传递依赖的替代清单。

| 组件 | 当前版本 | 上游声明许可 | 用途 |
| --- | --- | --- | --- |
| [gpui-pre / platform / windows](https://docs.rs/gpui-pre/0.3.16/gpui/) | 0.3.16 | Apache-2.0 | 原生窗口、控件、输入和 Windows 绘制后端 |
| [ttf-parser](https://github.com/harfbuzz/ttf-parser) | 0.25.1 | MIT OR Apache-2.0 | 字体元数据、集合字体面及轮廓 |
| [rustybuzz](https://github.com/harfbuzz/rustybuzz) | 0.20.1 | MIT | 实际字体文件的文本整形 |
| [ab_glyph_rasterizer](https://github.com/alexheretic/ab-glyph) | 0.1.10 | Apache-2.0 | 轮廓栅格化 |
| [image](https://github.com/image-rs/image) | 0.25.10 | MIT OR Apache-2.0 | 图像与 PNG 输出 |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.37.0 | MIT | SQLite 数据访问 |
| [libsqlite3-sys](https://github.com/rusqlite/rusqlite) | 0.35.0 | MIT | SQLite Rust 绑定及构建；随附 SQLite 源码另保留其上游声明 |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12.28 | MIT OR Apache-2.0 | 官方目录、许可和字体的 HTTPS 传输 |
| [rfd](https://github.com/PolyMeilex/rfd) | 0.15.4 | MIT | 原生文件 / 文件夹选择 |
| [open](https://github.com/Byron/open-rs) | 5.4.5 | MIT | 使用系统程序打开官方地址和数据文件夹 |
| [unicode-segmentation](https://github.com/unicode-rs/unicode-segmentation) | 1.13.3 | MIT OR Apache-2.0 | 输入光标与删除边界 |

其他依赖包括 serde、serde_json、sha2、chrono、url、anyhow、tempfile、uuid、walkdir、winreg、windows / windows-sys，以及 GPUI 的传递依赖。再分发者应使用本次包中由 [打包脚本](scripts/package.ps1) 生成的 `third-party/dependencies.json`、`third-party/README.md` 和原始许可文件核对精确版本、版权与条款选择，而非仅凭本表判断。SPDX 中 `OR` 代表上游提供可选择的许可，不能将多个方案自动理解为所有条件同时适用。

打包脚本从 Cargo 的 Windows x64 可达 normal / build 依赖收集归属信息和可取得的原始 license / NOTICE / copyright / authors 文件。上游没有独立许可正文时会列入 `third-party/LICENSE-REVIEW.md`，包的生成不代表该问题已经法律审核完毕。项目源文件保留的第三方声明也不应在再分发中删除。

## 字体、目录快照与下载

[目录快照来源记录](assets/catalog-PROVENANCE.md) 列出以下官方仓库、固定 commit 和取得方式：

- [Google Fonts](https://github.com/google/fonts)
- [Noto CJK](https://github.com/notofonts/noto-cjk)
- [Source Han Sans / 思源黑体](https://github.com/adobe-fonts/source-han-sans)
- [Source Han Serif / 思源宋体](https://github.com/adobe-fonts/source-han-serif)
- [LxgwWenKai / 霞鹜文楷](https://github.com/lxgw/LxgwWenKai)

应用内嵌的是来源与路径等目录元数据，不是全部字体或用户授权凭据。当前快照包含 2,147 个目录条目和 4,382 条字体文件路径；条目有语言 / 格式分组，不能等同于 2,147 个去重字族。12 个缺少同版本适用完整许可的条目保持 Unknown 并拒绝下载。

字体版权所有者保留其版权、商标和 Reserved Font Names。下载字体可能分别适用 SIL Open Font License 1.1、Apache License 2.0、Ubuntu Font Licence 1.0 或其他条件；它们不会因为通过 FontManager 取得而改为 MIT。应用下载时取得同一固定修订的完整许可、适用 NOTICE 及原始字体，保存在对应下载目录，并生成来源及摘要旁文件。

作品排版、字体文件嵌入、修改、再分发和单独出售字体是不同用途。应按该字体的完整正文履行版权、许可、保留名称及其他义务。应用中的“开放许可证据已匹配”是有条件的证据判定，不是 FontManager 对第三方字体发出的新授权。详见 [授权与证据规则](docs/LICENSING.md)。
