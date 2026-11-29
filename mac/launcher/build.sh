#!/bin/sh
# Builds "HyperHQ Runner.app" into a folder and signs it ad hoc (Apple silicon only).
#   sh mac/launcher/build.sh <folder> [swiftc options]
set -eu
[ $# -ge 1 ] || { echo "usage: build.sh <folder> [swiftc options]" >&2; exit 2; }
out=$1
shift
src=$(cd "$(dirname "$0")" && pwd)
app="$out/HyperHQ Runner.app"
mkdir -p "$app/Contents/MacOS"
cp "$src/Info.plist" "$app/Contents/Info.plist"
swiftc -O -target arm64-apple-macos15.0 "$@" -o "$app/Contents/MacOS/launcher" "$src/main.swift"
codesign --force --sign - "$app"
