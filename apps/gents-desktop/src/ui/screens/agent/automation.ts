import { dateAndTime } from "@/ui/lib/times";
import type { NodeView } from "@/hooks/fleetStore";
import { agentReadiness } from "@/ui/lib/agent-readiness";
import type {
  EventSource,
  Schedule,
  Tools,
  TriggerView,
} from "@source-inc/gents-desktop-client";
import { agentOf } from "@/ui/lib/agents";

const DAYS = [
  "Sunday",
  "Monday",
  "Tuesday",
  "Wednesday",
  "Thursday",
  "Friday",
  "Saturday",
];
const hhmm = (h: string, m: string) => `${h.padStart(2, "0")}:${m.padStart(2, "0")}`;
const plural = (n: number, unit: string) => `${n} ${unit}${n === 1 ? "" : "s"}`;

export function cadenceInWords(s: Schedule): string {
  if (s.cadence.kind === "interval") {
    const secs = s.cadence.interval_secs;
    if (secs % 3600 === 0)
      return `Every ${secs === 3600 ? "hour" : plural(secs / 3600, "hour")}`;
    if (secs % 60 === 0)
      return `Every ${secs === 60 ? "minute" : plural(secs / 60, "minute")}`;
    return `Every ${plural(secs, "second")}`;
  }
  if (s.cadence.kind === "once") {
    const parsed = Date.parse(s.cadence.at);
    return Number.isNaN(parsed)
      ? `Once at ${s.cadence.at}`
      : `Once at ${new Date(parsed).toLocaleString()}`;
  }
  const parts = s.cadence.expression.trim().split(/\s+/);
  if (parts.length !== 5) return `Cron ${s.cadence.expression}`;
  const [min, hour, dom, mon, dow] = parts;
  const num = /^\d+$/;
  if (dom === "*" && mon === "*" && num.test(min) && num.test(hour)) {
    const at = hhmm(hour, min);
    if (dow === "*") return `Every day at ${at}`;
    if (dow === "1-5") return `Every weekday at ${at}`;
    if (dow === "0,6" || dow === "6,0") return `Every weekend day at ${at}`;
    if (num.test(dow) && Number(dow) <= 6) return `Every ${DAYS[Number(dow)]} at ${at}`;
  }
  if (hour === "*" && dom === "*" && mon === "*" && dow === "*") {
    if (min === "*") return "Every minute";
    const m = /^\*\/(\d+)$/.exec(min);
    if (m) return `Every ${plural(Number(m[1]), "minute")}`;
  }
  if (dom === "*" && mon === "*" && dow === "*" && num.test(min)) {
    const h = /^\*\/(\d+)$/.exec(hour);
    if (h) return `Every ${plural(Number(h[1]), "hour")}`;
    if (hour === "*") return `Every hour at :${min.padStart(2, "0")}`;
  }
  return `Cron ${s.cadence.expression}`;
}

export function eventInWords(e: EventSource): string {
  const kind = e.event_kind ?? "changed";
  const article = /^[aeiou]/i.test(e.source_collection) ? "an" : "a";
  return `When ${article} ${e.source_collection} is ${kind}${e.filter ? " matching a filter" : ""}`;
}

export function sourceInWords(deployment: NodeView, t: TriggerView): string | null {
  const src = t.config.source;
  if (src.kind === "schedule") {
    const s = deployment.schedules.find((x) => x.schedule_id === src.schedule_id);
    return s ? cadenceInWords(s) : null;
  }
  const e = deployment.eventSources.find(
    (x) => x.event_source_id === src.event_source_id,
  );
  return e ? eventInWords(e) : null;
}

/** Whether an automation's last run failed: a schedule writes "error" for a
    fire that failed, and "failed" is kept for other sources. */
export const lastRunFailed = (t: Pick<TriggerView, "lastStatus">) =>
  t.lastStatus === "error" || t.lastStatus === "failed";

export type Readiness =
  | { ok: true; note: string | null }
  | { ok: false; reason: string };

export function triggerReadiness(deployment: NodeView, t: TriggerView): Readiness {
  const cfg = t.config;
  if (cfg.enabled === false) return { ok: false, reason: "Off" };
  if (sourceInWords(deployment, t) === null)
    return {
      ok: false,
      reason:
        cfg.source.kind === "schedule"
          ? "Schedule is missing"
          : "Event source is missing",
    };
  const task = deployment.tasks.find((x) => x.taskId === cfg.task_id);
  if (!task) return { ok: false, reason: "Task is missing" };
  if (task.enabled === false) return { ok: false, reason: "Task is disabled" };
  const b = agentOf(deployment, task.agentDid);
  if (!b) return { ok: false, reason: "Agent is missing" };
  const readiness = agentReadiness(deployment, b.agentDid);
  if (!readiness.ready)
    return { ok: false, reason: `${b.displayName}: ${readiness.reason}` };
  if (lastRunFailed(t))
    return {
      ok: true,
      note: `Last run failed${t.lastError ? `: ${t.lastError}` : ""}`,
    };
  if (t.nextRunAt) return { ok: true, note: `Next ${dateAndTime(t.nextRunAt)}` };
  return { ok: true, note: null };
}

export function actionInWords(deployment: NodeView, t: TriggerView): string {
  const task = deployment.tasks.find((x) => x.taskId === t.config.task_id);
  if (!task) return "run a missing task";
  const b = agentOf(deployment, task.agentDid);
  return `run ${task.name ?? task.taskId}${b ? ` with ${b.displayName}` : ""}`;
}

/** A profile's name, with its model as the hint where the name leaves it out. */
export function profileChoice(p: NodeView["inferenceProfiles"][number]) {
  const label = p.display_name ?? p.profile_id;
  return { label, hint: label.includes(p.model_name) ? undefined : p.model_name };
}

export function profileLabel(deployment: NodeView, profileId: string) {
  const p = deployment.inferenceProfiles.find((x) => x.profile_id === profileId);
  if (!p) return profileId;
  const { label, hint } = profileChoice(p);
  return hint ? `${label} · ${hint}` : label;
}

type BashSettings = NonNullable<NonNullable<Tools["host"]>["bash"]>;

export function supportsLoopback(
  mode: BashSettings["mode"],
  execution: BashSettings["execution_mode"],
) {
  return (
    mode === "Unrestricted" &&
    (execution === "workspace_write" || execution === "artifact_write")
  );
}

export function toolsInWords(tools: Tools | null | undefined): string {
  if (!tools) return "no tools";
  const files = tools.host?.files?.mode;
  const bash = tools.host?.bash;
  const parts = [
    files === "ReadWrite" ? "files rw" : files === "ReadOnly" ? "files ro" : "no files",
    !bash ||
    bash.mode === "Off" ||
    (bash.network_mode === "loopback" &&
      !supportsLoopback(bash.mode, bash.execution_mode))
      ? "no bash"
      : bash.mode === "Unrestricted"
        ? "any command"
        : "read-only commands",
  ];
  if (
    bash &&
    bash.mode !== "Off" &&
    (bash.network_mode !== "loopback" ||
      supportsLoopback(bash.mode, bash.execution_mode))
  )
    parts.push(
      bash.network_mode === "loopback"
        ? "localhost only"
        : bash.network_mode === "enabled"
          ? "network"
          : "no network",
    );
  if (tools.remote) parts.push("remote");
  if (tools.agents) parts.push("agents");
  return parts.join(" · ");
}

export function toolsLabel(deployment: NodeView, tools: Tools): string {
  const named = tools.display_name?.trim();
  if (named) return named;
  if (tools.tools_id.endsWith(":tools")) {
    const ownerDid = tools.tools_id.slice(0, -":tools".length);
    const ownerName = deployment.agents
      .find((agent) => agent.agentDid === ownerDid)
      ?.displayName.trim();
    if (ownerName && ownerName !== ownerDid) return ownerName;
    const configuredName = deployment.agentConfigs
      .find((agent) => agent.agent_did === ownerDid)
      ?.display_name?.trim();
    if (configuredName && configuredName !== ownerDid) return configuredName;
  }
  return "Unnamed tools";
}
