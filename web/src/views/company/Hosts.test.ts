import { describe, expect, it } from "vitest";
import { parseSetupLine, setupCommand } from "./Hosts";

describe("remote hosts", () => {
  it("builds the setup command with the public key quoted", () => {
    expect(setupCommand("mac", "ssh-ed25519 AAAA c")).toBe("sudo sh ops/mac-host-setup.sh --name mac --key 'ssh-ed25519 AAAA c'");
  });

  it("finds the setup script's line among the rest of a paste", () => {
    const line = '{"hyperhq_host":1,"name":"mac","target":"hyperhq-agent@mac.ts.net","port":22,"host_keys":["ssh-ed25519 AAAA"]}';
    const want = { name: "mac", target: "hyperhq-agent@mac.ts.net", port: 22, host_keys: ["ssh-ed25519 AAAA"] };
    expect(parseSetupLine(`me@mac ~ % sudo sh ops/mac-host-setup.sh\r\n${line}\r\n`)).toEqual(want);
    expect(parseSetupLine(`   ${line}   `)).toEqual(want);
  });

  it("says what is wrong with a paste that is not the script's line", () => {
    expect(parseSetupLine('{"x":1}')).toEqual({ error: expect.stringContaining("setup script") });
    expect(parseSetupLine("")).toHaveProperty("error");
  });
});
