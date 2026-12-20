#!/bin/bash
set -euo pipefail
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/stage.XXXXXXXX")
mounted=false
cleanup() {
    if $mounted; then
        hdiutil detach -quiet "$stage/mount" || return 1
    fi
    rm -rf -- "$stage"
}
trap cleanup EXIT
mkdir -p "$stage/image" "$stage/mount"
app="$stage/image/Hayatty.app"
bash packaging/bundle-macos.sh "$1" "$app"
archive=dist/hayatty-macos-arm64.tar.gz
pkg=dist/hayatty-macos-arm64.pkg
tar -czf "$archive" -C "$stage/image" Hayatty.app
pkgbuild --component "$app" --install-location /Applications --identifier dev.owayo.hayatty \
    --version "${HAYATTY_VERSION:-0.0.0}" "$pkg"
pkgutil --payload-files "$pkg" > "$stage/payload"
awk '/Hayatty.app\/Contents\/MacOS\/hayatty$/ { found=1 } END { exit !found }' "$stage/payload"

ln -s /Applications "$stage/image/Applications"
dmg="$stage/hayatty-macos-arm64.dmg"
for attempt in 1 2 3; do
    if hdiutil create -quiet -ov -volname Hayatty -srcfolder "$stage/image" -fs HFS+ -format UDZO "$dmg"; then
        break
    fi
    [[ $attempt -lt 3 ]] || exit 1
    sleep "$((attempt * 5))"
done
hdiutil verify -quiet "$dmg"
hdiutil attach -quiet -nobrowse -readonly -noautoopen -mountpoint "$stage/mount" "$dmg"
mounted=true
codesign --verify --strict "$stage/mount/Hayatty.app"
[[ $(readlink "$stage/mount/Applications") == /Applications ]]
[[ $(lipo -archs "$stage/mount/Hayatty.app/Contents/MacOS/hayatty") == arm64 ]]
hdiutil detach -quiet "$stage/mount"
mounted=false
mv -f "$dmg" dist/
