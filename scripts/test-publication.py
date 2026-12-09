#!/usr/bin/env python3
"""Exercise publication checks against real temporary Git repositories and ZIPs."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

SOURCE = Path(__file__).resolve().parent.parent

class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.command('git', 'init', '-q')
        self.command('git', 'config', 'user.name', 'Publication Test')
        self.command('git', 'config', 'user.email', 'test@example.invalid')
        self.command('git', 'config', 'core.autocrlf', 'false')
        paths = ['.public-files', 'README.md', 'assets/source-research.json', 'scripts/check-publication.py', '.githooks/run-check', '.githooks/pre-commit', '.githooks/pre-push']
        for path in paths:
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            if path.startswith(('scripts/', '.githooks/')):
                shutil.copyfile(SOURCE / path, target)
        self.put('.public-files', '\n'.join(paths) + '\n')
        self.put('README.md', 'Public application documentation.\n')
        self.put('assets/source-research.json', json.dumps(dict(schema_version=1, revision='fixture', trusted_domains=[], discovery=[], entries=[])))
        self.command('git', 'add', '.')
        self.command('git', 'commit', '-qm', 'Initial public source')

    def command(self, *args, ok=True, data=None):
        result = subprocess.run(args, cwd=self.root, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if ok:
            self.assertEqual(result.returncode, 0, result.stderr.decode(errors='replace'))
        return result

    def put(self, path, value):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(value, encoding='utf-8')

    def check(self, *args, allowed=True, data=None):
        result = self.command(sys.executable, str(SOURCE / 'scripts/check-publication.py'), *args, ok=False, data=data)
        self.assertEqual(result.returncode == 0, allowed, result.stdout.decode(errors='replace') + result.stderr.decode(errors='replace'))
        if not allowed:
            self.assertIn(b'PUBLICATION BLOCKED:', result.stderr)

    def test_public_snapshot_and_history_pass(self):
        self.check('--worktree')
        self.check('--staged')
        self.check('--history', 'HEAD')

    def test_unknown_file_is_blocked_in_index(self):
        self.put('notes.md', 'Internal notes')
        self.command('git', 'add', 'notes.md')
        self.check('--staged', allowed=False)

    def test_staged_bytes_checked_even_when_worktree_is_cleaned(self):
        self.put('README.md', 'User: private conversation\n')
        self.command('git', 'add', 'README.md')
        self.put('README.md', 'Clean working copy\n')
        self.check('--worktree')
        self.check('--staged', allowed=False)

    def test_deleted_private_file_still_blocks_history(self):
        self.put('notes.md', 'Private work')
        self.command('git', 'add', 'notes.md')
        self.command('git', 'commit', '-qm', 'Intermediate change')
        self.command('git', 'rm', '-q', 'notes.md')
        self.command('git', 'commit', '-qm', 'Remove notes')
        self.check('--staged')
        self.check('--history', 'HEAD', allowed=False)

    def test_replace_ref_cannot_hide_private_history(self):
        clean = self.command('git', 'rev-parse', 'HEAD').stdout.decode().strip()
        self.put('notes.md', 'Private work')
        self.command('git', 'add', 'notes.md')
        self.command('git', 'commit', '-qm', 'Intermediate change')
        private = self.command('git', 'rev-parse', 'HEAD').stdout.decode().strip()
        self.command('git', 'replace', private, clean)
        self.check('--history', 'HEAD', allowed=False)

    def test_graft_cannot_hide_private_history(self):
        self.put('notes.md', 'Private work')
        self.command('git', 'add', 'notes.md')
        self.command('git', 'commit', '-qm', 'Intermediate change')
        self.command('git', 'rm', '-q', 'notes.md')
        self.command('git', 'commit', '-qm', 'Remove notes')
        head = self.command('git', 'rev-parse', 'HEAD').stdout.decode().strip()
        self.put('.git/info/grafts', head + '\n')
        self.check('--history', 'HEAD', allowed=False)

    def test_old_tag_and_multiple_push_refs_are_checked(self):
        self.command('git', 'tag', '-a', 'private-tag', '-m', 'User: internal conversation')
        head = self.command('git', 'rev-parse', 'HEAD').stdout.strip()
        tag = self.command('git', 'rev-parse', 'private-tag').stdout.strip()
        zero = b'0' * 40
        self.check('--pre-push', data=b'refs/heads/main ' + head + b' refs/heads/main ' + zero + b'\n')
        self.check('--pre-push', allowed=False, data=b'refs/heads/main ' + head + b' refs/heads/main ' + zero + b'\nrefs/tags/private-tag ' + tag + b' refs/tags/private-tag ' + zero + b'\n')

    def test_personal_bundle_cannot_return(self):
        bundle = json.loads((self.root / 'assets/source-research.json').read_bytes())
        bundle['entries'] = [{'family': 'Private Fixture'}]
        self.put('assets/source-research.json', json.dumps(bundle))
        self.command('git', 'add', 'assets/source-research.json')
        self.check('--staged', allowed=False)

    def test_public_profile_path_is_blocked(self):
        self.put('README.md', 'Location: ' + 'C:' + chr(92) + 'Users' + chr(92) + 'PrivateFixture' + chr(92) + 'file.txt')
        self.check('--worktree', allowed=False)

    def test_git_pre_commit_hook_rejects_unknown_file(self):
        self.command('git', 'config', 'core.hooksPath', '.githooks')
        for path in (self.root / '.githooks').iterdir():
            path.chmod(0o755)
        self.put('notes.md', 'Internal notes')
        self.command('git', 'add', 'notes.md')
        result = self.command('git', 'commit', '-qm', 'Should fail', ok=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b'PUBLICATION BLOCKED:', result.stderr)

    def package(self, extra=None, tamper=False, root="FontManager", archive_comment=b"", entry_comment=b"", entry_extra=b""):
        paths = (self.root / '.public-files').read_text().splitlines()
        files = {p: (self.root / p).read_bytes() for p in paths}
        files.update({'FontManager.exe': b'MZ public fixture', 'third-party/dependencies.json': b'[]', 'third-party/README.md': b'License index', 'third-party/LICENSE-REVIEW.md': b'No missing licenses'})
        if extra:
            files.update(extra)
        files['PACKAGE-MANIFEST.json'] = json.dumps({'executable_sha256': hashlib.sha256(files['FontManager.exe']).hexdigest()}).encode()
        files['SHA256SUMS.txt'] = '\n'.join(hashlib.sha256(data).hexdigest() + '  ' + path for path, data in files.items()).encode()
        if tamper:
            files['FontManager.exe'] += b' changed'
        target = self.root / 'release.zip'
        with zipfile.ZipFile(target, 'w') as archive:
            archive.comment = archive_comment
            for path, data in files.items():
                entry = zipfile.ZipInfo(root + '/' + path)
                entry.comment = entry_comment
                entry.extra = entry_extra
                archive.writestr(entry, data)
        return str(target)

    def test_zip_content_and_checksums(self):
        self.check('--zip', self.package())
        self.check('--zip', self.package(tamper=True), allowed=False)

    def test_zip_rejects_extra_file_and_path_traversal(self):
        self.check('--zip', self.package({'notes.md': b'Private notes'}), allowed=False)
        self.check('--zip', self.package({'../escape.txt': b'Private notes'}), allowed=False)

    def test_zip_rejects_unreviewed_metadata(self):
        payload = b'User: private conversation'
        extra = b'\xff\xff' + len(payload).to_bytes(2, 'little') + payload
        for options in ({'archive_comment': payload}, {'entry_comment': payload}, {'entry_extra': extra}):
            with self.subTest(options=options):
                self.check('--zip', self.package(**options), allowed=False)

    def test_zip_rejects_unsafe_product_root(self):
        for root in ('..', '/absolute', 'C:/escape'):
            with self.subTest(root=root):
                self.check('--zip', self.package(root=root), allowed=False)

    def test_image_extension_does_not_bypass_content_check(self):
        self.put('icon.png', 'User: private conversation\n')
        manifest = (self.root / '.public-files').read_text()
        self.put('.public-files', manifest + 'icon.png\n')
        self.command('git', 'add', '.')
        self.check('--staged', allowed=False)

    def test_real_pre_push_blocks_private_history(self):
        remote = self.root / 'remote.git'
        self.command('git', 'init', '--bare', '-q', str(remote))
        self.command('git', 'config', 'core.hooksPath', '.githooks')
        for path in (self.root / '.githooks').iterdir():
            path.chmod(0o755)
        self.command('git', 'push', str(remote), 'HEAD:refs/heads/main')
        self.put('notes.md', 'Internal notes')
        self.command('git', 'add', 'notes.md')
        self.command('git', '-c', 'core.hooksPath=', 'commit', '-qm', 'Intermediate change')
        self.command('git', 'rm', '-q', 'notes.md')
        self.command('git', 'commit', '-qm', 'Remove notes')
        result = self.command('git', 'push', str(remote), 'HEAD:refs/heads/main', ok=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b'PUBLICATION BLOCKED:', result.stderr)

    def test_zip_rejects_personal_binary_path(self):
        self.check('--zip', self.package({'FontManager.exe': ('MZ ' + 'C:' + '/Users' + '/PrivateFixture' + '/file.rs').encode('utf-16-le')}), allowed=False)

if __name__ == '__main__':
    unittest.main()
