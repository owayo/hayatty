#!/bin/bash
set -euo pipefail
bin=$1
[[ $bin == */* ]] || bin="./$bin"
app=$2
identity=${3:--}
base=$(cd "$(dirname "$0")/.." && pwd)
[[ $(lipo -archs "$bin") == arm64 ]] || { echo "Expected an arm64 executable" >&2; exit 1; }
version=${HAYATTY_VERSION:-}
if [[ -z $version ]]; then
    output=$("$bin" --version)
    [[ $output == "hayatty "* ]] || { echo "Cannot read the Hayatty version" >&2; exit 1; }
    version=${output#hayatty }
fi
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Expected a numeric version" >&2; exit 1; }
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$bin" "$app/Contents/MacOS/hayatty"
install -m 644 "$base/assets/icons/app.icns" "$base/LICENSE" "$app/Contents/Resources/"
install -m 644 "$base/THIRD-PARTY-NOTICES.txt" "$app/Contents/Resources/"
install -m 644 "$base/packaging/Hayatty.sdef" "$app/Contents/Resources/"
for lang in en ja; do
    locale="$app/Contents/Resources/$lang.lproj"
    mkdir -p "$locale"
    install -m 644 "$base/packaging/$lang.lproj/InfoPlist.strings" "$locale/"
    plutil -lint "$locale/InfoPlist.strings"
done
fonts="$app/Contents/Resources/fonts"
mkdir -p "$fonts"
install -m 644 "$base/assets/fonts/"{FiraCode-Regular.ttf,FiraCode-Bold.ttf,SymbolsNerdFontMono-Regular.ttf,NOTICES.txt,SHA256SUMS} "$fonts/"
(cd "$fonts" && shasum -a 256 -c SHA256SUMS)
sed "s/@VERSION@/$version/g" "$base/packaging/Info.plist" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
minimum=$(plutil -extract LSMinimumSystemVersion raw "$app/Contents/Info.plist")
linked=$(otool -l "$app/Contents/MacOS/hayatty" | awk '$1 == "minos" {print $2}')
[[ "$linked" == "$minimum" ]] || { echo "Expected macOS $minimum, linked for $linked" >&2; exit 1; }
xmllint --noout "$app/Contents/Resources/Hayatty.sdef"
codesign --force --sign "$identity" "$app"
codesign --verify --strict "$app"
"$app/Contents/MacOS/hayatty" --check
