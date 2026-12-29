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

require_stopped() {
    local bundle="$1" result
    # Match the executable itself, including non-GUI clients and paths through
    # symlinks. A different installation can have the same bundle identifier.
    if result=$(/usr/sbin/lsof -nP -a -d txt -F p -- "$bundle/Contents/MacOS/hayatty" 2>&1); then
        fail "$bundle は使用中です。作業を保存し、Hayatty と接続中の MCP クライアントを終了してから再実行してください。"
    else
        # lsof exits with 1 and no output when there are no matching processes.
        [[ $? == 1 && -z "$result" ]] || fail "$bundle の使用状況を確認できませんでした。"
    fi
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
            require_stopped "$app"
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
replacing=false
cleanup() {
    trap '' HUP INT TERM
    # Moving the receipt commits the update. Test the source of each rename
    # so a signal arriving just after mv cannot leave a stale shell flag.
    if "$replacing" && [[ -f "$stage/sha256" ]]; then
        if [[ ! -e "$stage/Hayatty.app" ]]; then
            mv "$app" "$stage/Hayatty.app" || return 1
        fi
        if [[ -d "$stage/previous.app" ]]; then
            [[ ! -e "$app" && ! -L "$app" ]] || return 1
            mv "$stage/previous.app" "$app" || return 1
        fi
    fi
    rm -rf "$stage"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
echo "Installing to $app"
# Only the default local install uses the signing identity chosen for this checkout.
scripts=$(dirname "$0")
identity=-
if [[ "$root" -ef /Applications && -e "$scripts/../.git" ]]; then
    identity=$(git -C "$scripts/.." config --local --get hayatty.codesignIdentity) || {
        [[ $? == 1 ]] || fail "Cannot read the local signing configuration"
        identity=-
    }
fi
bash "$scripts/bundle-macos.sh" "$source_file" "$stage/Hayatty.app" "$identity"
digest "$stage/Hayatty.app/Contents/MacOS/hayatty" > "$stage/sha256"

legacy=""
if [[ "$root" -ef /Applications && -d "$HOME/Applications/Hayatty.app" && ! "$HOME/Applications" -ef "$root" ]]; then
    exec 8<"$HOME/Applications"
    lock_directory <&8
    if managed_copy "$HOME/Applications"; then legacy="$HOME/Applications"; fi
fi
if [[ -n "$legacy" ]]; then require_stopped "$legacy/Hayatty.app"; fi
replacing=true
if "$managed"; then
    require_stopped "$app"
    mv "$app" "$stage/previous.app"
fi
mv "$stage/Hayatty.app" "$app"
if ! "$binary" --check > "$stage/check.log" 2>&1 || ! mv -f "$stage/sha256" "$receipt"; then
    cat "$stage/check.log" >&2
    exit 1
fi
if [[ -n "$legacy" ]]; then
    require_stopped "$legacy/Hayatty.app"
    rm -rf "$legacy/Hayatty.app"
    rm "$legacy/.hayatty.sha256"
fi
if [[ "$root" -ef /Applications ]]; then /usr/bin/open -n "$app"; fi
cat "$stage/check.log" || :
echo "Installed $app" || :
