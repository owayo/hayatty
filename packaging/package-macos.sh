#!/bin/bash
set -euo pipefail
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/stage.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/Hayatty.app"
bash packaging/bundle-macos.sh "$1" "$app"
archive=dist/hayatty-macos-arm64.tar.gz
pkg=dist/hayatty-macos-arm64.pkg
tar -czf "$archive" -C "$stage" Hayatty.app
pkgbuild --component "$app" --install-location /Applications --identifier dev.owayo.hayatty \
    --version "${HAYATTY_VERSION:-0.0.0}" "$pkg"
pkgutil --payload-files "$pkg" > "$stage/payload"
awk '/Hayatty.app\/Contents\/MacOS\/hayatty$/ { found=1 } END { exit !found }' "$stage/payload"
