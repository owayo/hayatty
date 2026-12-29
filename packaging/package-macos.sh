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
version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$app/Contents/Info.plist")
notices=Hayatty.app/Contents/Resources/THIRD-PARTY-NOTICES.txt
tar -xOzf "$archive" "$notices" | cmp THIRD-PARTY-NOTICES.txt -
components="$stage/components.plist"
pkgbuild --analyze --root "$stage/image" "$components"
[[ $(plutil -extract 0.RootRelativeBundlePath raw "$components") == Hayatty.app ]]
plutil -replace 0.BundleIsRelocatable -bool NO "$components"
pkgbuild --root "$stage/image" --component-plist "$components" \
    --install-location /Applications --identifier dev.owayo.hayatty \
    --version "$version" "$pkg"
pkgutil --payload-files "$pkg" > "$stage/payload"
awk '/Hayatty.app\/Contents\/MacOS\/hayatty$/ { found=1 } END { exit !found }' "$stage/payload"
awk '/Hayatty\.app\/Contents\/Resources\/THIRD-PARTY-NOTICES\.txt$/ { found=1 } END { exit !found }' "$stage/payload"

# An empty <relocate/> is normal. A child would allow updating a copy elsewhere.
pkgutil --expand "$pkg" "$stage/expanded"
fixed='boolean(/pkg-info[@install-location="/Applications" and not(@relocatable="true")
    and not(relocate/*) and bundle[@id="dev.owayo.hayatty" and @path="./Hayatty.app"]])'
[[ $(xmllint --xpath "$fixed" "$stage/expanded/PackageInfo") == true ]] || {
    echo "Expected a fixed installation at /Applications/Hayatty.app" >&2
    exit 1
}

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
cmp THIRD-PARTY-NOTICES.txt "$stage/mount/$notices"
[[ $(readlink "$stage/mount/Applications") == /Applications ]]
[[ $(lipo -archs "$stage/mount/Hayatty.app/Contents/MacOS/hayatty") == arm64 ]]
hdiutil detach -quiet "$stage/mount"
mounted=false
mv -f "$dmg" dist/
