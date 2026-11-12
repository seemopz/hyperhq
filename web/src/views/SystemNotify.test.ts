import { describe, expect, it } from "vitest";
import { smtpBody } from "./SystemNotify";

describe("smtp settings", () => {
  const f = { host: " smtp.example.org ", port: "2525", username: "hq", password: "", from: "HyperHQ <hq@example.org>" };
  it("keeps the stored password when the field is blank", () => {
    expect(smtpBody(f)).toEqual({ host: "smtp.example.org", port: 2525, username: "hq", from: "HyperHQ <hq@example.org>" });
    expect(smtpBody({ ...f, password: "pw" }).password).toBe("pw");
  });
  it("sends no login without a username", () => {
    expect(smtpBody({ ...f, username: " ", password: "pw", port: "" })).toEqual({ host: "smtp.example.org", port: 587, username: null, from: "HyperHQ <hq@example.org>" });
  });
});
