#!/bin/sh
# Runs a local HyperHQ (front + one worker) against the fake claude CLI, with the built web UI.
#   cargo build --workspace && (cd web && pnpm build) && sh scripts/dev-stack.sh
# Log in as dev@example.org / "development password". Data lives in $HYPERHQ_DEV_DIR (default /tmp/hyperhq-dev), port $HYPERHQ_DEV_PORT (default 8470).
# The fake CLI only runs agents whose model is fake:<scenario>; the seeded agent `helper` uses fake:success.
# Scenarios (crates/fake-claude/scenarios): success, tool_call_long, silence, max_runtime, exit143_after_success,
# sigint_graceful, ignores_signals, rate_limit, rate_limit_no_reset, rate_limit_past_reset, auth_error,
# login_text_in_tool_output, crash, garbage_lines, spawn_grandchild, result_then_linger, delegate, ask_then_finish,
# approval_then_finish, resume_breaks.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
dir=${HYPERHQ_DEV_DIR:-/tmp/hyperhq-dev}
bin="$root/target/debug/hyperhq"
mkdir -p "$dir"
# Sockets get a short path of their own: a Unix socket path is limited to about 100 bytes.
run=$(mktemp -d /tmp/hyperhq-run.XXXXXX)
trap 'rm -rf "$run"' EXIT
cat > "$dir/hyperhq.toml" <<TOML
data_dir = "$dir/data"
run_dir = "$run"
claude_bin = "$root/target/debug/fake-claude"
web_dir = "$root/web/dist"
# No bubblewrap on macOS: agents are not isolated (never on a server).
dev = true
tick_ms = 500
[front]
listen = "127.0.0.1:${HYPERHQ_DEV_PORT:-8470}"
# Plain HTTP on localhost.
secure_cookies = false
TOML
if [ ! -e "$dir/data/instance.db" ]; then
    "$bin" --config "$dir/hyperhq.toml" admin account-add main --kind subscription
    "$bin" --config "$dir/hyperhq.toml" admin company-add lab --account main
    id=$(echo "development password" | "$bin" --config "$dir/hyperhq.toml" admin user-add dev --email dev@example.org --name Dev --instance-admin | tail -n 1)
    # As in the setup wizard: the first admin is a member of the company and leads "General".
    "$bin" --config "$dir/hyperhq.toml" admin member-add lab "$id" --name Dev --role admin
    printf -- '---\nname: helper\nmodel: fake:success\n---\nYou are a test agent.\n' | "$bin" --config "$dir/hyperhq.toml" admin agent-add lab
fi
"$bin" --config "$dir/hyperhq.toml" front &
front=$!
sleep 1
"$bin" --config "$dir/hyperhq.toml" worker --company lab &
worker=$!
trap 'kill $worker $front 2>/dev/null; rm -rf "$run"' EXIT INT TERM
wait
