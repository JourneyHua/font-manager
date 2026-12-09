"""Build the bundled catalog from official, public, keyless endpoints.

Only changes assets/catalog*. Runtime refresh uses the same Google tree strategy.
The snapshot contains no claimed SHA-256 hashes: these are measured at download.
"""
from __future__ import annotations
import concurrent.futures
import datetime as dt
import json
import argparse
from pathlib import Path
import re
import subprocess
import time
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[3]
CACHE = Path(__file__).resolve().parents[1] / '.catalog-cache'
CACHE.mkdir(exist_ok=True)
REPOS = [('google/fonts', 'main'), ('notofonts/noto-cjk', 'main'),
         ('adobe-fonts/source-han-sans', 'release'), ('adobe-fonts/source-han-serif', 'release'),
         ('lxgw/LxgwWenKai', 'main')]

REFRESH = False

def fetch(url, cache_name, limit=40 * 1024 * 1024):
    dest = CACHE / cache_name
    if dest.exists() and not (REFRESH and (cache_name.endswith('-head.json') or cache_name == 'google-metadata.json')):
        return json.loads(dest.read_text('utf-8'))
    for attempt in range(3):
        try:
            # curl uses the Windows certificate store; TLS checks remain enabled.
            process = subprocess.run(['curl', '--silent', '--show-error', '--fail', '--max-time', '90', '--proto', '=https', '--max-redirs', '0', '--user-agent', 'FontManager-catalog-builder/0.1', url], capture_output=True, check=True)
            raw = process.stdout
            if len(raw) > limit:
                raise ValueError('Response exceeds bound')
            text = raw.decode('utf-8')
            if text.startswith(")]}'"):
                text = text.split('\n', 1)[1]
            value = json.loads(text)
            dest.write_text(json.dumps(value, ensure_ascii=False), 'utf-8')
            return value
        except Exception:
            if attempt == 2:
                raise
            time.sleep(2)

def normalize(name):
    return ''.join(c.lower() for c in name if c.isalnum())

def raw_url(repo, revision, path):
    return 'https://raw.githubusercontent.com/' + repo + '/' + revision + '/' + quote(path, safe='/')

def license_path(path):
    name = path.rsplit('/', 1)[-1].upper()
    return name in ('OFL.TXT', 'OFL', 'LICENSE', 'LICENSE.TXT', 'LICENSE.MD', 'LICENCE', 'LICENCE.TXT', 'NOTICE', 'NOTICE.TXT', 'UFL.TXT') or name.startswith('LICENSE-')

def repo_data(pair):
    repo, branch = pair
    head = fetch('https://api.github.com/repos/' + repo + '/commits/' + branch, repo.replace('/', '-') + '-' + branch + '-head.json')
    revision = head['sha']
    tree = fetch('https://api.github.com/repos/' + repo + '/git/trees/' + revision + '?recursive=1', repo.replace('/', '-') + '-' + revision + '.json')
    if tree.get('truncated'):
        raise ValueError('Truncated upstream tree: ' + repo)
    return repo, revision, head['commit']['committer']['date'], [entry['path'] for entry in tree['tree'] if entry['type'] == 'blob']

def main():
    global REFRESH
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--refresh', action='store_true', help='Refresh official heads and metadata; immutable tree responses remain cached')
    REFRESH = parser.parse_args().refresh
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        futures = [pool.submit(repo_data, p) for p in REPOS]
        metadata = fetch('https://fonts.google.com/metadata/fonts', 'google-metadata.json', 16 * 1024 * 1024)
        data = [f.result() for f in futures]
    families = []
    documents = {}
    provenance = []
    meta = {normalize(v['family']): v for v in metadata['familyMetadataList']}
    for repo, revision, date, paths in data:
        provenance.append({'repository': repo, 'commit': revision, 'committed_at': date, 'tree_url': 'https://api.github.com/repos/' + repo + '/git/trees/' + revision + '?recursive=1'})
        if repo == 'google/fonts':
            groups = {}
            for path in paths:
                parts = path.split('/')
                if len(parts) >= 3 and parts[0] in ('ofl', 'apache', 'ufl') and path.lower().endswith(('.ttf', '.otf', '.ttc', '.otc')):
                    groups.setdefault('/'.join(parts[:2]), []).append(path)
            for directory, font_paths in sorted(groups.items()):
                entry = meta.get(normalize(directory.split('/')[1]), {})
                # Names from the official font filenames are a fallback for families missing in the web API.
                name = entry.get('family') or re.sub(r'(?<=[a-z])(?=[A-Z])', ' ', font_paths[0].split('/')[-1].split('-')[0].split('[')[0])
                kind = {'ofl': 'OfL', 'apache': 'Apache2', 'ufl': 'Ufl'}[directory.split('/')[0]]
                docs = sorted(p for p in paths if p.startswith(directory + '/') and license_path(p))
                primary = next((p for p in docs if p.rsplit('/', 1)[-1].upper() == {'OfL': 'OFL.TXT', 'Apache2': 'LICENSE.TXT', 'Ufl': 'LICENCE.TXT'}[kind]), None)
                primary = primary or next((p for p in docs if 'NOTICE' not in p.upper()), None)
                if not primary:
                    # Preserve every real family, but never pretend missing license text is verified.
                    kind = 'Unknown'
                fid = 'google-fonts:' + directory
                families.append({'id': fid, 'name': name, 'category': entry.get('category', 'unknown'), 'designer': entry.get('designer', ''), 'subsets': entry.get('subsets', []), 'source_url': 'https://github.com/' + repo + '/tree/' + revision + '/' + directory, 'license_kind': kind, 'license_url': raw_url(repo, revision, primary) if primary else '', 'license_text': None, 'files': [{'path': p, 'download_url': raw_url(repo, revision, p), 'style': p.rsplit('/', 1)[-1].rsplit('.', 1)[0], 'sha256': None} for p in sorted(font_paths)], 'commit': revision, 'updated_at': date})
                documents[fid] = [{'path': p, 'url': raw_url(repo, revision, p)} for p in docs]
        else:
            font_paths = [p for p in paths if p.lower().endswith(('.ttf', '.otf', '.ttc', '.otc'))]
            root_docs = [p for p in paths if license_path(p) and p.count('/') <= 1]
            if not font_paths or not root_docs:
                raise ValueError('Missing fonts or license in official repository: ' + repo)
            # Each official language/format directory is independently downloadable.
            groups = {}
            for path in font_paths:
                groups.setdefault(path.rsplit('/', 1)[0] if '/' in path else '', []).append(path)
            base = {'notofonts/noto-cjk': 'Noto CJK', 'adobe-fonts/source-han-sans': 'Source Han Sans 思源黑体', 'adobe-fonts/source-han-serif': 'Source Han Serif 思源宋体', 'lxgw/LxgwWenKai': 'LXGW WenKai 霞鹜文楷'}[repo]
            for directory, group in sorted(groups.items()):
                fid = repo + ':' + directory
                # License must be at this directory or an ancestor, never a sibling language/family.
                docs = sorted(p for p in paths if license_path(p) and (('/' not in p) or directory == p.rsplit('/', 1)[0] or directory.startswith(p.rsplit('/', 1)[0] + '/')))
                preferred = sorted(docs, key=lambda p: (-p.count('/'), p))
                primary = next((p for p in preferred if p.upper().endswith('OFL.TXT')), None) or next((p for p in preferred if 'LICENSE' in p.upper()), preferred[0] if preferred else None)
                label = directory.replace('/', ' · ')
                families.append({'id': fid, 'name': base + (' — ' + label if label else ''), 'category': 'serif' if 'serif' in repo or 'WenKai' in repo else 'sans-serif', 'designer': 'LXGW' if 'lxgw' in repo else 'Adobe / Google', 'subsets': ['chinese-simplified', 'chinese-traditional'], 'source_url': 'https://github.com/' + repo + '/tree/' + revision + ('/' + quote(directory, safe='/') if directory else ''), 'license_kind': 'OfL' if primary else 'Unknown', 'license_url': raw_url(repo, revision, primary) if primary else '', 'license_text': None, 'files': [{'path': p, 'download_url': raw_url(repo, revision, p), 'style': p.rsplit('/', 1)[-1].rsplit('.', 1)[0], 'sha256': None} for p in sorted(group)], 'commit': revision, 'updated_at': date})
                documents[fid] = [{'path': p, 'url': raw_url(repo, revision, p)} for p in docs]
    result = {'schema_version': 1, 'generated_at': dt.datetime.now(dt.timezone.utc).isoformat(), 'repositories': provenance, 'families': sorted(families, key=lambda f: f['name'].casefold()), 'license_documents': documents}
    dest = ROOT / 'assets' / 'catalog-official.json'
    dest.parent.mkdir(exist_ok=True)
    dest.write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n', 'utf-8')
    print(json.dumps({'families': len(families), 'files': sum(len(f['files']) for f in families), 'web_metadata_families': len(meta), 'repositories': provenance, 'snapshot': str(dest)}, ensure_ascii=False, indent=2))

if __name__ == '__main__':
    main()
