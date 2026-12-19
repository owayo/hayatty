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

# Keep the lock on the shell's directory descriptor until the transaction exits.
lock_directory() { /usr/bin/perl -MFcntl=:flock -e 'flock(STDIN, LOCK_EX) or die "Cannot lock install directory: $!"'; }

managed_copy() {
    local bundle="$1/Hayatty.app" stamp="$1/.hayatty.sha256"
    local executable="$bundle/Contents/MacOS/hayatty"
    [[ -d "$bundle" && ! -L "$bundle" && -f "$executable" && ! -L "$executable" &&
       -f "$stamp" && ! -L "$stamp" ]] &&
        [[ $(digest "$executable") == "$(<"$stamp")" ]] &&
        [[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$bundle/Contents/Info.plist") == dev.owayo.hayatty ]] &&
        codesign --verify --strict "$bundle"
}

if [[ "$action" == install ]]; then mkdir -p "$root"; fi
if [[ -d "$root" ]]; then
    exec 9<"$root"
    lock_directory <&9
fi
managed=false
if [[ -e "$app" || -L "$app" || -e "$receipt" || -L "$receipt" ]]; then
    managed_copy "$root" || fail "Missing or modified managed installation: $app"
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
stage=$(mktemp -d "$root/.hayatty.XXXXXXXX")
cleanup() {
    if [[ -d "$stage/previous.app" && ! -e "$app" ]]; then mv "$stage/previous.app" "$app" || return 1; fi
    rm -rf "$stage"
}
trap cleanup EXIT
echo "Installing to $app"
bash "$(dirname "$0")/bundle-macos.sh" "$source_file" "$stage/Hayatty.app"
digest "$stage/Hayatty.app/Contents/MacOS/hayatty" > "$stage/sha256"

legacy=""
if [[ "$root" -ef /Applications && -d "$HOME/Applications/Hayatty.app" && ! "$HOME/Applications" -ef "$root" ]]; then
    exec 8<"$HOME/Applications"
    lock_directory <&8
    if managed_copy "$HOME/Applications"; then legacy="$HOME/Applications"; fi
fi
# The installer may itself be running in a terminal in the app being replaced.
trap '' HUP
if "$managed" || [[ -n "$legacy" ]]; then
    targets=("$app")
    if [[ -n "$legacy" ]]; then targets+=("$legacy/Hayatty.app"); fi
    /usr/bin/osascript -l JavaScript "$(dirname "$0")/stop-macos-apps.js" "${targets[@]}"
fi
if "$managed"; then mv "$app" "$stage/previous.app"; fi
mv "$stage/Hayatty.app" "$app"
if ! "$binary" --check > "$stage/check.log" 2>&1 || ! mv -f "$stage/sha256" "$receipt"; then
    mv "$app" "$stage/Hayatty.app"
    cat "$stage/check.log" >&2
    exit 1
fi
if [[ -n "$legacy" ]]; then
    rm -rf "$legacy/Hayatty.app"
    rm "$legacy/.hayatty.sha256"
fi
if [[ "$root" -ef /Applications ]]; then /usr/bin/open -n "$app"; fi
cat "$stage/check.log" || :
echo "Installed $app" || :
