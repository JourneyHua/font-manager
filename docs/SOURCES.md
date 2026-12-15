# 字集公开字体来源库

从 [GitHub Releases](https://github.com/JourneyHua/font-manager/releases) 取得 `FontManager-sources-v3.json.gz` 和 `SHA256SUMS.txt`。来源包与程序内置的 gzip 快照内容相同。字集 3.0 可以离线检索，选择「设置与资料库 → 检查并更新官方资料」即可单独更新。2.0 继续使用原来的 `catalog-v2.json.gz`。

## 如何判断一份文件

| 等级 | 能够核实的内容 | 还需核对 |
| --- | --- | --- |
| A 文件一致 | 当前文件 SHA-256 和固定发行文件、官方压缩包内字款，或本机复核通过的固定来源下载记录一致 | 实际取得渠道、使用场景和授权 |
| B 官方资料相符 | 字体名称、文件名和版本符合官方清单，或具体产品名与厂商声明相符 | 文件可能被修改，不能凭此确认字节相同 |
| C 候选来源 | 同名、别名、系列、品牌或历史存档提供搜索入口 | 向发行商核实具体字款、修订和许可 |
| D 待补来源 | 尚无可用的公开来源 | 查找最初取得的文件、合同或订单 |

扫描中 `?` 表示还未读取并核对文件。集合文件多个字面共用文件摘要，字面序号独立。来源等级和商业使用许可分别展示。下载记录说明字集曾经从固定地址取得相同内容，无法证明磁盘上的其他副本来自该渠道。

## 复核下载和字体

```powershell
Get-FileHash .\FontManager-sources-v3.json.gz -Algorithm SHA256
python tools/verify_sources.py .\FontManager-sources-v3.json.gz --font .\sample.ttf
python tools/verify_sources.py --release FiraCode
python tools/verify_sources.py --release smiley-sans
```

第一步将输出与 `SHA256SUMS.txt` 中对应的一行以及 GitHub 附件的 SHA-256 比较。也可把预期值传给 `--sha256`。`--font` 只读本机文件并查找公开指纹。`--release` 会联网复核匹配的历史发行版，逐份下载到内存。脚本默认读取仓库 [v3 快照](../assets/catalog-v3.json.gz)。Python 3.10 及以上可直接运行，无第三方依赖。

以 [Fira Code 5.2](https://github.com/tonsky/FiraCode/releases/tag/5.2) 为例，在 [公开证据](../assets/provenance.json) 的 `releases` 中按发行页面查找。`archive` 是官方 ZIP 的 SHA-256。`files` 保存包内相对路径与每个字体的 SHA-256。直接文件的下载地址由 `url` 加相对路径得到。固定提交的日期指提交时间，发行附件的日期指上游发布时间，没有明确日期时记录核对日期。

`license` 指向许可或包含许可说明的发行页。`document` 通常对 UTF-8 原文去除首尾空白后计算 SHA-256。存在 `document_member` 时，改为核对 ZIP 中该条目的原始字节。旧日文 ZIP 的 `encoding` 指示如何解码文件名。引用的上游许可可能只适用于一部分内容，请同时查看发行版完整条款。

## 数据与更新记录

2026-12-15 首版公开资料修订号为 `2026121501`。发行目录共 2,154 个条目，4,382 个文件中有 400 个带预计算指纹。历史及作者发行资料另有 21 组、127 个文件指纹。共 527 个不同的文件摘要。461 条来源规则引用公开产品页、厂商入口和项目资料，其中含 1,882 行 Microsoft 产品清单。

- [Windows 10](https://learn.microsoft.com/en-us/typography/fonts/windows_10_font_list)、[Windows 11](https://learn.microsoft.com/en-us/typography/fonts/windows_11_font_list)、[Office 云字体](https://support.microsoft.com/en-us/office/fonts/cloud-fonts-in-office) 的 `listing` 行依次保存家族或字款、显示名称、文件名、清单版本。部分 Windows 字款需单独安装语言包，位置本身无法证明随附关系。[Microsoft 授权 FAQ](https://learn.microsoft.com/en-us/typography/fonts/font-faq) 说明不同使用方式的限制。
- [Microsoft Typography](https://learn.microsoft.com/en-us/typography/font-list/)、[方正字库](https://www.foundertype.com/index.php/FindFont/fontlist)、[汉仪字库](https://www.hanyi.com.cn/productList.php)、[Adobe Fonts](https://fonts.adobe.com/) 等作为发行与购买查询入口。第三方历史存档、系列前后缀只产生候选。
- 字集按需读取本项目 GitHub Releases 的正式版附件，校验 GitHub 返回的 SHA-256、数据结构与修订号。只采用更新的兼容修订。更新失败时保留既有资料。该校验依赖 GitHub 的发布记录，未使用独立发行签名。
- 每次公开修订应同时更新 `revision`、核对日期及变更说明。用 `python tools/build_v2_index.py` 重新生成，用 `python tools/build_v2_index.py --check` 和 `python tools/verify_sources.py` 离线复核。公开输入只含上游可复查数据。本机档案、备份、私有凭据、项目和字体原件均留在本地。
