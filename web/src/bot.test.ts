import { describe, expect, it } from "vitest";
import { agentState, botPixels, HUES, parts, personHue } from "./bot";

describe("bot avatars", () => {
  it("shows a run before a blocked task and a blocked task before paused", () => {
    expect(agentState({ paused: true, blocked: true }, true)).toBe("running");
    expect(agentState({ paused: true, blocked: true }, false)).toBe("blocked");
    expect(agentState({ paused: true }, false)).toBe("paused");
    expect(agentState({ paused: false, blocked: false }, false)).toBe("idle");
  });

  it("gives a person the same hue every time and spreads names over the hues", () => {
    expect(personHue("simon")).toBe(personHue("simon"));
    const hues = new Set(["simon", "eve", "ada", "mo", "sam", "lena", "omar", "kim"].map(personHue));
    expect([...hues].every((h) => h >= 0 && h < HUES)).toBe(true);
    expect(hues.size).toBeGreaterThan(3);
  });

  it("draws the same bot for the same seed and a different one for another", () => {
    expect(botPixels("nova", null, "idle", 16, 0)).toEqual(botPixels("nova", null, "idle", 16, 0));
    const differ = ["atlas", "quill", "ember", "orbit"].filter((s) => JSON.stringify(parts(s)) !== JSON.stringify(parts("nova")));
    expect(differ.length).toBe(4);
  });

  it("never blinks in the still frame", () => {
    // Eye types 0, 1 and 3 on a lit face draw in row 7; a blink moves them to row 8.
    for (let i = 0; i < 300; i++) {
      const p = parts(`seed-${i}`);
      if (p.face === 1 || ![0, 1, 3].includes(p.eyes)) continue;
      const row7 = botPixels(`seed-${i}`, null, "idle", 16, null).slice(7 * 16, 8 * 16);
      expect(row7, `seed-${i}`).toContain("l");
    }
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
