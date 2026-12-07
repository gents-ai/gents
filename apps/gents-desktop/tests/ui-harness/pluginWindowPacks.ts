import type {
  DesktopApiAdapter,
  UxPluginListing,
} from "@source-inc/gents-desktop-client";

export const PACK_VERSION_PATH = "/__fixtures__/plugin-window-pack-version";
const UPDATED_PACK = "fixtures/window_pack";
const UNRELATED_PACK = "fixtures/unrelated_pack";
export const WINDOW_COUNTERS = [
  { id: "window_counter", name: "Window counter", pack: UPDATED_PACK },
  { id: "second_counter", name: "Second counter", pack: UPDATED_PACK },
] as const;
const UNRELATED = {
  id: "unrelated_counter",
  name: "Unrelated counter",
  pack: UNRELATED_PACK,
};
const plugins = [...WINDOW_COUNTERS, UNRELATED];

async function version(method = "GET") {
  const response = await fetch(PACK_VERSION_PATH, { method });
  if (!response.ok) throw new Error("Could not read the plugin window pack fixture.");
  return response.text();
}

export function configurePluginWindowPacks(adapter: DesktopApiAdapter) {
  adapter.listInstalledPacks = async () => {
    const installed = await version();
    return {
      packs: [
        {
          pack: UPDATED_PACK,
          installed,
          latest: "2.0.0",
          outdated: installed === "1.0.0",
          error: null,
        },
        {
          pack: UNRELATED_PACK,
          installed: "1.0.0",
          latest: "1.0.0",
          outdated: false,
          error: null,
        },
      ],
    };
  };
  adapter.updatePack = async (pack) => {
    if (pack !== UPDATED_PACK) throw new Error(`Unexpected pack update: ${pack}`);
    await version("POST");
  };
  adapter.listUxPlugins = async () => ({
    /* No listing digest changes, so another window needs the pack update signal. */
    plugins: plugins.map(({ id, pack }): UxPluginListing => ({
      id: `${pack}/${id}`,
      door: "pack",
      producer: "file",
      file: `/packs/${pack}/${id}/plugin.js`,
      pack,
      contributes: { areas: ["nav", "plugin.pages"], directives: [] },
    })),
  });
  adapter.readUxPluginSource = async (listing) => {
    const plugin = plugins.find(({ id, pack }) => listing === `${pack}/${id}`);
    if (!plugin) throw new Error(`Unknown plugin fixture: ${listing}`);
    const installed = plugin.pack === UPDATED_PACK ? await version() : "1.0.0";
    return { source: pluginSource(plugin, installed), digest: installed };
  };
}

function pluginSource({ id, name }: { id: string; name: string }, version: string) {
  return `
import { NAV_AREA, PLUGIN_PAGE_AREA } from '@gents/ux-sdk'
import { useState } from 'react'
import { jsx, jsxs } from 'react/jsx-runtime'

const id = ${JSON.stringify(id)}
const name = ${JSON.stringify(name)}

export default {
  id,
  name,
  register(ctx) {
    let clicks = 0
    function Page() {
      const [count, setCount] = useState(clicks)
      const [remembered, setRemembered] = useState(() => ctx.storage.get('count', 0))
      return jsxs('section', { children: [
        jsx('h1', { children: name + ' ${version}' }),
        jsx('output', { 'data-testid': 'remembered', children: remembered }),
        jsx('button', { children: 'Remember next', onClick: () => {
          ctx.storage.set('count', remembered + 1)
          setRemembered(remembered + 1)
        } }),
        jsx('output', { 'data-testid': 'clicks', children: count }),
        jsx('button', { children: 'Add a click', onClick: () => setCount(++clicks) }),
      ] })
    }
    ctx.registerMany([
      { id: 'nav', area: NAV_AREA, data: { id, label: name, icon: 'zap', to: { name: 'plugin', pluginId: id }, placement: 'primary' } },
      { id: 'page', area: PLUGIN_PAGE_AREA, render: () => jsx(Page, {}) },
    ])
  },
}
`;
}
