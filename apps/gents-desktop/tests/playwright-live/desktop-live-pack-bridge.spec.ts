import { expect, test } from "../playwright/desktopTest";
import { LiveBridgeRunner } from "../live-bridge-runner";

test("live bridge loads actual node Page documents and refuses undeclared data", async () => {
  const runner = await LiveBridgeRunner.start();
  try {
    const source = "export default { id: 'fixture', register() {} };";
    await runner.adapter.applyConfigComponents({
      document: {
        node: { node_did: runner.nodeDid },
        pages: [
          {
            page_id: "fixture",
            node_did: runner.nodeDid,
            display_name: "Fixture",
            module: source,
          },
        ],
      },
    });
    const listed = await runner.adapter.listUxPlugins();
    expect(listed.plugins).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ id: "page/fixture", door: "document" }),
      ]),
    );
    expect((await runner.adapter.readUxPluginSource("page/fixture")).source).toBe(
      source,
    );
    await expect(
      runner.adapter.callUxData({
        ux: "page/fixture",
        nodeDid: runner.nodeDid,
        surface: "board",
        tool: "move",
        args: {},
      }),
    ).rejects.toThrow(/declares no data surfaces/);
    await expect(runner.adapter.readUxPluginSource("page/missing")).rejects.toThrow();
  } finally {
    await runner.dispose();
  }
});
