import { describe, expect, it } from "vitest";
import { installable, rollbackTarget, type Overview, type Version } from "./System";

const v = (version: string, status: Version["status"], checked_ms = 0): Version => ({ version, status, installed_ms: 0, checked_ms, detail: null });
const cli = (latest: string | null, versions: Version[], running = false): Overview["cli"] => ({
  versions, latest, checked_ms: 1, check_error: null, checks: true, token_set_ms: 1,
  job: running ? { version: "x", state: "running", error: null, started_ms: 0 } : null,
});

describe("system", () => {
  it("offers the latest version only when it is not in use", () => {
    expect(installable(cli("2.0.0", [v("1.0.0", "active")]))).toBe("2.0.0");
    expect(installable(cli("2.0.0", [v("2.0.0", "active")]))).toBeNull();
    expect(installable(cli("2.0.0", [v("2.0.0", "previous")]))).toBeNull();
    expect(installable(cli("2.0.0", [v("2.0.0", "failed")]))).toBe("2.0.0");
    expect(installable(cli("2.0.0", [], true))).toBeNull();
    expect(installable(cli(null, []))).toBeNull();
  });

  it("rolls back to the previous version that was active last", () => {
    expect(rollbackTarget([v("3", "active", 9), v("1", "previous", 2), v("2", "previous", 5)])).toBe("2");
    expect(rollbackTarget([v("3", "active")])).toBeNull();
  });
});
