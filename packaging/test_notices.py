"""Offline regression tests for the distributed Rust notices."""

import json
import tempfile
import unittest
from pathlib import Path

import notices


class NoticesTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.package = {
            "name": "example",
            "version": "1.2.3",
            "id": "registry-example",
            "source": "registry+https://github.com/rust-lang/crates.io-index",
            "license": "MIT",
            "manifest_path": str(self.root / "Cargo.toml"),
        }

    def write(self, filename, text):
        (self.root / filename).write_text(text, encoding="utf-8")

    def test_tree_excludes_workspace_and_unlinked_metadata_and_keeps_versions(self):
        workspace = dict(self.package, name="hayatty", id="app", source=None)
        other = dict(self.package, version="1.0.0", id="other")
        dev = dict(self.package, name="test-only", id="dev")
        metadata = {"packages": [workspace, self.package, other, dev], "workspace_members": ["app"]}
        windows = "hayatty v1.2.3 (path with spaces)\nexample v1.2.3\nexample v1.0.0"
        mac = "example v1.2.3\nexample v1.2.3 (*)"
        result = notices.select_packages(metadata, {"Windows": windows, "macOS": mac})
        self.assertEqual(result, [(other, ["Windows"]), (self.package, ["Windows", "macOS"])])
        with self.assertRaisesRegex(ValueError, "unmatched"):
            notices.select_packages(metadata, {"Windows": "unexpected v1.2.3"})

    def test_unknown_license_fails_even_when_text_exists(self):
        self.write("LICENSE", "Some terms")
        self.package["license"] = "MIT AND LicenseRef-Unreviewed"
        with self.assertRaisesRegex(ValueError, "review"):
            notices.crate_notices(self.package)

    def test_missing_or_blank_license_fails(self):
        self.write("COPYRIGHT", "Copyright Example")
        with self.assertRaisesRegex(ValueError, "missing"):
            notices.crate_notices(self.package)
        self.write("LICENSE", "\n")
        with self.assertRaisesRegex(ValueError, "empty"):
            notices.crate_notices(self.package)

    def test_unicode_requires_additional_terms_and_keeps_copyright(self):
        self.package["license"] = "(MIT OR Apache-2.0) AND Unicode-3.0"
        self.write("LICENSE-MIT", "MIT terms")
        self.write("license-apache-2.0", "Apache terms")
        self.write("COPYRIGHT", "Copyright Example")
        with self.assertRaisesRegex(ValueError, "Unicode-3.0"):
            notices.crate_notices(self.package)
        self.write("LICENSE-UNICODE", "Unicode terms")
        self.assertEqual(
            set(notices.crate_notices(self.package).values()),
            {"MIT terms", "Apache terms", "Copyright Example", "Unicode terms"},
        )

    def test_unicode_terms_alone_do_not_cover_the_crate(self):
        self.package["license"] = "(MIT OR Apache-2.0) AND Unicode-3.0"
        self.write("LICENSE-UNICODE", "Unicode terms")
        with self.assertRaisesRegex(ValueError, "missing"):
            notices.crate_notices(self.package)

    def test_objc2_must_match_reviewed_revision(self):
        self.package["repository"] = notices.OBJC2
        self.write(".cargo_vcs_info.json", json.dumps({"git": {"sha1": "0" * 40}}))
        with self.assertRaisesRegex(ValueError, "revision"):
            notices.crate_notices(self.package)
        sha = "d7d2fa23ceaa5e6096c923b081040e5d81b3b9df"
        self.write(".cargo_vcs_info.json", json.dumps({"git": {"sha1": sha}}))
        files = notices.crate_notices(self.package)
        self.assertIn(f"{notices.OBJC2}/blob/{sha}/LICENSE.md", files)

    def test_rust_preserves_escaped_copyright_and_detects_format_change(self):
        source = (
            '<h2 id="longer-version">Longer version</h2><p>Copyright: A &amp; B</p>'
            '<h2 id="out-of-tree-dependencies">Out-of-tree dependencies</h2>'
            '<h3>📦 sample-1</h3><p><b>License:</b> MIT</p>'
            '<summary><code>LICENSE</code></summary><pre>A &lt;B&gt;\n\nTerms</pre>'
        )
        header, sections = notices.rust_notices(source)
        self.assertIn("Copyright: A & B", header)
        self.assertEqual(sections, [("sample-1", "MIT", {"LICENSE": "A <B>\n\nTerms"})])
        with self.assertRaises(ValueError):
            notices.rust_notices(source.replace("summary", "title"))

    def test_rust_licenses_need_corresponding_terms(self):
        with self.assertRaisesRegex(ValueError, "review"):
            notices.standard_terms("License: Apache-2.0 AND LicenseRef-New", self.root)

    def test_check_is_read_only_and_detects_stale_or_missing_notices(self):
        path = self.root / "THIRD-PARTY-NOTICES.txt"
        with self.assertRaises(ValueError):
            notices.update(path, "crate 1\n", check=True)
        notices.update(path, "crate 1\n", check=False)
        notices.update(path, "crate 1\n", check=True)
        with self.assertRaises(ValueError):
            notices.update(path, "crate 2\n", check=True)
        self.assertEqual(path.read_bytes(), b"crate 1\n")


if __name__ == "__main__":
    unittest.main()
