#!/usr/bin/env python3
"""Offline CI builder for FontManager 2.0 compressed SHA-256 catalog snapshot.

First-principles design:
  - Converts all 2,147 official families (4,382 font files) from v1's pinned
    assets/catalog-official.json + curated Chinese commercial-free sources.
  - Precomputes SHA-256 fingerprints ONCE in offline CI with concurrent workers
    and a persistent resumable cache (v2/tools/.sha256-cache.json).
  - Emits a compact gzip-9 snapshot (v2/assets/catalog-v2.json.gz) so the
    desktop app embeds ~300 KB instead of ~10 MB of duplicate raw JSON and
    verifies local fonts offline in O(1) time.

Usage examples:
  python v2/tools/build_v2_index.py                      # convert + apply cached hashes
  python v2/tools/build_v2_index.py --hash-mode cjk      # hash all CJK official fonts
  python v2/tools/build_v2_index.py --hash-mode all      # hash all 4,382 official fonts
  python v2/tools/build_v2_index.py --hash-mode cjk --limit 20 --workers 8
"""
from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import gzip
import hashlib
import json
import pathlib
import sys
import urllib.error
import urllib.request

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
V1_CATALOG = REPO_ROOT / "assets" / "catalog-official.json"
CURATED_PATH = REPO_ROOT / "v2" / "assets" / "curated-sources.json"
CACHE_PATH = REPO_ROOT / "v2" / "tools" / ".sha256-cache.json"
OUT_GZ = REPO_ROOT / "v2" / "assets" / "catalog-v2.json.gz"
OUT_JSON = REPO_ROOT / "v2" / "assets" / "catalog-v2.json"

LICENSE_MAP = {
    "OfL": ("Ofl", "SIL Open Font License 1.1 · 允许免费商用、嵌入与再分发（保留版权声明，不可单独售卖字体文件）"),
    "Apache2": ("Apache2", "Apache License 2.0 · 允许免费商用、修改与再分发（保留许可与 NOTICE）"),
    "Ufl": ("Ufl", "Ubuntu Font Licence 1.0 · 允许免费商用与再分发（遵守命名与同协议要求）"),
    "FreeCommercial": ("FreeCommercial", "官方免费商用授权 · 请核对发行方最新许可条款"),
    "Proprietary": ("Proprietary", "专有/商业许可 · 需单独取得商业授权"),
    "Unknown": ("Unknown", "上游固定修订缺少完整许可文档，保持待核实"),
}


def provider_from_source(source_url: str, designer: str) -> str:
    if designer and designer.strip():
        return designer.strip()
    if "github.com/google/fonts" in source_url:
        return "Google Fonts"
    if "github.com/notofonts/noto-cjk" in source_url:
        return "Google Noto CJK"
    if "github.com/adobe-fonts/source-han" in source_url:
        return "Adobe / Google"
    if "github.com/lxgw/LxgwWenKai" in source_url:
        return "LXGW"
    return "Official"


def sha256_url(url: str, timeout: int = 45) -> str:
    req = urllib.request.Request(
        url,
        headers={"User-Agent": "FontManager2-IndexBuilder/2.0 (offline-ci)"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        h = hashlib.sha256()
        while chunk := resp.read(65536):
            h.update(chunk)
        return h.hexdigest()


def load_cache() -> dict[str, str]:
    if CACHE_PATH.is_file():
        try:
            data = json.loads(CACHE_PATH.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                return {k: v for k, v in data.items() if isinstance(v, str) and len(v) == 64}
        except Exception:
            pass
    return {}


def save_cache(cache: dict[str, str]) -> None:
    CACHE_PATH.parent.mkdir(parents=True, exist_ok=True)
    tmp = CACHE_PATH.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(cache, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    tmp.replace(CACHE_PATH)


def build_families(cache: dict[str, str]) -> list[dict]:
    curated_raw = json.loads(CURATED_PATH.read_text(encoding="utf-8"))
    alias_enrichments: dict[str, list[str]] = curated_raw.get("alias_enrichments", {})
    families: list[dict] = []
    seen_ids: set[str] = set()

    # 1. Start with curated Chinese free-commercial / open-source families
    for fam in curated_raw.get("families", []):
        seen_ids.add(fam["id"])
        for f in fam.get("files", []):
            url = f.get("download_url", "")
            if not f.get("sha256") and url in cache:
                f["sha256"] = cache[url]
        families.append(fam)

    # 2. Import all 2,147 pinned official families from v1 catalog
    if V1_CATALOG.is_file():
        v1 = json.loads(V1_CATALOG.read_text(encoding="utf-8"))
        for fam in v1.get("families", []):
            fid = fam["id"]
            if fid in seen_ids:
                continue
            seen_ids.add(fid)

            v1_kind = fam.get("license_kind", "Unknown")
            license_kind, license_summary = LICENSE_MAP.get(v1_kind, LICENSE_MAP["Unknown"])
            subsets = fam.get("subsets", [])
            name = fam.get("name", fid)
            is_cjk = any(s.startswith("chinese") or s in ("japanese", "korean") for s in subsets)

            aliases: list[str] = []
            for prefix, extra_aliases in alias_enrichments.items():
                if name.lower().startswith(prefix.lower()):
                    for a in extra_aliases:
                        if a not in aliases and a.lower() != name.lower():
                            aliases.append(a)

            files_out = []
            for f in fam.get("files", []):
                url = f.get("download_url", "")
                digest = (f.get("sha256") or "").strip().lower()
                if len(digest) != 64 and url in cache:
                    digest = cache[url]
                # Never mark Unknown-license files with a verified hash
                if license_kind == "Unknown":
                    digest = ""
                files_out.append(
                    {
                        "style": f.get("style", "Regular"),
                        "path": f.get("path", ""),
                        "download_url": url,
                        "sha256": digest,
                    }
                )

            families.append(
                {
                    "id": fid,
                    "name": name,
                    "aliases": aliases,
                    "provider": provider_from_source(
                        fam.get("source_url", ""), fam.get("designer", "")
                    ),
                    "category": fam.get("category", "sans-serif"),
                    "is_cjk": is_cjk,
                    "license_kind": license_kind,
                    "license_summary": license_summary,
                    "license_url": fam.get("license_url", ""),
                    "source_url": fam.get("source_url", ""),
                    "files": files_out,
                }
            )

    return families


def hash_missing(
    families: list[dict],
    cache: dict[str, str],
    mode: str,
    workers: int,
    limit: int | None,
) -> tuple[int, int]:
    if mode == "none":
        return 0, 0

    targets: list[tuple[dict, dict]] = []
    for fam in families:
        if fam["license_kind"] == "Unknown":
            continue
        if mode == "cjk" and not fam.get("is_cjk"):
            continue
        for f in fam.get("files", []):
            url = f.get("download_url", "")
            if url.startswith("https://") and len(f.get("sha256", "")) != 64:
                targets.append((fam, f))

    if limit is not None:
        targets = targets[:limit]

    if not targets:
        print("No uncached files to hash for mode:", mode)
        return 0, 0

    print(f"Hashing {len(targets)} official font files with {workers} workers (mode={mode})...")
    ok = 0
    failed = 0

    def work(item: tuple[dict, dict]) -> tuple[dict, str | None, str | None]:
        _, file_obj = item
        url = file_obj["download_url"]
        try:
            return file_obj, sha256_url(url), None
        except Exception as exc:
            return file_obj, None, str(exc)

    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        futures = [pool.submit(work, item) for item in targets]
        for idx, fut in enumerate(concurrent.futures.as_completed(futures), 1):
            file_obj, digest, err = fut.result()
            if digest:
                file_obj["sha256"] = digest
                cache[file_obj["download_url"]] = digest
                ok += 1
            else:
                failed += 1
                print(f"  [WARN] {file_obj['path']}: {err}", file=sys.stderr)
            if idx % 20 == 0 or idx == len(targets):
                save_cache(cache)
                print(f"  Progress: {idx}/{len(targets)} (ok={ok}, failed={failed})", flush=True)

    return ok, failed


def main() -> int:
    parser = argparse.ArgumentParser(description="Build FontManager 2.0 compressed SHA-256 catalog")
    parser.add_argument(
        "--hash-mode",
        choices=["none", "cjk", "all"],
        default="none",
        help="Which uncached official fonts to hash over HTTPS (default: none)",
    )
    parser.add_argument("--workers", type=int, default=8, help="Concurrent HTTP workers")
    parser.add_argument("--limit", type=int, default=None, help="Max files to hash in this run")
    parser.add_argument(
        "--write-json",
        action="store_true",
        help="Also write uncompressed catalog-v2.json for inspection",
    )
    args = parser.parse_args()

    cache = load_cache()
    families = build_families(cache)
    newly_hashed, failed = hash_missing(families, cache, args.hash_mode, args.workers, args.limit)

    now = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    snapshot = {
        "schema_version": 2,
        "generated_at": now,
        "snapshot_id": f"v2-{dt.datetime.now(dt.timezone.utc).strftime('%Y%m%d')}",
        "families": families,
    }

    raw_bytes = json.dumps(snapshot, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    gz_bytes = gzip.compress(raw_bytes, compresslevel=9, mtime=0)

    OUT_GZ.parent.mkdir(parents=True, exist_ok=True)
    OUT_GZ.write_bytes(gz_bytes)
    if args.write_json:
        OUT_JSON.write_bytes(raw_bytes)

    total_files = sum(len(f["files"]) for f in families)
    hashed_files = sum(
        1 for f in families for fi in f["files"] if len(fi.get("sha256", "")) == 64
    )
    ratio = (1.0 - len(gz_bytes) / max(len(raw_bytes), 1)) * 100.0

    print(
        f"Built {OUT_GZ.relative_to(REPO_ROOT)}:\n"
        f"  Families:     {len(families)}\n"
        f"  Font files:   {total_files} (SHA-256 hashed: {hashed_files}, newly hashed: {newly_hashed}, failed: {failed})\n"
        f"  Uncompressed: {len(raw_bytes):,} bytes\n"
        f"  Gzip-9 size:  {len(gz_bytes):,} bytes ({ratio:.1f}% smaller)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
