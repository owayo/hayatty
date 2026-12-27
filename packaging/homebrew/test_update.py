import hashlib
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from update import published_version, update_cask, verify_dmg


class HomebrewTests(unittest.TestCase):
    def test_only_accept_latest_stable_tag(self):
        release = dict(tagName="v26.12.111", isDraft=False, isPrerelease=False)
        for tag in ("", "v26.12.111"):
            self.assertEqual(published_version(release, tag), "26.12.111")
        with self.assertRaises(ValueError):
            published_version(release, "v26.12.110")
        for change in (dict(isDraft=True), dict(isPrerelease=True), dict(tagName="v26.12.111-rc1")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                published_version(release | change, "")

    def test_checksum_must_match_one_exact_dmg(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            dmg = root / "hayatty-26.12.111-macos-arm64.dmg"
            dmg.write_bytes(b"test dmg")
            digest = hashlib.sha256(dmg.read_bytes()).hexdigest()
            sums = root / "SHA256SUMS-26.12.111.txt"
            entry = f"{digest}  {dmg.name}\n"
            sums.write_text(entry + entry.replace(".dmg", ".pkg"), encoding="ascii")
            self.assertEqual(verify_dmg(root, "26.12.111"), digest)
            for invalid in ("", entry * 2, entry.replace(".dmg", ".zip"), entry.replace(digest, "0" * 64)):
                sums.write_text(invalid, encoding="ascii")
                with self.assertRaises(ValueError):
                    verify_dmg(root, "26.12.111")

    def test_only_update_once_and_never_downgrade(self):
        def cask(version, sha):
            return f'cask "hayatty" do\n  version "{version}"\n  sha256 "{sha}"\n  app "Hayatty.app"\nend\n'

        old = cask("26.12.111", "a" * 64)
        new = cask("27.1.100", "b" * 64)
        self.assertEqual(update_cask(old, "27.1.100", "b" * 64), new)
        self.assertEqual(update_cask(new, "27.1.100", "b" * 64), new)
        for bad in (new, old, old + old, old.replace("sha256", "sha1")):
            with self.assertRaises(ValueError):
                update_cask(bad, "26.12.111", "c" * 64)


if __name__ == "__main__":
    unittest.main()
