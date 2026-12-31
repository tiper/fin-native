#!/usr/bin/env python3
"""Negative controls exercise finished archives, not only generator branches."""
import gzip
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

from source_bundle import (PRIVATE_KEY_PATTERN, SENTRY_DSN_PATTERN, allowed, canonical, digest, read_regular,
                           snapshot, validate, write_archive)


class BundleTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.path = self.root / 'candidate.tar.gz'
        self.contents = {
            'LICENSE': (Path(os.environ.get('PLXNATIVE_TEST_GPL_TEXT', Path(__file__).resolve().parents[1] / 'LICENSE')).read_bytes(), 0o644),
            'LICENSING.md': (b'GPL-3.0-or-later', 0o644),
            'THIRD-PARTY-NOTICES.md': (b'third party', 0o644),
            'ipkroot/ctl/control': (b'License: GPL-3.0-or-later\n', 0o644),
            'Makefile': (b'all:\n\ttrue\n', 0o644),
            'rust-modules/Cargo.toml': (b'[package]\nlicense = "GPL-3.0-or-later"\n', 0o644),
            'rust-modules/Cargo.lock': (b'version = 4\n', 0o644),
            'pkg/appinfo.json': (b'{"id":"com.example.test"}', 0o644),
            'ci/patches/sentry-native-0001-webos-arm32.patch': (b'patch source', 0o644),
        }
        deps = []
        for name in ['ffmpeg', 'sentry-native', 'cargo-vendor', 'rust-runtime']:
            path = 'dependencies/' + name + '/source.txt'
            data = ('editable source for ' + name).encode()
            self.contents[path] = data, 0o644
            deps.append({'id': name, 'version': 'pinned-test', 'license': 'MIT',
                         'sources': [{'path': path, 'sha256': digest(data)}], 'recipes': ['Makefile'],
                         'patches': ['ci/patches/sentry-native-0001-webos-arm32.patch'] if name == 'sentry-native' else []})
        self.manifest = {'schema': 1, 'license': 'GPL-3.0-or-later', 'dependencies': deps,
                         'build_environment': {'compiler': 'fixture'}, 'git_commit': 'a' * 40}
        self.refresh()

    def tearDown(self):
        self.tmp.cleanup()

    def refresh(self):
        self.manifest['files'] = {name: {'sha256': digest(data), 'mode': mode}
                                  for name, (data, mode) in self.contents.items()}
        self.manifest['snapshot_sha256'] = snapshot(self.manifest['files'])

    def write(self):
        write_archive(self.path, dict(self.contents, **{'SOURCE-MANIFEST.json':
                                                      (canonical(self.manifest), 0o644)}), 1234)

    def check(self, **kwargs):
        self.write()
        return validate(self.path, **kwargs)

    def test_valid_and_deterministic(self):
        self.check(expected_snapshot=self.manifest['snapshot_sha256'])
        first = self.path.read_bytes()
        self.write()
        self.assertEqual(first, self.path.read_bytes())

    def test_samsung_source_is_included_and_generated_package_files_stay_out(self):
        for name in ('tizen/host/PlxHost/Program.cs', 'tizen/package.py', 'tizen/build-sdl.sh', 'mk/platform-tizen.mk'):
            self.assertTrue(allowed(name), name)
        for name in ('tizen/out/nightly.tpk', 'tizen/host/PlxHost/bin/PlxHost.dll',
                     'tizen/host/PlxHost/res/dev-boot.json', 'tizen/host/PlxHost/res/log-host.txt',
                     'tizen/author.p12', 'tizen/sdl-build/armv7/lib/libSDL2.a'):
            self.assertFalse(allowed(name), name)

    def test_missing_gpl(self):
        del self.contents['LICENSE']
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'missing required source'):
            self.check()

    def test_truncated_gpl(self):
        self.contents['LICENSE'] = b'GNU GENERAL PUBLIC LICENSE', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'complete GPL'):
            self.check()

    def test_metadata_mit(self):
        for name, data in [('rust-modules/Cargo.toml', b'license = "MIT"'),
                           ('pkg/appinfo.json', b'{"license":"MIT"}'),
                           ('ipkroot/ctl/control', b'License: MIT\n')]:
            with self.subTest(name=name):
                old = self.contents[name]
                self.contents[name] = data, 0o644
                self.refresh()
                with self.assertRaisesRegex(ValueError, 'metadata must be'):
                    self.check()
                self.contents[name] = old

    def test_snapshot_mismatch(self):
        with self.assertRaisesRegex(ValueError, 'expected candidate'):
            self.check(expected_snapshot='0' * 64)

    def test_changed_file_and_mode(self):
        self.contents['Makefile'] = b'changed', 0o755
        with self.assertRaisesRegex(ValueError, 'set/hash/mode mismatch'):
            self.check()

    def test_missing_dependency_source(self):
        del self.contents['dependencies/ffmpeg/source.txt']
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'wrong dependency source'):
            self.check()

    def test_missing_patch(self):
        del self.contents['ci/patches/sentry-native-0001-webos-arm32.patch']
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'recipe/patch'):
            self.check()

    def test_urls_do_not_replace_sources(self):
        self.manifest['dependencies'][0]['sources'] = []
        self.manifest['dependencies'][0]['url'] = 'https://example.org/source'
        with self.assertRaisesRegex(ValueError, 'missing dependency sources'):
            self.check()

    def test_missing_runtime(self):
        self.manifest['dependencies'].pop()
        with self.assertRaisesRegex(ValueError, 'rust-runtime'):
            self.check()

    def test_ass_source_requires_every_static_dependency(self):
        self.contents['ci/dependencies.json'] = json.dumps([
            {'id': name, 'bundled': True} for name in ['libass', 'freetype', 'fribidi', 'harfbuzz']]).encode(), 0o644
        for name in ['libass', 'freetype', 'fribidi', 'harfbuzz']:
            self.refresh()
            with self.assertRaisesRegex(ValueError, 'missing dependency source mapping: ' + name):
                self.check()
            path = 'dependencies/' + name + '/' + name + '.tar.xz'
            self.contents[path] = b'corresponding source', 0o644
            self.manifest['dependencies'].append({'id': name, 'version': 'pinned-test', 'license': 'MIT',
                'sources': [{'path': path, 'sha256': digest(b'corresponding source')}],
                'recipes': ['Makefile'], 'patches': []})
        self.refresh()
        self.check()

    def test_unknown_license(self):
        self.manifest['dependencies'][0]['license'] = 'NOASSERTION'
        with self.assertRaisesRegex(ValueError, 'unresolved dependency license'):
            self.check()

    def test_ass_compositor_header_is_required_when_the_facade_includes_it(self):
        self.test_ass_source_requires_every_static_dependency()
        for name in ['ci/build-libass.sh', 'ci/build-libass.py', 'ci/deps.py', 'include/ass.h']:
            self.contents[name] = b'fixture recipe', 0o644
        self.contents['src/ass.c'] = b'/* older facade without the private header */', 0o644
        self.refresh()
        self.check()  # Existing source bundles remain valid.
        self.contents['src/ass.c'] = b'#include "ass_composite.h"\n', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'missing ASS renderer source: src/ass_composite.h'):
            self.check()
        self.contents['src/ass_composite.h'] = b'fixture compositor', 0o644
        self.refresh()
        self.check()

    PATCH_PATH = 'ci/patches/libass-0001-fixture.patch'
    PATCH = b'diff --git a/libass/x.c b/libass/x.c\n'

    def pin_a_patch(self, listed=True, present=True, wrong_bytes=False):
        """A PR 4-shaped bundle: the libass pin names a patch, the bundle carries (or not) the file."""
        self.test_ass_source_requires_every_static_dependency()
        pins = json.loads(self.contents['ci/dependencies.json'][0])
        for pin in pins:
            if pin['id'] == 'libass':
                pin['patches'] = [{'path': self.PATCH_PATH, 'sha256': digest(self.PATCH), 'result': {}}]
        self.contents['ci/dependencies.json'] = json.dumps(pins).encode(), 0o644
        if present:
            self.contents[self.PATCH_PATH] = (self.PATCH + b'tampered' if wrong_bytes else self.PATCH), 0o644
        for dep in self.manifest['dependencies']:
            if dep['id'] == 'libass':
                dep['patches'] = [self.PATCH_PATH] if listed else []
        self.refresh()

    def test_ass_patch_pinned_and_carried_passes(self):
        self.pin_a_patch()
        self.check()

    def test_a_bundle_without_the_pinned_ass_patch_is_refused(self):
        self.pin_a_patch(present=False)
        with self.assertRaisesRegex(ValueError, 'missing pinned patch: ' + self.PATCH_PATH):
            self.check()

    def test_a_bundle_whose_libass_entry_does_not_list_the_patch_is_refused(self):
        self.pin_a_patch(listed=False)
        with self.assertRaisesRegex(ValueError, 'missing pinned patch'):
            self.check()

    def test_a_bundle_with_different_patch_bytes_is_refused(self):
        self.pin_a_patch(wrong_bytes=True)
        with self.assertRaisesRegex(ValueError, 'missing pinned patch'):
            self.check()

    def test_the_font_count_probe_source_is_required_when_the_facade_includes_it(self):
        self.test_ass_source_requires_every_static_dependency()
        for name in ['ci/build-libass.sh', 'ci/build-libass.py', 'ci/deps.py', 'include/ass.h']:
            self.contents[name] = b'fixture recipe', 0o644
        self.contents['src/ass.c'] = b'#include "ass_internal.h"\n', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'missing ASS renderer source: src/ass_internal.h'):
            self.check()
        self.contents['src/ass_internal.h'] = b'fixture', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'missing ASS renderer source: src/ass_fonts.c'):
            self.check()
        self.contents['src/ass_fonts.c'] = b'fixture', 0o644
        self.refresh()
        self.check()

    def test_the_ui_text_source_is_required_when_the_recipe_compiles_it(self):
        self.test_ass_source_requires_every_static_dependency()
        for name in ['ci/build-libass.sh', 'ci/deps.py', 'include/ass.h', 'src/ass.c']:
            self.contents[name] = b'fixture recipe', 0o644
        self.contents['ci/build-libass.py'] = b"str(ROOT / 'src/ass_text.c')\n", 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'missing ASS renderer source: src/ass_text.c'):
            self.check()
        self.contents['src/ass_text.c'] = b'fixture', 0o644
        self.refresh()
        self.check()

    def test_corrupt_compression_requires_exact_reviewed_hash(self):
        data = b'\x1f\x8bintentionally invalid gzip fixture'
        self.contents['dependencies/ffmpeg/corrupt.bin'] = data, 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'unreadable compressed'):
            self.check()
        with patch('source_bundle.PUBLIC_CORRUPT_FIXTURES', {digest(data): 'synthetic reviewed fixture'}):
            self.check()
            self.contents['dependencies/ffmpeg/corrupt.bin'] = data + b'changed', 0o644
            self.refresh()
            with self.assertRaisesRegex(ValueError, 'unreadable compressed'):
                self.check()

    def test_compressed_single_file(self):
        self.contents['dependencies/ffmpeg/example.txt.gz'] = gzip.compress(b'public example'), 0o644
        self.refresh()
        self.check()

    def test_compressed_single_file_secret(self):
        data = b'PLXNATIVE_' + b'PRIVATE_SENTINEL_compressed'
        self.contents['dependencies/ffmpeg/example.txt.gz'] = gzip.compress(data), 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'credential pattern'):
            self.check()

    def test_private_key_body(self):
        data = b'-----BEGIN ' + b'PRIVATE KEY-----\n' + b'a' * 48 + b'\n'
        self.contents['src/key.c'] = data, 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'credential pattern'):
            self.check()

    def test_documented_key_header_is_not_a_key(self):
        data = b'/* \"-----BEGIN ' + b'PRIVATE KEY-----\\n...\\n-----END PRIVATE KEY-----\\n\" */'
        self.contents['src/public-example.c'] = data, 0o644
        self.refresh()
        self.check()

    def test_private_sentinel(self):
        self.contents['src/private.c'] = b'PLXNATIVE_' + b'PRIVATE_SENTINEL_secret', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'credential pattern'):
            self.check()

    def test_private_literal(self):
        self.contents['src/private.c'] = b'private-household-hostname', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'private value'):
            self.check(private_values=[b'private-household-hostname'])

    def test_private_path(self):
        self.contents['pkg/auth.json'] = b'{}', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'private path'):
            self.check()

    def test_per_user_tv_config_files_are_private_paths(self):
        # `.tv-host`/`.tv-mac` and their per-user twins (`~/.config/plxnative/tv-host`, `tv-mac`,
        # read by tools/tv-config.sh) hold the maintainer's home network: neither spelling may ship.
        for name in ('.tv-host', '.tv-mac', 'tools/plxnative/tv-host', 'tools/plxnative/tv-mac'):
            with self.subTest(name=name):
                self.contents[name] = b'192.0.2.1\n', 0o644
                self.refresh()
                with self.assertRaisesRegex(ValueError, 'private path'):
                    self.check()
                del self.contents[name]

    def nested_archive(self, *, link=None, secret=False):
        out = io.BytesIO()
        with tarfile.open(fileobj=out, mode='w:gz') as archive:
            info = tarfile.TarInfo('source/file')
            if link:
                info.type, info.linkname = tarfile.SYMTYPE, link
                archive.addfile(info)
            else:
                data = b'PLXNATIVE_' + b'PRIVATE_SENTINEL_nested' if secret else b'normal'
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))
        self.contents['dependencies/ffmpeg/nested.tar.gz'] = out.getvalue(), 0o644
        self.refresh()

    def test_nested_secret(self):
        self.nested_archive(secret=True)
        with self.assertRaisesRegex(ValueError, 'credential pattern'):
            self.check()

    def test_nested_symlink_escape(self):
        self.nested_archive(link='../../outside')
        with self.assertRaisesRegex(ValueError, 'link escapes'):
            self.check()

    def test_public_demo_exception_is_hash_scoped_and_keeps_literal_checks(self):
        from source_bundle import scan
        sample = b'https://' + b'0' * 32 + b'@o0.ingest.sentry.io/1'
        name = 'fixture/sample.java'
        with patch('source_bundle.PUBLIC_SAMPLE_FILES', {name: (SENTRY_DSN_PATTERN, digest(sample))}):
            scan(sample, 'outer.tar.gz:' + name)
            with self.assertRaisesRegex(ValueError, 'credential pattern'):
                scan(sample + b'changed', 'outer.tar.gz:' + name)
            with self.assertRaisesRegex(ValueError, 'credential pattern'):
                scan(sample, 'another.java')
            with self.assertRaisesRegex(ValueError, 'private value'):
                scan(sample, name, [sample])

    def test_public_sample_exception_is_pattern_scoped(self):
        from source_bundle import scan
        key = b'-----BEGIN PRIVATE KEY-----\n' + b'A' * 64 + b'\n-----END PRIVATE KEY-----\n'
        name = 'cargo-vendor/fixture/src/lib.rs'
        with patch('source_bundle.PUBLIC_SAMPLE_FILES', {name: (PRIVATE_KEY_PATTERN, digest(key))}):
            scan(key, 'cargo-vendor.tar.gz:' + name)
        # The same file exempted for a DIFFERENT pattern is still refused.
        with patch('source_bundle.PUBLIC_SAMPLE_FILES', {name: (SENTRY_DSN_PATTERN, digest(key))}):
            with self.assertRaisesRegex(ValueError, 'credential pattern'):
                scan(key, 'cargo-vendor.tar.gz:' + name)

    def test_input_symlink_escape(self):
        (self.root / 'link').symlink_to('/etc/passwd')
        with self.assertRaisesRegex(ValueError, 'symlink input'):
            read_regular(self.root, 'link')

    def test_outer_symlink(self):
        self.write()
        with tarfile.open(self.root / 'bad.tar', 'w') as archive:
            info = tarfile.TarInfo('src/link')
            info.type, info.linkname = tarfile.SYMTYPE, '/etc/passwd'
            archive.addfile(info)
        with self.assertRaisesRegex(ValueError, 'nonregular'):
            validate(self.root / 'bad.tar')

    def test_path_escape(self):
        self.contents['../outside'] = b'file', 0o644
        self.refresh()
        with self.assertRaisesRegex(ValueError, 'unsafe archive path'):
            self.check()

    def test_restore_wires_supplied_cargo_and_runtime_sources(self):
        self.test_ass_source_requires_every_static_dependency()
        # The restore puts every bundled upstream input where the build finds it: the download
        # cache, under the names ci/dependencies.json gives them (a multi-file entry in a
        # directory of its own).
        pins = []
        for name in ['ffmpeg', 'sentry-native', 'libass', 'freetype', 'fribidi', 'harfbuzz', 'nanosvg']:
            members = ['dependencies/' + name + '/' + name + '.tar.xz']
            pin = {'id': name, 'bundled': True, 'version': 'pinned-test', 'license': 'MIT', 'patches': []}
            if name == 'nanosvg':
                members = ['dependencies/nanosvg/nanosvg.h', 'dependencies/nanosvg/nanosvgrast.h']
                pin['assets'] = {Path(m).stem: {'name': Path(m).name, 'url': 'https://example.invalid/' + Path(m).name,
                                                'sha256': digest(b'corresponding source')} for m in members}
            else:
                pin.update(archive=name + '.tar.xz', url='https://example.invalid/' + name,
                           sha256=digest(b'corresponding source'))
            for member in members:
                self.contents[member] = b'corresponding source', 0o644
            dep = next((d for d in self.manifest['dependencies'] if d['id'] == name), None)
            if dep is None:
                dep = {'id': name, 'version': 'pinned-test', 'license': 'MIT', 'recipes': ['Makefile'], 'patches': []}
                self.manifest['dependencies'].append(dep)
            dep['sources'] = [{'path': m, 'sha256': digest(b'corresponding source')} for m in members]
            pins.append(pin)
        self.contents.pop('dependencies/ffmpeg/source.txt')
        self.contents.pop('dependencies/sentry-native/source.txt')
        self.contents['ci/dependencies.json'] = json.dumps(pins).encode(), 0o644
        self.contents['rust-modules/.cargo/config.toml'] = b'[build]\n', 0o644
        for name, files in [
            ('cargo-vendor', {'cargo-vendor/test-crate/Cargo.toml': (b'[package]\nname="fixture"\n', 0o644)}),
            ('rust-runtime', {'rust-src/library/Cargo.lock': (b'fixture runtime source', 0o644),
                              'rust-notices/LICENSE': (b'fixture retained notice', 0o644)})]:
            nested = self.root / (name + '.tar.gz')
            write_archive(nested, files, 0)
            member = 'dependencies/' + name + '/' + nested.name
            self.contents[member] = nested.read_bytes(), 0o644
            dep = next(d for d in self.manifest['dependencies'] if d['id'] == name)
            dep['sources'] = [{'path': member, 'sha256': digest(nested.read_bytes())}]
        self.refresh()
        self.write()
        sysroot = self.root / 'isolated-toolchain'
        (sysroot / 'bin').mkdir(parents=True)
        # the prebuilt ARMv7 std the rebuild links (restore refuses a sysroot without it)
        std = sysroot / 'lib/rustlib/armv7-unknown-linux-gnueabi/lib'
        std.mkdir(parents=True)
        (std / 'libstd-0123456789abcdef.rlib').write_bytes(b'fixture prebuilt std')
        compiler = sysroot / 'bin/rustc'
        compiler.write_text('#!/bin/sh\nprintf "commit-hash: pinned-test\\n"\n')
        compiler.chmod(0o755)
        destination = self.root / 'restored'
        def restore(destination, cache=''):
            return subprocess.run([sys.executable, str(Path(__file__).with_name('restore-source-inputs.py')),
                                   str(self.path), '--expect-snapshot', self.manifest['snapshot_sha256'],
                                   '--destination', str(destination), '--rust-sysroot', str(sysroot)],
                                  capture_output=True, env=dict(os.environ, PLX_DEPS_CACHE=str(cache)))

        result = restore(destination)
        self.assertEqual(result.returncode, 0, result.stderr)
        # rust-src is the std's corresponding SOURCE, restored beside the tree; it is not installed
        # into the toolchain, because the build uses the prebuilt std and needs none.
        self.assertEqual((destination / 'rust-runtime-src/library/Cargo.lock').read_bytes(), b'fixture runtime source')
        self.assertFalse((sysroot / 'lib/rustlib/src').exists())
        self.assertEqual((destination / 'rust-runtime-notices/LICENSE').read_bytes(), b'fixture retained notice')
        self.assertTrue((destination / 'rust-modules/cargo-vendor/test-crate/Cargo.toml').is_file())
        self.assertIn(str(destination / 'rust-modules/cargo-vendor'),
                      (destination / 'rust-modules/.cargo/config.toml').read_text())
        for name in ['ffmpeg', 'sentry-native', 'libass', 'freetype', 'fribidi', 'harfbuzz']:
            self.assertEqual((destination / 'vendor/downloads' / (name + '.tar.xz')).read_bytes(),
                             b'corresponding source')
        for name in ['nanosvg.h', 'nanosvgrast.h']:
            self.assertEqual((destination / 'vendor/downloads/nanosvg-pinned-test' / name).read_bytes(),
                             b'corresponding source')
        result = restore(destination)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b'destination must not exist', result.stderr)

        shared_cache = self.root / 'shared-cache'
        cached_header = shared_cache / 'nanosvg-pinned-test/nanosvg.h'
        cached_header.parent.mkdir(parents=True)
        cached_header.write_bytes(b'corresponding source')
        result = restore(self.root / 'restored-shared', shared_cache)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(cached_header.with_name('nanosvgrast.h').read_bytes(), b'corresponding source')

        # Even names that would stay inside the cache must describe one component.
        pins[-1]['version'] = 'dev/preview'
        self.contents['ci/dependencies.json'] = json.dumps(pins).encode(), 0o644
        self.refresh()
        self.write()
        for cache in ('', shared_cache):
            with self.subTest(cache=cache):
                restore_root = self.root / ('invalid-shared' if cache else 'invalid-default')
                result = restore(restore_root, cache)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(b'unsafe dependency cache component', result.stderr)
                self.assertFalse(((cache or restore_root / 'vendor/downloads') / 'nanosvg-dev').exists())

    def producer_fixture(self):
        repo = self.root / 'repo'
        downloads = self.root / 'downloads'
        repo.mkdir()
        downloads.mkdir()
        deps = []
        for name, (data, mode) in self.contents.items():
            if name.startswith('dependencies/'):
                path = downloads / name
            else:
                path = repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            path.chmod(mode)
        for original in self.manifest['dependencies']:
            deps.append(dict(original))
        spec = self.root / 'inputs.json'
        spec.write_text(json.dumps({'dependencies': deps, 'build_environment': {'compiler': 'fixture'}}))
        for command in [['init', '-q'], ['add', '.'],
                        ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                         '-c', 'commit.gpgsign=false',
                         'commit', '-qm', 'fixture']]:
            subprocess.run(['git', '-C', str(repo)] + command, check=True, capture_output=True)
        script = str(Path(__file__).with_name('make-source-bundle.py'))
        command = [sys.executable, script, '--root', str(repo), '--output', str(self.path),
                   '--dependencies', str(spec), '--dependency-root', str(downloads)]
        return repo, command

    def test_producer_round_trip_and_dirty_snapshot(self):
        repo, command = self.producer_fixture()
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        first = self.path.read_bytes()
        before = validate(self.path)['snapshot_sha256']
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(first, self.path.read_bytes())
        (repo / 'Makefile').write_text('all:\n\techo changed\n')
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(before, validate(self.path)['snapshot_sha256'])

    def test_producer_keeps_locale_catalogs_as_build_inputs(self):
        catalogs = {
            'locales/en/widgets.json': b'{"widgets.title":{"value":"Information"}}',
            'locales/es/widgets.json': '{"widgets.title":"Información"}'.encode(),
            'locales/be/widgets.json': '{"widgets.title":"Звесткі"}'.encode(),
        }
        for name, data in catalogs.items():
            self.contents[name] = data, 0o644
        self.refresh()
        _repo, command = self.producer_fixture()
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        files = validate(self.path)['files']
        with tarfile.open(self.path, 'r:*') as archive:
            for name, data in catalogs.items():
                self.assertIn(name, files, "catalogs are required Cargo build inputs")
                self.assertEqual(archive.extractfile(name).read(), data)

    def test_producer_untracked_locale_catalog_refused(self):
        repo, command = self.producer_fixture()
        catalog = repo / 'locales/en/new.json'
        catalog.parent.mkdir(parents=True)
        catalog.write_text('{"widgets.new":{"value":"New label"}}')
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b'untracked source', result.stderr)

    def test_producer_untracked_source_refused(self):
        repo, command = self.producer_fixture()
        (repo / 'src').mkdir()
        (repo / 'src/new.c').write_text('new source')
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b'untracked source', result.stderr)

    def test_producer_keeps_package_and_host_check_inputs(self):
        repo, command = self.producer_fixture()
        required = ['licenses/retained.txt', '.claude/hooks/host-check.py',
                    '.agents/skills/wake-tv/wake-tv.sh']
        for name in required:
            path = repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('required source fixture')
        subprocess.run(['git', '-C', str(repo), 'add', '.'], check=True)
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        files = validate(self.path)['files']
        for name in required + ['ipkroot/ctl/control']:
            self.assertIn(name, files)

    def test_producer_ignored_private_file_not_archived(self):
        repo, command = self.producer_fixture()
        (repo / '.gitignore').write_text('.tv-host\n')
        subprocess.run(['git', '-C', str(repo), 'add', '.gitignore'], check=True)
        (repo / '.tv-host').write_bytes(b'PLXNATIVE_' + b'PRIVATE_SENTINEL_hidden')
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('.tv-host', validate(self.path)['files'])

    def test_checker_cli_rejects_wrong_snapshot(self):
        self.write()
        result = subprocess.run([sys.executable, str(Path(__file__).with_name('check-source-bundle.py')),
                                 str(self.path), '--expect-snapshot', '0' * 64], capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b'expected candidate', result.stderr)

    def test_gitmodules_and_store_paths_allowlisted(self):
        self.assertTrue(allowed('.gitmodules'))
        self.assertTrue(allowed('pkg/plyn-roots.pem'))
        self.assertTrue(allowed('store/Cargo.toml'))
        self.assertTrue(allowed('store/plyn_store_core/src/lib.rs'))
        self.assertFalse(allowed('store/target/debug/lib.rlib'))
        with self.assertRaisesRegex(ValueError, 'private path'):
            allowed('store/auth.json')

    def test_oss_tracked_sources_skips_store_gitlink_without_checkout(self):
        from source_bundle import tracked_sources
        repo, command = self.producer_fixture()
        (repo / '.gitmodules').write_text('[submodule "store"]\n\tpath = store\n\turl = git@github.com:plyn-tv/plyn-store.git\n\tupdate = none\n')
        subprocess.run(['git', '-C', str(repo), 'add', '.gitmodules'], check=True)
        subprocess.run(['git', '-C', str(repo), 'update-index', '--add', '--cacheinfo',
                        '160000,' + ('b' * 40) + ',store'], check=True)
        subprocess.run(['git', '-C', str(repo), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qm', 'add store gitlink'], check=True)
        names = [n for n, _, _, _ in tracked_sources(repo)]
        self.assertIn('.gitmodules', names)
        self.assertFalse(any(n.startswith('store/') or n == 'store' for n in names))
        result = subprocess.run(command, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        files = validate(self.path)['files']
        self.assertIn('.gitmodules', files)
        self.assertFalse(any(n.startswith('store/') for n in files))
        with self.assertRaisesRegex(ValueError, 'store submodule is not initialized'):
            list(tracked_sources(repo, include_store=True))
        # A non-store gitlink must still be refused even when include_store=False.
        subprocess.run(['git', '-C', str(repo), 'update-index', '--add', '--cacheinfo',
                        '160000,' + ('c' * 40) + ',other'], check=True)
        with self.assertRaisesRegex(ValueError, 'submodule needs explicit source support: other'):
            list(tracked_sources(repo))

    def test_include_store_bundles_store_submodule_into_tar_gz(self):
        repo, command = self.producer_fixture()
        store_repo = repo / 'store'
        store_repo.mkdir()
        (store_repo / 'Cargo.toml').write_text('[package]\nname = "plyn_store_core"\nlicense = "GPL-3.0-or-later"\n')
        (store_repo / 'src').mkdir()
        (store_repo / 'src/lib.rs').write_text('pub fn marker() {}\n')
        for cmd in [['init', '-q'], ['add', '.'],
                    ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                     '-c', 'commit.gpgsign=false', 'commit', '-qm', 'store fixture']]:
            subprocess.run(['git', '-C', str(store_repo)] + cmd, check=True, capture_output=True)
        store_head = subprocess.check_output(['git', '-C', str(store_repo), 'rev-parse', 'HEAD'], text=True).strip()
        (repo / '.gitmodules').write_text('[submodule "store"]\n\tpath = store\n\turl = git@github.com:plyn-tv/plyn-store.git\n\tupdate = none\n')
        subprocess.run(['git', '-C', str(repo), 'add', '.gitmodules'], check=True)
        subprocess.run(['git', '-C', str(repo), 'update-index', '--add', '--cacheinfo',
                        f'160000,{store_head},store'], check=True)
        subprocess.run(['git', '-C', str(repo), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qm', 'wire store'], check=True)
        store_tar = self.root / 'plyn-store-v0.10.0-source.tar.gz'
        out_idx = command.index('--output') + 1
        store_cmd = list(command)
        store_cmd[out_idx] = str(store_tar)
        store_cmd.append('--include-store')
        result = subprocess.run(store_cmd, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        files = validate(store_tar)['files']
        self.assertIn('.gitmodules', files)
        self.assertIn('store/Cargo.toml', files)
        self.assertIn('store/src/lib.rs', files)
        # Untracked source inside store/ must be refused under --include-store.
        (store_repo / 'src/untracked.rs').write_text('pub fn bad() {}\n')
        bad = subprocess.run(store_cmd, capture_output=True)
        self.assertEqual(bad.returncode, 1)
        self.assertIn(b'untracked source must be committed before bundling: store/src/untracked.rs', bad.stderr)

    def test_include_store_workspace_members_must_declare_gpl3(self):
        repo, command = self.producer_fixture()
        store_repo = repo / 'store'
        store_repo.mkdir()
        (store_repo / 'Cargo.toml').write_text(
            '[workspace]\nmembers = ["plyn-store-core", "plyn-store-ui"]\nresolver = "2"\n'
        )
        for member in ('plyn-store-core', 'plyn-store-ui'):
            m_dir = store_repo / member
            (m_dir / 'src').mkdir(parents=True)
            (m_dir / 'Cargo.toml').write_text(
                f'[package]\nname = "{member.replace("-", "_")}"\nversion = "0.1.0"\n'
                'edition = "2021"\nlicense = "GPL-3.0-or-later"\n'
            )
            (m_dir / 'src/lib.rs').write_text('pub fn ok() {}\n')
        for cmd in [['init', '-q'], ['add', '.'],
                    ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                     '-c', 'commit.gpgsign=false', 'commit', '-qm', 'store workspace']]:
            subprocess.run(['git', '-C', str(store_repo)] + cmd, check=True, capture_output=True)
        store_head = subprocess.check_output(['git', '-C', str(store_repo), 'rev-parse', 'HEAD'], text=True).strip()
        (repo / '.gitmodules').write_text('[submodule "store"]\n\tpath = store\n\turl = git@github.com:plyn-tv/plyn-store.git\n\tupdate = none\n')
        subprocess.run(['git', '-C', str(repo), 'add', '.gitmodules'], check=True)
        subprocess.run(['git', '-C', str(repo), 'update-index', '--add', '--cacheinfo',
                        f'160000,{store_head},store'], check=True)
        subprocess.run(['git', '-C', str(repo), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qm', 'wire workspace store'], check=True)
        store_tar = self.root / 'plyn-store-ws-source.tar.gz'
        out_idx = command.index('--output') + 1
        store_cmd = list(command)
        store_cmd[out_idx] = str(store_tar)
        store_cmd.append('--include-store')
        ok = subprocess.run(store_cmd, capture_output=True)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        files = validate(store_tar)['files']
        self.assertIn('store/plyn-store-core/Cargo.toml', files)
        self.assertIn('store/plyn-store-ui/Cargo.toml', files)

        # A workspace member without GPL-3.0-or-later must fail validation.
        (store_repo / 'plyn-store-ui/Cargo.toml').write_text(
            '[package]\nname = "plyn_store_ui"\nversion = "0.1.0"\nedition = "2021"\nlicense = "MIT"\n'
        )
        for cmd in [['add', 'plyn-store-ui/Cargo.toml'],
                    ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                     '-c', 'commit.gpgsign=false', 'commit', '-qm', 'bad member license']]:
            subprocess.run(['git', '-C', str(store_repo)] + cmd, check=True, capture_output=True)
        bad_head = subprocess.check_output(['git', '-C', str(store_repo), 'rev-parse', 'HEAD'], text=True).strip()
        subprocess.run(['git', '-C', str(repo), 'update-index', '--add', '--cacheinfo',
                        f'160000,{bad_head},store'], check=True)
        subprocess.run(['git', '-C', str(repo), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qm', 'bump bad store'], check=True)
        bad = subprocess.run(store_cmd, capture_output=True)
        self.assertEqual(bad.returncode, 1)
        self.assertIn(b'Cargo metadata must be GPL-3.0-or-later', bad.stderr)

    def test_restore_wires_store_cargo_vendor_config(self):
        self.test_restore_wires_supplied_cargo_and_runtime_sources()
        # Reset the intentional invalid version left by the end of the shared setup test.
        pins = json.loads(self.contents['ci/dependencies.json'][0].decode())
        pins[-1]['version'] = 'pinned-test'
        self.contents['ci/dependencies.json'] = json.dumps(pins).encode(), 0o644
        # Add store/Cargo.toml to the bundle and verify restore-source-inputs.py wires
        # store/.cargo/config.toml to the shared cargo-vendor directory for offline Store rebuilds.
        self.contents['store/Cargo.toml'] = (
            b'[package]\nname = "plyn_store"\nversion = "0.1.0"\nedition = "2021"\nlicense = "GPL-3.0-or-later"\n',
            0o644,
        )
        self.refresh()
        self.write()
        sysroot = self.root / 'isolated-toolchain'
        destination = self.root / 'restored-store'
        result = subprocess.run(
            [sys.executable, str(Path(__file__).with_name('restore-source-inputs.py')),
             str(self.path), '--expect-snapshot', self.manifest['snapshot_sha256'],
             '--destination', str(destination), '--rust-sysroot', str(sysroot)],
            capture_output=True, env=dict(os.environ, PLX_DEPS_CACHE=''),
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        store_cfg = (destination / 'store/.cargo/config.toml').read_text()
        self.assertIn('replace-with = "bundled-sources"', store_cfg)
        self.assertIn(str((destination / 'rust-modules/cargo-vendor').resolve()), store_cfg)

    def test_collect_source_inputs_include_store_requires_store_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / 'repo'
            (root / 'ci').mkdir(parents=True)
            (root / 'ci/dependencies.json').write_text('[]')
            (root / 'rust-modules').mkdir(parents=True)
            (root / 'rust-modules/Cargo.toml').write_text('[package]\nname="x"\nversion="0.1.0"\n')
            out = Path(tmp) / 'out'
            res = subprocess.run(
                [sys.executable, str(Path(__file__).with_name('collect-source-inputs.py')),
                 '--root', str(root), '--archive-root', str(root), '--output', str(out), '--include-store'],
                capture_output=True,
            )
            self.assertNotEqual(res.returncode, 0)
            self.assertIn(b'store manifest missing for --include-store', res.stderr)


class RepositoryTreeScan(unittest.TestCase):
    """Run the bundle's credential scan over the REAL tree, before any ARM build.

    The release step scans the bundle only after a full cross-build; a first-party fixture that
    looked like a token (X-Plex-Token=<20+ chars>) surfaced there and nowhere earlier.
    """

    def test_every_bundled_file_passes_the_credential_scan(self):
        from source_bundle import scan, tracked_sources
        root = Path(__file__).resolve().parents[1]
        failures, count = [], 0
        for name, data, _mode, _transformation in tracked_sources(root):
            count += 1
            try:
                scan(data, name, [])
            except ValueError as error:
                failures.append(str(error))
        self.assertGreater(count, 100)
        self.assertEqual(failures, [])

    def test_vendored_sample_exemptions_name_crates_the_lock_pins(self):
        """An exemption for a vendored crate the lock no longer holds is a dead hole in the scan.

        (The converse, a crate with a sample key that has no entry yet, shows only when the release
        step vendors the lock; nightly.yml's pull-request dry run is the first place that runs.)
        """
        from source_bundle import PUBLIC_SAMPLE_FILES
        lock = (Path(__file__).resolve().parents[1] / 'rust-modules/Cargo.lock').read_text()
        pinned = set(re.findall(r'^name = "([^"]+)"$', lock, re.M))
        vendored = {name.split('/')[1] for name in PUBLIC_SAMPLE_FILES if name.startswith('cargo-vendor/')}
        self.assertIn('ed25519-compact', vendored)
        self.assertEqual(sorted(vendored - pinned), [])

    def test_every_packaged_and_tracked_pkg_input_is_bundled(self):
        """Every tracked non-generated packaging input reaches the GPL source tarball.

        PR #1650 added files to `pkg/` and `Makefile` (`APP_FILES`) without adding them to
        `ci/source_bundle.py::PKG_FILES`. Only nightly/RC/release runs rebuild from the source
        tarball, so the omission broke nightly reconstruction after merge.
        """
        from source_bundle import PKG_FILES, allowed, tracked_sources
        root = Path(__file__).resolve().parents[1]
        tracked = set(filter(None, subprocess.check_output(['git', '-C', str(root), 'ls-files', '-z']).decode().split('\0')))
        bundled = {name for name, *_ in tracked_sources(root)}

        def make_print(target, flavor=None):
            cmd = ['make', '-s', target, 'LAB=']
            if flavor is not None:
                cmd.append(f'FLAVOR={flavor}')
            return subprocess.check_output(cmd, cwd=root, text=True).split()

        flavors = subprocess.check_output(
            [sys.executable, str(root / 'ci/flavor.py'), '--list'],
            cwd=root, text=True,
        ).split()
        self.assertTrue(flavors)

        sentry_handler = set(make_print('print-sentry-handler'))
        ffmpeg_staged = set(make_print('print-ffmpeg-staged'))

        missing_tracked = []
        missing_bundled = []

        def check_paths(origin, paths):
            for path in paths:
                if path not in tracked:
                    missing_tracked.append(f'{origin}: {path}')
                if path not in bundled:
                    missing_bundled.append(f'{origin}: {path}')

        for flavor in flavors:
            generated = {'pkg/plxnative', 'pkg/libass-plx.so.0', 'pkg/libgstdovifel.so', *sentry_handler, *ffmpeg_staged}
            if flavor != 'stable':
                generated.add(f'pkg/.flavor/{flavor}/appinfo.json')
            app_files = [p for p in make_print('print-app-files', flavor) if p not in generated]
            check_paths(f'APP_FILES ({flavor})', app_files)

        check_paths('SUBS_FONT_FILES', make_print('print-subs-font-files'))

        spec = importlib.util.spec_from_file_location('_source_bundle_tizen_pkg', root / 'tizen/package.py')
        tizen_pkg = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(tizen_pkg)
        tizen_inputs = [src for src, _dst in tizen_pkg.PAYLOAD] + [
            'pkg/nightly/largeIcon.png',
            tizen_pkg.NOTICES_FILE,
            *tizen_pkg.LICENSE_DOCS,
        ]
        check_paths('tizen/package.py', tizen_inputs)

        self.assertEqual(missing_tracked, [], 'packaged inputs must be git-tracked')
        self.assertEqual(
            missing_bundled, [],
            'packaged inputs omitted from GPL source tarball (update PKG_FILES in ci/source_bundle.py)',
        )

        for path in sorted(tracked):
            if path.startswith('pkg/'):
                self.assertTrue(allowed(path), f'tracked {path} excluded by ci/source_bundle.py::allowed()')
                self.assertIn(path, bundled, f'tracked {path} missing from tracked_sources()')

        stale_pkg_files = sorted(name for name in PKG_FILES if f'pkg/{name}' not in tracked)
        self.assertEqual(
            stale_pkg_files, [],
            'ci/source_bundle.py PKG_FILES names files that are not git-tracked under pkg/',
        )

    def test_store_cargo_target_dir_is_gitignored(self):
        root = Path(__file__).resolve().parents[1]
        for sample in (
            'rust-modules/target-release-sym-feed-store/.lib-artifacts.json',
            'rust-modules/target-feed-store/armv7-unknown-linux-gnueabi/release/libplyn_store_webos.a',
        ):
            with self.subTest(sample=sample):
                result = subprocess.run(
                    ['git', '-C', str(root), 'check-ignore', '-q', sample],
                )
                self.assertEqual(result.returncode, 0, f'{sample} must be ignored by .gitignore')


if __name__ == '__main__':
    unittest.main()
