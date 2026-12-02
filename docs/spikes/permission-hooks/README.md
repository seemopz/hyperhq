# Spike: permission hooks (2026-12-02)

Harness behind `docs/superpowers/specs/2026-12-02-agent-caution-level-design.md` ("Spike results"),
run with Claude Code 2.1.312 on macOS. It starts the real CLI (uses the Claude subscription) with
HyperHQ's flags in a temp folder; `mcp.py` stands in for HyperHQ, `hook.py` is a command hook.

```bash
python3 -I docs/spikes/permission-hooks/run.py block '{"prompt":"Run exactly this Bash command once: ./deploy-spike.sh"}'
```

The second argument selects the case; see the `spec` keys read in `run.py`.
