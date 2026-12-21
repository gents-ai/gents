/* Preview data must go through the calling Agent's node door, never the
   desktop's User bridge, whether in a native webview or under CDP. */
import { invoke, isTauri } from "@tauri-apps/api/core";
import ReactDOM from "react-dom/client";

import { installUxHost, type UxDataCallResult, type UxHost } from "@/contrib/plugin";
import { loadRuntimeUxPlugin, probeId, sandboxHostOf } from "@/contrib/loader";
import {
  setUxPluginEnabled,
  uxPluginRecords,
  type UxDeclaredContributions,
} from "@/contrib/plugins-store";
import { PluginPagePane, pluginPages } from "@/contrib/react/plugin-page";
import { capturePreviewConsole } from "@/sandbox/preview-console";
import type { PreviewConsoleEntry } from "@/sandbox/protocol";
import "../../App.css";

interface Binding {
  listing: string | null;
  declared: UxDeclaredContributions | null;
}

interface Target extends Binding {
  source: string;
  css: string | null;
  file: string;
  nodeDid: string;
  /** the id the listing declares; absent for a draft, whose module names it */
  pluginId: string | null;
}

const DOOR_QUIET_MS = 400;
const SETTLE_DEADLINE_MS = 15_000;

const native = isTauri();
const errors: PreviewConsoleEntry[] = [];
const previewConsole = native
  ? capturePreviewConsole((entry) => errors.push(entry))
  : undefined;

let inFlight = 0;
let lastActivity = performance.now();

async function request<T>(
  verb: string,
  body: unknown,
): Promise<{ value: T } | { error: string }> {
  if (native) return invoke("preview", { verb, body });
  const response = await fetch(`/__preview/${verb}`, {
    method: "POST",
    body: JSON.stringify(body),
  });
  return response.json();
}

async function door<T>(verb: string, body: unknown): Promise<T> {
  inFlight += 1;
  lastActivity = performance.now();
  try {
    const answer = await request<T>(verb, body);
    if ("error" in answer) throw new Error(answer.error);
    return answer.value;
  } finally {
    inFlight -= 1;
    lastActivity = performance.now();
  }
}

let node: { nodeDid: string } | null = null;

const dataCall = (
  ux: string,
  nodeDid: string,
  surface: string,
  tool: string,
  args: Record<string, unknown>,
) => door<UxDataCallResult>("data/call", { ux, nodeDid, surface, tool, args });

const host: UxHost = {
  shell: {
    route: () => ({ name: "sessions" }),
    navigate: () => undefined,
    deployments: () => (node ? [node as never] : []),
    selectedDeployment: () => node as never,
    selectedSessionId: () => null,
    send: () => Promise.reject(new Error("ctx.send does not run in preview")),
  },
  data: {
    call: dataCall,
    surfaces: (ux, nodeDid) =>
      door<{ surfaces: unknown[] }>("data/surfaces", { ux, nodeDid }).then(
        (answer) => answer.surfaces,
      ),
    /* one snapshot: a preview observes the page once */
    watch: async (ux, nodeDid, surface, tool, args, listener) => {
      listener({
        kind: "snapshot",
        value: await dataCall(ux, nodeDid, surface, tool, args),
      });
      return () => undefined;
    },
  },
  os: {
    openExternal: async () => false,
    revealPath: async () => false,
    pickDirectory: async () => null,
  },
};

async function boot(): Promise<string> {
  if (new URLSearchParams(location.search).get("theme") === "dark") {
    document.documentElement.dataset.theme = "dark";
  }
  const target = await door<Target>("target", {});
  node = { nodeDid: target.nodeDid };
  installUxHost(host);
  const module = { source: target.source, css: target.css };
  const pluginId = target.pluginId ?? (await probeId(module, target.file));
  const binding = target.pluginId
    ? target
    : await door<Binding>("bind", { id: pluginId });
  /* a plugin may ship off; the preview is the switch */
  await setUxPluginEnabled(pluginId, true);
  const loaded = await loadRuntimeUxPlugin(module, {
    previewConsole,
    origin: target.file,
    expectId: pluginId,
    door: binding.listing ? "document" : "dev",
    file: target.file,
    listing: binding.listing ?? undefined,
    declared: binding.declared ?? undefined,
  });
  if (!loaded)
    throw new Error(uxPluginRecords()[target.file]?.error ?? "the page did not load");
  return pluginId;
}

const pluginId = boot();

void pluginId.then(
  (id) => {
    ReactDOM.createRoot(document.getElementById("root")!).render(
      <PluginPagePane pluginId={id} />,
    );
  },
  (error: unknown) => console.error("[ux-preview] the page did not boot", error),
);

declare global {
  interface Window {
    __UX_PREVIEW__: {
      settled: () => Promise<Record<string, unknown>>;
      audit: () => Promise<unknown>;
    };
  }
}

/* resolves with the page's state once its data calls have gone quiet */
async function settled(): Promise<Record<string, unknown>> {
  let id: string;
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    id = await Promise.race([
      pluginId,
      new Promise<never>((_, reject) => {
        timer = setTimeout(
          () => reject(new Error("the preview page did not finish loading")),
          SETTLE_DEADLINE_MS,
        );
      }),
    ]);
  } catch (error) {
    return {
      loaded: false,
      error: error instanceof Error ? error.message : String(error),
    };
  } finally {
    clearTimeout(timer);
  }
  const deadline = performance.now() + SETTLE_DEADLINE_MS;
  const quiet = () =>
    inFlight === 0 &&
    performance.now() - lastActivity >= DOOR_QUIET_MS &&
    document.querySelector('[data-testid="ux-frame-viewport"]') !== null;
  while (
    uxPluginRecords()[id]?.status === "loaded" &&
    !quiet() &&
    performance.now() < deadline
  ) {
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  const record = uxPluginRecords()[id];
  const pages = pluginPages(id).map((page) => page.id);
  return {
    loaded: record?.status === "loaded",
    plugin_id: id,
    error: record?.error ?? null,
    pages,
    page: pages[0] ?? null,
    settled: quiet(),
  };
}

async function audit(): Promise<unknown> {
  const id = await pluginId;
  const frame = sandboxHostOf(id);
  if (!frame) throw new Error("the preview page has no sandbox frame");
  const [page] = pluginPages(id);
  if (!page) throw new Error("the plugin has no preview page");
  return frame.captureAudit(page.id);
}

async function finish() {
  const status = await settled();
  let audit: unknown = null;
  let auditError: string | null = null;
  if (status.loaded && status.page) {
    try {
      audit = await window.__UX_PREVIEW__.audit();
    } catch (error) {
      auditError = error instanceof Error ? error.message : String(error);
    }
  }
  await invoke("preview", {
    verb: "finished",
    body: { status, audit, auditError, console: errors },
  });
}

window.__UX_PREVIEW__ = { settled, audit };
if (native) void finish();
