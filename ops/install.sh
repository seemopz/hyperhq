#!/bin/sh
# Installs or updates HyperHQ on a Debian host. Idempotent; run as root.
#   sh install.sh [--binary ./hyperhq] [--web ./web/dist] [--company home]
# --binary installs the binary (later updates: `hyperhq-update`, i.e. ops/update.sh), --web the built UI.
# It never starts services and never touches nftables; ops/README.md has the next steps.
# It stops early when ops/spikes/sandbox-check.sh fails: agents only run sandboxed in production.
set -eu

binary=""
web=""
slug=""
while [ $# -gt 0 ]; do
    case "$1" in
        --binary) binary=$2; shift 2 ;;
        --web) web=$2; shift 2 ;;
        --company) [ -z "$slug" ] || { echo "one company per instance: --company may be given once" >&2; exit 2; }; slug=$2; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
[ -n "$binary" ] || [ -e /usr/local/bin/hyperhq ] || { echo "--binary <path> is required on the first install" >&2; exit 2; }
if [ -n "$web" ]; then
    [ -f "$web/index.html" ] || { echo "--web must be the built UI (web/dist with index.html)" >&2; exit 2; }
fi
here=$(cd "$(dirname "$0")" && pwd)

ensure_group() { getent group "$1" >/dev/null || groupadd --system "$1"; }
ensure_user() {
    # $1 user, $2 home
    if ! id "$1" >/dev/null 2>&1; then
        useradd --system --user-group --home-dir "$2" --shell /usr/sbin/nologin "$1"
    fi
    passwd --lock "$1" >/dev/null 2>&1 || true
}

ensure_group hyperhq-sock
ensure_user hyperhq /var/lib/hyperhq
usermod --append --groups hyperhq-sock hyperhq

# Production runs agents only inside bubblewrap (a worker with sandbox = "off" does not start), so
# stop before installing anything on a host where it cannot work. Any unprivileged user tests the
# same hardening as the worker unit.
if ! sh "$here/spikes/sandbox-check.sh" hyperhq; then
    echo "the sandbox check failed: fix the host (ops/README.md, Install) and run install.sh again" >&2
    exit 1
fi

if [ -n "$binary" ]; then
    install -D -m 0755 "$binary" /usr/local/bin/hyperhq
fi
if [ -n "$web" ]; then
    # Swap the whole directory, so old assets never mix with new ones.
    ui=/usr/local/share/hyperhq/web
    install -d -m 0755 /usr/local/share/hyperhq
    rm -rf "$ui.new" "$ui.old"
    cp -R "$web" "$ui.new"
    chmod -R u=rwX,go=rX "$ui.new"
    if [ -d "$ui" ]; then mv "$ui" "$ui.old"; fi
    mv "$ui.new" "$ui"
    rm -rf "$ui.old"
    echo "web UI installed in $ui"
fi
install -d -m 0751 -o hyperhq -g hyperhq /var/lib/hyperhq
install -d -m 0755 -o root -g root /var/lib/hyperhq/companies
install -d -m 0750 -o root -g hyperhq-sock /etc/hyperhq
if [ ! -e /etc/hyperhq/hyperhq.toml ]; then
    install -m 0640 -o root -g hyperhq-sock "$here/hyperhq.toml.example" /etc/hyperhq/hyperhq.toml
    echo "wrote /etc/hyperhq/hyperhq.toml from the example: review it"
fi

install -m 0644 "$here/systemd/hyperhq-front.service" /etc/systemd/system/hyperhq-front.service
install -m 0644 "$here/systemd/hyperhq-worker@.service" /etc/systemd/system/hyperhq-worker@.service
install -m 0644 "$here/systemd/hyperhq.tmpfiles.conf" /etc/tmpfiles.d/hyperhq.conf
install -m 0755 "$here/update.sh" /usr/local/sbin/hyperhq-update
systemd-tmpfiles --create /etc/tmpfiles.d/hyperhq.conf

if [ -n "$slug" ]; then
    case "$slug" in
        # As hyperhq checks them: a-z first, then a-z, 0-9 and -, at most 32 characters.
        [!a-z]*|*[!a-z0-9-]*) echo "invalid company slug: $slug" >&2; exit 2 ;;
    esac
    [ "${#slug}" -le 32 ] || { echo "invalid company slug: $slug (at most 32 characters)" >&2; exit 2; }
    user="hq-$slug"
    ensure_user "$user" "/var/lib/hyperhq/companies/$slug"
    usermod --append --groups hyperhq-sock "$user"
    # The front reaches this worker's socket through the worker's own group.
    usermod --append --groups "$user" hyperhq
    install -d -m 0700 -o "$user" -g "$user" "/var/lib/hyperhq/companies/$slug"
    echo "company $slug: user $user ready"
fi

systemctl daemon-reload
if command -v systemd-analyze >/dev/null; then
    systemd-analyze verify /etc/systemd/system/hyperhq-front.service || true
fi
echo "installed. Next: ops/README.md, section 'First start'."
