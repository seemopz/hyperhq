import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { Note } from "../api";
import { noteMeta, NoteRows, noteTitle } from "./Notes";

const note = (over: Partial<Note>): Note => ({ id: "n1", author_id: "mo", author: "Mo", body: "", task_id: null, updated_ms: 0, own: true, shares: [], ...over });

describe("notes", () => {
  it("names a note by its first line with text", () => {
    expect(noteTitle("\n## Buy a boat \n\nA red one.")).toBe("Buy a boat");
    expect(noteTitle(" \n#\n")).toBe("empty note");
  });

  it("says whose a note is, whether it is shared and whether it became a task", () => {
    expect(noteMeta(note({}))).toBe("");
    expect(noteMeta(note({ shares: [{ kind: "user", id: "eve" }], task_id: "t1" }))).toBe("shared · turned into task");
    expect(noteMeta(note({ own: false }))).toBe("shared by Mo");
  });

  it("lists notes with the cursor row marked and text as text", () => {
    const html = renderToStaticMarkup(createElement(NoteRows, { notes: [note({ body: "idea" }), note({ id: "n/2", body: "<img src=x>" })], cur: "n/2" }));
    expect(html).toContain('href="#/notes/n1"');
    expect(html).toMatch(/href="#\/notes\/n%2F2" aria-current="true"/);
    expect(html).toContain("&lt;img src=x&gt;");
  });
});
