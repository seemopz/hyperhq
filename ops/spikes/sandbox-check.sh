#!/bin/sh
# Sandbox feasibility check for HyperHQ runs (M0 Task 0.2).
# Run as root on the target host: sh sandbox-check.sh <unprivileged-test-user>
# Read-only except for one transient systemd unit and a scratch dir under /var/lib, both removed at the end.
# Exit 0 = bwrap works for an unprivileged user inside a hardened unit.
set -eu
user=${1:?usage: sandbox-check.sh <unprivileged-test-user>}
fail=0

show() { printf '%-48s %s\n' "$1" "$2"; }
sysctl_or_na() { if [ -r "/proc/sys/$1" ]; then cat "/proc/sys/$1"; else echo n/a; fi; }

show "kernel.unprivileged_userns_clone" "$(sysctl_or_na kernel/unprivileged_userns_clone)"
show "user.max_user_namespaces" "$(sysctl_or_na user/max_user_namespaces)"
show "kernel.apparmor_restrict_unprivileged_userns" "$(sysctl_or_na kernel/apparmor_restrict_unprivileged_userns)"
show "bwrap" "$(bwrap --version 2>/dev/null || echo missing)"
show "bwrap setuid bit" "$( [ -u "$(command -v bwrap 2>/dev/null || echo /nonexistent)" ] && echo yes || echo no)"
command -v bwrap >/dev/null || { echo "FAIL: bubblewrap not installed (apt install bubblewrap)"; exit 2; }

# Not under /tmp or /var/tmp: the unit's PrivateTmp=yes hides those, and the unit then fails with
# 226/NAMESPACE before bwrap starts. The real task folders live under /var/lib/hyperhq too.
task=$(mktemp -d /var/lib/ghq-sbx.XXXXXX)
trap 'rm -rf "$task"' EXIT
# A planted settings dir, a repo config and hooks, as HyperHQ hides and protects them in every run.
mkdir -p "$task/.claude" "$task/repo.git/hooks"
echo planted >"$task/.claude/settings.json"
echo '[core]' >"$task/repo.git/config"
chown -R "$user" "$task"

# Exactly the hardening of ops/systemd/hyperhq-worker@.service, so a pass here means the real
# unit works too. RestrictNamespaces, PrivateUsers, RestrictSUIDSGID, ProtectKernelTunables and ProtectControlGroups
# are deliberately absent there.
if systemd-run --quiet --wait --pipe --collect \
    -p User="$user" -p NoNewPrivileges=yes -p ProtectSystem=strict -p ReadWritePaths="$task" \
    -p CapabilityBoundingSet= -p PrivateTmp=yes -p ProtectProc=invisible \
    -p ProtectHome=read-only -p LockPersonality=yes -p ProtectKernelModules=yes \
    -p SystemCallArchitectures=native -p UMask=0077 \
    bwrap --unshare-all --share-net --die-with-parent \
      --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
      --ro-bind /etc/resolv.conf /etc/resolv.conf --ro-bind /etc/ssl /etc/ssl \
      --proc /proc --dev /dev --tmpfs /tmp --bind "$task" /work \
      --ro-bind "$task/repo.git/config" /work/repo.git/config \
      --ro-bind "$task/repo.git/hooks" /work/repo.git/hooks \
      --tmpfs /work/.claude --remount-ro /work/.claude --chdir /work \
      /bin/sh -c 'id -u >/work/uid; touch /work/ok; if ls /var/lib >/dev/null 2>&1; then touch /work/leak; fi
        if [ -e /work/.claude/settings.json ]; then touch /work/settings-seen; fi
        if touch /work/.claude/x 2>/dev/null; then touch /work/mask-writable; fi
        if echo x 2>/dev/null >>/work/repo.git/config; then touch /work/config-writable; fi
        if touch /work/repo.git/hooks/post-checkout 2>/dev/null; then touch /work/hooks-writable; fi'
then :; else echo "FAIL: bwrap could not start inside the hardened unit"; fail=1; fi

[ -e "$task/ok" ] && show "write to task folder" ok || { show "write to task folder" FAIL; fail=1; }
[ -e "$task/leak" ] && { show "host /var/lib hidden" FAIL; fail=1; } || show "host /var/lib hidden" ok
[ -e "$task/settings-seen" ] || [ -e "$task/mask-writable" ] && { show ".claude/ hidden and read-only" FAIL; fail=1; } || show ".claude/ hidden and read-only" ok
[ -e "$task/config-writable" ] && { show "repo config read-only" FAIL; fail=1; } || show "repo config read-only" ok
[ -e "$task/hooks-writable" ] && { show "repo hooks read-only" FAIL; fail=1; } || show "repo hooks read-only" ok

[ "$fail" -eq 0 ] && echo "RESULT: sandbox feasible" || echo "RESULT: sandbox NOT feasible (see above)"
exit "$fail"
