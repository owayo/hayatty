"""Publish the verified Release artifacts once, then check the public files."""

import hashlib
import json
import subprocess
import sys
from pathlib import Path


def release_exists(tag):
    """Only an explicit null allows creation. A failed lookup must stop the job."""
    query = """
        query($owner: String!, $repo: String!, $tag: String!) {
          repository(owner: $owner, name: $repo) {
            release(tagName: $tag) { tagName }
          }
        }
    """
    result = subprocess.run(
        [
            "gh",
            "api",
            "graphql",
            "-F",
            "owner={owner}",
            "-F",
            "repo={repo}",
            "-f",
            "tag=" + tag,
            "-f",
            "query=" + query,
        ],
        check=True,
        stdout=subprocess.PIPE,
    )
    answer = json.loads(result.stdout)
    if answer.get("errors"):
        raise ValueError(f"Could not check whether {tag} already exists")
    return answer["data"]["repository"]["release"] is not None


def publish(directory, tag):
    """Use the same checks after creation and when resuming a failed job."""
    files = sorted(directory.glob("hayatty-*"))
    files.append(directory / f"SHA256SUMS-{tag[1:]}.txt")
    expected = {}
    for path in files:
        with path.open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
            expected[path.name] = "sha256:" + digest

    if not release_exists(tag):
        subprocess.run(
            [
                "gh",
                "release",
                "create",
                tag,
                "--verify-tag",
                "--title",
                tag,
                "--generate-notes",
                *files,
            ],
            check=True,
        )

    result = subprocess.run(
        ["gh", "api", "repos/{owner}/{repo}/releases/tags/" + tag],
        check=True,
        stdout=subprocess.PIPE,
    )
    release = json.loads(result.stdout)
    if release["tag_name"] != tag or release["draft"] or release["prerelease"]:
        raise ValueError(f"Expected a published stable release for {tag}")
    assets = release["assets"]
    if sorted(a["name"] for a in assets) != sorted(expected):
        raise ValueError(f"Unexpected, duplicate or missing release assets for {tag}")
    for asset in assets:
        name = asset["name"]
        if asset["state"] != "uploaded" or asset.get("digest") != expected[name]:
            raise ValueError(f"Upload incomplete or SHA-256 mismatch for {name}")


if __name__ == "__main__":
    publish(Path(sys.argv[1]), sys.argv[2])
