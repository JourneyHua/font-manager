"""Fetch and audit complete pinned official license documents, without installing fonts.

Only exact, explicitly reviewed complete UTF-8 documents may enter the shipped digest
manifest. Raw upstream bytes and the detailed inspection report remain under
.local/license-review, outside the packaged assets. Never infer permission from an
official URL, a filename, a copyright heading, or a known terms substring alone.
"""
from __future__ import annotations

import argparse
import concurrent.futures
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import threading
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[3]
CATALOG = ROOT / "assets/catalog-official.json"
OUTPUT = ROOT / "assets/license-documents-reviewed.json"
CACHE = ROOT / ".local/license-review"
MAX_DOCUMENT = 2 * 1024 * 1024
REPOSITORIES = frozenset(("google/fonts", "notofonts/noto-cjk",
    "adobe-fonts/source-han-sans", "adobe-fonts/source-han-serif", "lxgw/LxgwWenKai"))
# Rust char::is_whitespace follows Unicode White_Space. Python str.isspace also
# includes U+001C..001F, so do not use Python strip/split for digest semantics.
RUST_WHITESPACE = "\t\n\v\f\r \u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000"
CANONICAL = (
    ("OfL", "silopenfontlicenseversion1.1", "preamblethegoalsoftheopenfontlicense",
     "otherdealingsinthefontsoftware.", "ee324dbd3eb5799cd0eaf00ed86bbffc5b1d3eb1044100260b8b9b420fe64e9d"),
    ("Apache2", "apachelicenseversion2.0", "termsandconditionsforuse,reproduction,anddistribution",
     "endoftermsandconditions", "d47178ca431605fdd919e3aa37b079e6dc3272ec65ac5ba0b18a574236e65233"),
    ("Ufl", "ubuntufontlicenceversion1.0", "preamblethislicenceallowsthelicensedfonts",
     "otherdealingsinthefontsoftware.", "c13fc1a8246961d82bac742df0a653fada3c6ad623f908c66fd29a63ba41b66e"),
)
APACHE_APPENDIX_SHA256 = "ca10e7b2b836b775a963e09836d622ca2beeba98d40b00c3bb2f941c968cf619"


def sha256(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


def trimmed(text: str) -> str:
    return text.strip(RUST_WHITESPACE)


def legal_key(text: str) -> str:
    return "".join(chr(ord(ch) + 32) if "A" <= ch <= "Z" else ch
                   for ch in text if ch not in RUST_WHITESPACE)


def official_location(url: str) -> tuple[str, str, str]:
    parsed = urlsplit(url)
    if (parsed.scheme != "https" or parsed.netloc != "raw.githubusercontent.com"
            or parsed.username or parsed.password or parsed.query or parsed.fragment):
        raise ValueError("Not an exact HTTPS raw.githubusercontent.com document URL")
    parts = parsed.path.removeprefix("/").split("/")
    if len(parts) < 4 or "/".join(parts[:2]) not in REPOSITORIES or not re.fullmatch(r"[0-9a-f]{40}", parts[2]):
        raise ValueError("Untrusted repository or non-pinned revision")
    decoded = [unquote(part, errors="strict") for part in parts[3:]]
    if any(not part or part in (".", "..") or any(ch in part for ch in "/\\:\x00") for part in decoded):
        raise ValueError("Unsafe document path")
    return "/".join(parts[:2]), parts[2], "/".join(decoded)


def catalog_documents(catalog: dict) -> list[dict]:
    documents: dict[str, dict] = {}
    families = {family["id"]: family for family in catalog["families"]}
    for family_id, entries in catalog["license_documents"].items():
        family = families[family_id]
        for entry in entries:
            repo, revision, path = official_location(entry["url"])
            if path != entry["path"] or revision != family["commit"]:
                raise ValueError("Catalog path or family revision mismatch: " + entry["url"])
            document = documents.setdefault(entry["url"], {"url": entry["url"], "repository": repo,
                "revision": revision, "path": path, "families": [], "catalog_kinds": []})
            document["families"].append(family_id)
            if family["license_kind"] not in document["catalog_kinds"]:
                document["catalog_kinds"].append(family["license_kind"])
    return sorted(documents.values(), key=lambda document: document["url"])


def fetch(document: dict, offline: bool) -> tuple[dict, bytes | None, str | None]:
    url = document["url"]
    official_location(url)
    destination = CACHE / (sha256(url.encode("utf-8")) + ".bin")
    if destination.exists():
        raw = destination.read_bytes()
        if len(raw) <= MAX_DOCUMENT:
            return document, raw, None
        return document, None, "Cached response exceeds size bound"
    if offline:
        return document, None, "Document absent from cache in --offline mode"
    partial = destination.with_suffix(".partial-" + str(threading.get_ident()))
    last_error = "Unknown transport failure"
    for attempt in range(3):
        try:
            process = subprocess.run(["curl", "--silent", "--show-error", "--fail",
                "--proto", "=https", "--max-redirs", "0", "--connect-timeout", "10",
                "--max-time", "75", "--max-filesize", str(MAX_DOCUMENT),
                "--user-agent", "FontManager-license-review/0.1", "--output", str(partial),
                "--write-out", "%{http_code}\n%{url_effective}", url],
                capture_output=True, check=True, timeout=80)
            response = process.stdout.decode("ascii").splitlines()
            if response != ["200", url]:
                raise ValueError("Response is not HTTP 200 at the exact requested URL: " + repr(response))
            raw = partial.read_bytes()
            if not raw or len(raw) > MAX_DOCUMENT:
                raise ValueError("Empty or oversized document")
            raw.decode("utf-8", errors="strict")
            os.replace(partial, destination)
            return document, raw, None
        except Exception as error:
            last_error = str(error)
            if isinstance(error, subprocess.CalledProcessError):
                last_error += ": " + error.stderr.decode("utf-8", errors="replace")[-600:]
        finally:
            partial.unlink(missing_ok=True)
    return document, None, last_error


def body_parts(text: str) -> dict:
    key_chars = []
    offsets = []
    for index, ch in enumerate(text):
        if ch not in RUST_WHITESPACE:
            key_chars.append(chr(ord(ch) + 32) if "A" <= ch <= "Z" else ch)
            offsets.append(index)
    key = "".join(key_chars)
    found = []
    shaped_but_changed = []
    for kind, title, first, last, expected in CANONICAL:
        if title not in key:
            continue
        start = key.find(first)
        if start < 0:
            continue
        end = key.find(last, start)
        if end < 0:
            continue
        end += len(last)
        actual = sha256(key[start:end].encode("utf-8"))
        if actual == expected:
            found.append({"kind": kind, "body_sha256": actual,
                "prefix": text[:offsets[start]], "suffix": text[offsets[end - 1] + 1:]})
        else:
            shaped_but_changed.append({"kind": kind, "body_sha256": actual})
    if len(found) != 1:
        return {"body_result": "multiple-standard-licenses" if len(found) > 1 else
                "changed-standard-body" if shaped_but_changed else "no-complete-standard-body",
                "changed_bodies": shaped_but_changed, "prefix": text, "suffix": ""}
    return {"body_result": "canonical", **found[0]}


def audit(document: dict, raw: bytes | None, error: str | None) -> dict:
    if error or raw is None:
        return {**document, "body_result": "fetch-error", "error": error}
    try:
        text = raw.decode("utf-8", errors="strict")
    except UnicodeDecodeError as error:
        return {**document, "body_result": "invalid-utf8", "error": str(error), "sha256_raw": sha256(raw)}
    parts = body_parts(text)
    exterior = {"kind": parts.get("kind"), "prefix": trimmed(parts["prefix"]), "suffix": trimmed(parts["suffix"])}
    return {**document, "bytes": len(raw), "sha256_raw": sha256(raw),
            "sha256_trimmed": sha256(trimmed(text).encode("utf-8")), **parts,
            "header_group": sha256(json.dumps(exterior, ensure_ascii=False, sort_keys=True).encode("utf-8"))}


def decision_source(path: Path | None, catalog_hash: str) -> dict:
    if path is None:
        path = OUTPUT if OUTPUT.exists() else CACHE / "decisions.json"
    source = json.loads(path.read_text(encoding="utf-8"))
    if source.get("schema_version") != 1 or source.get("catalog_sha256") != catalog_hash:
        raise ValueError("Review decisions belong to a different catalog revision: " + str(path))
    groups = source.get("header_groups", {})
    if isinstance(groups, list):
        groups = {group["id"]: group for group in groups}
    if not isinstance(groups, dict):
        raise ValueError("Review header_groups must be a map or an id-keyed array")
    for identity, group in groups.items():
        exterior = {"kind": group.get("kind"), "prefix": trimmed(group["prefix"]),
                    "suffix": trimmed(group["suffix"])}
        digest = sha256(json.dumps(exterior, ensure_ascii=False, sort_keys=True).encode("utf-8"))
        if digest != identity or group.get("decision") not in ("approved", "excluded"):
            raise ValueError("Review decision does not bind the exact header group: " + identity)
        if not group.get("note"):
            raise ValueError("Review decision lacks a substantive review note: " + identity)
        for binding in group.get("approved_documents", []):
            official_location(binding["url"])
            if not re.fullmatch(r"[0-9a-f]{64}", binding["sha256_trimmed"]):
                raise ValueError("Invalid exact document approval digest: " + identity)
    return groups


def attribution_fields(prefix: str) -> tuple[list[str], list[str]]:
    # These fields are descriptive only. Admission uses the exact reviewed group,
    # complete body digest, suffix policy and whole-document SHA, never this parser.
    paragraphs = re.split(r"(?:\r?\n)[ \t]*(?:\r?\n)", prefix)
    copyrights = [trimmed(paragraph) for paragraph in paragraphs if "copyright" in paragraph.lower()]
    rfns = [trimmed(match.group(0)) for match in re.finditer(
        r"(?i)(?:with\s+(?:the\s+)?)?reserved font names?[^\r\n]*", prefix)]
    return copyrights, rfns


def reviewed_manifest(report: dict, catalog: dict, groups: dict) -> dict:
    expected_urls = {document["url"] for document in catalog_documents(catalog)}
    actual_urls = [document["url"] for document in report["documents"]]
    if len(set(actual_urls)) != len(actual_urls) or set(actual_urls) != expected_urls:
        raise ValueError("Inspection must cover every pinned document exactly once")
    unreviewed = {document["header_group"] for document in report["documents"]
                  if document["body_result"] == "canonical" and document["header_group"] not in groups}
    if unreviewed:
        raise ValueError(f"Explicit decisions required for {len(unreviewed)} new exterior groups")
    approved = []
    rejected = []
    indexed_groups = {}
    for result in report["documents"]:
        key = result.get("header_group")
        decision = groups.get(key)
        reason = None
        if result["body_result"] != "canonical":
            reason = result.get("error") or result["body_result"]
        elif result["kind"] not in result["catalog_kinds"]:
            reason = "Complete standard body kind conflicts with the pinned catalog declaration"
        elif result["kind"] == "Apache2":
            suffix_hash = sha256(legal_key(result["suffix"]).encode("utf-8"))
            if trimmed(result["suffix"]) and suffix_hash != APACHE_APPENDIX_SHA256:
                reason = "Nonstandard material after complete Apache terms"
        elif trimmed(result["suffix"]) and (not decision or decision.get("suffix_policy") != "copyright-attribution"):
            reason = "Additional text after complete standard license body was not reviewed as attribution-only"
        if reason is None and (not decision or decision["decision"] != "approved"):
            reason = decision["note"] if decision else "Header group has not been explicitly reviewed"
        if reason is None and decision.get("approved_documents"):
            binding = {"url": result["url"], "sha256_trimmed": result["sha256_trimmed"]}
            if binding not in decision["approved_documents"]:
                reason = "Full document bytes or URL differ from the explicitly reviewed exception"
        if key and result["body_result"] == "canonical":
            group = indexed_groups.setdefault(key, {"id": key, "kind": result.get("kind"),
                "prefix": result.get("prefix", ""), "suffix": result.get("suffix", ""),
                "decision": decision["decision"] if decision else "excluded",
                "note": decision["note"] if decision else reason,
                "document_count": 0, "documents": []})
            if decision and decision.get("suffix_policy"):
                group["suffix_policy"] = decision["suffix_policy"]
            if decision and decision.get("approved_documents"):
                group["approved_documents"] = decision["approved_documents"]
            group["document_count"] += 1
            group["documents"].append(result["url"])
        common = {field: result[field] for field in ("url", "repository", "revision", "path")}
        if reason:
            rejected.append({**common, "kind": result.get("kind"),
                "sha256_trimmed": result.get("sha256_trimmed"), "header_group": key,
                "body_result": result["body_result"], "reason": reason})
            continue
        attribution = result["prefix"]
        if decision.get("suffix_policy") == "copyright-attribution":
            attribution += "\n\n" + result["suffix"]
        copyrights, rfns = attribution_fields(attribution)
        approved.append({**common, "kind": result["kind"],
            "sha256_trimmed": result["sha256_trimmed"], "copyright": copyrights,
            "reserved_font_names": rfns, "header_group": key, "review": decision["note"]})
    approved_urls = {document["url"] for document in approved}
    covered = []
    for family in catalog["families"]:
        documents = catalog["license_documents"].get(family["id"], [])
        if documents and all(document["url"] in approved_urls for document in documents):
            covered.append(family["id"])
    by_kind = {}
    by_repository = {}
    for document in approved:
        by_kind[document["kind"]] = by_kind.get(document["kind"], 0) + 1
        repo = document["repository"]
        by_repository[repo] = by_repository.get(repo, 0) + 1
    return {"schema_version": 1, "generated_at": report["generated_at"],
        "catalog_sha256": report["catalog_sha256"],
        "hash_algorithm": "sha256(utf8(text.trim()))",
        "review_policy": "Exact pinned complete UTF-8 document; Rust Unicode White_Space trim only. Complete canonical terms and every exterior word reviewed. New documents, changed bytes, unknown grants, restrictions, notices, and unreviewed headers are not approved.",
        "canonical_bodies": {entry[0]: entry[4] for entry in CANONICAL},
        "documents": approved, "rejected": rejected,
        "header_groups": sorted(indexed_groups.values(), key=lambda group: group["id"]),
        "summary": {"catalog_families": len(catalog["families"]),
            "unique_document_urls": len(report["documents"]), "approved_documents": len(approved),
            "excluded_documents": len(rejected), "reviewed_header_groups": len(groups),
            "fully_covered_catalog_families": len(covered), "approved_by_kind": by_kind,
            "approved_by_repository": by_repository}}


def publish_manifest(manifest: dict) -> None:
    partial = OUTPUT.with_suffix(".partial")
    try:
        partial.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
                           encoding="utf-8", newline="\n")
        os.replace(partial, OUTPUT)
    finally:
        partial.unlink(missing_ok=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true", help="Use the exact raw byte cache only")
    parser.add_argument("--workers", type=int, default=8, choices=range(1, 9))
    parser.add_argument("--fetch-only", action="store_true", help="Write inspection report, never the shipped manifest")
    parser.add_argument("--decisions", type=Path, help="Explicit reviewed group decisions; default existing manifest or local decisions")
    args = parser.parse_args()
    CACHE.mkdir(parents=True, exist_ok=True)
    raw_catalog = CATALOG.read_bytes()
    catalog = json.loads(raw_catalog)
    documents = catalog_documents(catalog)
    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        futures = [pool.submit(fetch, document, args.offline) for document in documents]
        for future in concurrent.futures.as_completed(futures):
            results.append(audit(*future.result()))
            if len(results) % 100 == 0 or len(results) == len(documents):
                print(json.dumps({"completed": len(results), "total": len(documents),
                    "errors": sum(result["body_result"] == "fetch-error" for result in results)}), flush=True)
    results.sort(key=lambda document: document["url"])
    report = {"schema_version": 1, "generated_at": dt.datetime.now(dt.timezone.utc).isoformat(),
        "catalog_sha256": sha256(raw_catalog), "documents": results}
    report_path = CACHE / "inspection.json"
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")
    counts = {}
    for result in results:
        counts[result["body_result"]] = counts.get(result["body_result"], 0) + 1
    print(json.dumps({"documents": len(results), "body_results": counts,
        "header_groups": len({result.get("header_group") for result in results if "header_group" in result}),
        "report": str(report_path)}, ensure_ascii=False), flush=True)
    if not args.fetch_only:
        groups = decision_source(args.decisions, report["catalog_sha256"])
        manifest = reviewed_manifest(report, catalog, groups)
        publish_manifest(manifest)
        print(json.dumps({"output": str(OUTPUT), **manifest["summary"]}, ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
