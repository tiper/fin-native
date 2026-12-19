"""Unit tests for ci/check-ls2-acg.py."""
import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

CI_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(CI_DIR))
_spec = importlib.util.spec_from_file_location("check_ls2_acg", CI_DIR / "check-ls2-acg.py")
check_ls2_acg = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(check_ls2_acg)


class CheckLs2AcgTests(unittest.TestCase):
    def test_real_repo_passes(self):
        self.assertEqual(check_ls2_acg.check_repo(CI_DIR.parent), [])

    def test_rejects_partner_group_in_store_acg(self):
        errors = check_ls2_acg.check_repo(CI_DIR.parent, store_acg=list(check_ls2_acg.mkipk.STORE_ACG) + ["media.operation"])
        self.assertTrue(any("non-public" in e and "media.operation" in e for e in errors), errors)

    def test_rejects_unused_public_group_in_store_acg(self):
        errors = check_ls2_acg.check_repo(CI_DIR.parent, store_acg=list(check_ls2_acg.mkipk.STORE_ACG) + ["audio.query"])
        self.assertTrue(any("unused groups" in e and "audio.query" in e for e in errors), errors)

    def test_rejects_missing_library_required_group(self):
        acg = [g for g in check_ls2_acg.mkipk.STORE_ACG if g != "displaypanel.query"]
        errors = check_ls2_acg.check_repo(CI_DIR.parent, store_acg=acg)
        self.assertTrue(any("missing required platform-library groups" in e and "displaypanel.query" in e for e in errors), errors)

    def test_rejects_unknown_dynamic_media_method(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p = root / "rust-modules/play-uri/src"
            p.mkdir(parents=True)
            (p / "uri_protocol.rs").write_text(
                'impl UriCall {\n'
                '    pub fn method(&self) -> &\'static str {\n'
                '        match self {\n'
                '            UriCall::Load => "load",\n'
                '            UriCall::Secret => "secretAdminMethod",\n'
                '        }\n'
                '    }\n'
                '}\n'
            )
            errors = check_ls2_acg.check_repo(root, store_acg=["displaypanel.query"])
            self.assertTrue(any("com.webos.media/secretAdminMethod" in e for e in errors), errors)

    def test_scans_production_code_after_test_module(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p = root / "rust-modules/platform-webos/src"
            p.mkdir(parents=True)
            (p / "sample.rs").write_text(
                '#[cfg(test)]\n'
                'mod tests {\n'
                '    const T: &str = "luna://com.webos.testonly/call";\n'
                '    fn helper() { let _ = "{"; }\n'
                '}\n'
                'const PROD: &str = "luna://com.webos.aftertest/call";\n'
            )
            errors = check_ls2_acg.check_repo(root, store_acg=["displaypanel.query"])
            self.assertTrue(any("com.webos.aftertest/call" in e for e in errors), errors)
            self.assertFalse(any("com.webos.testonly/call" in e for e in errors), errors)

    def test_rejects_unmapped_luna_call_in_fixture(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p = root / "rust-modules/platform-webos/src"
            p.mkdir(parents=True)
            (p / "sample.rs").write_text('const X: &str = "luna://com.webos.unknown/doThing";\n')
            errors = check_ls2_acg.check_repo(root, store_acg=["displaypanel.query"])
            self.assertTrue(any("unmapped LS2 URI" in e for e in errors), errors)

    def test_ignores_test_only_luna_calls_and_comments(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p = root / "rust-modules/platform-webos/src"
            p.mkdir(parents=True)
            (p / "sample.rs").write_text(
                '// luna://com.webos.commented/out\n'
                '#[cfg(test)]\n'
                'mod tests {\n'
                '    const T: &str = "luna://com.webos.testonly/call";\n'
                '}\n'
            )
            errors = check_ls2_acg.check_repo(root, store_acg=["displaypanel.query"])
            self.assertEqual(errors, [])

    def test_scans_store_submodule_when_present(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            p = root / "store/src"
            p.mkdir(parents=True)
            (p / "entitlement.rs").write_text(
                'const ALLOWED: &str = "luna://com.webos.service.sm/deviceid/getIDs";\n'
                'const FORBIDDEN: &str = "luna://com.webos.storeonly/secretMethod";\n'
                '#[cfg(test)]\n'
                'mod tests {\n'
                '    const T: &str = "luna://com.webos.storetest/ignored";\n'
                '}\n'
            )
            errors = check_ls2_acg.check_repo(root, store_acg=["displaypanel.query", "deviceinfo.query"])
            self.assertTrue(any("store/src/entitlement.rs" in e and "com.webos.storeonly/secretMethod" in e for e in errors), errors)
            self.assertFalse(any("com.webos.storetest/ignored" in e for e in errors), errors)
            self.assertFalse(any("com.webos.service.sm/deviceid/getIDs" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
