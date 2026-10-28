#!/bin/sh
# Runs GuildHQ on this machine (macOS or Linux) with the real claude CLI, to try it out:
#   sh scripts/try-local.sh
# One company `home`, your own login, data kept in ~/.guildhq-local between runs. Without a sandbox:
# agents are not isolated from each other or from your files (bubblewrap exists on Linux only), so
# give them only harmless tasks here. Ctrl-C stops everything.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
dir="${GUILDHQ_LOCAL_DIR:-$HOME/.guildhq-local}"
port="${GUILDHQ_LOCAL_PORT:-8471}"
bin="$root/target/release/guildhq"
claude=$(command -v claude || true)
[ -n "$claude" ] || { echo "the claude CLI is not on PATH (see https://docs.claude.com/en/docs/claude-code)" >&2; exit 1; }

cargo=$(command -v cargo || echo "$HOME/.cargo/bin/cargo")
[ -x "$cargo" ] || { echo "cargo not found: install Rust with rustup (https://rustup.rs)" >&2; exit 1; }

echo "Building GuildHQ and its web UI (the first build takes a few minutes)…"
(cd "$root" && "$cargo" build --release -q -p guildhq)
(cd "$root/web" && pnpm install --frozen-lockfile --silent && pnpm build >/dev/null)

mkdir -p "$dir"
cat > "$dir/guildhq.toml" <<TOML
data_dir = "$dir/data"
run_dir = "$dir/run"
claude_bin = "$claude"
web_dir = "$root/web/dist"
[front]
listen = "127.0.0.1:$port"
# Plain HTTP on this machine only.
secure_cookies = false
[limits]
global_tasks = 1
TOML

guildhq() { "$bin" --config "$dir/guildhq.toml" "$@"; }
# First start, one step at a time, each only if the database lacks it: a step that failed (a
# password too short, say) is simply done again on the next start.
command -v sqlite3 >/dev/null || { echo "sqlite3 is needed (macOS has it; on Debian: apt install sqlite3)" >&2; exit 1; }
has() { [ -e "$dir/data/instance.db" ] && [ -n "$(sqlite3 "$dir/data/instance.db" "$1")" ]; }
has "SELECT 1 FROM accounts WHERE id='main'" || guildhq admin account-add main --kind subscription
has "SELECT 1 FROM companies WHERE slug='home'" || guildhq admin company-add home --account main
if ! has "SELECT 1 FROM users LIMIT 1"; then
    printf 'Your e-mail for the login: '
    read -r email
    printf 'Your name: '
    read -r name
    while :; do
        printf 'Choose a password (at least 12 characters; it is not shown): '
        stty -echo 2>/dev/null || true
        read -r password
        stty echo 2>/dev/null || true
        echo
        [ "${#password}" -ge 12 ] && break
        echo "That is ${#password} characters; at least 12, please."
    done
    # As instance admin you may act in every company, `home` included.
    printf '%s\n' "$password" | guildhq admin user-add "$email" --name "$name" --instance-admin
fi

guildhq front &
front=$!
sleep 1
guildhq worker --company home &
worker=$!
trap 'kill $worker $front 2>/dev/null' EXIT INT TERM
# Ready when /health answers; a process that died says why above.
tries=0
until curl -fs -o /dev/null "http://127.0.0.1:$port/health"; do
    if ! kill -0 "$front" 2>/dev/null || ! kill -0 "$worker" 2>/dev/null || [ "$tries" -ge 30 ]; then
        echo "GuildHQ did not start (see the messages above)." >&2
        exit 1
    fi
    tries=$((tries + 1))
    sleep 1
done
echo
echo "GuildHQ runs at http://localhost:$port — log in, create an agent (Agents → New) and give it a task."
echo "Agents use your claude login on this machine. If a run reports \"not logged in\", run"
echo "\`claude setup-token\` and store the token under Company → Secrets as CLAUDE_CODE_OAUTH_TOKEN."
wait
