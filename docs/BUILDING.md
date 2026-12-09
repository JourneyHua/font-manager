# 构建、测试与便携打包

## 目标与依赖

发行目标为 Windows 10 / 11 x64，Rust target 为 `x86_64-pc-windows-msvc`。ARM64、32 位、macOS 和 Linux 不属于当前发行范围。具体 Windows 版本和显卡驱动兼容性仍需实机测试。

需要：

- 由 [工具链文件](../rust-toolchain.toml) 固定的 Rust **1.100.1**，以及 rustfmt、clippy。
- Visual Studio C++ Build Tools 的 MSVC x64 工具链与 Windows SDK。安装“使用 C++ 的桌面开发”组件，并确保构建会话能够找到链接器与 SDK。
- Python **3.10+**，用于提交、推送及发行包检查。
- PowerShell **7**，用于仓库脚本。Windows 内置 PowerShell 5.1 不满足这些脚本的运行条件。
- 首次取得依赖时能够访问 crates.io / Rust 工具链下载站。应用正常启动无需 Node.js、浏览器、WebView 或前端开发服务器。

[应用依赖](../crates/font-app/Cargo.toml) 将 `gpui-pre` 和 `gpui-pre-platform` 精确固定为 **0.3.16**。它们是社区 pre-release，不能将本项目描述成依赖官方 stable GPUI 0.3。完整解析结果以 [Cargo.lock](../Cargo.lock) 为准。

## 运行现成的程序

运行程序不要求安装 Rust、MSVC 构建工具或 PowerShell。当前 release 的 PE 导入表包含 `VCRUNTIME140.dll`、`icuuc.dll`、D3D11 / DirectWrite 等系统组件；需要 Microsoft Visual C++ v14 x64 运行库及相应 Windows 图形驱动。运行库可由 [微软官方说明](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist/) 取得，当前便携包没有捆绑或改名分发这些系统 DLL。

[微软 ICU 文档](https://learn.microsoft.com/en-us/windows/win32/intl/international-components-for-unicode--icu-) 说明 `icuuc.dll` 从 Windows 10 1703 起随系统提供。这只是该依赖的版本下限，不是本程序所有 GPUI / 图形 API 的完整兼容承诺；Windows 10 的具体最低可用 build 尚待实机测试。

## 本地构建

在仓库根目录执行：

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build --locked -p font-app --target x86_64-pc-windows-msvc
.\target\x86_64-pc-windows-msvc\debug\FontManager.exe
```

release 构建：

```powershell
cargo build --release --locked -p font-app --target x86_64-pc-windows-msvc
```

可执行文件名为 `FontManager.exe`，crate 名为 `font-app`。指定 target 后，产物默认位于 `target/x86_64-pc-windows-msvc/<profile>/`；没有指定 target 的构建通常写入 `target/<profile>/`。设置 `CARGO_TARGET_DIR` 时以该目录为准。开发构建为 SHA-256、字体解析与整形依赖设置了局部优化，仍应分别记录开发版和 release 性能，不能混用结果。

源码包含 release 的 Windows GUI subsystem 设置，因此双击运行不会额外弹出命令行窗口。release CLI 的 JSON 输出应通过管道或显式重定向采集；验证脚本使用 `ProcessStartInfo` 处理输出与退出码。

## 应用图标

原创「字卡」[SVG 原稿](../crates/font-app/resources/app-icon.svg) 同时用于界面标题栏和侧栏；[生成工具](../crates/font-app/examples/generate_app_icon.rs) 使用锁定的 resvg 将同一图稿生成 16／20／24／32／40／48／64／96／128／256px 十个透明 PNG 帧，写入 [ICO](../crates/font-app/resources/app-icon.ico)，并保留 [256px PNG](../crates/font-app/resources/app-icon.png)。

```powershell
cargo run --locked -p font-app --example generate_app_icon
cargo build --release --locked -p font-app --target x86_64-pc-windows-msvc
pwsh -File .\scripts\check-app-icon.ps1 -Executable .\target\x86_64-pc-windows-msvc\release\FontManager.exe
```

[构建脚本](../crates/font-app/build.rs) 通过 Windows SDK 将 [资源脚本](../crates/font-app/resources/app.rc) 的数字图标资源 1 编入 EXE。锁定的 GPUI Windows 实现加载该资源作为原生窗口图标，任务栏沿用窗口／类图标；资源编译失败会中止构建。[资源核对脚本](../scripts/check-app-icon.ps1) 逐帧核对 PE 与 ICO 的完整字节；独立工作流巡检还读取实际 HWND 的图标句柄，对照相同尺寸的资源像素。它借用窗口句柄，不销毁应用拥有的共享图标。

## 自动化与只读检查

[测试脚本](../scripts/test.ps1) 默认执行 core、sources、platform 的单元测试：

```powershell
pwsh -File .\scripts\test.ps1
pwsh -File .\scripts\test.ps1 -IncludeApp -Executable .\target\x86_64-pc-windows-msvc\debug\FontManager.exe
```

`-IncludeApp` 增加 GPUI 应用测试，首次运行可能需要编译较多依赖。脚本不构建桌面二进制；找不到已有调试程序时，会明确跳过 `doctor` 和只读扫描，而不是把跳过计为通过。可用 `-Executable` 指定已有 debug / release 程序。

仅验证已有程序，限制为一个指定目录：

```powershell
pwsh -File .\scripts\test.ps1 -SkipCargoTests -Executable .\target\release\FontManager.exe -ScanPath D:\FontFixtures
```

每次验证创建 `.local/verification/<时间与随机标识>/`，临时设置 `FONTMANAGER_DATA_DIR` 并在结束时恢复原环境值。输出包括进程 stdout / stderr、`doctor.json`、`scan.json` 和 `summary.json`；字体原始文件和 Windows 注册表不会被测试脚本修改。不传 `-ScanPath` 时只读扫描标准系统字体目录。源码测试中，平台操作使用临时模拟后端；部分预览和扫描夹具可能只读访问已安装字体。sources 中三个显式网络 smoke 测试默认忽略，不在常规离线测试中自动启用。

`-ProcessTimeoutSeconds` 控制 `doctor` / 扫描进程超时，默认 300 秒；Cargo 测试使用单独的 3,600 秒上限。扫描量大时应记录文件数、字节量、字体面数及构建模式。超时保留输出日志，不能记录为通过。

仓库的 [Windows Actions 工作流](../.github/workflows/windows.yml) 在 `windows-latest` 上固定 Rust 1.100.1，执行格式检查、全工作区严格 Clippy、全工作区测试、Windows x64 应用构建，并将构建出的 EXE 显式传给验证脚本执行 `doctor` 与只读扫描。若 EXE 缺失，workflow 会失败，不将脚本的可选跳过记作通过。CI 不运行字体安装、卸载、helper 提权、UAC 或 UI smoke；托管 runner 不是隔离验收环境，无头 runner 也不能验证桌面交互。真实用户／全局安装、卸载、恢复及 UAC 取消边界仍须在可还原快照的隔离 Windows VM 中人工实测；模拟后端结果不能替代该实测。

整合负责人还可按需要运行：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
pwsh -File .\scripts\smoke-ui.ps1 -Executable .\target\release\FontManager.exe
```

[界面 smoke 脚本](../scripts/smoke-ui.ps1) 会启动原生窗口并截图，需要交互式桌面；省略 `-OutputDirectory` 时为每次运行创建带时间戳和随机 ID 的独立目录，也可显式提供输出目录；它不是无头 UI 测试，也不验证所有鼠标、中文输入、UAC 或安装恢复流程。[扫描计时脚本](../scripts/bench-scan.ps1) 默认调用无 target 子目录的 debug 程序，可在记录性能时参考，不能用它推断 release 性能。验证输出保存在本地，发布前只选取必要且已去除个人资料的结果。

新增跨页工作流验收使用 [独立脚本](../scripts/smoke-workflow.ps1)，必须提供当前可执行文件和可复用的完成态官方下载缓存；脚本创建隔离数据目录，通过 `--smoke-workflow --smoke-independent` 启动。它验证实际 GPUI 渲染、目标 HWND 截图、明暗主题和矢量图标像素；批量执行部分仅连接内存后端，真实字体装卸始终禁用。

四类本机样本的只读验收入口为 `workflow_acceptance::tests::actual_font_workflow_acceptance`，默认忽略，必须显式提供环境变量：

```powershell
$env:FONT_MANAGER_ACCEPTANCE_INVENTORY = "<扫描基线 JSON 路径>"
$env:FONT_MANAGER_ACCEPTANCE_EVIDENCE = "<对应许可证据 JSON 路径>"
$env:FONT_MANAGER_ACCEPTANCE_REPORT = "<新的报告路径>"
cargo test --locked -p font-app --bin FontManager workflow_acceptance::tests::actual_font_workflow_acceptance -- --ignored --exact --nocapture
```

该验收重新读取志莽行书、Fira Code、Roboto／近似家族与思源 TTC 的实际字节，核对安装来源及前后摘要，执行仅在内存中模拟；缺样本明确失败，不能把跳过计为通过。基线和证据是本机验证输入，交付包不含这些私人清单。

## 命令行边界

| 命令 | 行为 |
| --- | --- |
| `doctor` | 创建 / 打开当前资料目录及数据库，输出环境、内置 / 缓存目录条目数、已有字体与证据统计；不下载或安装 |
| `scan [文件或目录...]` | 只读扫描并输出 JSON；省略路径时扫描标准安装目录。为评估打开本机证据库，不把本次字体结果写入库 |
| `verify [文件或目录...] [--force] [--offline]` | 与 GUI 共用自动核查和持久结果缓存；省略路径时扫描标准安装目录。默认按需取得固定官方文件与完整许可，强制重查跳过结果缓存，离线仅用本机证据；stdout 为 JSON、进度在 stderr，不安装或刷新目录 |
| `catalog` | 输出当前离线目录；`--refresh` 才联网更新 |
| `download <名称或ID>` | 从当前目录选择条目，下载原始文件与完整许可并保存证据；`--refresh` 可先更新目录；不安装 |

公开 CLI 没有安装或卸载命令。内部 `--font-operation` 是受约束的全局 helper 协议，不是对外安装 API。JSON 字段 `catalog_families` 是现有接口名称，其值是目录条目数，不保证是去重后的字族数。同名条目需要精确选择时使用目录中的 ID。

## 生成便携 ZIP

[打包脚本](../scripts/package.ps1) 默认构建 Windows x64 release：

```powershell
pwsh -File .\scripts\package.ps1
```

如需将发行包保存到其他目录，显式指定输出位置：

```powershell
pwsh -File .\scripts\package.ps1 -OutputDirectory D:\FontManagerPackages
```

打包始终先从当前源码构建，不接受预编译程序。脚本需要 Cargo 和完整的锁定依赖源缓存，以 `cargo metadata --locked --offline --filter-platform x86_64-pc-windows-msvc` 生成依赖许可资料，并检查可执行文件的 AMD64 PE 标识。发行前还须验证程序运行，将公开源码修订、程序 SHA-256 与验证结果对应。

输出在 `dist/字集-FontManager-<版本>-windows-x64-<时间与随机标识>/` 下，每次创建新目录，不覆盖既有包。内含便携目录、ZIP 和 ZIP 校验文件。ZIP 内有一层产品目录，主要内容：

- `FontManager.exe`、中文使用 / 许可 / 构建 / 架构文档，以及项目 MIT 许可。
- `THIRD-PARTY-NOTICES.md`、完整 Apache-2.0 文本，以及由锁定依赖生成的 `third-party/dependencies.json`、归属索引和可取得的原始 license / NOTICE / copyright 文件。
- 项目构建清单、各 crate 的 `src` / `examples` / `tests` 中的 Rust 源码和文本夹具，以及官方目录快照、完整许可文档审阅摘要、来源记录和仓库脚本。包括显式守卫的 Windows 实机验证示例源码；打包不执行示例。编译时嵌入的 JSON 按明确资源列表复制，快照不含字体二进制。
- `PACKAGE-MANIFEST.json`，记录版本、目标、打包时间、程序摘要、本次是否构建及许可文本待复核数量；`SHA256SUMS.txt` 记录包内文件摘要。

清单按应用可达的 normal / build 依赖生成，排除纯 dev 依赖；其中 build 项可能不链接进最终程序，因此这是保守的软件材料记录。对上游 crate 归档缺少的独立许可正文，仓库以 [补正清单](licenses/supplemental-manifest.json) 固定包名、版本、实际来源 commit 和每个文件的 SHA-256，保留完整许可、必要版权及取得依据。脚本逐文件校验后纳入包；与 Cargo 声明不一致、摘要不符或仍缺许可正文时停止打包。seahash 的许可全文来自紧邻发布 commit、仅补加 MIT 正文的官方修正，清单明确区分两次修订。不会伪造版权姓名或年份，也不将文件齐备宣称为法律认证。再分发前应核对 `third-party/LICENSE-REVIEW.md`、补正依据、原始条款与适用 NOTICE。

打包使用明确的源文件列表，不递归复制用户资料根、整个工作目录、Cargo 缓存或 `target`。它不包含用户数据库、下载字体、字体备份、私人授权、诊断日志或 API 凭据。ZIP 是无需安装器的应用分发形式，默认数据位置仍是 `%LOCALAPPDATA%\FontManager`；完整说明见 [使用说明](USAGE.md)。

## 公开文件与发布检查

公开源码和便携包共用 [精确文件允许清单](../.public-files)。新文件默认被 Git 忽略；维护者确认文件及其内容适合公开后，才在允许清单和 [.gitignore](../.gitignore) 中加入确切路径。内部工作资料、用户数据及诊断输出应保存在本地，不加入清单。

提交与推送检查需要 Python 3.10 或更新版本。克隆仓库后执行一次：

```powershell
pwsh -NoProfile -File .\scripts\install-publication-hooks.ps1
python scripts/check-publication.py --staged
python scripts/check-publication.py --history HEAD
python scripts/test-publication.py
```

本地 pre-commit 读取暂存区中的实际 Git 对象；pre-push 遍历每个待推送分支和标签的全部可达历史，并检查提交及标签消息。删除最新版本中的文件不会消除旧历史。浅克隆无法完成历史核验时会拒绝推送。CI 同样执行检查，但本地 hooks 才能在上传之前拦截；Git 克隆不会自动启用 hooks。

[检查脚本](../scripts/check-publication.py) 拒绝未批准路径、链接、已知对话格式、个人目录路径和内置个人调查记录。它无法识别任意自然语言中的所有私人信息；修改已批准文件时仍须审阅内容。不要用跳过 hooks 的参数发布未核验内容。

打包前检查允许文件，完成后重新打开 ZIP，核对实际文件集合、来源文件字节、逐文件 SHA-256、程序摘要及内容。第三方材料限定于依赖许可索引列出的许可文件。release 构建会映射本机源码和依赖目录，避免把构建路径写入程序。发布失败的包不得上传。

## 重建官方目录资源

仅在维护快照时使用 [目录生成器](../crates/font-sources/tools/build_catalog.py)，需要 Python 和 curl：

```powershell
python crates/font-sources/tools/build_catalog.py
python crates/font-sources/tools/build_catalog.py --refresh
```

完整取得流程、固定 commit、缺少许可的条目及快照范围见 [官方来源记录](../assets/catalog-PROVENANCE.md)。重建资源是维护操作；界面仅重新读取本地目录。显式 CLI `catalog --refresh` / `download --refresh` 保留 Google Fonts 目录刷新能力，其余四个仓库继续使用内置固定快照。

[本地官网参考目录](../assets/local-reference-catalog.json) 单独保存权利人介绍、产品许可入口和用途提醒。它按精确家族别名与必要厂商条件查询，既不扩展字体下载白名单，也不产生逐文件许可证据。更改其内容摘要会使旧核查结果重新核对；打包脚本显式包含该资源。各条目保留直接的官方来源 URL 与适用条件。
