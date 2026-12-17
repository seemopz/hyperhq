import { describe, expect, it } from "vitest";
import { cached, pollKey, pollsFor, remember } from "./poll";

describe("poll cache", () => {
  const task = (id: string) => pollKey(() => fetch(`/tasks/${id}`), [id]);

  it("gives a view opened again what it loaded last, per deps", () => {
    pollsFor("u1");
    remember(task("a"), { title: "A" });
    expect(cached(task("a"))).toEqual({ title: "A" });
    // Another task never starts from the first one's data.
    expect(cached(task("b"))).toBeNull();
    // Another poll with the same deps neither.
    expect(cached(pollKey(() => fetch("/agents"), ["a"]))).toBeNull();
  });

  it("forgets everything when the person changes", () => {
    pollsFor("u1");
    remember(task("a"), { title: "A" });
    pollsFor("u1");
    expect(cached(task("a"))).toEqual({ title: "A" });
    pollsFor("u2");
    expect(cached(task("a"))).toBeNull();
    // An answer to the first person's request that arrives now is not kept for the second.
    remember(task("a"), { title: "A" }, "u1");
    expect(cached(task("a"))).toBeNull();
    pollsFor(null);
    remember(task("a"), { title: "A" });
    pollsFor("u2");
    expect(cached(task("a"))).toBeNull();
  });

  it("keeps only the newest entries, and none for deps it cannot write", () => {
    pollsFor("u3");
    for (let i = 0; i < 60; i++) remember(task(String(i)), i);
    expect(cached(task("0"))).toBeNull();
    expect(cached(task("59"))).toBe(59);
    const cycle: unknown[] = [];
    cycle.push(cycle);
    const key = pollKey(() => 1, [cycle]);
    expect(key).toBe("");
    remember(key, 1);
    expect(cached(key)).toBeNull();
  });
});
