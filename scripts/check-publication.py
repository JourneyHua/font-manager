#!/usr/bin/env python3
"""Check the actual Git objects and ZIP bytes selected for publication."""
import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import zipfile

MANIFEST = '.public-files'
BUNDLE = 'assets/source-research.json'
PRIVATE = re.compile(r'(^|/)(?:\.git|\.local|\.private|node_modules|target|dist|__pycache__)(?:/|$)|(^|/)(?:AGENTS|CLAUDE|MEMORY|USER)\.md$|^docs/(?:research/|UX-REVIEW\.md$|VERIFICATION\.md$)|^design/icon-options/|\.(?:log|sqlite3?|db|bundle|pdb)$', re.I)
DIALOGUE = re.compile(r'(?m)^(?:<\|(?:im_start|im_end)\|>|\s*"role"\s*:\s*"(?:user|assistant|system)"\s*[,}]|(?:User|Assistant|Human):\s)')
PROFILE = re.compile(r'(?i)(?:[a-z]:[\\/]+Users[\\/]+(?!Public[\\/]|Default[\\/])[^\\/\s"<>]+[\\/]|/(?:home|Users)/[^/\s"<>]+/)')

class Rejected(Exception):
    pass

def git(*args, data=None):
    result = subprocess.run(['git', '--no-replace-objects', *args], input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if result.returncode:
        raise Rejected('Git could not read the requested index or complete history.')
    return result.stdout

def safe_path(path):
    parts = PurePosixPath(path).parts
    if not path or path.startswith('/') or any(c in path for c in '\\:*?[]') or any(ord(c) < 32 for c in path) or any(p in ('', '.', '..') for p in path.split('/')) or not parts:
        raise Rejected('Invalid publication path.')
    if PRIVATE.search(path):
        raise Rejected('Private or generated path is not publishable: ' + path)
    return path

def allowlist(raw):
    lines = raw.decode('utf-8-sig').splitlines()
    paths = [safe_path(line) for line in lines if line and not line.startswith('#')]
    if len(paths) != len(set(p.casefold() for p in paths)) or MANIFEST not in paths or BUNDLE not in paths:
        raise Rejected('Invalid or duplicate publication allowlist.')
    return set(paths)

def content_check(path, data):
    # These checks are tripwires, not a substitute for reviewing approved files.
    if path == BUNDLE:
        bundle = json.loads(data)
        if set(bundle) != {'schema_version', 'revision', 'trusted_domains', 'discovery', 'entries'} or bundle['schema_version'] != 1 or bundle['entries'] != []:
            raise Rejected('Personal source research must not be bundled.')
    texts = [data.decode('utf-8', errors='replace')]
    if b'\0' in data:
        texts.extend(data[offset:].decode('utf-16-le', errors='replace') for offset in (0, 1))
    if any(DIALOGUE.search(text) or PROFILE.search(text) for text in texts):
        raise Rejected('Conversation or personal profile path found in: ' + path)
    for value in (os.environ.get('USERPROFILE'), os.environ.get('HOME'), str(Path.cwd())):
        if not value or len(value) < 6:
            continue
        for needle in {value, value.replace('\\', '/'), value.replace('/', '\\')}:
            for encoding in ('utf-8', 'utf-16-le'):
                if needle.encode(encoding).lower() in data.lower():
                    raise Rejected('Local environment path found in: ' + path)

def blobs(ids):
    ordered = list(dict.fromkeys(ids))
    if not ordered:
        return {}
    raw = git('cat-file', '--batch', data=('\n'.join(ordered) + '\n').encode())
    result, cursor = {}, 0
    for oid in ordered:
        end = raw.index(b'\n', cursor)
        header = raw[cursor:end].split()
        if len(header) != 3 or header[1] != b'blob':
            raise Rejected('Expected a readable Git blob.')
        size = int(header[2])
        cursor = end + 1
        result[oid] = raw[cursor:cursor + size]
        cursor += size + 1
    return result

def entries(revision=None):
    result = {}
    raw = git('ls-tree', '-rz', '--full-tree', revision) if revision else git('ls-files', '--stage', '-z')
    for row in raw.split(b'\0'):
        if not row:
            continue
        meta, path = row.split(b'\t', 1)
        fields = meta.decode().split()
        mode, oid = (fields[0], fields[2]) if revision else (fields[0], fields[1])
        if mode not in ('100644', '100755') or (not revision and fields[2] != '0'):
            raise Rejected('Symlinks, submodules and unresolved entries are not publishable.')
        result[path.decode('utf-8')] = oid
    return result

def check_snapshot(items, reader, seen=None):
    if MANIFEST not in items:
        raise Rejected('Publication allowlist is missing; old history cannot be pushed.')
    approved = allowlist(reader(MANIFEST))
    if set(items) != approved:
        extra = sorted(set(items) - approved)
        missing = sorted(approved - set(items))
        raise Rejected('Allowlist mismatch. Unapproved: ' + ', '.join(extra[:8]) + '; missing: ' + ', '.join(missing[:8]))
    for path in sorted(items):
        safe_path(path)
        key = (path, items[path])
        if seen is None or key not in seen:
            content_check(path, reader(path))
            if seen is not None:
                seen.add(key)
    return len(items)

def check_index():
    items = entries()
    values = blobs(items.values())
    count = check_snapshot(items, lambda p: values[items[p]])
    print(f'Publication index passed: {count} approved files.')

def check_worktree():
    approved = allowlist(Path(MANIFEST).read_bytes())
    for path in approved:
        target = Path(path)
        linked = any(getattr(part.lstat(), 'st_file_attributes', 0) & 0x400 or part.is_symlink() for part in (target, *target.parents))
        if not target.is_file() or linked:
            raise Rejected('Missing or linked approved file: ' + path)
        content_check(path, target.read_bytes())
    print(f'Publication worktree passed: {len(approved)} approved files; other files are excluded.')

def check_history(tips):
    grafts = os.environ.get('GIT_GRAFT_FILE') or git('rev-parse', '--git-path', 'info/grafts').decode().strip()
    if Path(grafts).exists():
        raise Rejected('Local grafts must be removed before the complete history can be checked.')
    if git('rev-parse', '--is-shallow-repository').strip() == b'true':
        raise Rejected('Full history is required for the publication check.')
    resolved = [git('rev-parse', '--verify', tip + '^{commit}').decode().strip() for tip in tips]
    commits = git('rev-list', *resolved).decode().splitlines()
    seen, trees = set(), set()
    for commit in commits:
        content_check('commit message', git('show', '-s', '--format=%B', commit))
        tree = git('rev-parse', commit + '^{tree}').strip()
        if tree in trees:
            continue
        trees.add(tree)
        items = entries(commit)
        values = blobs(items.values())
        check_snapshot(items, lambda p: values[items[p]], seen)
    print(f'Publication history passed: {len(commits)} commits, {len(trees)} trees.')

def check_push():
    tips = []
    for line in sys.stdin:
        fields = line.split()
        if len(fields) != 4:
            raise Rejected('Invalid pre-push input.')
        local_ref, oid, remote_ref, _ = fields
        if set(oid) == {'0'}:
            continue
        if not remote_ref.startswith(('refs/heads/', 'refs/tags/')):
            raise Rejected('Only branches and release tags may be pushed.')
        target = oid
        while git('cat-file', '-t', target).strip() == b'tag':
            tag = git('cat-file', 'tag', target)
            content_check('tag message', tag)
            target = tag.splitlines()[0].split()[1].decode()
        tips.append(oid)
    if tips:
        check_history(tips)

def check_zip(filename):
    with zipfile.ZipFile(filename) as archive:
        entries = archive.infolist()
        if archive.comment or any(entry.comment or entry.extra for entry in entries):
            raise Rejected('ZIP comments and extra metadata are not part of the reviewed package.')
        for entry in entries:
            safe_path(entry.filename[:-1] if entry.is_dir() else entry.filename)
        files = [entry for entry in entries if not entry.is_dir()]
        roots = {entry.filename.split('/')[0] for entry in entries}
        if len(roots) != 1:
            raise Rejected('ZIP must have one product directory.')
        prefix = roots.pop() + '/'
        items = {}
        for entry in files:
            path = safe_path(entry.filename[len(prefix):])
            if path.casefold() in {p.casefold() for p in items} or (entry.external_attr >> 16) & 0o170000 == 0o120000:
                raise Rejected('Duplicate or linked ZIP entry.')
            items[path] = archive.read(entry)
        approved = allowlist(items[MANIFEST])
        # The local reviewed policy controls the package too.
        if approved != allowlist(Path(MANIFEST).read_bytes()):
            raise Rejected('ZIP allowlist differs from the reviewed source.')
        generated = {'FontManager.exe', 'PACKAGE-MANIFEST.json', 'SHA256SUMS.txt', 'third-party/dependencies.json', 'third-party/README.md', 'third-party/LICENSE-REVIEW.md'}
        dependencies = json.loads(items['third-party/dependencies.json'])
        for package in dependencies:
            for path in package['license_files']:
                if not path.startswith('licenses/'):
                    raise Rejected('Dependency file is outside the license directory.')
                generated.add(safe_path('third-party/' + path))
        if set(items) != approved | generated:
            raise Rejected('ZIP contains unapproved files or omits required files.')
        sums = {}
        for line in items['SHA256SUMS.txt'].decode().splitlines():
            digest, path = line.split('  ', 1)
            if path in sums or not re.fullmatch('[0-9a-f]{64}', digest):
                raise Rejected('Invalid package checksum list.')
            sums[safe_path(path)] = digest
        if set(sums) != set(items) - {'SHA256SUMS.txt'}:
            raise Rejected('Package checksum coverage mismatch.')
        for path, data in items.items():
            if path in approved and data != Path(path).read_bytes():
                raise Rejected('ZIP source differs from reviewed worktree: ' + path)
            content_check(path, data)
            if path in sums and hashlib.sha256(data).hexdigest() != sums[path]:
                raise Rejected('Package checksum mismatch: ' + path)
        manifest = json.loads(items['PACKAGE-MANIFEST.json'])
        if manifest['executable_sha256'] != hashlib.sha256(items['FontManager.exe']).hexdigest():
            raise Rejected('Executable does not match package manifest.')
        print(f'Publication ZIP passed: {len(items)} files; hashes and content checked.')

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--staged', action='store_true')
    mode.add_argument('--worktree', action='store_true')
    mode.add_argument('--history', nargs='+')
    mode.add_argument('--pre-push', action='store_true')
    mode.add_argument('--zip')
    args = parser.parse_args()
    if args.staged:
        check_index()
    elif args.worktree:
        check_worktree()
    elif args.history:
        check_history(args.history)
    elif args.pre_push:
        check_push()
    else:
        check_zip(args.zip)

if __name__ == '__main__':
    try:
        main()
    except (Rejected, ValueError, KeyError, OSError, zipfile.BadZipFile) as error:
        print('PUBLICATION BLOCKED: ' + str(error), file=sys.stderr)
        sys.exit(1)
