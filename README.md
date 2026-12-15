# 字集 FontManager 3.0

面向 Windows 10 / 11 x64 的本地字体工作台。粘贴项目文案，找出能完整显示的字体，比较不同字重和版本，把选择保存到项目里。无需账号。

## 快速开始

1. 解压便携包，启动 `FontManager.exe`。首次扫描会逐批显示字体。也可拖入 TTF、OTF、TTC、OTC 文件或文件夹。
2. 输入多行文案。选择「完整」查看已通过全文检查的字面。单击家族旁的数量展开样式。
3. 点双栏图标或按空格加入对比。调整字号、间距、背景和可变轴，用「排版」配置中英搭配。
4. 在左侧新建项目，已选候选会一起加入。用 `Ctrl+S` 保存命名版本。需要保留原件时，在许可允许的情况下选择「冻结原件」。
5. 选择「临时启用」或「启用项目」。已有临时字体时关闭主窗口会进入托盘。需要永久装卸时，在检查器选择安装、同样式替换或卸载。可从「装卸历史与备份」恢复旧版。
6. 在「文件来源与许可」查看证据。A 表示文件指纹相同，B 表示官方资料相符，C 提供候选，D 等待补充。可在设置中更新官方资料或导出本机档案。

[下载 Windows 发行版](https://github.com/JourneyHua/font-manager/releases) · [来源库与复核方法](docs/SOURCES.md)

## 从旧版升级

默认资料目录为 `%LOCALAPPDATA%\FontManager`。3.0 使用 `fontmanager3.sqlite3`，自动只读导入同目录的 `fontmanager2.sqlite3`。0.1.1 可从「设置与资料库」选择 `library.sqlite3` 导入。历史备份仍在原位置，保留旧资料目录即可继续查找、恢复和导出。新旧版资料独立保存。

来源证据、许可资料与个人登记分别展示。同名匹配只提供线索。具体使用范围请核对相应版本的许可与项目约定。

## 开发

```powershell
cargo run --locked -p fm-app
cargo build --release --locked -p fm-app
python tools/package.py
```

便携包位于 `dist/FontManager-3.0.0-windows-x64.zip`。构建依赖 Rust 1.100.1、MSVC、Windows SDK 与 Python。详见[构建与验证](docs/BUILDING.md)。

[使用说明](docs/USAGE.md) · [架构](docs/ARCHITECTURE.md) · [授权与证据](docs/LICENSING.md) · [第三方声明](THIRD-PARTY-NOTICES.md)

原创代码按 [MIT](LICENSE) 提供。发行包只含字体目录资料，不含用户字体、凭据或项目。
