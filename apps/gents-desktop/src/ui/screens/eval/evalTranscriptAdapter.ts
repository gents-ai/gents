/* Pure projection from eval trial data (completed `export_retained_transcript`
   or live `Progress` / `RunView` snapshots + case stages) into Desktop's native
   `RenderedTimelineItem[]` so Eval Trial tabs reuse Desktop's existing
   `TranscriptPanel` directly with zero duplicate chat/tool-call renderers. */
import type {
  EvalCaseDetailResponse,
  EvalRunDetailResponse,
  EvalTrialDetailResponse,
  EvalTrialVerdictWire,
  RenderedTimelineItem,
  RenderedToolCallView,
} from "@source-inc/gents-desktop-client";

const READY = { state: "ready" as const };

/** Mirrors `crates/gents/src/eval/outcome.rs::EvidenceClass`. */
export type EvalEvidenceClass = "pass" | "fail" | "not_evidence" | "unknown";

/** Shared outcome classifier matching `gents::eval::outcome::classify`
    (plus `SlotClass` wire labels from `EvalReport`). */
export function classifyVerdictOutcome(
  kind: string | null | undefined,
  providerReason?: string | null,
): EvalEvidenceClass {
  switch (kind) {
    case "passed":
    case "pass":
      return "pass";
    case "model_acceptance":
    case "deadline":
    case "tool":
    case "runtime":
    case "skipped_prerequisite":
    case "fail":
      return "fail";
    case "provider":
      if (providerReason === "rejected") return "fail";
      if (providerReason === "unavailable") return "not_evidence";
      return "unknown";
    case "infrastructure":
    case "not_evidence":
      return "not_evidence";
    case "inconclusive":
    case "grader":
    case "unknown":
    default:
      return "unknown";
  }
}

export interface LiveStageCheckSummary {
  check: string;
  kind?: string | null;
  provider_reason?: string | null;
  score_bp?: number | null;
  detail?: string | null;
  feedback?: string | null;
}

export interface LiveStageSummary {
  terminal_state?: string | null;
  failure_detail?: string | null;
  checks?: LiveStageCheckSummary[];
}

export interface LiveGoalEntry {
  collection: string;
  capture?: string | null;
  min: number;
  max?: number | null;
}

export interface LiveTrialSlot {
  cell_id: string;
  case_id: string;
  trial_index: number;
  attempt: number;
  stage_id?: string | null;
  started_at?: string;
  written_at?: string;
  live?: {
    elapsed_secs?: number;
    requests?: number;
    model_turns?: number;
    input_tokens?: number | null;
    output_tokens?: number | null;
    tool_calls?: number;
    failed_tool_calls?: number;
    tools?: Record<string, { calls: number; failed: number }>;
    last_tool?: {
      tool_name: string;
      state?: string | null;
      result?: string | null;
    } | null;
    stages?: Record<string, LiveStageSummary>;
    documents?: Record<string, number>;
    captures?: Record<string, number>;
    schemas?: string[];
  } | null;
  goal?: LiveGoalEntry[];
}

export interface EvalStageStep {
  stageId: string;
  status: "pending" | "running" | "passed" | "failed" | "ungraded";
  passedChecks: number;
  failedChecks: number;
  totalChecks: number;
}

export interface EvalRunMeta {
  definitionId: string | null;
  definitionChanged: boolean;
  cellLabel: string | null;
  slotClass: string | null;
  scoreBp: number | null;
  liveSlot: LiveTrialSlot | null;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function asString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function stringifyCompact(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

/** Extracts canonical definition metadata, settled slot status, and live in-flight
    slot from an `EvalRunDetailResponse` for a specific trial. */
export function extractRunMetaForTrial(
  runDetail: EvalRunDetailResponse | null,
  trial: {
    trialId: string;
    caseId?: string | null;
    cellId?: string | null;
  },
): EvalRunMeta {
  let definitionId: string | null = null;
  let definitionChanged = false;
  let cellLabel: string | null = null;
  let slotClass: string | null = null;
  let scoreBp: number | null = null;
  let liveSlot: LiveTrialSlot | null = null;

  const view = asRecord(runDetail?.view);
  const report = asRecord(view?.report) ?? view;
  const runSummary = asRecord(report?.run);
  const runDef = asRecord(runSummary?.definition);
  const origin = asRecord(report?.origin);
  const originDef = asRecord(origin?.definition);
  definitionId =
    asString(runDef?.definition_id) ??
    asString(originDef?.definition_id) ??
    asString(report?.definition_id) ??
    asString(view?.definition_id);
  definitionChanged = report?.definition_changed === true;

  const cells = Array.isArray(report?.cells) ? report.cells : [];

  // Pass 1: exact `latest.trial_id` match across all cells and slots so an
  // earlier `planned` slot can never mask a completed repetition.
  let matchedExact = false;
  for (const rawCell of cells) {
    const cell = asRecord(rawCell);
    if (!cell) continue;
    const cellId = asString(cell.cell_id);
    const label = asString(cell.label) ?? cellId;
    const slots = Array.isArray(cell.slots) ? cell.slots : [];
    for (const rawSlot of slots) {
      const slot = asRecord(rawSlot);
      if (!slot) continue;
      const latest = asRecord(slot.latest);
      if (asString(latest?.trial_id) === trial.trialId) {
        cellLabel = label;
        slotClass = asString(slot.class);
        scoreBp = typeof slot.score_bp === "number" ? slot.score_bp : null;
        matchedExact = true;
        break;
      }
    }
    if (matchedExact) break;
  }

  // Pass 2: if no settled attempt carries `trialId` yet, resolve cell label and
  // a single unambiguous slot by `(cellId, caseId)`.
  if (!matchedExact) {
    let candidate: {
      label: string | null;
      slotClass: string | null;
      scoreBp: number | null;
    } | null = null;
    let candidateCount = 0;
    for (const rawCell of cells) {
      const cell = asRecord(rawCell);
      if (!cell) continue;
      const cellId = asString(cell.cell_id);
      const label = asString(cell.label) ?? cellId;
      if (trial.cellId && cellId === trial.cellId && !cellLabel) {
        cellLabel = label;
      }
      if (!trial.caseId) continue;
      if (trial.cellId && cellId !== trial.cellId) continue;
      const slots = Array.isArray(cell.slots) ? cell.slots : [];
      for (const rawSlot of slots) {
        const slot = asRecord(rawSlot);
        if (!slot || asString(slot.case_id) !== trial.caseId) continue;
        const latest = asRecord(slot.latest);
        if (asString(latest?.trial_id)) continue;
        candidateCount += 1;
        candidate = {
          label,
          slotClass: asString(slot.class),
          scoreBp: typeof slot.score_bp === "number" ? slot.score_bp : null,
        };
      }
    }
    if (candidateCount === 1 && candidate) {
      cellLabel = candidate.label;
      slotClass = candidate.slotClass;
      scoreBp = candidate.scoreBp;
    }
  }

  const progress = asRecord(runDetail?.progress);
  const progressSlots = asRecord(progress?.slots);
  if (
    progressSlots &&
    Object.prototype.hasOwnProperty.call(progressSlots, trial.trialId)
  ) {
    const slot = asRecord(progressSlots[trial.trialId]) as LiveTrialSlot | null;
    if (slot) liveSlot = slot;
  }

  return { definitionId, definitionChanged, cellLabel, slotClass, scoreBp, liveSlot };
}

/** Projects per-stage check summaries recorded in `Progress.slots[trialId].live.stages`
    into `EvalTrialVerdictWire[]` so live check verdicts render before trial completion. */
export function extractLiveVerdicts(
  liveSlot: LiveTrialSlot | null,
): EvalTrialVerdictWire[] {
  const stages = liveSlot?.live?.stages;
  if (!stages) return [];
  const out: EvalTrialVerdictWire[] = [];
  for (const [stageId, rawStage] of Object.entries(stages)) {
    const stage = asRecord(rawStage);
    const checks = Array.isArray(stage?.checks) ? stage.checks : [];
    for (let i = 0; i < checks.length; i += 1) {
      const c = asRecord(checks[i]);
      if (!c) continue;
      const checkName = asString(c.check);
      if (!checkName) continue;
      out.push({
        verdict_id: `live:${stageId}:${i}:${checkName}`,
        stage_id: stageId,
        check: checkName,
        tier: "live",
        weight: 1,
        kind: asString(c.kind) ?? "unknown",
        score_bp: typeof c.score_bp === "number" ? c.score_bp : null,
        detail: asString(c.detail) ?? asString(c.feedback),
        provider_reason: asString(c.provider_reason),
      });
    }
  }
  return out;
}

/** Builds ordered stage stepper pills from the case definition, live stage
    summaries, and settled verdicts. Never assumes prior stages passed. */
export function buildStageSteps(
  caseDetail: EvalCaseDetailResponse | null,
  verdicts: readonly EvalTrialVerdictWire[],
  activeStageId: string | null,
  isRunning: boolean,
  liveStages?: Record<string, LiveStageSummary> | null,
): EvalStageStep[] {
  const orderedIds: string[] = [];
  const seen = new Set<string>();
  const addId = (id: string) => {
    if (!seen.has(id)) {
      seen.add(id);
      orderedIds.push(id);
    }
  };
  for (const stage of caseDetail?.stages ?? []) addId(stage.stage_id);
  for (const verdict of verdicts) addId(verdict.stage_id);
  for (const stageId of Object.keys(liveStages ?? {})) addId(stageId);
  if (activeStageId) addId(activeStageId);

  const activeIdx = activeStageId ? orderedIds.indexOf(activeStageId) : -1;

  return orderedIds.map((stageId, index) => {
    const stageVerdicts = verdicts.filter((v) => v.stage_id === stageId);
    const liveStage = liveStages ? asRecord(liveStages[stageId]) : null;
    const liveChecks = Array.isArray(liveStage?.checks) ? liveStage.checks : [];
    const liveFailed = Boolean(asString(liveStage?.failure_detail));

    const effectiveChecks: Array<{
      kind: string | null;
      providerReason: string | null;
    }> =
      stageVerdicts.length > 0
        ? stageVerdicts.map((v) => ({
            kind: v.kind,
            providerReason: v.provider_reason ?? null,
          }))
        : liveChecks.map((c) => {
            const rec = asRecord(c);
            return {
              kind: asString(rec?.kind),
              providerReason: asString(rec?.provider_reason),
            };
          });

    let passedChecks = 0;
    let failedChecks = 0;
    for (const check of effectiveChecks) {
      const cls = classifyVerdictOutcome(check.kind, check.providerReason);
      if (cls === "pass") passedChecks += 1;
      else if (cls === "fail") failedChecks += 1;
    }

    const caseStage = caseDetail?.stages.find((s) => s.stage_id === stageId);
    const totalChecks = Math.max(effectiveChecks.length, caseStage?.checks.length ?? 0);

    let status: EvalStageStep["status"] = "pending";
    if (isRunning && activeStageId === stageId) {
      status = "running";
    } else if (failedChecks > 0 || liveFailed) {
      status = "failed";
    } else if (effectiveChecks.length > 0) {
      status =
        passedChecks === effectiveChecks.length && passedChecks >= totalChecks
          ? "passed"
          : "ungraded";
    } else if (liveStage !== null || (isRunning && activeIdx > index)) {
      status = "ungraded";
    }

    return {
      stageId,
      status,
      passedChecks,
      failedChecks,
      totalChecks,
    };
  });
}

function extractTextFromContent(content: unknown): {
  text: string;
  reasoning: string | null;
  toolUses: Array<{ id: string; name: string; input: string | null }>;
  toolResults: Array<{ callId: string; output: string | null; failed: boolean }>;
} {
  let text = "";
  let reasoning: string | null = null;
  const toolUses: Array<{ id: string; name: string; input: string | null }> = [];
  const toolResults: Array<{ callId: string; output: string | null; failed: boolean }> =
    [];

  if (typeof content === "string") {
    return { text: content, reasoning, toolUses, toolResults };
  }
  if (!Array.isArray(content)) {
    return { text: stringifyCompact(content) ?? "", reasoning, toolUses, toolResults };
  }

  const textParts: string[] = [];
  const reasoningParts: string[] = [];
  for (const part of content) {
    if (typeof part === "string") {
      textParts.push(part);
      continue;
    }
    const block = asRecord(part);
    if (!block) continue;
    const type = asString(block.type);
    if (
      type === "text" ||
      type === "input_text" ||
      type === "output_text" ||
      type === "summary_text" ||
      (!type && typeof block.text === "string")
    ) {
      const value = asString(block.text);
      if (value) textParts.push(value);
    } else if (type === "thinking" || type === "reasoning") {
      const value =
        asString(block.thinking) ?? asString(block.text) ?? asString(block.summary);
      if (value) reasoningParts.push(value);
    } else if (type === "tool_use" || type === "function_call") {
      const name = asString(block.name) ?? "tool";
      const id =
        asString(block.id) ?? asString(block.call_id) ?? `${name}:${toolUses.length}`;
      const input = stringifyCompact(block.input ?? block.arguments);
      toolUses.push({ id, name, input });
    } else if (type === "tool_result" || type === "function_call_output") {
      const callId = asString(block.tool_use_id) ?? asString(block.call_id) ?? "";
      const output =
        typeof block.content === "string"
          ? block.content
          : Array.isArray(block.content)
            ? block.content
                .map((c) => asString(asRecord(c)?.text) ?? stringifyCompact(c) ?? "")
                .filter(Boolean)
                .join("\n")
            : stringifyCompact(block.output ?? block.content);
      toolResults.push({
        callId,
        output,
        failed: block.is_error === true,
      });
    }
  }
  text = textParts.join("\n").trim();
  if (reasoningParts.length > 0) reasoning = reasoningParts.join("\n\n").trim();
  return { text, reasoning, toolUses, toolResults };
}

function extractResponsesReasoning(msg: Record<string, unknown>): string | null {
  if (Array.isArray(msg.summary)) {
    const parts = msg.summary
      .map((entry) =>
        typeof entry === "string"
          ? entry
          : (asString(asRecord(entry)?.text) ?? stringifyCompact(entry) ?? ""),
      )
      .filter(Boolean);
    if (parts.length > 0) return parts.join("\n\n").trim();
  }
  const direct = asString(msg.text) ?? asString(msg.thinking);
  if (direct) return direct;
  if (msg.content !== undefined) {
    const extracted = extractTextFromContent(msg.content);
    return extracted.reasoning || extracted.text || null;
  }
  return null;
}

function toolCallView(
  key: string,
  name: string,
  input: string | null,
  output: string | null,
  statusKind: string,
  callId: string | null,
): RenderedToolCallView {
  return {
    itemKey: key,
    toolName: name,
    statusKind,
    toolCallId: callId,
    presentation: {
      kind: "generic",
      summary: null,
      input,
      output,
    },
    reconstruction: READY,
  };
}

function messageFingerprint(raw: unknown): string {
  try {
    return JSON.stringify(raw);
  } catch {
    return String(raw);
  }
}

function isVerifiedPrefix(
  prefix: readonly unknown[],
  full: readonly unknown[],
): boolean {
  if (prefix.length === 0 || prefix.length > full.length) return false;
  for (let i = 0; i < prefix.length; i += 1) {
    if (messageFingerprint(prefix[i]) !== messageFingerprint(full[i])) {
      return false;
    }
  }
  return true;
}

function appendConversationMessages(
  items: RenderedTimelineItem[],
  messages: unknown[],
  prefix: string,
  seqStart: number,
  timestamp: string | null,
): number {
  let seq = seqStart;
  const pendingTools = new Map<string, RenderedToolCallView>();

  const attachResult = (callId: string, output: string | null, failed: boolean) => {
    const existing = pendingTools.get(callId);
    if (existing && existing.presentation.kind === "generic") {
      existing.presentation.output = output;
      existing.statusKind = failed ? "failed" : "completed";
      return true;
    }
    return false;
  };

  for (let i = 0; i < messages.length; i += 1) {
    const msg = asRecord(messages[i]);
    if (!msg) continue;

    const itemType = asString(msg.type);
    if (itemType === "reasoning") {
      const reasoning = extractResponsesReasoning(msg);
      if (reasoning) {
        items.push({
          kind: "assistantMessage",
          itemKey: `${prefix}:reasoning:${i}`,
          requestId: null,
          sequence: seq++,
          content: null,
          reasoning,
          timestamp,
          reconstruction: READY,
        });
      }
      continue;
    }
    if (itemType === "function_call") {
      const name = asString(msg.name) ?? "tool";
      const callId = asString(msg.call_id) ?? asString(msg.id) ?? `${prefix}:fc:${i}`;
      const view = toolCallView(
        `${prefix}:tool:${i}`,
        name,
        stringifyCompact(msg.arguments),
        null,
        "completed",
        callId,
      );
      pendingTools.set(callId, view);
      items.push({
        kind: "toolGroup",
        itemKey: `${prefix}:tg:${i}`,
        messageSequence: seq++,
        tools: [view],
      });
      continue;
    }
    if (itemType === "function_call_output") {
      const callId = asString(msg.call_id) ?? "";
      const output = stringifyCompact(msg.output);
      if (!attachResult(callId, output, false) && output) {
        items.push({
          kind: "toolGroup",
          itemKey: `${prefix}:tgo:${i}`,
          messageSequence: seq++,
          tools: [
            toolCallView(
              `${prefix}:toolout:${i}`,
              "tool_output",
              null,
              output,
              "completed",
              callId || null,
            ),
          ],
        });
      }
      continue;
    }

    const role = asString(msg.role);
    if (!role || role === "system" || role === "developer") continue;

    if (role === "tool") {
      const callId = asString(msg.tool_call_id) ?? "";
      const extracted = extractTextFromContent(msg.content);
      const output = extracted.text || stringifyCompact(msg.content);
      if (!attachResult(callId, output, false) && output) {
        items.push({
          kind: "toolGroup",
          itemKey: `${prefix}:toolrole:${i}`,
          messageSequence: seq++,
          tools: [
            toolCallView(
              `${prefix}:toolrole:${i}:call`,
              asString(msg.name) ?? "tool",
              null,
              output,
              "completed",
              callId || null,
            ),
          ],
        });
      }
      continue;
    }

    const extracted = extractTextFromContent(msg.content);

    if (role === "user") {
      for (const res of extracted.toolResults) {
        attachResult(res.callId, res.output, res.failed);
      }
      if (extracted.text) {
        items.push({
          kind: "userMessage",
          itemKey: `${prefix}:u:${i}`,
          requestId: null,
          ownsTurn: true,
          sequence: seq++,
          content: extracted.text,
          timestamp,
          reconstruction: READY,
        });
      }
      continue;
    }

    if (role === "assistant") {
      const rawToolCalls = Array.isArray(msg.tool_calls) ? msg.tool_calls : [];
      const groupTools: RenderedToolCallView[] = [];
      for (let t = 0; t < rawToolCalls.length; t += 1) {
        const call = asRecord(rawToolCalls[t]);
        if (!call) continue;
        const fn = asRecord(call.function);
        const name = asString(fn?.name) ?? asString(call.name) ?? "tool";
        const callId = asString(call.id) ?? `${prefix}:tc:${i}:${t}`;
        const args = stringifyCompact(fn?.arguments ?? call.arguments);
        const view = toolCallView(
          `${prefix}:tc:${i}:${t}`,
          name,
          args,
          null,
          "completed",
          callId,
        );
        pendingTools.set(callId, view);
        groupTools.push(view);
      }
      for (let t = 0; t < extracted.toolUses.length; t += 1) {
        const use = extracted.toolUses[t]!;
        const view = toolCallView(
          `${prefix}:tu:${i}:${t}`,
          use.name,
          use.input,
          null,
          "completed",
          use.id,
        );
        pendingTools.set(use.id, view);
        groupTools.push(view);
      }

      const reasoning =
        extracted.reasoning ??
        asString(msg.reasoning_content) ??
        asString(msg.reasoning);

      if (extracted.text || reasoning) {
        items.push({
          kind: "assistantMessage",
          itemKey: `${prefix}:a:${i}`,
          requestId: null,
          sequence: seq++,
          content: extracted.text || null,
          reasoning,
          timestamp,
          reconstruction: READY,
        });
      }
      if (groupTools.length > 0) {
        items.push({
          kind: "toolGroup",
          itemKey: `${prefix}:tg:${i}`,
          messageSequence: seq++,
          tools: groupTools,
        });
      }
    }
  }

  return seq;
}

function formatGoalProgressLines(liveSlot: LiveTrialSlot | null): string {
  const goal = liveSlot?.goal;
  const live = liveSlot?.live;
  if (!Array.isArray(goal) || goal.length === 0 || !live) return "";
  const lines: string[] = [];
  for (const entry of goal) {
    if (!entry || typeof entry.collection !== "string" || typeof entry.min !== "number")
      continue;
    let observed: number | undefined;
    if (entry.capture) {
      observed = live.captures?.[entry.capture];
    } else if (entry.collection === "schemas") {
      observed = Array.isArray(live.schemas) ? live.schemas.length : undefined;
    } else {
      observed = live.documents?.[entry.collection];
    }
    const observedText = typeof observed === "number" ? String(observed) : "?";
    const expectedText =
      typeof entry.max === "number" ? `${entry.min}..${entry.max}` : String(entry.min);
    const target = entry.capture
      ? `${entry.collection} (${entry.capture})`
      : entry.collection;
    lines.push(`- ${target}: ${observedText}/${expectedText}`);
  }
  return lines.join("\n");
}

/** Converts an eval trial's completed retained transcript (or live SSE progress
    while running) into `RenderedTimelineItem[]` for Desktop's existing
    `TranscriptPanel`. */
export function projectEvalTrialTimeline(params: {
  trialDetail: EvalTrialDetailResponse | null;
  caseDetail: EvalCaseDetailResponse | null;
  liveSlot: LiveTrialSlot | null;
  isRunning: boolean;
}): RenderedTimelineItem[] {
  const { trialDetail, caseDetail, liveSlot, isRunning } = params;
  const items: RenderedTimelineItem[] = [];
  let seq = 0;

  const transcript = asRecord(trialDetail?.transcript);
  const stages = Array.isArray(transcript?.stages) ? transcript.stages : [];

  if (stages.length > 0) {
    let prevSessionId: string | null = null;
    let prevSessionMessages: unknown[] = [];

    for (let s = 0; s < stages.length; s += 1) {
      const stage = asRecord(stages[s]);
      if (!stage) continue;
      const prefix = `stage:${s}`;
      const sessionId = asString(stage.session_id);
      const calls = Array.isArray(stage.calls) ? stage.calls : [];
      const lastCall = calls.length > 0 ? asRecord(calls[calls.length - 1]) : null;
      const callTime = asString(lastCall?.created_at);
      const req = asRecord(lastCall?.request);
      const fullConversation = Array.isArray(req?.messages)
        ? req.messages
        : Array.isArray(req?.input)
          ? req.input
          : [];
      const context = asRecord(stage.context);
      const reduced = context?.final_call_reduced === true;
      const sameSession =
        sessionId !== null && prevSessionId !== null && sessionId === prevSessionId;

      let conversation = fullConversation;
      if (sameSession && !reduced && prevSessionMessages.length > 0) {
        if (isVerifiedPrefix(prevSessionMessages, fullConversation)) {
          conversation = fullConversation.slice(prevSessionMessages.length);
        } else if (isVerifiedPrefix(fullConversation, prevSessionMessages)) {
          conversation = [];
        }
      }

      const beforeCount = items.length;
      if (conversation.length > 0) {
        seq = appendConversationMessages(
          items,
          conversation,
          `${prefix}:req`,
          seq,
          callTime,
        );
      } else if (!sameSession) {
        const caseStage = caseDetail?.stages[s];
        if (caseStage?.prompt) {
          items.push({
            kind: "userMessage",
            itemKey: `${prefix}:prompt`,
            requestId: asString(stage.request_id),
            ownsTurn: true,
            sequence: seq++,
            content: caseStage.prompt,
            timestamp: callTime,
            reconstruction: READY,
          });
        }
      }

      const finalOutput = asRecord(stage.final_output) ?? asRecord(lastCall?.output);
      let finalWire: unknown[] = [];
      if (finalOutput) {
        const wire = Array.isArray(finalOutput.wire) ? finalOutput.wire : [];
        finalWire = wire;
        const beforeFinal = items.length;
        if (wire.length > 0) {
          seq = appendConversationMessages(
            items,
            wire,
            `${prefix}:final`,
            seq,
            callTime,
          );
        }
        const reasoning = asString(finalOutput.reasoning);
        if (reasoning && items.length > beforeFinal) {
          const last = items[items.length - 1];
          if (last && last.kind === "assistantMessage" && !last.reasoning) {
            last.reasoning = reasoning;
          }
        } else if (items.length === beforeFinal && reasoning) {
          items.push({
            kind: "assistantMessage",
            itemKey: `${prefix}:final-reasoning`,
            requestId: asString(stage.request_id),
            sequence: seq++,
            content: null,
            reasoning,
            timestamp: callTime,
            reconstruction: READY,
          });
        }
      }

      if (sessionId !== null) {
        prevSessionId = sessionId;
        prevSessionMessages = [...fullConversation, ...finalWire];
      } else {
        prevSessionId = null;
        prevSessionMessages = [];
      }

      const compactions = Array.isArray(context?.compactions)
        ? context.compactions
        : [];
      for (let c = 0; c < compactions.length; c += 1) {
        const comp = asRecord(compactions[c]);
        if (!comp) continue;
        items.push({
          kind: "sessionCompaction",
          itemKey: `${prefix}:compact:${c}`,
          sequence: seq++,
          messagesCompacted:
            typeof comp.messages_compacted === "number"
              ? comp.messages_compacted
              : null,
          originalTokens:
            typeof comp.original_tokens === "number" ? comp.original_tokens : null,
          compactedTokens:
            typeof comp.compacted_tokens === "number" ? comp.compacted_tokens : null,
          timestamp: asString(comp.created_at),
          summary: null,
          filesRead: null,
          filesModified: null,
        });
      }

      if (items.length === beforeCount && !sameSession) {
        const outputs = Array.isArray(stage.outputs) ? stage.outputs : [];
        for (let o = 0; o < outputs.length; o += 1) {
          const out = asRecord(outputs[o]);
          const wire = Array.isArray(out?.wire) ? out.wire : [];
          if (wire.length > 0) {
            seq = appendConversationMessages(
              items,
              wire,
              `${prefix}:out:${o}`,
              seq,
              callTime,
            );
          }
        }
      }
    }
    return items;
  }

  // Live / pre-completion projection from case prompts + SSE `Progress` slot.
  const caseStages = caseDetail?.stages ?? [];
  const activeStageId = liveSlot?.stage_id ?? null;
  const activeIdx = activeStageId
    ? caseStages.findIndex((s) => s.stage_id === activeStageId)
    : -1;
  const stagesToShow =
    activeIdx >= 0 ? caseStages.slice(0, activeIdx + 1) : caseStages.slice(0, 1);

  for (let i = 0; i < stagesToShow.length; i += 1) {
    const stage = stagesToShow[i]!;
    if (stage.prompt) {
      items.push({
        kind: "userMessage",
        itemKey: `live:prompt:${stage.stage_id}`,
        requestId: null,
        ownsTurn: true,
        sequence: seq++,
        content: stage.prompt,
        timestamp: liveSlot?.started_at ?? null,
        reconstruction: READY,
      });
    }
  }

  const live = liveSlot?.live;
  if (live) {
    const tools: RenderedToolCallView[] = [];
    for (const [toolName, tally] of Object.entries(live.tools ?? {})) {
      const isLast = live.last_tool?.tool_name === toolName;
      const statusKind =
        isLast && live.last_tool?.state
          ? live.last_tool.state
          : tally.failed > 0
            ? "failed"
            : "completed";
      tools.push(
        toolCallView(
          `live:tool:${toolName}`,
          toolName,
          `${tally.calls} call${tally.calls === 1 ? "" : "s"}${tally.failed > 0 ? ` (${tally.failed} failed)` : ""}`,
          isLast ? (live.last_tool?.result ?? null) : null,
          statusKind,
          null,
        ),
      );
    }
    if (tools.length > 0) {
      items.push({
        kind: "toolGroup",
        itemKey: `live:tools:${liveSlot?.stage_id ?? "run"}`,
        messageSequence: seq++,
        tools,
      });
    }
    if (isRunning) {
      const stats: string[] = [];
      if (liveSlot?.stage_id) stats.push(`Stage \`${liveSlot.stage_id}\``);
      if (typeof live.model_turns === "number") stats.push(`${live.model_turns} turns`);
      if (typeof live.tool_calls === "number")
        stats.push(`${live.tool_calls} tool calls`);
      if (
        typeof live.input_tokens === "number" ||
        typeof live.output_tokens === "number"
      ) {
        stats.push(
          `${(live.input_tokens ?? 0).toLocaleString()} in / ${(live.output_tokens ?? 0).toLocaleString()} out tokens`,
        );
      }
      if (typeof live.elapsed_secs === "number")
        stats.push(`${live.elapsed_secs}s elapsed`);
      const goalLines = formatGoalProgressLines(liveSlot);
      const summary = [stats.join(" · "), goalLines].filter(Boolean).join("\n\n");
      items.push({
        kind: "liveAssistant",
        itemKey: `live:status:${liveSlot?.stage_id ?? "active"}`,
        content: summary || "Running trial on connected node…",
        reasoning: null,
      });
    }
  } else if (isRunning) {
    items.push({
      kind: "liveAssistant",
      itemKey: "live:waiting",
      content: "Waiting for trial execution updates from the connected node…",
      reasoning: null,
    });
  }

  return items;
}
