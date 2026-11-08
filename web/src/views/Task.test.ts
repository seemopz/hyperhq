import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { Run } from "../api";
import { backTo, Composer, grouped, numbered, Thread, type Msg } from "./Task";

const msg = (id: string, who: string, ms: number, extra: Partial<Msg> = {}): Msg => ({ id, who, agent: false, me: false, ms, body: id, ...extra });

describe("task page", () => {
  it("goes back to the inbox only when the task was opened from it", () => {
    expect(backTo("lab", "#/c/lab/inbox")).toEqual({ href: "#/c/lab/inbox", label: "inbox" });
    expect(backTo("lab", "#/c/lab/board")).toEqual({ href: "#/c/lab/board", label: "board" });
    expect(backTo("lab", "")).toEqual({ href: "#/c/lab/board", label: "board" });
    // The inbox of another company is no way back.
    expect(backTo("lab", "#/c/other/inbox").label).toBe("board");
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

  it("shows the empty hint without messages and names the assignee in the composer", () => {
    expect(renderToStaticMarkup(createElement(Thread, { msgs: [], empty: "No comments yet." }))).toContain("No comments yet.");
    const html = renderToStaticMarkup(createElement(Composer, { value: "", onChange: () => undefined, send: async () => undefined, placeholder: "Message", to: "@coder" }));
    expect(html).toContain("@coder");
    expect(html).toContain("shift+enter new line");
    expect(html).toMatch(/<button[^>]*disabled/);
  });
});
