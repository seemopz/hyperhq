import { describe, expect, it } from "vitest";
import { chatItems, toolLabel, type ChatMsg, type ChatStep } from "./chat";

const msg = (id: string, role: string, body: string, ms: number): ChatMsg => ({ id, role, author_id: role === "user" ? "u1" : null, body, created_ms: ms });
const step = (id: string, kind: "text" | "tool", body: string, ms: number): ChatStep => ({ id, run_id: "r1", kind, body, created_ms: ms });
const shape = (items: ReturnType<typeof chatItems>) =>
  items.map((x) => ("msg" in x ? `${x.msg.role}:${x.msg.body}` : `steps[${x.steps.map((s) => s.body).join(",")}]${x.working ? " working" : ""}`));

describe("chat items", () => {
  it("puts the steps between the question and the answer and drops the text the answer repeats", () => {
    const items = chatItems(
      [msg("m1", "user", "hi", 10), msg("m2", "agent", "Done: 2 files.", 40)],
      [step("s1", "text", "Let me check.", 20), step("s2", "tool", "Bash(ls)", 30), step("s3", "text", "Done: 2 files.", 40)],
      true,
    );
    expect(shape(items)).toEqual(["user:hi", "steps[Let me check.,Bash(ls)]", "agent:Done: 2 files."]);
  });

  it("keeps the group open while the live chat waits for its answer", () => {
    const steps = [step("s1", "tool", "Read(a.rs)", 20)];
    expect(shape(chatItems([msg("m1", "user", "hi", 10)], steps, true))).toEqual(["user:hi", "steps[Read(a.rs)] working"]);
    // An ended chat no longer works on it.
    expect(shape(chatItems([msg("m1", "user", "hi", 10)], steps, false))).toEqual(["user:hi", "steps[Read(a.rs)]"]);
  });

  it("orders a tie as question, steps, answer and keeps texts the answer does not repeat", () => {
    const items = chatItems(
      [msg("m2", "agent", "Yes", 10), msg("m1", "user", "ok?", 10)],
      [step("s1", "text", "Checking", 10)],
      false,
    );
    expect(shape(items)).toEqual(["user:ok?", "steps[Checking]", "agent:Yes"]);
  });

  it("drops a cut text that starts the answer, and a group that is only that text", () => {
    const long = "x".repeat(10);
    const items = chatItems([msg("m1", "user", "q", 1), msg("m2", "agent", `${long}yz`, 5)], [step("s1", "text", `${long}…`, 5)], true);
    expect(shape(items)).toEqual(["user:q", "agent:xxxxxxxxxxyz"]);
  });

  it("names connector tools by their server", () => {
    expect(toolLabel("mcp__hyperhq__get_task(01a2)")).toBe("hyperhq · get_task(01a2)");
    expect(toolLabel("mcp__github-hyperhq__list_issues")).toBe("github-hyperhq · list_issues");
    expect(toolLabel("Bash(ls)")).toBe("Bash(ls)");
  });
});
