#!/bin/sh
# Builds the macOS package of a release: the runner and client binary, hyperhq-procs, hyperhq-ui,
# the launcher app and its LaunchAgent, and the root helper's LaunchDaemon. On an Apple silicon Mac:
#   sh scripts/package-macos.sh <tag> <folder>
# SHA256SUMS-macos is a file of its own: ops/update.sh checks every file named in SHA256SUMS.
set -eu
[ $# -eq 2 ] || { echo "usage: package-macos.sh <tag> <folder>" >&2; exit 2; }
[ "$(uname -sm)" = "Darwin arm64" ] || { echo "needs an Apple silicon Mac" >&2; exit 1; }
mkdir -p "$2"
out=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."

name="hyperhq-$1-aarch64-apple-darwin"
[ ! -e "$out/$name" ] || { echo "$out/$name exists already" >&2; exit 1; }
# As old as the launcher's target (mac/launcher/build.sh).
MACOSX_DEPLOYMENT_TARGET=15.0 cargo build --release --locked -p hyperhq
mkdir "$out/$name"
cp "${CARGO_TARGET_DIR:-target}/release/hyperhq" "$out/$name/"
sh mac/procs/build.sh "$out/$name"
sh mac/ui/build.sh "$out/$name"
sh mac/launcher/build.sh "$out/$name"
cp mac/launcher/dev.hyperhq.runner.plist mac/root-helper/dev.hyperhq.root-helper.plist "$out/$name/"
codesign --verify --strict "$out/$name/hyperhq" "$out/$name/hyperhq-procs" "$out/$name/hyperhq-ui" \
    "$out/$name/HyperHQ Runner.app"
# No AppleDouble files (._*) from extended attributes.
COPYFILE_DISABLE=1 tar -C "$out" -czf "$out/$name.tar.gz" "$name"
(cd "$out" && shasum -a 256 "$name.tar.gz" > SHA256SUMS-macos)
