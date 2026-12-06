#!/bin/sh
# Updates HyperHQ from a release package. Run as root on the host.
#   sh update.sh                 the newest GitHub release
#   sh update.sh v0.2.0          a given release (also the way back to an older one)
#   sh update.sh --file <pkg>    a package already on disk (hyperhq-<tag>-x86_64-linux.tar.gz)
#   sh update.sh --pr 152 [--commit <sha>]
#                                the CI build of an open pull request (its newest one, or the one of
#                                that head commit), to try it before the merge; back with `sh update.sh`
#   --with-migrations            also install a pull request build that adds database migrations
#                                (the way back is then `admin rollback --restore`, ops/README.md)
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
usage="usage: update.sh [vX.Y.Z | --file <package.tar.gz> | --pr <number> [--commit <sha>]] [--with-migrations]"

file=""
tag=""
pr=""
commit=""
migrations_ok=""
while [ $# -gt 0 ]; do
    case "$1" in
        --file) [ $# -ge 2 ] || die "$usage"; file=$2; shift 2 ;;
        --pr) [ $# -ge 2 ] || die "$usage"; pr=$2; shift 2 ;;
        --commit) [ $# -ge 2 ] || die "$usage"; commit=$2; shift 2 ;;
        --with-migrations) migrations_ok=1; shift ;;
        -*) die "$usage" ;;
        *) [ -z "$tag" ] || die "one tag at most"; tag=$1; shift ;;
    esac
done
sources=0
for s in "$file" "$tag" "$pr"; do [ -z "$s" ] || sources=$((sources + 1)); done
[ "$sources" -le 1 ] || die "$usage"
[ -z "$commit" ] || [ -n "$pr" ] || die "--commit goes with --pr"
if [ -n "$tag" ]; then
    case "$tag" in v[0-9]*.[0-9]*.[0-9]*) ;; *) die "not a release tag: $tag (e.g. v0.2.0)" ;; esac
    case "$tag" in *[!0-9A-Za-z.+-]*) die "not a release tag: $tag" ;; esac
fi
if [ -n "$pr" ]; then
    case "$pr" in ''|*[!0-9]*|0*) die "not a pull request number: $pr" ;; esac
fi
if [ -n "$commit" ]; then
    case "$commit" in *[!0-9a-f]*) die "not a commit: $commit (hex, e.g. 1a2b3c4)" ;; esac
    [ ${#commit} -ge 7 ] && [ ${#commit} -le 40 ] || die "not a commit: $commit (7 to 40 hex digits)"
fi
[ "$(id -u)" -eq 0 ] || die "run as root"
[ "$(uname -m)" = x86_64 ] || die "releases exist for x86_64 Linux only, this host is $(uname -m)"
[ -x "$installed" ] || die "HyperHQ is not installed: run ops/install.sh first (ops/README.md, Install)"
for cmd in tar sha256sum; do command -v "$cmd" >/dev/null || die "$cmd is missing"; done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ -z "$file" ]; then
    for cmd in curl python3; do command -v "$cmd" >/dev/null || die "$cmd is missing (apt install $cmd)"; done
    # The repository is private: a fine-grained token with read access to its contents (and to
    # its Actions, for --pr).
    [ -r "$token_file" ] || die "no GitHub token in $token_file (ops/README.md, Updates)"
    # The header goes through a file (`-H @file`), so the token never shows in the process list.
    printf 'Authorization: Bearer %s\n' "$(tr -d '[:space:]' <"$token_file")" >"$work/auth"
    auth="@$work/auth"
fi

if [ -n "$pr" ]; then
    # The ci workflow's package job uploads the artifact hyperhq-pr-<n> for every push to the PR.
    curl -fsS -H "$auth" -H "Accept: application/vnd.github+json" \
        "https://api.github.com/repos/$repo/actions/artifacts?name=hyperhq-pr-$pr&per_page=100" \
        -o "$work/artifacts.json" \
        || die "could not list the builds of pull request $pr (does the token have Actions: Read-only?)"
    # One line: id, head commit, digest (or -), download url; the newest live build (of the commit).
    python3 -I -c '
import json, sys
arts = json.load(open(sys.argv[1])).get("artifacts", [])
want = sys.argv[2]
live = [a for a in arts if not a.get("expired") and a.get("workflow_run", {}).get("head_sha", "").startswith(want)]
live.sort(key=lambda a: a.get("created_at", ""), reverse=True)
if live:
    a = live[0]
    print(a["id"], a["workflow_run"]["head_sha"], a.get("digest") or "-", a["archive_download_url"], sep="\t")
' "$work/artifacts.json" "$commit" >"$work/artifact"
    [ -s "$work/artifact" ] || die "no build of pull request $pr${commit:+ at $commit} (still running, failed, or older than 14 days?)"
    IFS="$(printf '\t')" read -r _id head digest url <"$work/artifact"
    case "$head" in *[!0-9a-f]*|'') die "unexpected commit from GitHub: $head" ;; esac
    echo "pull request $pr, commit $head"
    curl -fsSL -H "$auth" "$url" -o "$work/artifact.zip" || die "download of the build of pull request $pr failed"
    case "$digest" in
        sha256:*) [ "$(sha256sum "$work/artifact.zip" | cut -d ' ' -f 1)" = "${digest#sha256:}" ] \
            || die "the download does not match the digest GitHub lists" ;;
    esac
    pkg="hyperhq-pr$pr-x86_64-linux.tar.gz"
    # Only these two names come out of the zip, so nothing else in it lands anywhere.
    python3 -I -c '
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
for name in sys.argv[3:]:
    with z.open(name) as src, open(sys.argv[2] + "/" + name, "wb") as dst:
        dst.write(src.read())
' "$work/artifact.zip" "$work" "$pkg" SHA256SUMS 2>/dev/null || die "the build of pull request $pr has no $pkg"
    (cd "$work" && sha256sum -c --strict SHA256SUMS) >/dev/null || die "checksum of $pkg does not match"
    file="$work/$pkg"
elif [ -z "$file" ]; then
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

# A pull request build says which one it is and which migrations it adds (the package job in
# .github/workflows/ci.yml). Read as text, never run.
if [ -f "$dir/BUILD" ]; then
    build() { sed -n "s/^$1=//p" "$dir/BUILD" | head -n 1; }
    if [ -n "$pr" ]; then
        [ "$(build pr)" = "$pr" ] && [ "$(build commit)" = "$head" ] \
            || die "the package is not the build of pull request $pr at $head"
    fi
    added=$(build migrations)
    echo "pull request build $(build version) (PR $(build pr), commit $(build commit))"
    if [ -n "$added" ]; then
        [ -n "$migrations_ok" ] || die "this build adds the migrations $added; a release cannot read the \
database afterwards, and the way back loses all work since. Pass --with-migrations to install it anyway"
        echo "adds the migrations $added: the way back is admin rollback --restore (ops/README.md)"
    fi
elif [ -n "$pr" ]; then
    die "the package of pull request $pr has no BUILD file"
fi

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
