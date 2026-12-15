"""Build a path-remapped portable Windows archive and verify its actual bytes."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / 'target' / 'portable'
OUTPUT = ROOT / 'dist'


def sha(data):
    return hashlib.sha256(data).hexdigest()


def json_bytes(value):
    return (json.dumps(value, ensure_ascii=False, indent=2) + '\n').encode()


def build():
    env = os.environ.copy()
    roots = [(ROOT, '/fontmanager'), (Path.home(), '/build'),
             (env.get('CARGO_HOME', Path.home() / '.cargo'), '/cargo'),
             (env.get('RUSTUP_HOME', Path.home() / '.rustup'), '/rust')]
    env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join(
        f'--remap-path-prefix={src}={dst}' for src, dst in roots)
    subprocess.run(['cargo', 'build', '--release', '--locked', '--target-dir', 'target/portable',
                    '-p', 'fm-app'], cwd=ROOT, env=env, check=True)
    return (TARGET / 'release' / 'FontManager.exe').read_bytes()


def licenses(files):
    metadata = json.loads(subprocess.check_output([
        'cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform',
        'x86_64-pc-windows-msvc'], cwd=ROOT))
    crates = [p for p in metadata['packages'] if p['source']]
    notices = []
    shared = {}
    for pkg in crates:
        name, version = pkg['name'], pkg['version']
        loc = Path(pkg['manifest_path']).parent
        terms = []
        for path in sorted(loc.iterdir()):
            if path.is_file() and path.name.lower().startswith(('license', 'licence', 'copyright', 'copying', 'notice')):
                dest = f'licenses/{name}-{version}/{path.name}'
                files['third-party/' + dest] = path.read_bytes()
                terms.append(dest)
        if name in ('anyhow', 'iced', 'error-code'):
            shared[name] = terms
        notices.append(dict(name=name, version=version, license=pkg['license'],
                            repository=pkg['repository'], license_files=terms))
    notes = ['# License sources', '', 'License files are copied from the locked crates. The following entries use a shared upstream or standard license text.', '']
    for entry in notices:
        if entry['license_files']:
            continue
        if entry['name'].startswith('iced_'):
            entry['license_files'] = shared['iced']
        elif 'Apache-2.0' in (entry['license'] or ''):
            entry['license_files'] = [f for f in shared['anyhow'] if 'APACHE' in f]
        elif entry['license'] == 'BSL-1.0':
            entry['license_files'] = shared['error-code']
        elif entry['license'] == 'CC0-1.0':
            notes.append('- CC0 1.0 legal code https://creativecommons.org/publicdomain/zero/1.0/legalcode')
        else:
            raise ValueError('Check upstream license for ' + entry['name'])
        notes.append(f"- {entry['name']} {entry['version']} ({entry['license']})")
    files['third-party/dependencies.json'] = json_bytes(notices)
    files['third-party/README.md'] = b'Windows build and dependency license inventory. See dependencies.json and LICENSE-REVIEW.md.\n'
    files['third-party/LICENSE-REVIEW.md'] = ('\n'.join(notes) + '\n').encode()


def main():
    for args in [['tools/build_v2_index.py', '--check'], ['tools/verify_sources.py'], ['scripts/check-publication.py', '--worktree']]:
        subprocess.run([sys.executable, *args], cwd=ROOT, check=True)
    executable = build()
    files = {s: (ROOT / s).read_bytes() for s in (ROOT / '.public-files').read_text(encoding='utf-8').splitlines() if s and not s.startswith('#')}
    files['FontManager.exe'] = executable
    licenses(files)
    files['PACKAGE-MANIFEST.json'] = json_bytes({'version': '3.0.0', 'target': 'x86_64-pc-windows-msvc', 'executable_sha256': sha(executable)})
    files['SHA256SUMS.txt'] = ''.join(f'{sha(b)}  {s}\n' for s, b in sorted(files.items())).encode()
    OUTPUT.mkdir(exist_ok=True)
    dest = OUTPUT / 'FontManager-3.0.0-windows-x64.zip'
    tmp = dest.with_suffix('.tmp')
    with zipfile.ZipFile(tmp, 'w') as archive:
        for s, b in sorted(files.items()):
            archive.writestr(zipfile.ZipInfo('FontManager-3.0.0/' + s), b, compress_type=zipfile.ZIP_DEFLATED)
    subprocess.run([sys.executable, 'scripts/check-publication.py', '--zip', str(tmp)], cwd=ROOT, check=True)
    tmp.replace(dest)
    (OUTPUT / 'FontManager.exe').write_bytes(executable)
    sources = OUTPUT / 'FontManager-sources-v3.json.gz'
    sources.write_bytes(files['assets/catalog-v3.json.gz'])
    (OUTPUT / 'SHA256SUMS.txt').write_bytes(''.join(
        f'{sha(p.read_bytes())}  {p.name}\n' for p in (dest, sources)).encode('ascii'))
    print(dest, sha(dest.read_bytes()))


if __name__ == '__main__':
    main()
