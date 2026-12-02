# Command hook: logs its input; "allow <cmd>" answers allow for exactly that Bash command.
import json, sys, pathlib
case, mode = pathlib.Path(sys.argv[1]), sys.argv[2]
data = json.load(sys.stdin)
with open(case / "log.jsonl", "a") as f: f.write(json.dumps({"src": "hook:" + mode, "in": data}) + "\n")
if mode == "allow" and data.get("tool_input", {}).get("command") == sys.argv[3]:
    print(json.dumps({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}}))
