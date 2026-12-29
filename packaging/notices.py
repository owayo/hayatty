"""Generate THIRD-PARTY-NOTICES.txt offline from the locked graph and Rust sysroot.

Run 'cargo fetch --locked --manifest-path spike/Cargo.toml' first to cache all
targets. Run 'python -B packaging/notices.py --check' to verify without writing.
"""

import argparse
import hashlib
import html
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "THIRD-PARTY-NOTICES.txt"
WINDOWS = "x86_64-pc-windows-msvc"
MACOS = "aarch64-apple-darwin"
CARGO_FLAGS = ("--locked", "--offline", "--manifest-path", "spike/Cargo.toml")

# Review the entire expression, including any additional AND obligations.
REVIEWED = {
    "MIT", "BSD-3-Clause", "0BSD", "MIT OR BSD-3-Clause", "Unlicense OR MIT",
    "MIT OR Apache-2.0", "Apache-2.0 OR MIT", "0BSD OR Apache-2.0",
    "0BSD OR MIT OR Apache-2.0", "Zlib OR Apache-2.0 OR MIT",
    "MIT OR Zlib OR Apache-2.0", "(MIT OR Apache-2.0) AND Unicode-3.0",
}
NOTICE_FILE = re.compile(
    r"(LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE|UNLICENSE|AUTHORS|PATENTS)([-._].*)?", re.I
)

# These crates omit the repository-level notice from their crates.io archives.
# Each revision's LICENSE.md is the same file. Verify before adding revisions.
OBJC2 = "https://github.com/madsmtm/objc2"
OBJC2_REVISIONS = {
    "b4167b582b2f75f9a1be75495c41b765344fd03c",  # block2
    "8852b424193ca41602281b3d7540d7c8ed51e49a",  # dispatch2
    "d7d2fa23ceaa5e6096c923b081040e5d81b3b9df",  # objc2
    "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b",  # framework crates
    "8d214f5477365ffcbcbb7de058c86ed9a518efb7",  # objc2-encode
}
OBJC2_SHA256 = "7f976f7e9cb2d87df7230606feb932c3f21ac0e664045a775b600046ff850c54"


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, encoding="utf-8")


def select_packages(metadata, trees):
    """Join target-specific normal edges to manifests without host-specific paths."""
    members = set(metadata["workspace_members"])
    index = {}
    for pkg in metadata["packages"]:
        key = f"{pkg['name']} v{pkg['version']}"
        if key in index:
            raise ValueError(f"ambiguous package source for {key}")
        index[key] = pkg

    selected = {}
    for platform, tree in trees.items():
        for line in tree.splitlines():
            key = " ".join(line.split()[:2])
            if key not in index:
                raise ValueError(f"unmatched cargo tree entry: {line}")
            pkg = index[key]
            if pkg["id"] in members:
                continue
            if pkg["source"] != "registry+https://github.com/rust-lang/crates.io-index":
                raise ValueError(f"review non-crates.io source for {key}")
            selected.setdefault(key, set()).add(platform)
        if not any(platform in targets for targets in selected.values()):
            raise ValueError(f"no dependencies found for {platform}")
    return [(index[key], sorted(selected[key])) for key in sorted(selected)]


def runtime_packages():
    metadata = json.loads(command("cargo", "metadata", *CARGO_FLAGS, "--format-version", "1"))

    def tree(target, *options):
        return command(
            "cargo", "tree", *CARGO_FLAGS, "-p", "hayatty", "--target", target,
            "-e", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}", *options,
        )

    return select_packages(metadata, {
        "Windows": tree(WINDOWS) + tree(WINDOWS, "--features", "store"),
        "macOS": tree(MACOS),
    })


def normalize(text):
    # Ignore differing checkout line endings and trailing whitespace.
    return "\n".join(line.rstrip() for line in text.splitlines()).strip("\n")


def read_notice(path):
    text = normalize(path.read_text(encoding="utf-8"))
    if not text:
        raise ValueError(f"empty license or notice: {path}")
    return text


def crate_notices(pkg):
    root = Path(pkg["manifest_path"]).parent
    license_id = pkg["license"]
    if license_id not in REVIEWED:
        raise ValueError(f"{pkg['name']}: review license {license_id!r} before distributing")
    files = {
        path.name: read_notice(path)
        for path in sorted(root.iterdir(), key=lambda p: p.name)
        if NOTICE_FILE.fullmatch(path.name) and path.is_file()
    }
    if pkg.get("repository") == OBJC2:
        sha = json.loads((root / ".cargo_vcs_info.json").read_text(encoding="utf-8"))["git"]["sha1"]
        if sha not in OBJC2_REVISIONS or license_id not in {"MIT", "Zlib OR Apache-2.0 OR MIT"}:
            raise ValueError(f"{pkg['name']}: review objc2 revision {sha}")
        original = Path(__file__).with_name("objc2-LICENSE.md").read_text(encoding="utf-8")
        if hashlib.sha256(original.encode()).hexdigest() != OBJC2_SHA256:
            raise ValueError("objc2-LICENSE.md does not match the reviewed upstream file")
        files[f"{OBJC2}/blob/{sha}/LICENSE.md"] = normalize(original)
        return files

    primary = [name for name in files if name.upper() != "LICENSE-UNICODE"]
    if not any(name.upper().startswith(("LICENSE", "LICENCE", "UNLICENSE")) for name in primary):
        raise ValueError(f"{pkg['name']}: missing license text")
    if "AND Unicode-3.0" in license_id and "LICENSE-UNICODE" not in files:
        raise ValueError(f"{pkg['name']}: missing Unicode-3.0 license text")
    return files


def rust_notices(source):
    """Extract the bundled standard library notice, keeping the upstream text."""
    _, content = source.split('<h2 id="longer-version">', 1)
    header, dependencies = content.split('<h2 id="out-of-tree-dependencies">', 1)
    _, header = header.split("</h2>", 1)
    header = html.unescape(re.sub("<[^>]+>", "", header))
    header = "\n".join(line.strip() for line in header.splitlines() if line.strip())
    sections = []
    for entry in dependencies.split("<h3>")[1:]:
        name, body = entry.split("</h3>", 1)
        name = html.unescape(name.removeprefix("📦 "))
        license_id = body.split("<b>License:</b> ", 1)[-1].split("</p>", 1)[0]
        files = {
            html.unescape(filename): normalize(html.unescape(text))
            for filename, text in re.findall(
                r"<summary><code>(.*?)</code></summary>\s*<pre>(.*?)</pre>", body, re.S
            )
        }
        if files:
            sections.append((name, html.unescape(license_id), files))
    count = sum(len(files) for _, _, files in sections)
    if (not count or count != source.count("<pre>") or count != source.count("<summary>")
            or "Copyright:" not in header):
        raise ValueError("review the new format of Rust's COPYRIGHT-library.html")
    return header, sorted(sections)


def standard_terms(header, directory):
    # The Rust distribution ships a separate text for each in-tree license.
    known = {"Apache-2.0", "MIT", "Unicode-3.0", "LLVM-exception", "BSD-2-Clause"}
    names = set()
    for expression in re.findall(r"^License: (.*)$", header, re.M):
        names.update(re.findall(r"[\w.-]+", expression))
    names -= {"WITH", "AND", "OR"}
    if not names or names - known:
        raise ValueError(f"review Rust standard library licenses: {sorted(names)}")
    return {name: read_notice(directory / f"{name}.txt") for name in sorted(names)}


def generate():
    doc = Path(command("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    library = (doc / "COPYRIGHT-library.html").read_text(encoding="utf-8")
    header, sections = rust_notices(library)
    terms = standard_terms(header, doc / "licenses")

    # Reference identical texts once, preserving the filenames for each source.
    texts = {}
    lines = [
        "Hayatty third-party notices",
        "===========================",
        "",
        "Generated by packaging/notices.py from spike/Cargo.lock and the Rust toolchain.",
        "Bracketed numbers refer to the full notices at the end of this file.",
        "",
        "Application dependencies",
        "------------------------",
        f"Windows ({WINDOWS}, including Store) and macOS ({MACOS}).",
        "Build, test and procedural macro dependencies are excluded.",
    ]

    def reference(files):
        for filename, text in sorted(files.items()):
            number = texts.setdefault(text, len(texts) + 1)
            lines.append(f"  [{number}] {filename}")

    for pkg, platforms in runtime_packages():
        lines += ["", f"{pkg['name']} {pkg['version']} ({', '.join(platforms)})",
                  f"  License: {pkg['license']}"]
        files = crate_notices(pkg)
        if pkg.get("repository") == OBJC2:
            if pkg["authors"]:
                authors = [author.partition(" <")[0] for author in pkg["authors"]]
                lines.append("  Authors: " + ", ".join(authors))
            files["MIT terms (Rust license template)"] = terms["MIT"]
        reference(files)

    lines += [
        "", "Rust Standard Library", "---------------------",
        command("rustc", "--version").strip(), "Source: share/doc/rust/COPYRIGHT-library.html",
        "", header, "",
    ]
    reference(terms)
    lines += [
        "", "Supplementary notices supplied with the Rust Standard Library",
        "-------------------------------------------------------------",
        "Rust supplies these texts for the library across all of its targets.",
        "Some of these components are specific to other targets.",
    ]
    for name, license_id, files in sections:
        lines += ["", name, f"  License: {license_id}"]
        reference(files)
    lines += ["", "License and notice texts", "------------------------"]
    for text, number in texts.items():
        lines += ["", f"[{number}]", "", text]
    return "\n".join(lines) + "\n"


def update(path, generated, *, check):
    if check:
        if not path.is_file() or path.read_text(encoding="utf-8") != generated:
            raise ValueError(f"{path.name} is missing or stale. Run python -B packaging/notices.py")
    else:
        path.write_bytes(generated.encode("utf-8"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the committed notices differ")
    args = parser.parse_args()
    try:
        update(OUTPUT, generate(), check=args.check)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f"notices: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
