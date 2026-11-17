import { afterEach, describe, expect, it, vi } from "vitest";
import { undoWindow } from "./Inbox";

describe("undoWindow", () => {
  afterEach(() => vi.useRealTimers());

  it("runs a decision when its window ends, or at once on flush, and only once", () => {
    vi.useFakeTimers();
    const q = undoWindow(6000);
    const a = vi.fn();
    const b = vi.fn();
    q.add(a);
    vi.advanceTimersByTime(6000);
    expect(a).toHaveBeenCalledOnce();
    q.add(b);
    q.flush();
    expect(b).toHaveBeenCalledOnce();
    vi.advanceTimersByTime(6000);
    q.flush();
    expect(a).toHaveBeenCalledOnce();
    expect(b).toHaveBeenCalledOnce();
  });

  it("undo cancels a decision not yet sent and reports one already sent", () => {
    vi.useFakeTimers();
    const q = undoWindow(6000);
    const kept = vi.fn();
    const sent = vi.fn();
    expect(q.add(kept)()).toBe(true);
    const late = q.add(sent);
    q.flush();
    expect(late()).toBe(false);
    vi.advanceTimersByTime(6000);
    expect(kept).not.toHaveBeenCalled();
    expect(sent).toHaveBeenCalledOnce();
  });
});
