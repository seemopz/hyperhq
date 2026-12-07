import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { Agent, Member, Run, Task } from "../api";
import { AddSubtask, backTo, Composer, grouped, numbered, queuedNote, steersInto, subtaskBody, Thread, type Msg } from "./Task";
import { when } from "./common";

const msg = (id: string, who: string, ms: number, extra: Partial<Msg> = {}): Msg => ({ id, who, agent: false, me: false, ms, body: id, ...extra });

describe("task page", () => {
  it("goes back to the inbox only when the task was opened from it", () => {
    expect(backTo("#/inbox")).toEqual({ href: "#/inbox", label: "inbox" });
    expect(backTo("#/board")).toEqual({ href: "#/board", label: "board" });
    expect(backTo("")).toEqual({ href: "#/board", label: "board" });
  });

  it("folds follow-ups of the same sender, not across events or long pauses", () => {
    const g = grouped([
      msg("a", "@coder", 0),
      msg("b", "@coder", 60_000),
      msg("e", "system", 61_000, { event: true }),
      msg("c", "@coder", 62_000),
      msg("d", "@coder", 62_000 + 600_000),
      msg("f", "you", 62_000 + 601_000),
    ]);
    expect(g.map((m) => m.cont)).toEqual([false, true, false, false, false, false]);
  });

  it("numbers runs from the oldest and lists the newest first", () => {
    const run = (id: string) => ({ id }) as Run;
    expect(numbered([run("r1"), run("r2"), run("r3")]).map(({ run, n }) => `${n}:${run.id}`)).toEqual(["3:r3", "2:r2", "1:r1"]);
  });

  it("says when a queued retry is due, and that a due one still waits", () => {
    const run = (status: string, not_before_ms: number) => ({ status, not_before_ms }) as Run;
    expect(queuedNote(run("queued", 2000), 1000)).toBe(`retry at ${when(2000)}`);
    expect(queuedNote(run("queued", 1000), 1000)).toBe("waiting to start");
    expect(queuedNote(run("running", 2000), 1000)).toBeNull();
  });

  it("says which remote host a due run waits for", () => {
    const run = { status: "queued", not_before_ms: 0, waiting_for_hosts: ["xcode"] } as Run;
    expect(queuedNote(run, 1)).toBe("waiting for host xcode");
    expect(queuedNote({ ...run, waiting_for_hosts: undefined, waiting_for_runner: "mac" }, 1)).toBe("waiting for runner mac");
  });

  it("renders bubbles, events and the typing line as text", () => {
    const html = renderToStaticMarkup(createElement(Thread, {
      msgs: [msg("<b>hi</b>", "@coder", 1, { agent: true }), msg("x", "you", 2, { me: true }), msg("picked up", "system", 3, { event: true })],
      typing: "@coder is working on it…",
    }));
    expect(html).toContain('role="log"');
    expect(html).toContain("&lt;b&gt;hi&lt;/b&gt;");
    expect(html).toContain('class="msg me"');
    expect(html).toContain('class="ev"');
    expect(html).toContain("@coder is working on it…");
  });

  it("renders Markdown in bubbles and keeps single line breaks", () => {
    const html = renderToStaticMarkup(createElement(Thread, { msgs: [msg("**done**\nsee `x`\n\n- a\n- b", "@coder", 1, { agent: true })] }));
    expect(html).toContain('<div class="bubble"><div class="markdown"><p><strong>done</strong><br/>see <code>x</code></p><ul><li>a</li><li>b</li></ul></div></div>');
  });

  it("shows the empty hint without messages and names the assignee in the composer", () => {
    expect(renderToStaticMarkup(createElement(Thread, { msgs: [], empty: "No comments yet." }))).toContain("No comments yet.");
    const html = renderToStaticMarkup(createElement(Composer, { value: "", onChange: () => undefined, send: async () => undefined, placeholder: "Message", to: "@coder" }));
    expect(html).toContain("@coder");
    expect(html).toContain("⇧↵</span><span class=\"sr\">shift+enter</span> new line");
    expect(html).toMatch(/<button[^>]*disabled/);
  });

  it("says a comment goes to the running run and offers to interrupt it", () => {
    const props = { value: "x", onChange: () => undefined, send: async () => undefined, placeholder: "Message", to: "@coder" };
    const plain = renderToStaticMarkup(createElement(Composer, props));
    expect(plain).not.toContain("Interrupt");
    const live = renderToStaticMarkup(createElement(Composer, { ...props, interrupt: async () => undefined }));
    expect(live).toContain("goes to the running run of");
    expect(live).toContain(">Interrupt</button>");
    const note = renderToStaticMarkup(createElement(Thread, { msgs: [msg("a", "you", 0, { note: "taken by the running run" })] }));
    expect(note).toContain("taken by the running run");
  });

  it("steers only into the assignee's own run, never into a review, triage or answer-only run", () => {
    const run = (agent_id: string, trigger: string) => ({ agent_id, trigger, status: "running" }) as Run;
    expect(steersInto(run("a1", "assignment"), "a1")).toBe(true);
    expect(steersInto(run("a1", "comment"), "a1")).toBe(true);
    expect(steersInto(run("a2", "assignment"), "a1")).toBe(false);
    expect(steersInto(undefined, "a1")).toBe(false);
    expect(steersInto(run("a1", "assignment"), null)).toBe(false);
    for (const t of ["review", "triage", "mention", "agent_mention", "mention_retry"]) expect(steersInto(run("a1", t), "a1")).toBe(false);
  });

  it("builds a sub-task body for an agent, a person or nobody, leaving project and goal to the server", () => {
    expect(subtaskBody("p", " Check disks ", "a:ag1", ["t1"])).toEqual({
      title: "Check disks", parent_task_id: "p", assignee_agent_id: "ag1", assignee_user_id: undefined, depends_on: ["t1"],
    });
    expect(subtaskBody("p", "x", "u:sim", [])).toMatchObject({ assignee_agent_id: undefined, assignee_user_id: "sim" });
    expect(subtaskBody("p", "x", "", [])).toMatchObject({ assignee_agent_id: undefined, assignee_user_id: undefined });
  });

  it("offers agents, people and open tasks other than the parent, and needs a title", () => {
    const task = (id: string, status: string) => ({ id, title: `T-${id}`, status }) as Task;
    const html = renderToStaticMarkup(createElement(AddSubtask, {
      parent: "p",
      agents: [{ id: "ag1", name: "coder" } as Agent],
      members: [{ user_id: "sim", name: "Simon" } as Member],
      tasks: [task("p", "open"), task("o", "in_progress"), task("d", "done")],
      done: () => undefined,
    }));
    expect(html).toContain('aria-label="Sub-task title"');
    expect(html).toContain('value="a:ag1">coder');
    expect(html).toContain('value="u:sim">Simon');
    expect(html).toContain("T-o");
    expect(html).not.toContain("T-p");
    expect(html).not.toContain("T-d");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>Add/);
  });
});
