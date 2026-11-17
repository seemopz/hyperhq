#!/bin/sh
# Updates HyperHQ from a release package. Run as root on the host.
#   sh update.sh                 the newest GitHub release
#   sh update.sh v0.2.0          a given release (also the way back to an older one)
#   sh update.sh --file <pkg>    a package already on disk (hyperhq-<tag>-x86_64-linux.tar.gz)
# install.sh installs this script as `hyperhq-update`.
#
# Order: refresh users and units, swap the binary with `admin update` (snapshot, restart, health
# check, rollback by itself), and only after that succeeds the web UI, so a failed update never
# leaves a new UI next to the old binary. Same version as installed: the binary step is skipped.
set -eu

repo=${HYPERHQ_REPO:-seemopz/hyperhq}
token_file=${HYPERHQ_TOKEN_FILE:-/etc/hyperhq/github.token}
config=${HYPERHQ_CONFIG:-/etc/hyperhq/hyperhq.toml}
installed=/usr/local/bin/hyperhq

die() { echo "update: $*" >&2; exit 1; }

file=""
tag=""
case "${1:-}" in
    --file) [ $# -eq 2 ] || die "usage: update.sh --file <package.tar.gz>"; file=$2 ;;
    -*) die "usage: update.sh [vX.Y.Z | --file <package.tar.gz>]" ;;
    "") ;;
    *) [ $# -eq 1 ] || die "one tag at most"; tag=$1 ;;
esac
if [ -n "$tag" ]; then
    case "$tag" in v[0-9]*.[0-9]*.[0-9]*) ;; *) die "not a release tag: $tag (e.g. v0.2.0)" ;; esac
    case "$tag" in *[!0-9A-Za-z.+-]*) die "not a release tag: $tag" ;; esac
fi
[ "$(id -u)" -eq 0 ] || die "run as root"
[ "$(uname -m)" = x86_64 ] || die "releases exist for x86_64 Linux only, this host is $(uname -m)"
[ -x "$installed" ] || die "HyperHQ is not installed: run ops/install.sh first (ops/README.md, Install)"
for cmd in tar sha256sum; do command -v "$cmd" >/dev/null || die "$cmd is missing"; done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ -z "$file" ]; then
    for cmd in curl python3; do command -v "$cmd" >/dev/null || die "$cmd is missing (apt install $cmd)"; done
    # The repository is private: a fine-grained token with read access to its contents.
    [ -r "$token_file" ] || die "no GitHub token in $token_file (ops/README.md, Updates)"
    # The header goes through a file (`-H @file`), so the token never shows in the process list.
    printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$token_file")" >"$work/auth"
    auth="@$work/auth"
    if [ -n "$tag" ]; then path="releases/tags/$tag"; else path="releases/latest"; fi
    curl -fsS -H "$auth" -H "Accept: application/vnd.github+json" \
        "https://api.github.com/repos/$repo/$path" -o "$work/release.json" \
        || die "could not read $path of $repo (token valid? release published?)"
    # Line 1: the tag; then one line per asset: name, a tab, its API url.
    python3 -I -c '
import json, sys
r = json.load(open(sys.argv[1]))
print(r["tag_name"])
for a in r.get("assets", []):
    print(a["name"] + "\t" + a["url"])
' "$work/release.json" >"$work/assets"
    tag=$(head -n 1 "$work/assets")
    case "$tag" in v[0-9]*) ;; *) die "unexpected tag from GitHub: $tag" ;; esac
    case "$tag" in *[!0-9A-Za-z.+-]*) die "unexpected tag from GitHub: $tag" ;; esac
    pkg="hyperhq-$tag-x86_64-linux.tar.gz"
    for name in "$pkg" SHA256SUMS; do
        url=$(awk -F '\t' -v n="$name" 'NR > 1 && $1 == n { print $2 }' "$work/assets")
        [ -n "$url" ] || die "release $tag has no $name yet (the artifacts job may still run)"
        curl -fsSL -H "$auth" -H "Accept: application/octet-stream" "$url" -o "$work/$name" \
            || die "download of $name failed"
    done
    (cd "$work" && sha256sum -c --strict SHA256SUMS) >/dev/null || die "checksum of $pkg does not match"
    file="$work/$pkg"
fi

[ -f "$file" ] || die "no such package: $file"
tar -C "$work" -xzf "$file" || die "$file is not a HyperHQ package"
dir=$(find "$work" -mindepth 1 -maxdepth 1 -type d -name 'hyperhq-*-linux' | head -n 1)
[ -n "$dir" ] && [ -x "$dir/hyperhq" ] && [ -f "$dir/web/index.html" ] && [ -f "$dir/ops/install.sh" ] \
    || die "$file is not a HyperHQ package"

new=$("$dir/hyperhq" --version) || die "the packaged binary does not run on this host"
old=$("$installed" --version)
echo "installed: $old, package: $new"

# install.sh runs twice and is written for a first install, so its output is shown only on failure.
# $1: the message on failure, the rest: install.sh's arguments.
run_install() {
    msg=$1; shift
    sh "$dir/ops/install.sh" "$@" >"$work/install.log" 2>&1 || { cat "$work/install.log" >&2; die "$msg"; }
}

# Users, units and the update script itself; it runs the sandbox check first.
run_install "install.sh failed, nothing was updated"
echo "sandbox check passed; users, units and hyperhq-update refreshed"
if [ "$new" = "$old" ]; then
    echo "binary unchanged: skipping admin update"
else
    "$installed" --config "$config" admin update "$dir/hyperhq" \
        || die "admin update failed; the previous binary is back and the web UI is unchanged"
fi
run_install "installing the web UI failed; the binary is $new already" --web "$dir/web"
echo "updated to $new. Reload open browser tabs."
