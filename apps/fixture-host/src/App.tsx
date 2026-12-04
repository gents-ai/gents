import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
  type FormEvent,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  createDesktopClient,
  createDesktopStore,
  type DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";
import {
  ChatComposer,
  ChatTranscriptPanel,
  type OptimisticPendingTurn,
} from "@source-inc/gents-desktop-chat";
import { FleetDashboard } from "@source-inc/gents-desktop-fleet";

const DOMAIN = "fixture-domain";

function domainCmd(name: string) {
  return `plugin:${DOMAIN}|${name}`;
}

export function App() {
  const bridge = useMemo(() => createDesktopClient(), []);
  const store = useMemo(() => createDesktopStore(bridge), [bridge]);
  const storeState = useSyncExternalStore(store.subscribe, store.getState);
  const [log, setLog] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [pending, setPending] = useState<OptimisticPendingTurn | null>(null);
  const [draft, setDraft] = useState("");
  const [session, setSession] = useState<DesktopSessionSnapshot | null>(null);

  useEffect(
    () => () => {
      void store.stop();
    },
    [store],
  );

  const push = useCallback((line: string) => {
    setLog((prev) => [line, ...prev].slice(0, 40));
  }, []);

  const run = useCallback(
    async <T,>(label: string, fn: () => Promise<T>): Promise<T> => {
      setBusy(true);
      setError(null);
      try {
        const result = await fn();
        push(`${label}: ${JSON.stringify(result).slice(0, 400)}`);
        return result;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        push(`${label} ERROR: ${message}`);
        throw err;
      } finally {
        setBusy(false);
      }
    },
    [push],
  );

  const runQuiet = useCallback(
    (label: string, fn: () => Promise<unknown>) => {
      void run(label, fn).catch(() => undefined);
    },
    [run],
  );

  const snapshot = storeState.snapshot;
  const runtime = snapshot?.client ?? null;
  const deployments = runtime?.deployments ?? [];
  const selectedDeployment = deployments[0] ?? null;
  const selectedSession = selectedDeployment?.sessions[0] ?? null;

  useEffect(() => {
    if (!selectedDeployment || !selectedSession) {
      setSession(null);
      return;
    }

    let cancelled = false;
    void bridge
      .sessionSnapshot({
        sessionId: selectedSession.sessionId,
        nodeDid: selectedDeployment.nodeDid,
      })
      .then((nextSession) => {
        if (!cancelled) setSession(nextSession);
      })
      .catch((err: unknown) => {
        if (cancelled) return;
        const message = err instanceof Error ? err.message : String(err);
        setError(message);
        push(`session_snapshot ERROR: ${message}`);
      });
    return () => {
      cancelled = true;
    };
  }, [
    bridge,
    push,
    selectedSession,
    selectedDeployment,
    storeState.generation,
  ]);

  function sendChat(event: FormEvent) {
    event.preventDefault();
    if (!selectedDeployment || !draft.trim()) return;
    const content = draft.trim();
    setDraft("");
    void run("chat_send", () =>
      bridge.chatSend({
        nodeDid: selectedDeployment.nodeDid,
        agentDid: selectedDeployment.node.defaultAgentDid ?? null,
        sessionId: selectedSession?.sessionId ?? null,
        content,
      }),
    )
      .then((receipt) => {
        setPending({
          sessionId: receipt.sessionId,
          requestId: receipt.requestId,
          content,
          lifecycleState: "pending",
          selectedSkillIds: [],
          foldedIntoRequestId: null,
          origin: null,
          createdAt: null,
        });
        return store.refresh();
      })
      .catch(() => undefined);
  }

  return (
    <main>
      <h1 data-testid="fixture-title">Indigo Relay Fixture Host</h1>
      <p>
        Downstream shell: own bundle id, <code>AppDataDir</code> home,
        enrolled-remote bootstrap (no runtime-admin), co-resident file-backed
        domain plugin.
      </p>

      <div className="panel">
        <strong>Gents bridge</strong>
        <div>
          <button
            disabled={busy}
            data-testid="bridge-start"
            onClick={() => runQuiet("client_start", () => store.start())}
          >
            Start client
          </button>
          <button
            disabled={busy}
            data-testid="bridge-snapshot"
            onClick={() => runQuiet("client_snapshot", () => store.refresh())}
          >
            Snapshot
          </button>
        </div>
      </div>

      <div className="panel">
        <strong>Domain plugin</strong>
        <div>
          <button
            disabled={busy}
            data-testid="domain-home"
            onClick={() =>
              runQuiet("domain_home", () =>
                invoke(domainCmd("domain_home_path")),
              )
            }
          >
            Domain home path
          </button>
          <button
            disabled={busy}
            data-testid="domain-put"
            onClick={() =>
              runQuiet("domain_put", () =>
                invoke(domainCmd("domain_doc_put"), {
                  id: "kitchen-item-1",
                  body: JSON.stringify({ item: "oats", qty: 1 }),
                }),
              )
            }
          >
            Put domain doc
          </button>
          <button
            disabled={busy}
            data-testid="domain-list"
            onClick={() =>
              runQuiet("domain_list", () =>
                invoke(domainCmd("domain_doc_list")),
              )
            }
          >
            List domain docs
          </button>
        </div>
      </div>

      <section className="package-surface" data-testid="fixture-chat-surface">
        <h2>Chat package</h2>
        <ChatTranscriptPanel
          selectedSessionId={selectedSession?.sessionId ?? null}
          session={session}
          optimisticPendingTurn={pending}
        />
        <ChatComposer
          activeRequestId={session?.latestRequestId ?? null}
          activityStatus={
            selectedDeployment
              ? null
              : {
                  kind: "blocked",
                  label: "Pair a node",
                  detail: "Pair a node before sending.",
                  animated: false,
                }
          }
          approxSerializedBytes={runtime?.approxSerializedBytes ?? 0}
          agentLabel={selectedDeployment?.node.defaultAgentDid ?? null}
          canSend={Boolean(selectedDeployment) && Boolean(draft.trim())}
          draft={draft}
          interruptVisible={false}
          rowCount={runtime?.rowCount ?? 0}
          sending={busy}
          turnState={session?.turnState ?? null}
          onDraftChange={setDraft}
          onInterruptClick={() => undefined}
          onSend={sendChat}
        />
      </section>

      <section className="package-surface" data-testid="fixture-fleet-surface">
        <h2>Fleet package</h2>
        <FleetDashboard
          addingPeer={busy}
          brand={
            <div className="fixture-brand" data-testid="fixture-brand">
              <strong>Indigo Relay</strong>
              <span>Independent agent console</span>
            </div>
          }
          bootstrap={snapshot?.bootstrap ?? null}
          deployments={deployments}
          accessRequests={runtime?.accessRequests ?? null}
          loading={false}
          starting={!storeState.started && busy}
          onRequestRuntimeAccess={(address) =>
            run("runtime_access_request", async () => {
              const request = await bridge.api.requestRuntimeAccess(address);
              await store.refresh();
              return request;
            })
          }
          onOpenChat={(nodeDid) => push(`open_chat: ${nodeDid}`)}
          onOpenConfig={(nodeDid) => push(`open_config: ${nodeDid}`)}
          onRemoveRuntime={(peerId) =>
            run("runtime_remove", () => bridge.api.removeRuntime(peerId)).then(
              () => store.refresh(),
            )
          }
          onRenameRuntime={(peerId, label) =>
            run("runtime_rename", () =>
              bridge.api.renameRuntime(peerId, label),
            ).then(() => store.refresh())
          }
        />
      </section>

      {error ? (
        <p className="error" data-testid="fixture-error">
          {error}
        </p>
      ) : null}

      <div className="panel">
        <strong>Log</strong>
        <pre data-testid="fixture-log">{log.join("\n") || "(empty)"}</pre>
      </div>
    </main>
  );
}
