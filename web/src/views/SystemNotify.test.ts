import { describe, expect, it } from "vitest";
import { formKey, smtpBody } from "./SystemNotify";

describe("transport form keys", () => {
  it("never collide between sibling panes, also while nothing is set", () => {
    expect(formKey("public_url")).not.toBe(formKey("smtp"));
    expect(formKey("public_url", 5)).not.toBe(formKey("smtp", 5));
  });
});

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
