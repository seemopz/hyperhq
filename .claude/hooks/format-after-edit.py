#!/usr/bin/env python3
"""Run the project's formatter on the edited file. Never blocks."""
import json, os, subprocess, sys

# Full path: ~/.cargo/bin is not on PATH in Claude's shell.
FORMATTERS = {".rs": [os.path.expanduser("~/.cargo/bin/rustfmt"), "--edition", "2024"]}

data = json.load(sys.stdin)
path = data.get("tool_input", {}).get("file_path", "")
cmd = FORMATTERS.get(os.path.splitext(path)[1])
if cmd and os.path.isfile(path):
    try:
        subprocess.run(cmd + [path], capture_output=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired) as e:
        print(f"formatter skipped: {e}", file=sys.stderr)
sys.exit(0)
