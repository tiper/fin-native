"""Exercise actual service archive metadata for every install identity, without an NDK."""
import io
import json
import os
import subprocess
import sys
from pathlib import Path
import tarfile
import tempfile
import unittest

import mkipk
from rust_toolchain import pinned


class StorageServicePackage(unittest.TestCase):
    def stage_app(self, data, app):
        appdir = data / "usr/palm/applications" / app["id"]
        appdir.mkdir(parents=True)
        (appdir / "appinfo.json").write_text(json.dumps({**app, "requiredPermissions": mkipk.STORAGE_PERMISSIONS}))

    def test_built_helper_packages_for_every_flavor_when_available(self):
        repo = Path(__file__).resolve().parent.parent
        if not (repo / "pkg/plxnative-storage").is_file():
            self.skipTest("cross-built helper not available")
        for flav in mkipk.flavor.FLAVORS:
            with self.subTest(flavor=flav), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                app = mkipk.flavor.appinfo_for(flav, "20260919")
                self.assertEqual(app["requiredPermissions"], ["database.operation", "securitykey.operation"])
                data = root / "data"
                self.stage_app(data, app)
                mkipk.stage_storage_service(repo, data, app)
                mkipk.write_packageinfo(data, app)
                mkipk.write_targz(root / "data.tar.gz", data, "")
                self.assertEqual(mkipk.storage_archive_errors((root / "data.tar.gz").read_bytes(), app["id"]), [])

    def test_every_flavor_has_private_native_service_and_no_writable_state(self):
        for flav in mkipk.flavor.FLAVORS:
            app_id = mkipk.flavor.app_id(flav)
            with self.subTest(app_id=app_id), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "pkg").mkdir()
                (root / "pkg/plxnative-storage").write_bytes(b"\x7fELF\x01\x01" + bytes(12) + b"\x28\x00")
                app = {"id": app_id, "title": "Plyn", "vendor": "Plyn", "version": "0.6.6"}
                data = root / "data"
                self.stage_app(data, app)
                mkipk.stage_storage_service(root, data, app)
                mkipk.write_packageinfo(data, app)
                archive = root / "data.tar.gz"
                mkipk.write_targz(archive, data, "")
                self.assertEqual(mkipk.storage_archive_errors(archive.read_bytes(), app_id), [])
                first = archive.read_bytes()
                mkipk.write_targz(archive, data, "")
                self.assertEqual(first, archive.read_bytes())
                with tarfile.open(fileobj=io.BytesIO(archive.read_bytes()), mode="r:gz") as tf:
                    service = json.load(tf.extractfile(f"usr/palm/services/{app_id}.storage/services.json"))
                    self.assertEqual(service["services"], [{"name": app_id + ".storage", "commands": []}])
                    package = json.load(tf.extractfile(f"usr/palm/packages/{app_id}/packageinfo.json"))
                    self.assertEqual(package["services"], [app_id + ".storage"])
                    self.assertEqual(package["requiredPermissions"], ["database.operation", "securitykey.operation"])
                    application = json.load(tf.extractfile(f"usr/palm/applications/{app_id}/appinfo.json"))
                    self.assertEqual(application["requiredPermissions"], package["requiredPermissions"])
                    self.assertFalse(any("/state" in m.name for m in tf.getmembers()))
                    helpers = ["/" + m.name for m in tf.getmembers()
                               if m.name.endswith("/plxnative-storage")]
                    self.assertEqual(len(helpers), 1)
                    # Execute the real Rust path validator, not a Python copy of its allowlist.
                    result = subprocess.run(
                        ["cargo", "+" + pinned(), "test", "--manifest-path",
                         str(Path(__file__).resolve().parent.parent / "rust-modules/Cargo.toml"),
                         "-p", "plxnative-storage", "--bin", "plxnative-storage", "runtime::tests::packaged_app_identity",
                         "--", "--exact"],
                        env={**os.environ, "CARGO_INCREMENTAL": "0",
                             "PATH": str(Path.home() / ".cargo" / "bin") + os.pathsep + os.environ.get("PATH", ""),
                             "PLX_TEST_PACKAGED_HELPERS": "\n".join(helpers)},
                        capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn("test result: ok. 1 passed;", result.stdout)

    def test_archive_checker_rejects_obsolete_state_and_foreign_service(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "usr/palm/applications/com.beb.plxnative/state").mkdir(parents=True)
            foreign = root / "usr/palm/services/com.beb.plxnative.debug.storage"
            foreign.mkdir(parents=True)
            (foreign / "auth.json").write_text('{"token":"synthetic-fixture"}')
            archive = root.parent / (root.name + ".tar.gz")
            try:
                mkipk.write_targz(archive, root, "")
                errors = mkipk.storage_archive_errors(archive.read_bytes(), "com.beb.plxnative")
                self.assertIn("obsolete writable app state is forbidden", errors)
                self.assertIn("runtime credentials or rendezvous files must not be packaged", errors)
                self.assertIn("service payload must contain exactly this flavor's descriptor and helper", errors)
            finally:
                archive.unlink(missing_ok=True)

    def test_archive_checker_rejects_private_session_records(self):
        for name in ("session.json", "consent.json"):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                data = root / "data/usr/palm/applications/com.beb.plxnative"
                data.mkdir(parents=True)
                (data / name).write_text("{}")
                archive = root / "data.tar.gz"
                mkipk.write_targz(archive, root / "data", "")
                errors = mkipk.storage_archive_errors(archive.read_bytes(), "com.beb.plxnative")
                self.assertIn("runtime credentials or rendezvous files must not be packaged", errors)

    def test_missing_helper_is_a_build_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(SystemExit):
                mkipk.stage_storage_service(Path(tmp), Path(tmp) / "data", {"id": "com.beb.plxnative"})

    def test_store_package_uses_aligned_required_acg_and_tv_plyn_webos_identity(self):
        repo = Path(__file__).resolve().parent.parent
        app = mkipk.store_appinfo(repo)
        self.assertEqual(app["id"], "tv.plyn.webos")
        self.assertEqual(app["title"], "Plyn")
        self.assertEqual(app["vendor"], "ARUA Inc.")
        self.assertEqual(app["appDescription"], "Native client for Plex")
        self.assertEqual(app["requiredACG"], mkipk.STORE_ACG)
        self.assertNotIn("requiredPermissions", app)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pkg").mkdir()
            (root / "pkg/plxnative-storage").write_bytes(b"\x7fELF\x01\x01" + bytes(12) + b"\x28\x00")
            (root / "pkg/appinfo.json").write_text((repo / "pkg/appinfo.json").read_text())
            data = root / "data"
            appdir = data / "usr/palm/applications" / app["id"]
            appdir.mkdir(parents=True)
            (appdir / "appinfo.json").write_text(json.dumps(app))
            mkipk.stage_storage_service(root, data, app)
            mkipk.write_packageinfo(data, app, is_store=True)
            ctl = root / "control"
            ctl.write_text((repo / "ipkroot/ctl/control").read_text())
            ctl_text, _ = mkipk.control_with_size(ctl, data, "store", is_store=True)
            self.assertIn("Package: tv.plyn.webos\n", ctl_text)
            self.assertIn("Maintainer: ARUA Inc. <support@plyn.tv>\n", ctl_text)
            self.assertIn("Homepage: https://plyn.tv\n", ctl_text)
            self.assertIn("Description: Plyn — native client for Plex on LG webOS\n", ctl_text)
            self.assertNotIn("unofficial", ctl_text.lower())
            self.assertNotIn("not affiliated", ctl_text.lower())
            archive = root / "data.tar.gz"
            mkipk.write_targz(archive, data, "")
            self.assertEqual(mkipk.storage_archive_errors(archive.read_bytes(), "tv.plyn.webos"), [])
            with tarfile.open(fileobj=io.BytesIO(archive.read_bytes()), mode="r:gz") as tf:
                service = json.load(tf.extractfile("usr/palm/services/tv.plyn.webos.storage/services.json"))
                self.assertEqual(service["id"], "tv.plyn.webos.storage")
                self.assertEqual(service["services"], [{"name": "tv.plyn.webos.storage", "commands": []}])
                package = json.load(tf.extractfile("usr/palm/packages/tv.plyn.webos/packageinfo.json"))
                self.assertEqual(package["app"], "tv.plyn.webos")
                self.assertEqual(package["id"], "tv.plyn.webos")
                self.assertEqual(package["vendor"], "ARUA Inc.")
                self.assertEqual(package["services"], ["tv.plyn.webos.storage"])
                self.assertEqual(package["requiredACG"], mkipk.STORE_ACG)
                self.assertNotIn("requiredPermissions", package)
                application = json.load(tf.extractfile("usr/palm/applications/tv.plyn.webos/appinfo.json"))
                self.assertEqual(application["vendor"], "ARUA Inc.")
                self.assertEqual(application["requiredACG"], package["requiredACG"])
                self.assertNotIn("requiredPermissions", application)

            emitted = root / "emitted-store-appinfo.json"
            proc = subprocess.run(
                [sys.executable, str(repo / "ci/mkipk.py"), "--emit-appinfo", "store", str(emitted)],
                env={**os.environ, "STORE": "1"},
                capture_output=True, text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("id=tv.plyn.webos", proc.stdout)
            self.assertEqual(json.loads(emitted.read_text()), app)

    def test_store_stage_resources_aligns_localized_title_and_description(self):
        repo = Path(__file__).resolve().parent.parent
        tracked = sorted(p.parent.name for p in (repo / "pkg/resources").glob("*/appinfo.json"))
        self.assertGreaterEqual(len(tracked), 18)
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp) / "data"
            store_app = mkipk.store_appinfo(repo)
            staged_store = mkipk.stage_resources(repo, data, store_app)
            self.assertEqual(staged_store, tracked)
            for loc in staged_store:
                doc = json.loads((data / "usr/palm/applications/tv.plyn.webos/resources" / loc / "appinfo.json").read_text(encoding="utf-8"))
                self.assertEqual(set(doc), {"title", "appDescription"})
                self.assertEqual(doc["title"], "Plyn")
                self.assertEqual(doc["appDescription"], "Native client for Plex")

            # Non-store flavors keep the tracked localized descriptions untouched.
            stable_app = mkipk.flavor.appinfo_for("stable")
            staged_stable = mkipk.stage_resources(repo, data, stable_app)
            self.assertEqual(staged_stable, tracked)
            for loc in staged_stable:
                orig = json.loads((repo / "pkg/resources" / loc / "appinfo.json").read_text(encoding="utf-8"))
                doc = json.loads((data / "usr/palm/applications" / stable_app["id"] / "resources" / loc / "appinfo.json").read_text(encoding="utf-8"))
                self.assertEqual(doc, orig)

    def test_store_control_preserves_other_fields_and_requires_target_lines(self):
        repo = Path(__file__).resolve().parent.parent
        raw = (repo / "ipkroot/ctl/control").read_text()
        transformed = mkipk.store_control(raw)
        self.assertIn("Package: tv.plyn.webos\n", transformed)
        self.assertIn("Maintainer: ARUA Inc. <support@plyn.tv>\n", transformed)
        self.assertIn("Homepage: https://plyn.tv\n", transformed)
        self.assertIn("Description: Plyn — native client for Plex on LG webOS\n", transformed)
        self.assertIn("License: GPL-3.0-or-later\n", transformed)
        for missing_key in ("Package:", "Maintainer:", "Homepage:", "Description:"):
            broken = "\n".join(ln for ln in raw.splitlines() if not ln.startswith(missing_key)) + "\n"
            with self.assertRaises(SystemExit):
                mkipk.store_control(broken)

    def test_store_archive_checker_rejects_missing_or_mismatched_required_acg(self):
        repo = Path(__file__).resolve().parent.parent
        base_app = mkipk.store_appinfo(repo)
        for label, mutate in (
            ("missing requiredACG", lambda a, p: (a.pop("requiredACG"), None)),
            ("uses requiredPermissions", lambda a, p: (a.pop("requiredACG"), a.update(requiredPermissions=mkipk.STORAGE_PERMISSIONS))),
            ("packageinfo mismatch", lambda a, p: p.update(requiredACG=mkipk.STORE_ACG[:-1])),
        ):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "pkg").mkdir()
                (root / "pkg/plxnative-storage").write_bytes(b"\x7fELF\x01\x01" + bytes(12) + b"\x28\x00")
                app = dict(base_app)
                data = root / "data"
                mkipk.stage_storage_service(root, data, app)
                pkg_path = mkipk.write_packageinfo(data, app, is_store=True)
                pkg = json.loads(pkg_path.read_text())
                mutate(app, pkg)
                appdir = data / "usr/palm/applications" / app["id"]
                appdir.mkdir(parents=True)
                (appdir / "appinfo.json").write_text(json.dumps(app))
                pkg_path.write_text(json.dumps(pkg))
                archive = root / "data.tar.gz"
                mkipk.write_targz(archive, data, "")
                errors = mkipk.storage_archive_errors(archive.read_bytes(), "tv.plyn.webos")
                self.assertIn("app/package identity or store ACG capability groups differ", errors)

    def test_store_extra_install_identities_helper_validation(self):
        repo = Path(__file__).resolve().parent.parent
        identities_rs = repo / "rust-modules/build_support/install_identities.rs"
        if "PLX_EXTRA_INSTALL_IDENTITIES" not in identities_rs.read_text():
            self.skipTest("M1.3 PLX_EXTRA_INSTALL_IDENTITIES not yet landed in install_identities.rs")
        with tempfile.TemporaryDirectory() as tmp:
            extra = Path(tmp) / "install-identity.json"
            extra.write_text(json.dumps([{"name": "store", "app_id": "tv.plyn.webos", "object_id": "plyn.store"}]))
            result = subprocess.run(
                ["cargo", "+" + pinned(), "test", "--manifest-path",
                 str(repo / "rust-modules/Cargo.toml"),
                 "-p", "plxnative-storage", "--bin", "plxnative-storage", "runtime::tests::packaged_app_identity",
                 "--", "--exact"],
                env={**os.environ, "CARGO_INCREMENTAL": "0",
                     "PATH": str(Path.home() / ".cargo" / "bin") + os.pathsep + os.environ.get("PATH", ""),
                     "PLX_EXTRA_INSTALL_IDENTITIES": str(extra),
                     "PLX_TEST_PACKAGED_HELPERS": "/usr/palm/services/tv.plyn.webos.storage/plxnative-storage"},
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("test result: ok. 1 passed;", result.stdout)


if __name__ == "__main__":
    unittest.main()
