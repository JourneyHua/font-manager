# 字集 3.0 构建与验证

项目面向 Windows 10 / 11 x64。构建环境为 Visual Studio C++ Build Tools、Windows SDK、Rust [1.100.1](../rust-toolchain.toml)、Python 3.10+ 和 PowerShell 7。首次构建需要取得 [Cargo.lock](../Cargo.lock) 中的依赖。使用已打包的程序只需要 Windows 图形驱动和适用的 [Visual C++ x64 运行库](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist/)。

## 本地验证

在仓库根目录的独立 PowerShell 会话中运行。临时目录隔离 SQLite、下载、附件和归档。测试只读访问 Windows 字体样本，临时启用使用模拟后端。

```powershell
$env:FONTMANAGER_DATA_DIR = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString()))).FullName
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo build --release --locked -p fm-app
python tools/build_v2_index.py --check
python tools/verify_sources.py
python scripts/check-publication.py --worktree
python scripts/test-publication.py
```

常规测试离线运行。用下面的单独测试验证上游 Lato 和 Ubuntu 的固定发行文件、完整文档、缓存复用和本地改动检测。它需要能连接 `raw.githubusercontent.com`。

```powershell
cargo test --locked -p fm-core fetch_regular_with_all_licenses_and_reject_tampering -- --ignored
```

## 性能复测

使用上面创建的隔离目录。Release 为 Windows GUI 子系统，通过管道读取 JSON 输出。先建索引，再测未变更的刷新。`scan --force` 会在隔离目录重建索引。`verify` 直接读取指定文件或目录，省略路径时核对所有已配置位置。`catalog-sync <HTTPS 地址>` 会下载自定义参考快照。

```powershell
$exe = Resolve-Path .\target\release\FontManager.exe
& $exe scan | Out-Host
& $exe scan | Out-Host
& $exe benchmark | Out-Host
& $exe benchmark 10000 | Out-Host
& $exe benchmark-ui | Out-Host
& $exe verify "$env:WINDIR\Fonts\cambria.ttc" | Out-Host
& $exe sources (Join-Path $env:FONTMANAGER_DATA_DIR 'inventory.json') | Out-Host
```

`benchmark` 用「春季新品上市 Studio 2026」对所有字面进行真实整形。`third_ms` 是检查循环找到第三个完整字面的时间。`mean_search_us` 包含五种查询的过滤和分组。给定数量超过本机字面数时，测量会复用原文件，生成不同的测试标识与家族名。合成样本用于评估规模影响，不能代表一万份不同字体的磁盘开销。

`benchmark-ui` 要求隔离目录和交互式桌面。它禁用会话自动恢复与定时保存，记录进入主程序到 iced 首次帧回调的时间，并测量每帧移动 18 像素、连续 120 帧的平均帧率。首帧时间不包含进程启动前的加载，也不保证所有图片已绘制。图片字节数只统计应用持有的 RGBA 缓存。Windows 默认使用 DX12，可用 `WGPU_BACKEND=vulkan` 或 `ICED_BACKEND=tiny-skia` 进行后端对照。

### 3.0 本机基线

2026-12-15，Windows x64、i5-10400、RTX 4060、75 Hz，Release 构建。测试时无并发编译。系统文件缓存可能已预热。单机样本含 1,022 个可读字体文件，约 4.02 GiB，合计 682 个家族和 1,056 个字面。另有 1 个文件无法解析。首次扫描从空数据库开始。

| 任务 | 结果 |
| --- | --- |
| 2.0 全量扫描，外部计时 | 24.65 秒 |
| 3.0 首次扫描，命令内部计时 | 5.45 秒 |
| 3.0 增量扫描 | 74 毫秒，重新散列 0 个文件 |
| 1,056 个真实字面的全文检查 | 246 毫秒，482 个完整，0 个检查错误 |
| 10,000 个合成记录的全文检查 | 2.08 秒，五种查询平均 6.57 毫秒 |
| 两次 DX12 首帧 | 1.30 秒、1.22 秒 |
| 120 帧连续滚动 | 两次均约 75 FPS |

首帧仍超过 1 秒。并发构建期间首帧曾测得 2.44 秒。上述数字仅描述本次环境。共享字体载入、失败重试与退出释放由模拟后端测试，其他设计软件对会话字体的识别和真实系统安装流程需要另行验证。

## 构建便携包

```powershell
python tools/package.py
python scripts/check-publication.py --zip dist/FontManager-3.0.0-windows-x64.zip
```

[打包脚本](../tools/package.py) 从源码构建并重映射开发机目录。`dist` 下的 EXE 与 ZIP 内程序相同。压缩包包含程序、[公开文件清单](../.public-files) 中的文件、三方依赖与许可清单、`PACKAGE-MANIFEST.json` 和 `SHA256SUMS.txt`。检查器读取实际 ZIP 字节，与工作区源码逐文件对照。若只需要开发构建，使用 `cargo run --locked -p fm-app`。

## 更新来源与公开检查

`python tools/build_v2_index.py` 从 `assets/sources.json.gz`、`assets/curated-sources.json` 和 `assets/provenance.json` 离线重建 v3 嵌入目录。`--check` 检查一致性。显式指定 `--hash-mode cjk --workers 8` 时，仅请求缺失的东亚字形文件指纹，复用本机 `tools/.sha256-cache.json`，成功后同时更新来源清单与内置快照。发布前检查固定仓库、修订、许可路径、原文摘要及新增指纹。打包脚本同时输出 `FontManager-sources-v3.json.gz` 及 `SHA256SUMS.txt`。详见[独立来源库说明](SOURCES.md)。`sources-update` 按需复核正式发行附件。`FONTMANAGER_DATA_DIR` 隔离模式禁用永久装卸。

仓库默认忽略新文件。需要公开的源码路径同时加入 [.gitignore](../.gitignore) 和 [.public-files](../.public-files)。安装本地钩子使用 `pwsh -NoProfile -File scripts/install-publication-hooks.ps1`。可分别执行 `python scripts/check-publication.py --staged` 和 `python scripts/check-publication.py --history HEAD` 检查暂存区及历史。完整检查流程见 [Windows CI](../.github/workflows/windows.yml)。
