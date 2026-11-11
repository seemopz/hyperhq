import { describe as suite, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ApiError } from "../api";
import { bootLines, Login, loginError, openCommand, summaryLines } from "./Login";

const noop = () => undefined;

suite("terminal login", () => {
  it("prints the tty's message for wrong credentials and the server's reason otherwise", () => {
    expect(loginError(new ApiError(401, "invalid username or password"))).toBe("Login incorrect");
    expect(loginError(new ApiError(429, "too many failed logins; try again later"))).toBe("too many failed logins; try again later");
    expect(loginError(new TypeError("Failed to fetch"))).toMatch(/cannot be reached/);
  });

  it("types the page the app stays on", () => {
    expect(openCommand("")).toBe("hyperhq open inbox");
    expect(openCommand("#/me")).toBe("hyperhq open notifications");
    expect(openCommand("#/board")).toBe("hyperhq open board");
    expect(openCommand("#/tasks/0123456789abcdef")).toBe("hyperhq open task 01234567");
  });

  it("sums up only what the API knows", () => {
    expect(summaryLines(1, null)).toEqual(["1 item waits in your inbox", "No company token budget set"]);
    expect(summaryLines(3, { budgets: [{ scope: "company", monthly_tokens: 200, used: 50 }] })).toEqual([
      "3 items wait in your inbox",
      "25 % of this month's token budget used",
    ]);
  });

  it("claims a sandbox only when the worker reports one", () => {
    const texts = (sandbox?: string) => bootLines(sandbox).map((l) => l.text);
    expect(texts("bwrap")).toContain("Started the sandbox for agent runs");
    expect(bootLines("off")).toContainEqual({ text: "Sandbox is off (dev)", warn: true });
    expect(texts("off").join()).not.toMatch(/Started the sandbox/);
    expect(texts().join()).not.toMatch(/sandbox/i);
  });

  it("starts as a terminal with a heading, the tty pane and a live output", () => {
    const html = renderToStaticMarkup(createElement(Login, { onLogin: noop }));
    expect(html).toContain('<main class="tlogin"');
    expect(html).toContain('<h1 class="sr">Log in to HyperHQ</h1>');
    expect(html).toContain("<legend>tty1 · hyperhq</legend>");
    expect(html).toContain('aria-live="polite"');
    expect(html).not.toMatch(/inputmode="email"/i);
  });

  it("asks again in a popup with labelled fields when the session ended", () => {
    const html = renderToStaticMarkup(createElement(Login, { onLogin: noop, note: "Your session ended." }));
    expect(html).toContain('<dialog class="modal narrow relogin"');
    expect(html).toContain("<legend>tty1 · session ended</legend>");
    expect(html).toContain('<label for="rl-user">hyperhq login:</label><input id="rl-user"');
    expect(html).toContain('<label for="rl-pass">Password:</label><input id="rl-pass"');
    expect(html).toMatch(/autocomplete="current-password"/i);
    expect(html).toContain('type="submit"');
    expect(html).toContain("Your session ended.");
    expect(html).not.toMatch(/inputmode="email"/i);
  });
});
