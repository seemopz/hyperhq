import { afterEach, describe, expect, it, vi } from "vitest";
import { attachAndStart, filesProblem, startTask, uploadFailure } from "./files";

const MB = 1 << 20;
const f = (name: string, size = 1) => ({ name, size });

describe("filesProblem", () => {
  it("takes a normal set", () => {
    expect(filesProblem([])).toBeNull();
    expect(filesProblem([f("Über sicht (1).pdf", 16 * MB), f("b.csv", 16 * MB)])).toBeNull();
  });

  it("names what the server would refuse", () => {
    expect(filesProblem([f("big.bin", 16 * MB + 1)])).toContain("big.bin");
    expect(filesProblem([f("a", 16 * MB), f("b", 16 * MB), f("c", 1)])).toContain("32 MB");
    expect(filesProblem(Array.from({ length: 51 }, (_, i) => f(`f${i}`)))).toContain("50");
    expect(filesProblem([f("a.txt"), f("A.TXT")])).toContain("A.TXT");
    expect(filesProblem([f(".env")])).toContain(".env");
    expect(filesProblem([f("a\\b")])).toContain("a\\b");
    expect(filesProblem([f("ü".repeat(101))])).not.toBeNull();
  });
});

describe("attachAndStart", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    uploadFailure.clear();
  });

  /// Every request, answered 204 unless its path contains `failing`.
  function server(failing?: string) {
    const calls: { method: string; path: string; type: string; body: unknown }[] = [];
    vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
      calls.push({ method: init.method!, path, type: (init.headers as Record<string, string>)["content-type"], body: init.body });
      return failing && path.includes(failing)
        ? new Response(JSON.stringify({ error: "the task has a file of that name" }), { status: 409 })
        : new Response(null, { status: 204 });
    });
    return calls;
  }

  const files = [new File(["a"], "Über #1?.txt"), new File(["b"], "b.txt")];

  it("uploads the raw bytes one after another, then starts the task", async () => {
    const calls = server();
    expect(await attachAndStart("t1", files)).toBe(true);
    expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      "PUT /api/company/tasks/t1/files/%C3%9Cber%20%231%3F.txt",
      "PUT /api/company/tasks/t1/files/b.txt",
      "POST /api/company/tasks/t1/start",
    ]);
    expect(calls[0].type).toBe("application/octet-stream");
    expect(calls[0].body).toBe(files[0]);
    expect(calls[2].type).toBe("application/json");
    expect(uploadFailure.size).toBe(0);
  });

  it("does not start a task whose upload failed, and keeps the reason for its page", async () => {
    const calls = server("b.txt");
    expect(await attachAndStart("t1", files)).toBe(false);
    expect(calls.map((c) => c.method)).toEqual(["PUT", "PUT"]);
    expect(uploadFailure.get("t1")).toContain("b.txt: the task has a file of that name");
    expect(uploadFailure.get("t1")).toContain("not started");
    // A comment wakes nobody on a task waiting in a department inbox: the page offers the start.
    expect(uploadFailure.get("t1")).toContain("then start it");
    expect(uploadFailure.get("t1")).not.toContain("omment");
  });

  it("keeps the reason until a start went through", async () => {
    uploadFailure.set("t1", "x");
    server("/start");
    await expect(startTask("t1")).rejects.toThrow();
    expect(uploadFailure.has("t1")).toBe(true);
    const calls = server();
    await startTask("t1");
    expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual(["POST /api/company/tasks/t1/start"]);
    expect(uploadFailure.has("t1")).toBe(false);
  });

  it("keeps the reason when only the start failed", async () => {
    server("/start");
    expect(await attachAndStart("t1", files)).toBe(false);
    expect(uploadFailure.get("t1")).toContain("files are attached");
  });
});
