#!/usr/bin/env python3
"""Rebuild the embedded FontManager directory from five pinned trees and curated references."""
from __future__ import annotations

import argparse
import concurrent.futures
import re
import urllib.parse
import gzip
import hashlib
import json
import pathlib
import sys
import urllib.error
import urllib.request

REPO_ROOT = pathlib.Path(__file__).resolve().parents[1]
CURATED_PATH = REPO_ROOT / "assets" / "curated-sources.json"
SOURCES = REPO_ROOT / "assets" / "sources.json.gz"
CACHE_PATH = REPO_ROOT / "tools" / ".sha256-cache.json"
OUT_GZ = REPO_ROOT / "assets" / "catalog-v3.json.gz"
OUT_JSON = REPO_ROOT / "assets" / "catalog-v3.json"

LICENSE_MAP = {
    "OfL": ("Ofl", "SIL Open Font License 1.1 · 允许免费商用、嵌入与再分发（保留版权声明，不可单独售卖字体文件）"),
    "Apache2": ("Apache2", "Apache License 2.0 · 允许免费商用、修改与再分发（保留许可与 NOTICE）"),
    "Ufl": ("Ufl", "Ubuntu Font Licence 1.0 · 允许免费商用与再分发（遵守命名与同协议要求）"),
    "FreeCommercial": ("FreeCommercial", "官方免费商用授权 · 请核对发行方最新许可条款"),
    "Proprietary": ("Proprietary", "专有/商业许可 · 需单独取得商业授权"),
    "Unknown": ("Unknown", "上游固定修订缺少完整许可文档，保持待核实"),
}


def validate_path(item, prefix):
    path = item['path']
    parts = path.split('/')
    if any(s in ('', '.', '..') or '\\' in s or ':' in s for s in parts):
        raise ValueError(path)
    url = item.get('download_url', item.get('url'))
    if not url.startswith(prefix) or urllib.parse.unquote(url[len(prefix):]) != path:
        raise ValueError(url)


def sha256_url(url: str, timeout: int = 45) -> str:
    req = urllib.request.Request(
        url,
        headers={"User-Agent": "FontManager-IndexBuilder/3.0"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = resp.read(128 * 1024 * 1024 + 1)
        if resp.geturl() != url or len(data) > 128 * 1024 * 1024 or data[:4] not in (b'OTTO', b'ttcf', b'\0\1\0\0'):
            raise ValueError('Unexpected font response')
        return hashlib.sha256(data).hexdigest()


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

    source = json.loads(gzip.decompress(SOURCES.read_bytes()))
    pins = {e['commit']:e['repository'] for e in source['repositories']}
    if set(pins.values()) != {'google/fonts', 'notofonts/noto-cjk', 'adobe-fonts/source-han-sans', 'adobe-fonts/source-han-serif', 'lxgw/LxgwWenKai'}:
        raise ValueError('Unexpected upstream repositories')
    for fam in source['families']:
        fid, commit = fam['id'], fam['commit']
        if fid in seen_ids or not re.fullmatch('[0-9a-f]{40}',commit):
            raise ValueError(fid)
        seen_ids.add(fid)
        repo = pins[commit]
        prefix = f'https://raw.githubusercontent.com/{repo}/{commit}/'
        if not fam['source_url'].startswith(f'https://github.com/{repo}/tree/{commit}'):
            raise ValueError(fam['source_url'])
        docs = source['license_documents'][fid]
        for doc in docs:
            validate_path(doc, prefix)
            if not re.fullmatch('[0-9a-f]{64}', doc['sha256_trimmed']):
                raise ValueError('Missing document fingerprint for ' + fid)
        kind, summary = LICENSE_MAP[fam['license_kind']]
        if any(not doc['reviewed'] for doc in docs):
            summary = '该修订含待单独核对的许可声明，请查看完整原文。'
        if kind != 'Unknown' and fam['license_url'] not in [d['url'] for d in docs]:
            raise ValueError('Missing license for ' + fid)
        for f in fam['files']:
            validate_path(f,prefix)
            digest = f['sha256'] or cache.get(f['download_url'],'')
            if digest and not re.fullmatch('[0-9a-f]{64}',digest):
                raise ValueError(fid)
            f['sha256'] = digest if kind != 'Unknown' else ''
        item = {k:fam[k] for k in ('id','name','aliases','provider','category','is_cjk','license_url','source_url','files')}
        item['aliases'] = list(dict.fromkeys([*fam['aliases'],*alias_enrichments.get(fam['name'],[])]))
        item.update(license_kind=kind, license_summary=summary,
                    documents=[d['url'] for d in docs],
                    document_hashes=[d['sha256_trimmed'] for d in docs],
                    reviewed=bool(docs) and all(d['reviewed'] for d in docs))
        families.append(item)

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
    parser = argparse.ArgumentParser(description="Build FontManager 3.0 catalog")
    parser.add_argument('--check',action='store_true')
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
        help="Also write uncompressed catalog-v3.json for inspection",
    )
    args = parser.parse_args()

    cache = load_cache() if args.hash_mode != 'none' else {}
    families = build_families(cache)
    newly_hashed, failed = hash_missing(families, cache, args.hash_mode, args.workers, args.limit)

    if failed:
        return 1
    provenance = json.loads((REPO_ROOT / 'assets/provenance.json').read_bytes())
    identity = hashlib.sha256(json.dumps([families, provenance],sort_keys=True).encode()).hexdigest()[:16]
    snapshot = {
        "schema_version": 3,
        "generated_at": provenance['checked'],
        "snapshot_id": f"v3-{identity}",
        "provenance": provenance,
        "families": families,
    }

    raw_bytes = json.dumps(snapshot, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    gz_bytes = gzip.compress(raw_bytes, compresslevel=9, mtime=0)

    OUT_GZ.parent.mkdir(parents=True, exist_ok=True)
    if args.check:
        if gzip.decompress(OUT_GZ.read_bytes()) != raw_bytes:
            raise ValueError('Catalog differs from pinned input')
    else:
        if newly_hashed or cache:
            source = json.loads(gzip.decompress(SOURCES.read_bytes()))
            updates = {f['id']:f['files'] for f in families}
            for f in source['families']:
                f['files'] = updates[f['id']]
            SOURCES.write_bytes(gzip.compress(json.dumps(source,ensure_ascii=False,separators=(',',':')).encode(),mtime=0))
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
