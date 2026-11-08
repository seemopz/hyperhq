#!/bin/sh
# Sandbox feasibility check for HyperHQ runs inside a container (docs/release-plan.md, phase 2).
# Run on a machine with Docker (OrbStack, Docker Desktop, Docker on Linux):
#   sh docker-sandbox-check.sh
#   SECCOMP=path/to/profile.json sh docker-sandbox-check.sh   # a custom profile instead of unconfined
# Builds a small test image (hyperhq-sandbox-spike) and starts throwaway containers; nothing else.
# Exit 0 = some option set lets bwrap run as an unprivileged user with HyperHQ's flags.
set -eu
image=hyperhq-sandbox-spike
seccomp=${SECCOMP:-unconfined}
command -v docker >/dev/null || { echo "FAIL: docker not found"; exit 2; }

show() { printf '%-48s %s\n' "$1" "$2"; }

show "docker server" "$(docker info --format '{{.OperatingSystem}}, kernel {{.KernelVersion}}, {{.Architecture}}')"
show "docker security options" "$(docker info --format '{{.SecurityOptions}}')"
show "seccomp profile under test" "$seccomp"

docker build -q -t "$image" - >/dev/null <<'DOCKERFILE'
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends bubblewrap ca-certificates \
    && rm -rf /var/lib/apt/lists/* && useradd --uid 10001 --user-group --no-create-home wb-test
DOCKERFILE

# Read inside the container, where the kernel and Docker's /proc overmounts apply.
docker run --rm "$image" sh -c '
  for k in kernel/unprivileged_userns_clone user/max_user_namespaces kernel/apparmor_restrict_unprivileged_userns; do
    if [ -r /proc/sys/$k ]; then v=$(cat /proc/sys/$k); else v=n/a; fi
    printf "%-48s %s\n" "$k" "$v"
  done
  printf "%-48s %s\n" bwrap "$(bwrap --version)"'

# Runs in the container as wb-test: the bwrap call of sandbox-check.sh (HyperHQ's flags, a planted
# settings dir, repo config and hooks), then the same checks. Prints PASS or what failed.
inner='set -u
task=$(mktemp -d /tmp/ghq-sbx.XXXXXX)
mkdir -p "$task/.claude" "$task/repo.git/hooks"
echo planted >"$task/.claude/settings.json"
echo "[core]" >"$task/repo.git/config"
if ! bwrap --unshare-all --share-net --die-with-parent \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
    --ro-bind /etc/resolv.conf /etc/resolv.conf --ro-bind /etc/ssl /etc/ssl \
    --proc /proc --dev /dev --tmpfs /tmp --bind "$task" /work \
    --ro-bind "$task/repo.git/config" /work/repo.git/config \
    --ro-bind "$task/repo.git/hooks" /work/repo.git/hooks \
    --tmpfs /work/.claude --remount-ro /work/.claude --chdir /work \
    /bin/sh -c "touch /work/ok; if ls /var/lib >/dev/null 2>&1; then touch /work/leak; fi
      if [ -e /work/.claude/settings.json ]; then touch /work/settings-seen; fi
      if touch /work/.claude/x 2>/dev/null; then touch /work/mask-writable; fi
      if echo x >>/work/repo.git/config 2>/dev/null; then touch /work/config-writable; fi
      if touch /work/repo.git/hooks/post-checkout 2>/dev/null; then touch /work/hooks-writable; fi
      if head -c1 /proc/kcore >/dev/null 2>&1; then touch /work/kcore-readable; fi" 2>"$task.err"
then echo "bwrap: $(head -n1 "$task.err")"; exit 1; fi
bad=""
[ -e "$task/ok" ] || bad="$bad task-folder-not-writable"
[ -e "$task/leak" ] && bad="$bad /var/lib-visible"
{ [ -e "$task/settings-seen" ] || [ -e "$task/mask-writable" ]; } && bad="$bad .claude-not-masked"
[ -e "$task/config-writable" ] && bad="$bad repo-config-writable"
[ -e "$task/hooks-writable" ] && bad="$bad repo-hooks-writable"
[ -e "$task/kcore-readable" ] && bad="$bad /proc/kcore-readable"
[ -z "$bad" ] && echo PASS || { echo "checks failed:$bad"; exit 1; }'

# From Docker's defaults to everything relaxed; the first passing set is the minimum.
# shortcut: option values must not contain spaces (word splitting), fine for these and plain paths.
minimum=""
for opts in \
    "" \
    "--security-opt seccomp=$seccomp" \
    "--security-opt seccomp=$seccomp --security-opt systempaths=unconfined" \
    "--security-opt seccomp=$seccomp --security-opt apparmor=unconfined" \
    "--security-opt seccomp=$seccomp --security-opt systempaths=unconfined --security-opt apparmor=unconfined"
do
    # shellcheck disable=SC2086 # $opts is a list of options on purpose
    out=$(docker run --rm --user 10001:10001 --cap-drop ALL --security-opt no-new-privileges \
        $opts "$image" sh -c "$inner" 2>&1) && ok=1 || ok=0
    show "${opts:-(docker defaults)}" "$(printf '%s' "$out" | tail -n1)"
    if [ "$ok" -eq 1 ] && [ -z "$minimum" ]; then minimum=${opts:-(docker defaults)}; fi
done

if [ -n "$minimum" ]; then
    echo "RESULT: sandbox feasible in a container; minimum options: $minimum"
    exit 0
fi
echo "RESULT: sandbox NOT feasible in a container without --privileged (see above)"
exit 1
