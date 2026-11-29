#!/bin/sh
# Builds hyperhq-procs into a folder (Apple silicon only).
#   sh mac/procs/build.sh <folder>
set -eu
[ $# -eq 1 ] || { echo "usage: build.sh <folder>" >&2; exit 2; }
swiftc -O -target arm64-apple-macos15.0 -o "$1/hyperhq-procs" "$(dirname "$0")/main.swift"
