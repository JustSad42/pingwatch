#!/usr/bin/env bash
set -euo pipefail

version=${1:?Usage: package.sh VERSION ARCH BUILD_MESSAGES}
arch=${2:?Missing architecture}
messages=${3:?Missing cargo build messages}
icon=$(python3 - "$messages" <<'PY'
import json
import pathlib
import sys

with open(sys.argv[1], encoding="utf-8") as stream:
    for line in stream:
        event = json.loads(line)
        if event.get("reason") == "build-script-executed":
            icon = pathlib.Path(event["out_dir"]) / "PingWatch.icns"
            if icon.is_file():
                print(icon)
                break
    else:
        sys.exit("PingWatch.icns not found in Cargo's build output")
PY
)
app="out/PingWatch.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 target/release/PingWatch "$app/Contents/MacOS/PingWatch"
install -m 644 "$icon" "$app/Contents/Resources/PingWatch.icns"
cp packaging/macos/Info.plist "$app/Contents/Info.plist"
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
lipo -verify_arch "$arch" "$app/Contents/MacOS/PingWatch"
codesign --force --sign - "$app"
codesign --verify --strict -v "$app"

name="PingWatch-macOS-$arch.zip"
ditto -c -k --keepParent "$app" "out/$name"
(
    cd out
    shasum -a 256 "$name" > "$name.sha256"
)
