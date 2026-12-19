#!/bin/bash
set -euo pipefail

action=${1:?Missing action}
root=${INSTALL_DIR:?Set INSTALL_DIR to a directory}
case "$root" in /*) ;; *) root="$PWD/$root" ;; esac
app="$root/Hayatty.app"
binary="$app/Contents/MacOS/hayatty"
receipt="$root/.hayatty.sha256"
fail() { echo "$*" >&2; exit 1; }
digest() { openssl dgst -sha256 < "$1" | awk '{print $NF}'; }

managed=false
if [[ -e "$app" || -L "$app" || -e "$receipt" || -L "$receipt" ]]; then
    [[ -d "$app" && ! -L "$app" && -f "$binary" && ! -L "$binary" && -f "$receipt" && ! -L "$receipt" ]] ||
        fail "Not a managed Hayatty installation: $app"
    [[ $(digest "$binary") == "$(<"$receipt")" ]] || fail "Executable changed: $app"
    [[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist") == dev.owayo.hayatty ]]
    codesign --verify --strict "$app"
    managed=true
fi
case "$action" in
    verify)
        "$managed" || fail "No local installation in $root"
        exec "$binary" --check
        ;;
    uninstall)
        if "$managed"; then
            rm -rf "$app"
            rm "$receipt"
            echo "Removed $app"
        fi
        exit 0
        ;;
    install) source_file=$2 ;;
    *) fail "Unknown action: $action" ;;
esac
mkdir -p "$root"
stage=$(mktemp -d "$root/.hayatty.XXXXXXXX")
cleanup() {
    if [[ -d "$stage/previous.app" && ! -e "$app" ]]; then mv "$stage/previous.app" "$app" || return 1; fi
    rm -rf "$stage"
}
trap cleanup EXIT
bash "$(dirname "$0")/bundle-macos.sh" "$source_file" "$stage/Hayatty.app"
digest "$stage/Hayatty.app/Contents/MacOS/hayatty" > "$stage/sha256"
if "$managed"; then mv "$app" "$stage/previous.app"; fi
mv "$stage/Hayatty.app" "$app"
if "$binary" --check && mv -f "$stage/sha256" "$receipt"; then
    echo "Installed $app"
else
    mv "$app" "$stage/Hayatty.app"
    exit 1
fi
