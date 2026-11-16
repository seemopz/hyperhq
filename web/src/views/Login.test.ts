import { describe as suite, expect, it } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ApiError } from "../api";
import { Login, loginError } from "./Login";

const noop = () => undefined;

suite("login", () => {
  it("says plainly that the credentials are wrong and passes the server's reason otherwise", () => {
    expect(loginError(new ApiError(401, "invalid username or password"))).toBe("Wrong username or password.");
    expect(loginError(new ApiError(429, "too many failed logins; try again later"))).toBe("too many failed logins; try again later");
    expect(loginError(new TypeError("Failed to fetch"))).toMatch(/cannot be reached/);
  });

  it("is a card with a heading and labelled fields", () => {
    const html = renderToStaticMarkup(createElement(Login, { onLogin: noop }));
    expect(html).toContain('<main class="login"');
    expect(html).toMatch(/<h1 id="[^"]+">Log in<\/h1>/);
    expect(html).toContain("<label>Username<input");
    expect(html).toContain("<label>Password<input");
    expect(html).toMatch(/autocomplete="current-password"/i);
    expect(html).not.toMatch(/inputmode="email"/i);
  });

  it("asks again in a popup with labelled fields when the session ended", () => {
    const html = renderToStaticMarkup(createElement(Login, { onLogin: noop, note: "Your session ended." }));
    expect(html).toContain('<dialog class="modal narrow relogin"');
    expect(html).toMatch(/<h2 id="[^"]+">Log in again<\/h2>/);
    expect(html).toContain("<label>Username<input");
    expect(html).toMatch(/autocomplete="current-password"/i);
    expect(html).toContain('type="submit"');
    expect(html).toContain("Log out");
    expect(html).toContain("Your session ended.");
  });
});
