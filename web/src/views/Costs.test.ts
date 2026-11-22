import { afterEach, describe as suite, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { blocks, CostTable, monthName, months, percent, thisMonth, tok, type Usage } from "./Costs";
import { ChannelPane, channelState, LINK_TTL_MS, openTelegramLink, PasswordForm, TelegramWait, waitForLink, type Channel } from "./Notifications";

const u = (key: string | null, tokens: number, cost_usd: number, runs: number): Usage => ({ key, name: key, tokens, cost_usd, runs });

suite("costs", () => {
  it("formats token counts, percentages and block bars", () => {
    expect([tok(950), tok(12_345), tok(5_000_000)]).toEqual(["950", "12.3k", "5.0M"]);
    expect(percent(83, 100)).toBe(83);
    expect(percent(5, 0)).toBe(0);
    expect(blocks(50, 10)).toBe("█████░░░░░");
    expect(blocks(250, 4)).toBe("████");
    expect(blocks(-5, 3)).toBe("░░░");
  });

  it("lists months newest first across a year boundary", () => {
    expect(thisMonth(new Date(Date.UTC(2026, 10, 30, 23)))).toBe("2026-11");
    expect(months("2026-02", 3)).toEqual(["2026-02", "2026-01", "2025-12"]);
    expect(monthName("2026-10")).toBe("October 2026");
    expect(monthName("2026-10", "short")).toBe("Oct");
  });

  it("renders a cost table with shares and a sum line", () => {
    const html = renderToStaticMarkup(createElement(CostTable, {
      title: "Model", what: "model", rows: [u("sonnet", 7_500_000, 9.8, 3), u("haiku", 2_500_000, 1.2, 1)], name: (r: Usage) => r.name,
    }));
    expect(html).toContain('aria-label="Costs by model"');
    expect(html).toContain("<td>sonnet</td>");
    expect(html).toContain("75 %");
    expect(html).toContain("25 %");
    expect(html).toMatch(/<tfoot><tr><td>Total<\/td><td class="num" data-th="tokens"[^>]*>10\.0M<\/td><td data-th="share">100 %<\/td><td class="num" data-th="cost">\$11\.00<\/td><td class="num" data-th="runs">4<\/td>/);
    expect(renderToStaticMarkup(createElement(CostTable, { title: "Name", what: "agent", rows: [], name: () => "" }))).toContain("No runs in this month.");
  });

  it("shows no shares when the group has no tokens", () => {
    const html = renderToStaticMarkup(createElement(CostTable, { title: "Name", what: "agent", rows: [u("odin", 0, 0, 2)], name: (r: Usage) => r.name }));
    expect(html).not.toContain(" %");
    expect(html.match(/<td data-th="share">—<\/td>/g)).toHaveLength(2);
  });
});

suite("notifications", () => {
  const pane = (kind: "telegram" | "webhook" | "email", current?: Channel) =>
    renderToStaticMarkup(createElement(ChannelPane, { kind, current, edit: () => {}, done: () => {} }));

  it("says whether a channel is set up and on", () => {
    expect(channelState(undefined)).toEqual(["not set up", "muted"]);
    expect(channelState({ id: "email", kind: "email", enabled: true })).toEqual(["on", "vio"]);
    expect(channelState({ id: "email", kind: "email", enabled: false })).toEqual(["off", "muted"]);
  });

  it("offers set up for a channel that is not saved yet", () => {
    const html = pane("email");
    expect(html).toContain("Not set up yet. Enter your address.");
    expect(html).toContain("[e] Set up");
    expect(html).not.toContain("Send test");
  });

  it("offers a deep link instead of a form for Telegram", () => {
    const html = pane("telegram");
    expect(html).toContain("Not connected yet.");
    expect(html).toContain("Connect Telegram");
    expect(html).not.toContain("Send test");
    expect(html).not.toContain("[e]");
  });

  it("asks for a fresh link only when the Telegram link is not verified", () => {
    const row = { id: "telegram", kind: "telegram" as const, enabled: true, chat_id: "481516234" };
    const ok = pane("telegram", { ...row, verified: true });
    expect(ok).toContain("Send test");
    expect(ok).not.toContain("Connect again");
    expect(ok).not.toContain("Edit");
    const stale = pane("telegram", { ...row, verified: false });
    expect(stale).toContain("Replies need a fresh link.");
    expect(stale).toContain("Connect again");
  });

  it("shows a saved channel's values on leader lines, the webhook secret never", () => {
    const tg = pane("telegram", { id: "telegram", kind: "telegram", enabled: true, chat_id: "481516234", verified: true });
    expect(tg).toContain("telegram · <span class=\"vio\">on</span>");
    expect(tg).toContain("481516234");
    expect(tg).toContain("Send via Telegram");
    const wh = pane("webhook", { id: "webhook", kind: "webhook", enabled: false, url: "https://hooks.example.org/x" });
    expect(wh).toContain("saved and hidden");
    expect(wh).toMatch(/<input type="checkbox" disabled=""/);
    expect(wh).toContain("switched in Edit");
  });

  it("shows the Telegram link while waiting, opened safely", () => {
    const html = renderToStaticMarkup(createElement(TelegramWait, { url: "https://t.me/bot?start=abc" }));
    expect(html).toContain('href="https://t.me/bot?start=abc"');
    expect(html).toContain('rel="noopener noreferrer"');
    expect(html).toContain("Open Telegram");
  });

  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

  it("polls for the Telegram link only while the page is visible, and stops after the link's lifetime", () => {
    vi.useFakeTimers();
    const listeners: Array<() => void> = [];
    const doc = {
      hidden: false,
      addEventListener: (_: string, f: () => void) => listeners.push(f),
      removeEventListener: (_: string, f: () => void) => listeners.splice(listeners.indexOf(f), 1),
    };
    const reload = vi.fn();
    const expire = vi.fn();
    const stop = waitForLink(reload, expire, doc as unknown as Document);
    vi.advanceTimersByTime(9000);
    expect(reload).toHaveBeenCalledTimes(3);
    doc.hidden = true;
    vi.advanceTimersByTime(30_000);
    expect(reload).toHaveBeenCalledTimes(3);
    doc.hidden = false;
    listeners.forEach((f) => f());
    expect(reload).toHaveBeenCalledTimes(4);
    vi.advanceTimersByTime(LINK_TTL_MS);
    expect(expire).toHaveBeenCalledOnce();
    stop();
    expect(listeners).toHaveLength(0);
    const n = reload.mock.calls.length;
    vi.advanceTimersByTime(60_000);
    expect(reload).toHaveBeenCalledTimes(n);
  });

  it("opens the Telegram deep link in a new tab without an opener", async () => {
    const url = "https://t.me/hq_bot?start=abc";
    const fetch = vi.fn(async () => new Response(JSON.stringify({ url })));
    vi.stubGlobal("fetch", fetch);
    const open = vi.fn();
    expect(await openTelegramLink(open)).toBe(url);
    expect(fetch).toHaveBeenCalledWith("/api/me/channels/telegram/link", expect.objectContaining({ method: "POST" }));
    expect(open).toHaveBeenCalledWith(url, "_blank", "noopener");
  });

  it("keeps the password form for the settings popup", () => {
    const html = renderToStaticMarkup(createElement(PasswordForm));
    expect(html.match(/type="password"/g)).toHaveLength(2);
    expect(html).toContain('minLength="12"');
    expect(html).toContain("Change password");
  });
});
