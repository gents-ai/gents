import { describe, expect, it } from "vitest";
import { hostOf, otherDevicesReach } from "../../src/ui/lib/nodeReach";
import { loadLeanFamilyCases } from "./leanGenerator";

describe("generated hosts other devices reach", () => {
  it("decides IPv4 hosts as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { octets: number[] };
      expected: boolean;
    }>("families::node_reach_other_devices_v4::cases()");
    expect(cases).toHaveLength(13);
    for (const { input, expected } of cases)
      expect(
        otherDevicesReach({ kind: "v4", octets: input.octets }),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("decides IPv6 hosts as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { segments: number[] };
      expected: boolean;
    }>("families::node_reach_other_devices_v6::cases()");
    expect(cases).toHaveLength(9);
    for (const { input, expected } of cases)
      expect(
        otherDevicesReach({ kind: "v6", segments: input.segments }),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);

  it("decides named hosts as the model does", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { name: string };
      expected: boolean;
    }>("families::node_reach_other_devices_name::cases()");
    expect(cases).toHaveLength(7);
    for (const { input, expected } of cases)
      expect(
        otherDevicesReach({ kind: "name", name: input.name }),
        JSON.stringify(input),
      ).toBe(expected);
  }, 600_000);
});

describe("the host of a node address", () => {
  it("reads the URL parser's canonical IPv4, IPv6 and name hosts", () => {
    expect(hostOf("http://127.1:9191/api/v0/graphql")).toEqual({
      kind: "v4",
      octets: [127, 0, 0, 1],
    });
    expect(hostOf("http://[::1]:9191")).toEqual({
      kind: "v6",
      segments: [0, 0, 0, 0, 0, 0, 0, 1],
    });
    expect(hostOf("http://[FE80:0:0:0:1:2:3:4]:9191")).toEqual({
      kind: "v6",
      segments: [0xfe80, 0, 0, 0, 1, 2, 3, 4],
    });
    expect(hostOf("https://Amy.Example/api/v0/graphql")).toEqual({
      kind: "name",
      name: "amy.example",
    });
    expect(hostOf("not an address")).toBeNull();
  });
});
