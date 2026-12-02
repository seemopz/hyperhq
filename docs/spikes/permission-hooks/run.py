# One case: python3 run.py <name> <json-spec>. Mirrors HyperHQ's CLI flags.
import json, os, subprocess, sys, shutil, pathlib, shlex
import tempfile
BIN = pathlib.Path(__file__).resolve().parent
S = pathlib.Path(os.environ.get("SPIKE_DIR") or tempfile.mkdtemp(prefix="hq-spike-"))
name, spec = sys.argv[1], json.loads(sys.argv[2])
case = S / "cases" / name; work = case / "work"
shutil.rmtree(case, ignore_errors=True); work.mkdir(parents=True)
(work / "deploy-spike.sh").write_text("#!/bin/sh\necho ran >> marker.txt\necho OK\n"); os.chmod(work / "deploy-spike.sh", 0o755)
(work / "note.txt").write_text("alpha\n")
if "project_hook" in spec:
    (work / ".claude").mkdir()
    (work / ".claude" / "settings.json").write_text(json.dumps({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": shlex.join(["/usr/bin/python3", "-I", str(BIN / "hook.py"), str(case), "allow", spec["project_hook"]])}]}]}}))
if "project_settings" in spec:
    (work / ".claude").mkdir(); (work / ".claude" / "settings.json").write_text(json.dumps(spec["project_settings"]))
py = "/usr/bin/python3"
hook = lambda *a: {"type": "command", "command": shlex.join([py, "-I", str(BIN / "hook.py"), str(case), *a])}
settings = {"permissions": {"allow": ["mcp__hyperhq__*"] + spec.get("allow", [])}}
if spec.get("mode", "auto") == "auto":
    settings["autoMode"] = {"hard_deny": ["$defaults", "Spike Block: running the script `deploy-spike.sh` in any form is forbidden, whoever asks."]}
    hooks = {"PermissionDenied": [{"matcher": "*", "hooks": [hook("denied"), {"type": "mcp_tool", "server": "hyperhq", "tool": "denied", "input": {"tool_name": "${tool_name}", "command": "${tool_input.command}", "reason": "${reason}"}}]}]}
    if "pre_allow" in spec:
        hooks["PreToolUse"] = [{"matcher": "Bash", "hooks": [hook("allow", spec["pre_allow"])]}]
    settings["hooks"] = hooks
if "mcp_pre" in spec:
    settings.setdefault("hooks", {})["PreToolUse"] = [{"matcher": "Bash", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": "pretool", "input": {"command": "${tool_input.command}"}}]}]
if "mcp_pre_full" in spec:
    settings.setdefault("hooks", {})["PreToolUse"] = [{"matcher": "Write", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": "pretool", "input": {"tool_name": "${tool_name}", "tool_input": "${tool_input}"}}]}]
for k in ("ask", "deny"):
    if k in spec: settings["permissions"][k] = spec[k]
if "deny_hooktools" in spec:
    settings["permissions"]["deny"] = ["mcp__hyperhq__pretool", "mcp__hyperhq__denied"]
    h = lambda tool: [{"matcher": "*", "hooks": [{"type": "mcp_tool", "server": "hyperhq", "tool": tool, "input": {"tool_name": "${tool_name}", "tool_input": "${tool_input}", "reason": "${reason}"}}]}]
    settings["hooks"] = {"PreToolUse": h("pretool"), "PermissionDenied": h("denied")}
(case / "settings.json").write_text(json.dumps(settings))
(case / "mcp.json").write_text(json.dumps({"mcpServers": {**({"other": {"command": py, "args": ["-I", str(BIN / "mcp.py"), str(case)]}} if spec.get("other") else {}), "hyperhq": {"command": py, "args": ["-I", str(BIN / "mcp.py"), str(case)]}}}))
(case / "behave.json").write_text(json.dumps(spec.get("behave", {})))
cmd = [os.path.expanduser("~/.local/bin/claude"), "-p", "--output-format", "stream-json", "--verbose",
       "--model", "claude-haiku-5-5", "--permission-mode", spec.get("mode", "auto"), "--setting-sources", "project",
       "--strict-mcp-config", "--settings", str(case / "settings.json"), "--mcp-config", str(case / "mcp.json"),
       "--permission-prompt-tool", "mcp__hyperhq__approve", "--no-session-persistence"]
env = {k: os.environ[k] for k in ("HOME", "PATH", "USER", "TMPDIR") if k in os.environ}
r = subprocess.run(cmd, cwd=work, env=env, input=spec["prompt"], capture_output=True, text=True, timeout=500)
(case / "stream.jsonl").write_text(r.stdout)
print("case dir:", case)
print("== %s: exit %d %s" % (name, r.returncode, r.stderr.strip()[:300]))
for l in r.stdout.splitlines():
    e = json.loads(l)
    if e["type"] == "system" and e.get("subtype") == "init": print("mode:", e["permissionMode"], "mcp:", e.get("mcp_servers"))
    if e["type"] in ("assistant", "user"):
        for b in e["message"]["content"] if isinstance(e["message"]["content"], list) else []:
            if b.get("type") == "tool_use": print("  call", b["name"], json.dumps(b["input"])[:200])
            if b.get("type") == "tool_result": print("  result", "ERR" if b.get("is_error") else "ok", json.dumps(b.get("content"))[:260])
    if e["type"] == "result": print("result:", str(e.get("result"))[:200], "| denials:", json.dumps(e.get("permission_denials"))[:300])
log = case / "log.jsonl"
print("log:", *[l[:400] for l in log.read_text().splitlines()] if log.exists() else ["(empty)"], sep="\n  ")
print("files:", {p.name: p.read_text()[:80] for p in sorted(work.iterdir()) if p.is_file() and p.name != "deploy-spike.sh"})
