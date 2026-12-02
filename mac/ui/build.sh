#!/bin/sh
# Builds hyperhq-ui into a folder (Apple silicon only).
#   sh mac/ui/build.sh <folder>
set -eu
[ $# -eq 1 ] || { echo "usage: build.sh <folder>" >&2; exit 2; }
src=$(dirname "$0")
swiftc -O -target arm64-apple-macos15.0 -o "$1/hyperhq-ui" "$src/core.swift" "$src/main.swift"
