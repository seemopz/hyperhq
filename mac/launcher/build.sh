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
# The __RESTRICT section and the hardened runtime keep code out that others want to load
# (DYLD_INSERT_LIBRARIES): it would have the grants. With SIP off, as in Cirrus' images, only the
# section does (tried on the VM).
swiftc -O -target arm64-apple-macos15.0 "$@" -o "$app/Contents/MacOS/launcher" "$src/main.swift" \
    -Xlinker -sectcreate -Xlinker __RESTRICT -Xlinker __restrict -Xlinker /dev/null
codesign --force --sign - --options runtime --entitlements "$src/entitlements.plist" "$app"
