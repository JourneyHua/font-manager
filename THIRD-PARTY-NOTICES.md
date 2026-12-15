# Third-Party Notices

FontManager 3.0 original source code and documentation are licensed under the MIT License (see [LICENSE](LICENSE)).

This project depends on open-source Rust crates resolved in [Cargo.lock](Cargo.lock), including:

- **iced** (`0.14`) — MIT License — native Rust GUI framework (`https://iced.rs`)
- **rusqlite** (`0.37`, bundled SQLite) — MIT License / SQLite Public Domain
- **rustybuzz** (`0.20`) & **ttf-parser** (`0.25`) — MIT / Apache-2.0 — OpenType shaping and parsing
- **ab_glyph_rasterizer** (`0.1`) — Apache-2.0 — software outline rasterizer fallback
- **windows** (`0.58`) & **windows-sys** (`0.61`) — MIT / Apache-2.0 — Windows DirectWrite, Direct2D, WIC, and GDI bindings
- **reqwest** (`0.12`), **tokio** (`1`), **flate2** (`1`), **sha2** (`0.10`), **serde** (`1`), **anyhow** (`1`), **chrono** (`0.4`), **rfd** (`0.15`), **open** (`5`) — MIT / Apache-2.0
- **tray-icon**, **muda**, **image**, **memmap2**, **unicode-segmentation**, **winreg**, **uuid** and **url** — see the resolved versions and individual terms in the portable archive's `third-party/dependencies.json` and `third-party/licenses/`.

Build the Windows dependency inventory with `python tools/package.py`. `third-party/LICENSE-REVIEW.md` records the shared and standard license texts used when a crate omits its own copy.

## Font Licenses

FontManager distributes metadata, public references and file digests. No font binaries are included. The current catalog is `assets/catalog-v3.json.gz`. The v2 snapshot is retained for older clients. The [source directory](docs/SOURCES.md) describes upstream links, licensing references, versioned files, archives and verification procedures. Names and marks belong to their respective owners.

Fonts downloaded or managed through FontManager remain governed by their respective upstream licenses (e.g., SIL Open Font License 1.1, Apache License 2.0, Ubuntu Font Licence 1.0, or vendor commercial terms). Using FontManager never changes or replaces any font's license.
