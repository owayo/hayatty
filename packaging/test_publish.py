"""Exercise publication and retries without contacting GitHub."""

import hashlib
import json
import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import publish

TAG = "v26.12.111"


class PublishTest(unittest.TestCase):
    """Use a temporary directory and model GitHub responses at the CLI boundary."""

    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.packages = [
            "hayatty-26.12.111-" + suffix
            for suffix in (
                "macos-arm64.dmg",
                "macos-arm64.pkg",
                "macos-arm64.tar.gz",
                "windows-x64-setup.exe",
                "windows-x64.zip",
            )
        ]
        for name in self.packages:
            (self.root / name).write_bytes(name.encode())
        self.sums = "SHA256SUMS-26.12.111.txt"
        (self.root / self.sums).write_text(
            "".join(
                f"{hashlib.sha256(n.encode()).hexdigest()}  {n}\n"
                for n in self.packages
            ),
            encoding="ascii",
            newline="\n",
        )
        self.assets = [
            {
                "name": path.name,
                "state": "uploaded",
                "digest": "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest(),
            }
            for path in self.root.iterdir()
        ]
        self.release = dict(
            tag_name=TAG, draft=False, prerelease=False, assets=self.assets
        )
        self.exists = True
        self.creates = 0
        self.fail_verification = False
        command = patch("subprocess.run", side_effect=self.gh)
        command.start()
        self.addCleanup(command.stop)

    def gh(self, args, **kwargs):
        self.assertTrue(kwargs["check"])
        if args[:3] == ["gh", "api", "graphql"]:
            self.assertIn("tag=" + TAG, args)
            release = {"tagName": TAG} if self.exists else None
            result = {"data": {"repository": {"release": release}}}
        elif args[:3] == ["gh", "release", "create"]:
            self.assertFalse(self.exists)
            self.assertEqual(args[3], TAG)
            self.assertIn("--verify-tag", args)
            self.assertCountEqual(
                [p.name for p in args[args.index("--generate-notes") + 1 :]],
                self.packages + [self.sums],
            )
            self.exists = True
            self.creates += 1
            result = None
        else:
            self.assertEqual(
                args, ["gh", "api", "repos/{owner}/{repo}/releases/tags/" + TAG]
            )
            self.assertTrue(self.exists)
            if self.fail_verification:
                raise subprocess.CalledProcessError(1, args)
            result = self.release
        return subprocess.CompletedProcess(args, 0, json.dumps(result))

    def test_retry_after_publication_only_checks_the_assets(self):
        self.exists = False
        self.fail_verification = True
        with self.assertRaises(subprocess.CalledProcessError):
            publish.publish(self.root, TAG)
        self.fail_verification = False
        publish.publish(self.root, TAG)
        self.assertEqual(self.creates, 1)

    def test_a_failed_lookup_is_not_permission_to_create_a_release(self):
        result = {"data": {"repository": {"release": None}}, "errors": ["unavailable"]}
        with patch("subprocess.run") as command:
            command.return_value.stdout = json.dumps(result)
            with self.assertRaises(ValueError):
                publish.publish(self.root, TAG)
        command.assert_called_once()

    def test_a_missing_duplicate_or_changed_asset_stops_the_retry(self):
        for name in (self.packages[0], self.sums):
            asset = next(item for item in self.assets if item["name"] == name)
            others = [item for item in self.assets if item is not asset]
            for changes in (
                [],
                [asset, asset],
                [asset | {"state": "starter"}],
                [asset | {"digest": None}],
                [asset | {"digest": "sha256:" + "0" * 64}],
            ):
                with self.subTest(file=name, changes=changes):
                    self.release["assets"] = others + changes
                    with self.assertRaises(ValueError):
                        publish.publish(self.root, TAG)
        self.assertEqual(self.creates, 0)

    def test_only_the_stable_release_for_the_tag_may_be_reused(self):
        for key, value in (("draft", True), ("prerelease", True), ("tag_name", "older")):
            with self.subTest(key), patch.dict(self.release, {key: value}):
                with self.assertRaises(ValueError):
                    publish.publish(self.root, TAG)
        self.assertEqual(self.creates, 0)


if __name__ == "__main__":
    unittest.main()
