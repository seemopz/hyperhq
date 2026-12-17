import { afterEach, describe, expect, it, vi } from "vitest";
import { approvalCode, toEntries, undoWindow, yesCovers } from "./Inbox";

describe("approvalCode", () => {
  it("shows what a file tool would change, and a shell prompt only for a command", () => {
    expect(approvalCode("Bash", { command: "ls -l", description: "x" })).toBe("$ ls -l");
    expect(approvalCode("Edit", { file_path: "/w/a", old_string: "one", new_string: "two" })).toBe("/w/a\n- one\n+ two");
    expect(approvalCode("Write", { file_path: "/w/a", content: "hi" })).toBe("/w/a\nhi");
    expect(approvalCode("mcp__x__y", { id: 1 })).toBe('{"id":1}');
  });

  it("says when an Edit changes every occurrence and marks every changed line", () => {
    const edit = { file_path: "/w/a", old_string: "one\n+ x", new_string: "two\nthree", replace_all: true };
    expect(approvalCode("Edit", edit)).toBe("/w/a\n(every occurrence)\n- one\n- + x\n+ two\n+ three");
  });

  it("shows the whole input when a file card could hide what runs", () => {
    // A line break in the path could fake the -/+ lines.
    const fake = { file_path: "/w/a\n- safe\n+ safe", old_string: "x", new_string: "y" };
    expect(approvalCode("Edit", fake)).toBe(JSON.stringify(fake));
    expect(approvalCode("Write", { file_path: "/w/a\r", content: "hi" })).toBe('{"file_path":"/w/a\\r","content":"hi"}');
    // The stored input runs whole, so a key the card would not show shows it all.
    const extra = { file_path: "/w/a", old_string: "x", new_string: "y", mode: "0777" };
    expect(approvalCode("Edit", extra)).toBe(JSON.stringify(extra));
    expect(approvalCode("Write", { file_path: "/w/a", content: "hi", x: 1 })).toBe('{"file_path":"/w/a","content":"hi","x":1}');
    // The tool name comes from the agent: an object's own keys only.
    expect(approvalCode("constructor", { a: 1 })).toBe('{"a":1}');
    expect(approvalCode("__proto__", { a: 1 })).toBe('{"a":1}');
  });

  it("shows what else a Bash call sets", () => {
    expect(approvalCode("Bash", { command: "ls", description: "x", timeout: 5, run_in_background: true }))
      .toBe('$ ls\n{"timeout":5,"run_in_background":true}');
  });

  it("shows the whole input of any other tool, even one with a command", () => {
    expect(approvalCode("mcp__x__y", { command: "ls", host: "prod" })).toBe('{"command":"ls","host":"prod"}');
  });
});

describe("yesCovers", () => {
  it("says what a yes lets through, per kind of call", () => {
    expect(yesCovers("Bash")).toContain("once");
    for (const t of ["Edit", "Write", "NotebookEdit"]) expect(yesCovers(t)).toContain("this file");
    expect(yesCovers("mcp__github__create_issue")).toContain("exactly this call");
    expect(yesCovers("Bash (unreadable; a yes runs nothing)")).toContain("lets nothing run");
  });
});

describe("approval entries", () => {
  it("say why auto mode blocked the call", () => {
    const approval = { id: "a", task_id: "t", agent: "coder", tool_name: "Bash", input: { command: "ls" }, status: "pending", created_ms: 1 };
    const none = { items: [], approvals: [], plans: [], mails: [], gates: [], proposals: [], names: new Map<string, string>() };
    const approvals = [{ ...approval, blocked_by: "[Production Deploy]" }, { ...approval, blocked_by: null }];
    const [blocked, asked] = toEntries({ ...none, approvals }, (async () => undefined) as never);
    expect(blocked.body).toBe("Blocked by auto mode: [Production Deploy]");
    expect(asked.body).toBeUndefined();
    expect(asked.note).toBe(yesCovers("Bash"));
  });

  it("keep a sudo request's own reason and never print a missing command", () => {
    const sudo = { runner: "mac", run_as: "root", reason: "to test", decidable: true };
    const approval = { id: "a", task_id: "t", agent: "ios", tool_name: "request_sudo", input: { run_as: "root" }, status: "pending", created_ms: 1, blocked_by: "x", sudo };
    const none = { items: [], approvals: [], plans: [], mails: [], gates: [], proposals: [], names: new Map<string, string>() };
    const [e] = toEntries({ ...none, approvals: [approval] }, (async () => undefined) as never);
    expect([e.body, e.code]).toEqual(["to test", '{"run_as":"root"}']);
    const [s] = toEntries({ ...none, approvals: [{ ...approval, input: { command: "id" } }] }, (async () => undefined) as never);
    expect(s.code).toBe("$ id");
  });
});

describe("undoWindow", () => {
  afterEach(() => vi.useRealTimers());

  it("runs a decision when its window ends, or at once on flush, and only once", () => {
    vi.useFakeTimers();
    const q = undoWindow(6000);
    const a = vi.fn();
    const b = vi.fn();
    q.add(a);
    vi.advanceTimersByTime(6000);
    expect(a).toHaveBeenCalledOnce();
    q.add(b);
    q.flush();
    expect(b).toHaveBeenCalledOnce();
    vi.advanceTimersByTime(6000);
    q.flush();
    expect(a).toHaveBeenCalledOnce();
    expect(b).toHaveBeenCalledOnce();
  });

  it("undo cancels a decision not yet sent and reports one already sent", () => {
    vi.useFakeTimers();
    const q = undoWindow(6000);
    const kept = vi.fn();
    const sent = vi.fn();
    expect(q.add(kept)()).toBe(true);
    const late = q.add(sent);
    q.flush();
    expect(late()).toBe(false);
    vi.advanceTimersByTime(6000);
    expect(kept).not.toHaveBeenCalled();
    expect(sent).toHaveBeenCalledOnce();
  });
});
