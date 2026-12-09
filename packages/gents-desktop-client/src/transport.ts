import { normalizeInvokeError } from "./errors.js";
import type { ClientUpdateEvent as GeneratedClientUpdateEvent } from "./generated/ClientUpdateEvent.js";
import type { EvalRunWatchBridgeRequest } from "./generated/EvalRunWatchBridgeRequest.js";
import type { EvalRunWatchEvent } from "./generated/EvalRunWatchEvent.js";
import type { UxDataWatchEvent } from "./generated/UxDataWatchEvent.js";
import type { UxDataCallRequest } from "./types/uxPlugins.js";

export type { EvalRunWatchEvent } from "./generated/EvalRunWatchEvent.js";
export type { UxDataWatchEvent } from "./generated/UxDataWatchEvent.js";

export type ClientUpdateEvent = Partial<GeneratedClientUpdateEvent>;

export type Unlisten = () => void;

const PROVIDER_LOGIN_URL_EVENT = {
  openai: "desktop://codex-login-url",
  anthropic: "desktop://claude-login-url",
  grok: "desktop://grok-login-url",
  google: "desktop://google-login-url",
} as const;

export type OauthProvider = keyof typeof PROVIDER_LOGIN_URL_EVENT;

export interface DesktopTransport {
  invoke<T>(command: string, args?: unknown): Promise<T>;
  listenClientUpdated(
    handler: (e: ClientUpdateEvent) => void,
  ): Promise<Unlisten>;
  listenProviderLoginUrl?(
    provider: OauthProvider,
    handler: (url: string) => void,
  ): Promise<Unlisten>;
  watchUxData?(
    request: UxDataCallRequest,
    listener: (event: UxDataWatchEvent) => void,
  ): Promise<Unlisten>;
  watchEvalRun?(
    request: EvalRunWatchBridgeRequest,
    listener: (event: EvalRunWatchEvent) => void,
  ): Promise<Unlisten>;
}

const BRIDGE_PLUGIN = "gents-desktop-bridge";

export function bridgeCommand(command: string): string {
  if (command.startsWith("plugin:")) {
    return command;
  }
  return `plugin:${BRIDGE_PLUGIN}|${command}`;
}

export function tauriTransport(): DesktopTransport {
  return {
    async watchUxData(request, listener) {
      const { Channel, invoke } = await import("@tauri-apps/api/core");
      const channel = new Channel<UxDataWatchEvent>();
      channel.onmessage = listener;
      const id = await invoke<string>(bridgeCommand("desktop_ux_data_watch"), {
        request,
        channel,
      });
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        channel.onmessage = () => {};
        void invoke(bridgeCommand("desktop_ux_data_unwatch"), { id }).catch(
          () => {},
        );
      };
    },
    async watchEvalRun(request, listener) {
      const { Channel, invoke } = await import("@tauri-apps/api/core");
      const channel = new Channel<EvalRunWatchEvent>();
      channel.onmessage = listener;
      const id = await invoke<string>(bridgeCommand("desktop_eval_run_watch"), {
        request,
        channel,
      }).catch((error: unknown) => {
        throw normalizeInvokeError(error);
      });
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        channel.onmessage = () => {};
        void invoke(bridgeCommand("desktop_eval_run_unwatch"), { id }).catch(
          () => {},
        );
      };
    },
    async invoke<T>(command: string, args?: unknown): Promise<T> {
      const { invoke } = await import("@tauri-apps/api/core");
      return invoke<T>(
        bridgeCommand(command),
        args as Record<string, unknown> | undefined,
      );
    },
    async listenClientUpdated(handler) {
      const { listen } = await import("@tauri-apps/api/event");
      const unlisten = await listen<ClientUpdateEvent>(
        "desktop://client-updated",
        (event) => {
          handler(event.payload ?? {});
        },
      );
      return () => {
        unlisten();
      };
    },
    async listenProviderLoginUrl(provider, handler) {
      if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) {
        return () => {};
      }
      const { listen } = await import("@tauri-apps/api/event");
      return listen<{ url?: string }>(
        PROVIDER_LOGIN_URL_EVENT[provider],
        (event) => {
          const url = event.payload?.url;
          if (url) handler(url);
        },
      );
    },
  };
}
