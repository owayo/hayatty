"""Update the Apple silicon cask from the latest published Hayatty release."""

import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

REPO = "owayo/hayatty"
VERSION = r"[0-9]{2}\.(?:[1-9]|1[0-2])\.[1-9][0-9]{2,}"
SHA = r"[0-9a-f]{64}"


def published_version(release, expected_tag):
    tag = release["tagName"]
    if release["isDraft"] or release["isPrerelease"] or not re.fullmatch("v" + VERSION, tag):
        raise ValueError(f"Not a stable Hayatty release: {tag}")
    if expected_tag and expected_tag != tag:
        raise ValueError(f"Expected {expected_tag}, latest release is {tag}")
    return tag[1:]


def verify_dmg(directory, version):
    name = f"hayatty-{version}-macos-arm64.dmg"
    dmg = directory / name
    sums = (directory / f"SHA256SUMS-{version}.txt").read_text(encoding="ascii")
    hashes = re.findall(rf"^({SHA})  {re.escape(name)}$", sums, re.MULTILINE)
    with dmg.open("rb") as file:
        digest = hashlib.file_digest(file, "sha256").hexdigest()
    if not dmg.stat().st_size or hashes != [digest]:
        raise ValueError(f"Missing, duplicate or incorrect SHA-256 for {name}")
    return digest


def update_cask(text, version, digest):
    version_line = re.compile(rf'^  version "({VERSION})"$', re.MULTILINE)
    sha_line = re.compile(rf'^  sha256 "({SHA})"$', re.MULTILINE)
    versions = version_line.findall(text)
    hashes = sha_line.findall(text)
    if len(versions) != 1 or len(hashes) != 1:
        raise ValueError("Expected one version and SHA-256 in the Hayatty cask")
    current = versions[0]
    if tuple(map(int, current.split("."))) > tuple(map(int, version.split("."))):
        raise ValueError(f"Refusing to downgrade Hayatty {current} to {version}")
    if current == version and hashes[0] != digest:
        raise ValueError(f"The checksum for Hayatty {version} has changed")
    text = version_line.sub(f'  version "{version}"', text)
    return sha_line.sub(f'  sha256 "{digest}"', text)


def main(cask, expected_tag):
    release = json.loads(subprocess.check_output([
        "gh", "release", "view", "-R", REPO, "--json", "tagName,isDraft,isPrerelease",
    ]))
    version = published_version(release, expected_tag)
    with TemporaryDirectory() as directory:
        subprocess.run([
            "gh", "release", "download", f"v{version}", "-R", REPO, "--dir", directory,
            "--pattern", f"hayatty-{version}-macos-arm64.dmg",
            "--pattern", f"SHA256SUMS-{version}.txt",
        ], check=True, stdout=sys.stderr)
        digest = verify_dmg(Path(directory), version)
    before = cask.read_text(encoding="utf-8")
    after = update_cask(before, version, digest)
    if before != after:
        cask.write_text(after, encoding="utf-8", newline="\n")
    print(version)


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
