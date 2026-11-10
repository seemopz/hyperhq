import { describe, expect, it } from "vitest";
import type { Task } from "../api";
import { inMine, untriaged } from "../board";

describe("departments", () => {
  it("shows a person their own departments unless they ask for all", () => {
    expect(inMine("ops", ["ops", "dev"], false)).toBe(true);
    expect(inMine("hr", ["ops"], false)).toBe(false);
    expect(inMine("hr", ["ops"], true)).toBe(true);
    // Things of no department (company notices) always show, and a person in no department sees everything.
    expect(inMine(null, ["ops"], false)).toBe(true);
    expect(inMine(undefined, ["ops"], false)).toBe(true);
    expect(inMine("hr", [], false)).toBe(true);
  });
  it("lists a department's inbox oldest first", () => {
    const t = (id: string, department_id: string, triage: boolean, status: string, created_ms: number) =>
      ({ id, department_id, triage, status, created_ms }) as Task;
    const tasks = [t("new", "ops", true, "open", 2), t("old", "ops", true, "blocked", 1), t("taken", "ops", false, "open", 0),
      t("other", "dev", true, "open", 0), t("gone", "ops", true, "cancelled", 0)];
    expect(untriaged(tasks, "ops").map((x) => x.id)).toEqual(["old", "new"]);
  });
});
