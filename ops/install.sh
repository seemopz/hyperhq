#!/bin/sh
# Installs or updates GuildHQ on a Debian host. Idempotent; run as root.
#   sh install.sh --binary ./guildhq [--company home] [--company lab]
# It never starts services and never touches nftables; ops/README.md has the next steps.
set -eu

binary=""
companies=""
while [ $# -gt 0 ]; do
    case "$1" in
        --binary) binary=$2; shift 2 ;;
        --company) companies="$companies $2"; shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ "$(id -u)" -eq 0 ] || { echo "run as root" >&2; exit 1; }
[ -n "$binary" ] || { echo "--binary <path> is required" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)

ensure_group() { getent group "$1" >/dev/null || groupadd --system "$1"; }
ensure_user() {
    # $1 user, $2 home
    if ! id "$1" >/dev/null 2>&1; then
        useradd --system --user-group --home-dir "$2" --shell /usr/sbin/nologin "$1"
    fi
    passwd --lock "$1" >/dev/null 2>&1 || true
}

ensure_group guildhq-sock
ensure_user guildhq /var/lib/guildhq
usermod --append --groups guildhq-sock guildhq

install -D -m 0755 "$binary" /usr/local/bin/guildhq
install -d -m 0751 -o guildhq -g guildhq /var/lib/guildhq
install -d -m 0755 -o root -g root /var/lib/guildhq/companies
install -d -m 0750 -o root -g guildhq-sock /etc/guildhq
if [ ! -e /etc/guildhq/guildhq.toml ]; then
    install -m 0640 -o root -g guildhq-sock "$here/guildhq.toml.example" /etc/guildhq/guildhq.toml
    echo "wrote /etc/guildhq/guildhq.toml from the example: review it"
fi

install -m 0644 "$here/systemd/guildhq-front.service" /etc/systemd/system/guildhq-front.service
install -m 0644 "$here/systemd/guildhq-worker@.service" /etc/systemd/system/guildhq-worker@.service
install -m 0644 "$here/systemd/guildhq.tmpfiles.conf" /etc/tmpfiles.d/guildhq.conf
systemd-tmpfiles --create /etc/tmpfiles.d/guildhq.conf

for slug in $companies; do
    case "$slug" in
        *[!a-z0-9-]*|-*|"") echo "invalid company slug: $slug" >&2; exit 2 ;;
    esac
    user="wb-$slug"
    ensure_user "$user" "/var/lib/guildhq/companies/$slug"
    usermod --append --groups guildhq-sock "$user"
    # The front reaches this worker's socket through the worker's own group.
    usermod --append --groups "$user" guildhq
    install -d -m 0700 -o "$user" -g "$user" "/var/lib/guildhq/companies/$slug"
    echo "company $slug: user $user ready"
done

systemctl daemon-reload
if command -v systemd-analyze >/dev/null; then
    systemd-analyze verify /etc/systemd/system/guildhq-front.service || true
fi
echo "installed. Next: ops/README.md, section 'First start'."
