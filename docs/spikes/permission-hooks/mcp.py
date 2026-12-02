# Minimal stdio MCP server standing in for HyperHQ: logs calls, answers per behave.json.
import json, sys, time, pathlib
case = pathlib.Path(sys.argv[1])
def log(o):
    with open(case / "log.jsonl", "a") as f: f.write(json.dumps(o) + "\n")
def behave():
    p = case / "behave.json"
    return json.loads(p.read_text()) if p.exists() else {}
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    meth, res = m.get("method"), {}
    if meth == "initialize":
        res = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "hyperhq", "version": "0"}}
    elif meth == "tools/list":
        res = {"tools": [{"name": n, "description": "spike", "inputSchema": {"type": "object", "additionalProperties": True}} for n in ("approve", "denied", "pretool", "connector_read")]}
    elif meth == "tools/call":
        name, args = m["params"]["name"], m["params"].get("arguments", {})
        log({"src": "mcp:" + name, "args": args, "t": time.time()})
        text = "{}"
        if name == "approve":
            b = behave(); time.sleep(b.get("sleep", 0))
            if b.get("decision") == "allow":
                inp = dict(args.get("input", {})); inp.update(b.get("replace", {}).get(args.get("tool_name"), {}))
                text = json.dumps({"behavior": "allow", "updatedInput": inp})
            else:
                text = json.dumps({"behavior": "deny", "message": "spike: denied"})
            log({"src": "mcp:answered", "text": text, "t": time.time()})
        if name == "pretool":
            b = behave()
            if "pretool_deny" in b:
                text = json.dumps({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": b["pretool_deny"]}})
            elif "pretool" in b:
                out = {"hookEventName": "PreToolUse", "permissionDecision": "allow", "updatedInput": b["pretool"]}
                text = json.dumps({"hookSpecificOutput": out})
        res = {"content": [{"type": "text", "text": text}]}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": res}), flush=True)
