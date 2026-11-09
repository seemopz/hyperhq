import { describe, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { DocSummary } from "../api";
import { CommentItem, DocRows, pages, sourcePassage } from "./Docs";

const doc = (id: string, title: string, project_id: string | null = null): DocSummary => ({ id, title, project_id, revision: 3, updated_ms: 0 });

describe("docs", () => {
  it("finds the source text of a selected passage", () => {
    const body = "## Goals\n- Ship 1.0 by December\n\nEach track has one owner.\nOwners draft their part.";
    expect(sourcePassage(body, "Ship 1.0 by December")).toBe("Ship 1.0 by December");
    // A rendered paragraph joins its lines: the source keeps the line break.
    expect(sourcePassage(body, "one owner. Owners draft")).toBe("one owner.\nOwners draft");
    expect(sourcePassage(body, "  (a+b) ")).toBeNull();
    // Across a list marker the text is not in the source as-is.
    expect(sourcePassage(body, "Goals Ship")).toBeNull();
    expect(sourcePassage(body, "   ")).toBeNull();
    expect(sourcePassage("cost (per task)", "(per task)")).toBe("(per task)");
  });

  it("lists pages with the cursor row marked and titles as text", () => {
    const html = renderToStaticMarkup(createElement(DocRows, {
      docs: [doc("a", "Q4 roadmap"), doc("b", "<img src=x onerror=alert(1)>", "p1")],
      owner: (d: DocSummary) => (d.project_id ? "web app" : "the company"),
      cur: "b",
      link: (id: string) => `#/c/lab/docs/${id}`,
    }));
    expect(html).toContain('href="#/c/lab/docs/a"');
    expect(html).toMatch(/data-doc="b" aria-current="true"/);
    expect(html).toMatch(/data-doc="a" aria-current="false"/);
    expect(html).toContain("&lt;img src=x");
    expect(html).not.toContain("<img");
    expect(html).toContain("web app");
    expect(pages(1)).toBe("1 page");
    expect(pages(4)).toBe("4 pages");
  });

  it("shows a comment with its passage and hides Resolve for viewers", () => {
    const c = { id: "c1", revision: 2, quote: "one owner", body: "Who?", author_kind: "agent", author_id: "a1", created_ms: 0, resolved_ms: null, outdated: true };
    const props = { slug: "lab", doc: "d1", c, who: "scout", done: () => undefined };
    const member = renderToStaticMarkup(createElement(CommentItem, { ...props, viewer: false }));
    expect(member).toContain("“one owner”");
    expect(member).toContain("passage changed");
    expect(member).toContain("Resolve");
    expect(renderToStaticMarkup(createElement(CommentItem, { ...props, viewer: true }))).not.toContain("Resolve");
  });
});
