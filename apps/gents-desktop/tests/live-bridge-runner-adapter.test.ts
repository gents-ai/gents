import { describe, expect, it, vi } from "vitest";

import { createBridgeHttpAdapter } from "./live-bridge-runner/adapter";

describe("live bridge runner startup/config adapter", () => {
  it("loads the real inference catalog route", async () => {
    const catalog = { contractVersion: 1, defaultsVersion: "test", providers: [] };
    const getJson = vi.fn().mockResolvedValue(catalog);
    const adapter = createBridgeHttpAdapter({
      getJson,
      postJson: vi.fn(),
    });

    await expect(adapter.getInferenceSetupCatalog()).resolves.toBe(catalog);
    expect(getJson).toHaveBeenCalledWith("/desktop/inference/setup/catalog");
  });

  it("routes provider discovery and both recommendations through the bridge", async () => {
    const postJson = vi.fn().mockResolvedValue({ models: [] });
    const adapter = createBridgeHttpAdapter({ getJson: vi.fn(), postJson });
    const request = { provider: "local", modelName: "test-model" };

    await adapter.discoverInferenceModels(
      request as unknown as Parameters<typeof adapter.discoverInferenceModels>[0],
    );
    await adapter.getInferenceModelRecommendation(
      request as unknown as Parameters<
        typeof adapter.getInferenceModelRecommendation
      >[0],
    );
    await adapter.getInferenceBackendRecommendation(
      request as unknown as Parameters<
        typeof adapter.getInferenceBackendRecommendation
      >[0],
    );

    expect(postJson).toHaveBeenNthCalledWith(
      1,
      "/desktop/inference/models/discover",
      request,
    );
    expect(postJson).toHaveBeenNthCalledWith(
      2,
      "/desktop/inference/model/recommendation",
      request,
    );
    expect(postJson).toHaveBeenNthCalledWith(
      3,
      "/desktop/inference/backend/recommendation",
      request,
    );
  });

  it("routes component packs through canonical apply", async () => {
    const snapshot = { bootstrap: {}, client: null };
    const postJson = vi.fn().mockResolvedValue(snapshot);
    const adapter = createBridgeHttpAdapter({
      getJson: vi.fn(),
      postJson,
    });
    const request = {
      document: {
        node: { node_did: "did:test:agent" },
        contexts: [
          {
            node_did: "did:test:agent",
            context_id: "context-a",
            name: "Context A",
          },
        ],
      },
    };

    await expect(adapter.applyConfigComponents(request)).resolves.toBe(snapshot);
    expect(postJson).toHaveBeenCalledWith("/desktop/config/components/apply", request);
  });

  it("routes existing component edits through canonical patch", async () => {
    const postJson = vi.fn().mockResolvedValue({ bootstrap: {}, client: null });
    const adapter = createBridgeHttpAdapter({ getJson: vi.fn(), postJson });
    const request = {
      nodeDid: "did:test:agent",
      patches: [{ collection: "AgentContext" as const, id: "context-a", changes: {} }],
    };
    await adapter.patchConfigComponents(request);
    expect(postJson).toHaveBeenCalledWith("/desktop/config/components/patch", request);
  });

  it("routes event source saves through the bridge command", async () => {
    const postJson = vi.fn().mockResolvedValue({ bootstrap: {}, client: null });
    const adapter = createBridgeHttpAdapter({ getJson: vi.fn(), postJson });
    const request = {
      document: {
        node_did: "did:test:agent",
        event_source_id: "event-a",
        source_collection: "AgentRequest",
      },
    };
    await adapter.saveEventSourceConfig(request);
    expect(postJson).toHaveBeenCalledWith("/desktop/event-source/save", request);
  });
  it("routes pack and UX operations to the bridge", async () => {
    const getJson = vi.fn().mockResolvedValue({ plugins: [] });
    const postJson = vi.fn().mockResolvedValue({});
    const adapter = createBridgeHttpAdapter({ getJson, postJson });
    await adapter.listInstalledPacks();
    await adapter.listInstalledPacks("did:test:node");
    await adapter.listPackPluginSlots();
    await adapter.listPackWireSources();
    await adapter.readPackAccount();
    await adapter.searchPacks("game", 2);
    await adapter.packInfo("demo/game");
    const install = { package: "demo/game" } as Parameters<
      typeof adapter.installPack
    >[0];
    await adapter.installPack(install);
    await adapter.listUxPlugins();
    await adapter.readUxPluginSource("demo/game/board");
    const surfaces = { ux: "demo/game/board", nodeDid: "did:test:node" };
    await adapter.listUxDataSurfaces(surfaces);
    const data = { ...surfaces, surface: "board", tool: "move", args: { cell: 3 } };
    await adapter.callUxData(data);
    const plugin = { ux: "demo/game/board", name: "game", input: { cell: 3 } };
    await adapter.callPackPlugin(plugin);
    expect(getJson.mock.calls).toEqual([
      ["/desktop/packs/installed"],
      ["/desktop/packs/plugin-slots"],
      ["/desktop/packs/wire-sources"],
      ["/desktop/packs/account"],
      ["/desktop/ux/plugins"],
    ]);
    expect(postJson.mock.calls).toEqual([
      ["/desktop/packs/installed", { nodeDid: "did:test:node" }],
      ["/desktop/packs/search", { query: "game", page: 2 }],
      ["/desktop/packs/info", { package: "demo/game" }],
      ["/desktop/packs/install", install, 300_000],
      ["/desktop/ux/source", { id: "demo/game/board" }],
      ["/desktop/ux/surfaces", surfaces],
      ["/desktop/ux/data", data],
      ["/desktop/ux/plugin-call", plugin],
    ]);
  });
});
