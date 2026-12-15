import { expect, it } from "vitest";
import { asksSystem, notifyDue } from "../../src/ui/lib/notify/permission";
import type { NotifyPermission } from "../../src/ui/lib/notify/platform";
import { loadLeanFamilyCases } from "./leanGenerator";

it("tells, offers once or drops what falls due as the model decides, from the speaking window only", async () => {
  const cases = await loadLeanFamilyCases<{
    input: {
      supported: boolean;
      permission: NotifyPermission;
      offered: boolean;
      speaks: boolean;
      app_in_front: boolean;
    };
    expected: string;
  }>("families::client_shell_notify_permission_notify_due::cases()");
  expect(cases).toHaveLength(48);
  for (const { input, expected } of cases)
    expect(
      notifyDue(
        input.supported,
        input.permission,
        input.offered,
        input.speaks,
        input.app_in_front,
      ),
      JSON.stringify(input),
    ).toBe(expected);
}, 600_000);

it("asks the system only on the person's Turn on, where it hasn't answered", async () => {
  const cases = await loadLeanFamilyCases<{
    input: { supported: boolean; permission: NotifyPermission; turn_on: boolean };
    expected: boolean;
  }>("families::client_shell_notify_permission_asks_system::cases()");
  expect(cases).toHaveLength(12);
  for (const { input, expected } of cases)
    expect(
      asksSystem(input.supported, input.permission, input.turn_on),
      JSON.stringify(input),
    ).toBe(expected);
}, 600_000);
