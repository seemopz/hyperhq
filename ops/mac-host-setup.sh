#!/bin/sh
# Prepares a Mac as a HyperHQ remote host (ops/README.md, "A Mac as remote host").
#
#   sudo sh ops/mac-host-setup.sh --name mac --key 'ssh-ed25519 AAAA… hyperhq-mac' [--from <server IP>] [--user hyperhq-agent]
#   sudo sh ops/mac-host-setup.sh --remove [--user hyperhq-agent]
#
# HyperHQ shows the first command under Admin → Remote hosts → "Add Mac", with the public half of
# a key it made on the server. This script creates a separate user without admin rights for the
# agents, lets that key (and only it) log in as that user, turns on Remote Login, prepares Xcode
# for the user if it is installed, and prints one line to paste back into HyperHQ: name, address
# and the Mac's own host key. Nothing secret is printed. Running it again is harmless.
set -eu

user=hyperhq-agent
name=""
key=""
from=""
remove=0

die() {
    echo "mac-host-setup: $*" >&2
    exit 1
}
say() {
    echo "mac-host-setup: $*" >&2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --name) name=${2-}; shift 2 ;;
        --key) key=${2-}; shift 2 ;;
        --from) from=${2-}; shift 2 ;;
        --user) user=${2-}; shift 2 ;;
        --remove) remove=1; shift ;;
        *) die "unknown argument: $1" ;;
    esac
done

[ "$(uname -s)" = Darwin ] || die "this script is for macOS"
[ "$(id -u)" -eq 0 ] || die "run with sudo"
case "$user" in
    "" | *[!a-z0-9_-]*) die "--user: use a-z, 0-9, _ and -" ;;
esac

# Only an account this script made is changed or deleted: never a person's own (--user typo).
fullname="HyperHQ agents"
ours() {
    dscl . -read "/Users/$user" RealName 2>/dev/null | grep -q "$fullname"
}
if id "$user" >/dev/null 2>&1 && ! ours; then
    die "$user exists and is not an account this script made (full name \"$fullname\"); pick another --user"
fi

if [ "$remove" -eq 1 ]; then
    if id "$user" >/dev/null 2>&1; then
        dseditgroup -o edit -d "$user" -t user _developer 2>/dev/null || true
        dseditgroup -o edit -d "$user" -t user com.apple.access_ssh 2>/dev/null || true
        sysadminctl -deleteUser "$user" >&2 || die "could not delete $user"
        say "removed $user and its home folder"
    else
        say "$user does not exist"
    fi
    say "Remote Login was left as it is (System Settings → General → Sharing)"
    exit 0
fi

case "$name" in
    "" | *[!a-z0-9-]*) die "--name: use a-z, 0-9 and - (as in HyperHQ)" ;;
esac
[ ${#name} -le 32 ] || die "--name: up to 32 characters"
case "$key" in
    "ssh-ed25519 "*) ;;
    *) die "--key: the public key HyperHQ showed (ssh-ed25519 …)" ;;
esac
case "$key" in
    *"'"* | *'"'* | *"
"*) die "--key: one line without quotes" ;;
esac
case "$from" in
    *[!0-9a-fA-F.:/,]*) die "--from: an IP address (or several, comma-separated)" ;;
esac

# 1. The agents' user: not an admin, hidden from the login window, a password nobody needs.
if id "$user" >/dev/null 2>&1; then
    say "user $user exists"
else
    pw=$(openssl rand -base64 24)
    sysadminctl -addUser "$user" -fullName "$fullname" -password "$pw" >&2 || die "could not create $user"
    unset pw
    id "$user" >/dev/null 2>&1 || die "could not create $user (see the messages above)"
    say "created user $user"
fi
dscl . -create "/Users/$user" IsHidden 1
home=$(dscl . -read "/Users/$user" NFSHomeDirectory | awk '{print $2}')
[ -d "$home" ] || createhomedir -c -u "$user" >/dev/null
[ -d "$home" ] || die "no home folder for $user"

# 2. Only HyperHQ's key logs in, without forwarding of any kind; optionally only from the server.
opts="restrict,pty"
[ -n "$from" ] && opts="$opts,from=\"$from\""
install -d -m 0700 -o "$user" -g staff "$home/.ssh"
printf '%s %s\n' "$opts" "$key" >"$home/.ssh/authorized_keys"
chown "$user":staff "$home/.ssh/authorized_keys"
chmod 0600 "$home/.ssh/authorized_keys"
say "key installed for $user"

# 3. Remote Login. systemsetup needs Full Disk Access for the terminal on recent macOS.
if systemsetup -getremotelogin 2>/dev/null | grep -q ": On"; then
    say "Remote Login is on"
elif systemsetup -f -setremotelogin on >/dev/null 2>&1; then
    say "turned Remote Login on"
else
    die "could not turn on Remote Login: turn it on in System Settings → General → Sharing, then run this again"
fi
# Limited to listed users? Then add the agents' user; who else may log in stays as it is.
if dscl . -read /Groups/com.apple.access_ssh >/dev/null 2>&1; then
    dseditgroup -o checkmember -m "$user" com.apple.access_ssh >/dev/null 2>&1 \
        || dseditgroup -o edit -a "$user" -t user com.apple.access_ssh
    say "$user may use Remote Login"
fi

# 4. Xcode, if installed: license, debugging without a password prompt.
dev=$(xcode-select -p 2>/dev/null || true)
case "$dev" in
    *.app/*)
        xcodebuild -license accept >/dev/null 2>&1 || say "could not accept the Xcode license (run: sudo xcodebuild -license)"
        DevToolsSecurity -enable >/dev/null 2>&1 || true
        dseditgroup -o checkmember -m "$user" _developer >/dev/null 2>&1 \
            || dseditgroup -o edit -a "$user" -t user _developer
        say "Xcode prepared for $user"
        ;;
    *) say "no Xcode found (xcode-select -p: ${dev:-none}); install it later and run this again" ;;
esac

# 5. The line for HyperHQ: the Tailscale name if Tailscale runs, else the local name.
addr=""
ts=/Applications/Tailscale.app/Contents/MacOS/Tailscale
command -v tailscale >/dev/null 2>&1 && ts=$(command -v tailscale)
if [ -x "$ts" ]; then
    tmp=$(mktemp)
    if "$ts" status --json >"$tmp" 2>/dev/null; then
        addr=$(plutil -extract Self.DNSName raw -o - "$tmp" 2>/dev/null || true)
        addr=${addr%.}
    fi
    rm -f "$tmp"
fi
[ -n "$addr" ] || addr="$(scutil --get LocalHostName).local"
hostkey=$(cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub) || die "no ed25519 host key in /etc/ssh"
say "address: $addr — paste the next line into HyperHQ:"
printf '{"hyperhq_host":1,"name":"%s","target":"%s@%s","port":22,"host_keys":["%s"]}\n' "$name" "$user" "$addr" "$hostkey"
