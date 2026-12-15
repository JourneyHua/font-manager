"""Check a public v3 source pack, optionally re-fetch an official release in memory."""
from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import re
from urllib.parse import urlsplit
from urllib.request import Request, urlopen
import zipfile

DEFAULT = Path(__file__).resolve().parents[1] / 'assets' / 'catalog-v3.json.gz'
LIMIT = 128 * 1024 * 1024


def check(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def valid_hash(text):
    return re.fullmatch(r'[a-f0-9]{64}', text) is not None


def public_url(text):
    u = urlsplit(text)
    check(u.scheme == 'https' and u.hostname and not u.username and not u.password,
          'Expected an HTTPS source')


def fetch(url):
    public_url(url)
    with urlopen(Request(url, headers={'User-Agent': 'FontManager-source-check/3'}), timeout=60) as r:
        public_url(r.geturl())
        raw = r.read(LIMIT + 1)
    check(0 < len(raw) <= LIMIT, 'Unexpected download size')
    return raw


def normalized_document(url):
    return digest(fetch(url).decode('utf-8').strip().encode('utf-8'))


def verify_release(release):
    if release.get('archive'):
        raw = fetch(release['url'])
        check(digest(raw) == release['archive'], 'Archive has changed')
        archive = zipfile.ZipFile(io.BytesIO(raw))
        names = {}
        for item in archive.infolist():
            name = item.filename
            if release.get('encoding') == 'cp932' and not item.flag_bits & 0x800:
                name = name.encode('cp437').decode('cp932')
            check(name not in names and item.file_size <= LIMIT, 'Unexpected ZIP entry')
            names[name] = item

        def read(name):
            return archive.read(names[name])
    else:
        def read(name):
            return fetch(release['url'] + name)
    if 'document_member' in release:
        actual = digest(read(release['document_member']))
    else:
        actual = normalized_document(release['license'])
    check(actual == release['document'], 'Terms have changed')
    for name, expected in release['files']:
        check(digest(read(name)) == expected, 'Font has changed: ' + name)
    print('Verified', release['label'], release['version'], len(release['files']))


def validate(pack):
    check(pack['schema_version'] == 3, 'Expected v3')
    directory, families = pack['provenance'], pack['families']
    check(set(directory) == {'checked', 'revision', 'channels', 'releases'}, 'Unexpected provenance data')
    identity = digest(json.dumps([families, directory], sort_keys=True).encode())[:16]
    check(pack['snapshot_id'] == 'v3-' + identity, 'Snapshot identity mismatch')
    hashes = set()
    for family in families:
        public_url(family['source_url'])
        check(len(family.get('documents', [])) == len(family.get('document_hashes', [])), 'Missing terms')
        for file in family['files']:
            if file.get('sha256'):
                check(valid_hash(file['sha256']), 'Invalid font digest')
                hashes.add(file['sha256'])
    for channel in directory['channels']:
        check(set(channel) <= {'label', 'source', 'terms', 'note', 'names', 'prefix', 'suffix', 'vendor', 'listing'},
              'Unexpected reference field')
        public_url(channel['source'])
        if channel.get('terms'):
            public_url(channel['terms'])
        for row in channel.get('listing', []):
            check(len(row) == 4 and '/' not in row[2] and '\\' not in row[2], 'Invalid public listing')
    for release in directory['releases']:
        check(set(release) <= {'source', 'url', 'version', 'date', 'label', 'archive', 'license', 'document',
                               'document_member', 'encoding', 'files'}, 'Unexpected release field')
        for key in ['source', 'url', 'license']:
            public_url(release[key])
        check(valid_hash(release['document']), 'Invalid terms digest')
        if release.get('archive'):
            check(valid_hash(release['archive']), 'Invalid archive digest')
        for name, expected in release['files']:
            check(valid_hash(expected) and not name.startswith('/') and not set(('', '.', '..')).intersection(name.split('/'))
                  and ':' not in name and '\\' not in name, 'Unexpected upstream file')
            hashes.add(expected)
    print(pack['snapshot_id'], 'channels', len(directory['channels']), 'releases', len(directory['releases']),
          'unique hashes', len(hashes))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('path', type=Path, default=DEFAULT, nargs='?')
    parser.add_argument('--sha256', help='Expected SHA-256 of the compressed source pack')
    parser.add_argument('--release', help='Fetch matching provenance releases by name or URL, e.g. FiraCode')
    parser.add_argument('--font', help='Check a local file against public hashes without uploading it', type=Path)
    args = parser.parse_args()
    data = args.path.read_bytes()
    if args.sha256:
        check(digest(data) == args.sha256.lower(), 'Download checksum mismatch')
    with gzip.GzipFile(fileobj=io.BytesIO(data)) as stream:
        raw = stream.read(32 * 1024 * 1024 + 1)
    check(len(raw) <= 32 * 1024 * 1024, 'Oversize source pack')
    pack = json.loads(raw)
    validate(pack)
    releases = pack['provenance']['releases']
    if args.font:
        sha = digest(args.font.read_bytes())
        hits = [(f['source_url'], x['path']) for f in pack['families'] for x in f['files'] if x.get('sha256') == sha]
        hits.extend((r['source'], name) for r in releases for name, h in r['files'] if h == sha)
        print(sha, hits if hits else 'No exact upstream match in this snapshot')
    if args.release:
        matches = [r for r in releases if args.release.casefold() in (r['label'] + ' ' + r['source']).casefold()]
        check(matches, 'No release matched')
        for release in matches:
            verify_release(release)


if __name__ == '__main__':
    main()
