#!/bin/sh
# Runs a local GuildHQ (front + one worker) against the fake claude CLI, with the built web UI.
#   cargo build --workspace && (cd web && pnpm build) && sh scripts/dev-stack.sh
# Log in as dev@example.org / "development password". Data lives in /tmp/guildhq-dev.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
dir=/tmp/guildhq-dev
bin="$root/target/debug/guildhq"
mkdir -p "$dir"
cat > "$dir/guildhq.toml" <<TOML
data_dir = "$dir/data"
run_dir = "$dir/run"
claude_bin = "$root/target/debug/fake-claude"
web_dir = "$root/web/dist"
tick_ms = 500
[front]
listen = "127.0.0.1:8470"
# Plain HTTP on localhost.
secure_cookies = false
TOML
if [ ! -e "$dir/data/instance.db" ]; then
    "$bin" --config "$dir/guildhq.toml" admin account-add main --kind subscription
    "$bin" --config "$dir/guildhq.toml" admin company-add lab --account main
    echo "development password" | "$bin" --config "$dir/guildhq.toml" admin user-add dev@example.org --name Dev --instance-admin
fi
"$bin" --config "$dir/guildhq.toml" front &
front=$!
sleep 1
"$bin" --config "$dir/guildhq.toml" worker --company lab &
worker=$!
trap 'kill $worker $front 2>/dev/null' EXIT INT TERM
wait
