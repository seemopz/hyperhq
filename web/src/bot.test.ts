import { describe, expect, it } from "vitest";
import { botPixels, parts } from "./bot";

describe("bot avatars", () => {
  it("draws the same bot for the same seed and a different one for another", () => {
    expect(botPixels("nova", null, "idle", 16, 0)).toEqual(botPixels("nova", null, "idle", 16, 0));
    const differ = ["atlas", "quill", "ember", "orbit"].filter((s) => JSON.stringify(parts(s)) !== JSON.stringify(parts("nova")));
    expect(differ.length).toBe(4);
  });

  it("fills N×N pixels at both sizes", () => {
    expect(botPixels("nova", null, "running", 16, 500)).toHaveLength(256);
    expect(botPixels("nova", null, "running", 32, 500)).toHaveLength(1024);
  });

  it("gives managers and workers a hat, reviewers glasses, and sky eyes only while running", () => {
    const has = (role: string | null, key: string, state: "idle" | "running" = "idle") => botPixels("nova", role, state, 16, 0).includes(key as never);
    expect(has("worker", "hat")).toBe(true);
    expect(has("manager", "tie")).toBe(true);
    expect(has("reviewer", "glass")).toBe(true);
    expect(has(null, "hat")).toBe(false);
    expect(has(null, "sky")).toBe(false);
    expect(has(null, "sky", "running")).toBe(true);
  });
});
