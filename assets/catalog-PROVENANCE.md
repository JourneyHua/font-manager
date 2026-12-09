# Official catalog provenance

This is a data snapshot of official upstream font repositories, not a bundled font distribution. The Rust `font-sources` crate embeds `catalog-official.json`; no network is required to browse it. Font binaries and complete license text are fetched for on-demand preview, file verification, or an explicit download. The application's MIT license does not replace any font license.

The snapshot was acquired on 2026-12-07 from public, unauthenticated HTTPS endpoints. It contains **2,147 downloadable-directory entries and 4,382 actual font file paths**. Google entries correspond to family directories; Chinese supplements are grouped by upstream language/format directory, so these entry counts are not unique typographic-family counts.

| Official repository | Fixed commit | Commit timestamp (UTC) | Entries |
| --- | --- | --- | ---: |
| [google/fonts](https://github.com/google/fonts) | `4662aa00aa3cbe69de11428b65ead922c2ab9683` | 2026-12-04T15:48:53Z | 2,068 |
| [notofonts/noto-cjk](https://github.com/notofonts/noto-cjk) | `f8d157532fbfaeda587e826d4cd5b21a49186f7c` | 2024-09-19T09:26:59Z | 37 |
| [adobe-fonts/source-han-sans](https://github.com/adobe-fonts/source-han-sans) | `a4f7cf94edfb9d7ffbdfc4841de276358bd7e0f2` | 2025-06-25T03:29:46Z | 23 |
| [adobe-fonts/source-han-serif](https://github.com/adobe-fonts/source-han-serif) | `7889f11bf31170b5d092a083b357c8c8130f89e0` | 2024-07-30T18:49:37Z | 16 |
| [lxgw/LxgwWenKai](https://github.com/lxgw/LxgwWenKai) | `f4cc16fa07f7d115135d203065e711d43c3076d3` | 2026-11-26T09:54:39Z | 3 |

The acquisition combines [Google Fonts metadata](https://fonts.google.com/metadata/fonts), including its optional XSSI prefix, with one non-truncated recursive Git tree per repository at an actual 40-character commit. Adobe's release branches contain distributable fonts; master branches contain sources and are not substituted. Every entry records an exact source tree URL, commit, timestamp, raw font URLs, and a manifest of applicable license/NOTICE paths.

There were 1,961 web metadata family names. Six names were absent from this pinned Git font tree: Edu NSW ACT Cursive; Edu NSW ACT Hand Pre; Edu QLD Hand; Edu SA Hand; Edu VIC WA NT Hand; Edu VIC WA NT Hand Pre. They are not assigned invented raw paths. All 2,068 Google repository family directories with actual TTF/OTF/TTC/OTC files are included, including families absent from the web metadata.

## License boundaries

Directory classification is provisional: 2,092 OFL, 38 Apache 2.0, 5 Ubuntu Font Licence and 12 Unknown entries. The snapshot deliberately contains **no preclaimed SHA-256 fingerprints** and **no fabricated license text**. Verification requires the bytes subsequently fetched from the same fixed official revision.

Twelve directory entries have no applicable complete license document in this exact upstream tree and stay Unknown; downloads are withheld: six jsMath directories (`apache/jsmathcmbx10`, `apache/jsmathcmex10`, `apache/jsmathcmmi10`, `apache/jsmathcmr10`, `apache/jsmathcmsy10`, `apache/jsmathcmti10`), `ofl/kumaroneoutline`, `ofl/mplusrounded1c`, `ofl/playwritenzbasicguides`, `ofl/tinos`, and Noto CJK directories `android` and `google-fonts`. A sibling family's license is never borrowed to hide a missing document.

Downloads retrieve complete original applicable OFL/LICENSE/NOTICE documents first. Original license bytes are saved alongside untouched font bytes. Each font sidecar records its measured SHA-256, complete license text with document URLs and commit, acquisition time, and separate document hashes. The core license evaluator compares the actual scanned font's SHA-256, official provenance and complete recognized legal terms; a name match or `fsType` flag never establishes VerifiedOpen.

Only HTTPS with normal certificate validation is accepted. Exact raw download paths must bind to one of the five repositories above and its fixed commit. All redirects are refused. Path traversal, encoded separators, Windows device names, credentials, alternate ports, unexpected hosts and mutable branch downloads are rejected. Limits are 128 MiB per font, 1 GiB per family, 2 MiB per license document and 8 MiB total license documents. Requests use a 12-second connect timeout and 120-second overall timeout. Cancellation is checked before requests and between streamed reads; a stalled request remains bounded by its request timeout.

A successful download appears only after an atomic directory rename. Failed or cancelled transfers remove their temporary transaction; retry uses another unique transaction and retains prior successful downloads. Nothing in `font-sources` installs fonts or changes user/system font stores.

## Rebuilding and runtime refresh

From the workspace root, run:

```sh
python crates/font-sources/tools/build_catalog.py
python crates/font-sources/tools/build_catalog.py --refresh
```

The first command reuses locally cached official responses when available. `--refresh` reacquires public branch heads and Google metadata, while preserving immutable tree caches. The builder needs Python and curl, uses Windows certificate trust, and writes only the catalog resource and its own ignored response cache. No API key is required.

Runtime `refresh_catalog` checks Google's official current commit first. If unchanged, it skips the metadata and large tree responses and leaves the cache untouched. A changed Google commit triggers one metadata response plus one complete recursive tree response; a valid result atomically replaces the app-owned catalog cache. Failed, truncated or cancelled refreshes preserve the previous catalog. Chinese supplements remain at the bundled commits until the snapshot is rebuilt. Catalog refresh never downloads or installs font files.
